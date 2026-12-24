//! SQLite storage schema, persistent WAL connection management, and cached queries.
//!
//! STRICT records with a legacy read projection, FTS5 and little-endian f32 vectors.

mod backup;
pub(crate) mod engineering;
pub(crate) mod fts;
mod migration;
use t3_core::ro_vfs;
#[cfg(test)]
mod ro_vfs_tests;

pub use backup::BackupReceipt;

use crate::time::{deterministic_legacy_revision_id, split_compact_json_array_elements};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
    types::Value as SqlValue,
};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use t3_core::{SECRET_ERROR, SafePathGuard, T3Error, T3Result, contains_secret, content_hash_for};
use t3_protocol::memory::{
    EvidenceState, MemoryModule, MemoryRecord, MemoryRevision, MemoryScope, RecordSpec,
    ScopeFilter, VaultTier,
};

const SCHEMA_BASE_SQL: &str = "
CREATE TABLE IF NOT EXISTS meta(
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
    id UNINDEXED,
    title,
    content,
    tags,
    tokenize='unicode61'
);
CREATE TABLE IF NOT EXISTS memories_fts_map(
    id TEXT PRIMARY KEY,
    fts_rowid INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS memory_vectors(
    id TEXT PRIMARY KEY,
    model_id TEXT NOT NULL,
    dim INTEGER NOT NULL,
    vec_f32 BLOB NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS vault_sync(
    file_path TEXT PRIMARY KEY,
    mtime_ms REAL NOT NULL,
    content_hash TEXT NOT NULL,
    file_size INTEGER
);
";

const MIGRATION_COLUMNS: [(&str, &str); 8] = [
    ("version", "INTEGER NOT NULL DEFAULT 1"),
    ("hit_count", "INTEGER NOT NULL DEFAULT 0"),
    ("last_recalled_at", "TEXT"),
    ("history_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("supersedes_id", "TEXT"),
    ("memory_scope", "TEXT NOT NULL DEFAULT 'shared'"),
    ("worktree_id", "TEXT NOT NULL DEFAULT ''"),
    ("branch_name", "TEXT NOT NULL DEFAULT ''"),
];

const SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

const KNOWN_REVISION_KEYS: [&str; 9] = [
    "revisionId",
    "revision_id",
    "version",
    "title",
    "content",
    "updatedAt",
    "updated_at",
    "agent",
    "reason",
];

/// Unknown extra JSON fields preserved per `revision_id` for lossless history round-trips.
pub type HistoryUnknownFields = HashMap<String, Vec<(String, Value)>>;

/// Row stored in `vault_sync` tracking Markdown file reconciliation state.
#[derive(Debug, Clone, PartialEq)]
pub struct VaultSyncRow {
    /// Absolute path of the tracked Markdown file.
    pub file_path: String,
    /// File modification timestamp in milliseconds since Unix epoch.
    pub mtime_ms: f64,
    /// SHA-256 hex digest of the Markdown file's UTF-8 text.
    pub content_hash: String,
    /// File byte size recorded at last sync (`None` for legacy Node-written rows).
    pub file_size: Option<u64>,
}

/// Raw vector row fetched from `memory_vectors` joined with `records`.
#[derive(Debug, Clone)]
pub struct StoredVectorRow {
    /// Memory ID.
    pub id: String,
    /// Owning project slug (never `global` / `_global`).
    pub project_slug: String,
    /// Embedding model ID.
    pub model_id: String,
    /// Declared vector dimensionality.
    pub dim: usize,
    /// Little-endian `f32` bytes.
    pub vec_f32: Vec<u8>,
    /// Memory visibility scope (`Shared` or `Worktree`).
    pub scope: MemoryScope,
    /// Worktree identifier (empty for shared records).
    pub worktree_id: String,
}

/// Lightweight ownership metadata fetched for an existing row without decoding
/// potentially forbidden `global` rows into a [`MemoryRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordOwnership {
    /// Raw `project_slug` column.
    pub project_slug: String,
    /// Optional `project_root` column.
    pub project_root: Option<String>,
    /// Raw `memory_scope` column.
    pub memory_scope: Option<String>,
    /// Raw `worktree_id` column.
    pub worktree_id: String,
}

/// Persistent SQLite connection wrapper with WAL mode, symlink-safe parent
/// verification, and optional strict read-only mode.
#[derive(Debug)]
pub struct VaultDb {
    conn: Connection,
    db_path: PathBuf,
    read_only: bool,
}

impl VaultDb {
    /// Opens or creates the SQLite index database at `db_path`, verifying that
    /// its parent directory and DB/sidecar files are not symlinks, enabling WAL
    /// mode, applying idempotent migrations, and ensuring all indexes exist.
    pub fn open(db_path: impl AsRef<Path>) -> T3Result<Self> {
        let db_path = db_path.as_ref();
        let (guard, rel_db) = anchor_db_parent(db_path, true)?;
        Self::open_in_guard(&guard, &rel_db)
    }

    /// Opens or creates a SQLite database strictly inside an existing dirfd-anchored
    /// [`SafePathGuard`], verifying parent `(dev, ino)` stability and checking that
    /// the DB file and any `-wal`/`-shm`/`-journal` sidecars are not symlinks.
    pub fn open_in_guard(guard: &SafePathGuard, rel_db_path: impl AsRef<Path>) -> T3Result<Self> {
        let rel = rel_db_path.as_ref();
        let (resolved_path, rel_parent, before_dev_ino) =
            verify_db_and_sidecars_in_guard(guard, rel, true, true)?;

        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&resolved_path, flags).map_err(sqlite_err)?;

        verify_parent_dir_unchanged(guard, &rel_parent, before_dev_ino)?;
        let db = Self {
            conn,
            db_path: resolved_path,
            read_only: false,
        };
        retry_sqlite_busy(|| configure_pragmas(&db.conn))?;
        migration::ensure_schema(&db, guard, &rel_parent)?;
        fts::register(&db.conn)?;
        Ok(db)
    }

    /// Opens an existing SQLite database in strict 100% read-only mode
    /// (`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`), executing zero DDL,
    /// zero migrations, zero directory creation, and verifying parent/sidecar
    /// symlink safety.
    pub fn open_readonly(db_path: impl AsRef<Path>) -> T3Result<Self> {
        let db_path = db_path.as_ref();
        let (guard, rel_db) = anchor_db_parent(db_path, false)?;
        Self::open_readonly_in_guard(&guard, &rel_db)
    }

    /// Opens an existing SQLite database in strict 100% read-only mode inside an
    /// existing [`SafePathGuard`], guaranteeing zero creation or modification of
    /// `-wal` / `-shm` sidecar files at the VFS layer.
    pub fn open_readonly_in_guard(
        guard: &SafePathGuard,
        rel_db_path: impl AsRef<Path>,
    ) -> T3Result<Self> {
        let rel = rel_db_path.as_ref();
        let (resolved_path, rel_parent, before_dev_ino) =
            verify_db_and_sidecars_in_guard(guard, rel, false, false)?;
        let (has_nonempty_wal, has_shm) = inspect_wal_sidecars_in_guard(guard, rel)?;

        let conn = if !has_nonempty_wal {
            let uri = ro_vfs::encode_sqlite_uri_with_query(&resolved_path, "immutable=1");
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            Connection::open_with_flags(&uri, flags).map_err(sqlite_err)?
        } else if !has_shm {
            return Err(T3Error::Sqlite(format!(
                "refusing read-only open with non-empty -wal and missing -shm sidecar: {}",
                resolved_path.display()
            )));
        } else {
            ro_vfs::ensure_strict_ro_vfs_registered()?;
            let uri = ro_vfs::encode_sqlite_uri_with_query(&resolved_path, "readonly_shm=1");
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            Connection::open_with_flags_and_vfs(&uri, flags, ro_vfs::STRICT_RO_VFS_NAME)
                .map_err(sqlite_err)?
        };

        verify_parent_dir_unchanged(guard, &rel_parent, before_dev_ino)?;
        conn.execute_batch(
            "
            PRAGMA busy_timeout = 5000;
            PRAGMA query_only = ON;
            PRAGMA foreign_keys = ON;
            PRAGMA cache_size = -64000;
            ",
        )
        .map_err(sqlite_err)?;
        // Probe database header / WAL-index immediately so crash-leftover or
        // corrupted `-shm` files fail explicitly during open without touching disk.
        let _schema_version: i64 = conn
            .query_row("PRAGMA schema_version;", [], |r| r.get(0))
            .map_err(sqlite_err)?;
        fts::register(&conn)?;
        Ok(Self {
            conn,
            db_path: resolved_path,
            read_only: true,
        })
    }

    /// Returns the database path.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Returns `true` if this connection was opened in strict read-only mode.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Returns a shared reference to the underlying persistent [`Connection`].
    #[must_use]
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Returns a mutable reference to the underlying persistent [`Connection`].
    pub fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

fn anchor_db_parent(db_path: &Path, create_missing: bool) -> T3Result<(SafePathGuard, PathBuf)> {
    let Some(file_name) = db_path.file_name() else {
        return Err(T3Error::InvalidProjectScope(format!(
            "database path must include a filename: {}",
            db_path.display()
        )));
    };
    let parent = match db_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };

    // Walk up until we find an existing ancestor directory, rejecting any
    // symlink on the parent directory itself or any existing ancestor segment
    // being traversed below the anchor.
    let mut existing_ancestor = parent.to_path_buf();
    let mut missing_segments: Vec<OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(&existing_ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(T3Error::SymlinkEscape {
                        path: existing_ancestor,
                    });
                }
                if !meta.file_type().is_dir() {
                    return Err(T3Error::InvalidProjectScope(format!(
                        "database parent path is not a directory: {}",
                        existing_ancestor.display()
                    )));
                }
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if !create_missing {
                    return Err(T3Error::Io(err));
                }
                let Some(seg) = existing_ancestor.file_name() else {
                    return Err(T3Error::Io(err));
                };
                missing_segments.push(seg.to_os_string());
                match existing_ancestor.parent() {
                    Some(p) if !p.as_os_str().is_empty() => {
                        existing_ancestor = p.to_path_buf();
                    }
                    _ => {
                        existing_ancestor = PathBuf::from(".");
                    }
                }
            }
            Err(err) => return Err(T3Error::Io(err)),
        }
    }

    let guard = SafePathGuard::new(&existing_ancestor)?;
    let mut rel = PathBuf::new();
    for seg in missing_segments.into_iter().rev() {
        rel.push(seg);
    }
    rel.push(file_name);
    Ok((guard, rel))
}

fn verify_db_and_sidecars_in_guard(
    guard: &SafePathGuard,
    rel_db_path: &Path,
    create_parent: bool,
    allow_missing_db: bool,
) -> T3Result<(PathBuf, PathBuf, (u64, u64))> {
    let Some(leaf) = rel_db_path.file_name() else {
        return Err(T3Error::InvalidProjectScope(format!(
            "database path must include a filename: {}",
            rel_db_path.display()
        )));
    };
    let rel_parent = match rel_db_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };

    #[cfg(unix)]
    let dev_ino = {
        let (_dir_fd, dev, ino) = guard.open_verified_dir(&rel_parent, create_parent)?;
        (dev, ino)
    };
    #[cfg(not(unix))]
    let dev_ino = {
        if create_parent {
            let full_parent = guard.anchor().join(&rel_parent);
            fs::create_dir_all(&full_parent)?;
        }
        (0u64, 0u64)
    };

    let resolved_db = guard.assert_no_symlink_segments(rel_db_path, allow_missing_db)?;
    match fs::symlink_metadata(&resolved_db) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape { path: resolved_db });
            }
            if !meta.file_type().is_file() {
                return Err(T3Error::InvalidProjectScope(format!(
                    "database path is not a regular file: {}",
                    resolved_db.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && allow_missing_db => {}
        Err(err) => return Err(T3Error::Io(err)),
    }

    // Verify SQLite WAL/SHM/journal sidecar files (if present) are not symlinks.
    for suffix in SIDECAR_SUFFIXES {
        let mut sidecar_name = leaf.to_os_string();
        sidecar_name.push(suffix);
        let sidecar_rel = if rel_parent == Path::new(".") {
            PathBuf::from(sidecar_name)
        } else {
            rel_parent.join(sidecar_name)
        };
        let resolved_sidecar = guard.assert_no_symlink_segments(&sidecar_rel, true)?;
        if let Ok(meta) = fs::symlink_metadata(&resolved_sidecar) {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: resolved_sidecar,
                });
            }
            if !meta.file_type().is_file() {
                return Err(T3Error::InvalidProjectScope(format!(
                    "SQLite sidecar path is not a regular file: {}",
                    resolved_sidecar.display()
                )));
            }
        }
    }

    Ok((resolved_db, rel_parent, dev_ino))
}

#[cfg(unix)]
fn verify_parent_dir_unchanged(
    guard: &SafePathGuard,
    rel_parent: &Path,
    expected: (u64, u64),
) -> T3Result<()> {
    let (_fd, dev, ino) = guard.open_verified_dir(rel_parent, false)?;
    if (dev, ino) != expected {
        return Err(T3Error::InvalidProjectScope(format!(
            "SQLite parent directory identity drifted under {}",
            guard.anchor().display()
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_parent_dir_unchanged(
    _guard: &SafePathGuard,
    _rel_parent: &Path,
    _expected: (u64, u64),
) -> T3Result<()> {
    Ok(())
}

/// Converts a `rusqlite::Error` into [`T3Error::Sqlite`].
#[must_use]
pub fn sqlite_err(err: rusqlite::Error) -> T3Error {
    T3Error::Sqlite(err.to_string())
}

fn is_sqlite_busy(err: &T3Error) -> bool {
    let T3Error::Sqlite(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    lower.contains("database is locked")
        || lower.contains("database table is locked")
        || lower.contains("database schema is locked")
}

fn retry_sqlite_busy<T, F>(mut f: F) -> T3Result<T>
where
    F: FnMut() -> T3Result<T>,
{
    const MAX_ATTEMPTS: u32 = 12;
    let mut delay_ms = 20_u64;
    for attempt in 0..MAX_ATTEMPTS {
        match f() {
            Ok(val) => return Ok(val),
            Err(err) if is_sqlite_busy(&err) && attempt + 1 < MAX_ATTEMPTS => {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                delay_ms = delay_ms.saturating_mul(2).min(200);
            }
            Err(err) => return Err(err),
        }
    }
    f()
}

fn inspect_wal_sidecars_in_guard(
    guard: &SafePathGuard,
    rel_db_path: &Path,
) -> T3Result<(bool, bool)> {
    let Some(leaf) = rel_db_path.file_name() else {
        return Err(T3Error::InvalidProjectScope(format!(
            "database path must include a filename: {}",
            rel_db_path.display()
        )));
    };
    let rel_parent = match rel_db_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let sidecar_rel = |suffix: &str| {
        let mut name = leaf.to_os_string();
        name.push(suffix);
        if rel_parent == Path::new(".") {
            PathBuf::from(name)
        } else {
            rel_parent.join(name)
        }
    };

    let has_nonempty_wal = match guard.open_regular_nofollow(sidecar_rel("-wal")) {
        Ok(file) => file.metadata()?.len() > 0,
        Err(T3Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };
    let has_shm = match guard.open_regular_nofollow(sidecar_rel("-shm")) {
        Ok(_file) => true,
        Err(T3Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };
    Ok((has_nonempty_wal, has_shm))
}

/// Executes `f` inside a `BEGIN IMMEDIATE` SQLite transaction when the
/// connection is currently in autocommit mode (or directly within an active
/// caller transaction).
///
/// Uses `rusqlite::Transaction` (`DropBehavior::Rollback`) so both closure
/// errors and `COMMIT` failures (e.g. deferred foreign-key constraint errors)
/// roll back cleanly and restore `conn.is_autocommit() == true`.
pub fn run_in_immediate_tx<T, F>(conn: &Connection, f: F) -> T3Result<T>
where
    F: FnOnce(&Connection) -> T3Result<T>,
{
    if !conn.is_autocommit() {
        return f(conn);
    }
    let tx =
        Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(sqlite_err)?;
    let val = f(&tx)?;
    tx.commit().map_err(sqlite_err)?;
    Ok(val)
}

fn configure_pragmas(conn: &Connection) -> T3Result<()> {
    conn.execute_batch(
        "
        PRAGMA busy_timeout = 5000;
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
        PRAGMA foreign_keys = ON;
        PRAGMA journal_size_limit = 4194304;
        PRAGMA cache_size = -64000;
        ",
    )
    .map_err(sqlite_err)
}

const LEXICAL_VERSION: &str = "4";

pub(crate) fn lexical_index_ready(conn: &Connection) -> T3Result<bool> {
    Ok(conn.table_exists(None, "meta").map_err(sqlite_err)?
        && get_meta(conn, "lexical_version")?.as_deref() == Some(LEXICAL_VERSION))
}

fn backfill_fts_map_idempotent(conn: &Connection) -> T3Result<()> {
    if lexical_index_ready(conn)? {
        return Ok(());
    }
    run_in_immediate_tx(conn, |conn| {
        if lexical_index_ready(conn)? {
            return Ok(());
        }
        if !table_columns(conn, "memories_fts_map")?.contains("token_count") {
            conn.execute_batch(
                "ALTER TABLE memories_fts_map ADD COLUMN token_count INTEGER NOT NULL DEFAULT 0",
            )
            .map_err(sqlite_err)?;
        }
        conn.execute_batch("DELETE FROM memories_fts; DELETE FROM memories_fts_map;")
            .map_err(sqlite_err)?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT id,project_slug,title,content,tags_json FROM {RECORD_SOURCE}
            WHERE LOWER(TRIM(project_slug)) NOT IN ('_global','global')
            AND LOWER(TRIM(COALESCE(memory_scope,'shared'))) IN ('','shared','worktree')"
            ))
            .map_err(sqlite_err)?;
        let mut rows = stmt.query([]).map_err(sqlite_err)?;
        while let Some(row) = rows.next().map_err(sqlite_err)? {
            let field = |i: usize| row.get::<_, String>(i).map_err(sqlite_err);
            let tags = parse_tags_json(&field(4)?).join(" ");
            index_document(conn, &field(0)?, &field(1)?, &field(2)?, &field(3)?, &tags)?;
        }
        put_meta(conn, "lexical_version", LEXICAL_VERSION)
    })
}

pub(crate) fn index_document(
    conn: &Connection,
    id: &str,
    slug: &str,
    title: &str,
    body: &str,
    tags: &str,
) -> T3Result<()> {
    let stream = crate::lexical::stream(title, body, tags);
    let count = stream.split_ascii_whitespace().count();
    conn.prepare_cached("INSERT INTO memories_fts(id,title,content,tags) VALUES (?1,'',?2,?3)")
        .map_err(sqlite_err)?
        .execute(params![id, stream, crate::lexical::project_token(slug)])
        .map_err(sqlite_err)?;
    conn.prepare_cached(
        "INSERT OR REPLACE INTO memories_fts_map(id,fts_rowid,token_count) VALUES (?1,?2,?3)",
    )
    .map_err(sqlite_err)?
    .execute(params![id, conn.last_insert_rowid(), count as i64])
    .map_err(sqlite_err)?;
    Ok(())
}

fn table_columns(conn: &Connection, table: &str) -> T3Result<HashSet<String>> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sqlite_err)?;
    let mut cols = HashSet::new();
    for col in rows {
        cols.insert(col.map_err(sqlite_err)?);
    }
    Ok(cols)
}

/// Returns `true` if `raw` denotes the forbidden global scope/slug (`"global"` or `"_global"`).
#[must_use]
pub fn is_global_identifier(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "global" | "_global"
    )
}

pub(crate) fn vector_generation(conn: &Connection, slug: &str) -> T3Result<Option<String>> {
    get_meta(conn, &format!("vector_gen:{slug}"))
}

/// Queries SQLite `PRAGMA data_version` (microsecond read-only cross-connection change counter).
pub fn query_data_version(conn: &Connection) -> T3Result<i64> {
    conn.query_row("PRAGMA data_version;", [], |r| r.get(0))
        .map_err(sqlite_err)
}

/// Reads a value from the `meta` key-value table.
pub fn get_meta(conn: &Connection, key: &str) -> T3Result<Option<String>> {
    let mut stmt = conn
        .prepare_cached("SELECT value FROM meta WHERE key = ?1")
        .map_err(sqlite_err)?;
    stmt.query_row(params![key], |r| r.get(0))
        .optional()
        .map_err(sqlite_err)
}

/// Inserts or replaces a key-value entry in the `meta` table.
pub fn put_meta(conn: &Connection, key: &str, value: &str) -> T3Result<()> {
    let mut stmt = conn
        .prepare_cached("INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)")
        .map_err(sqlite_err)?;
    stmt.execute(params![key, value]).map_err(sqlite_err)?;
    Ok(())
}

/// Deletes a key from the `meta` table.
pub fn delete_meta(conn: &Connection, key: &str) -> T3Result<()> {
    let mut stmt = conn
        .prepare_cached("DELETE FROM meta WHERE key = ?1")
        .map_err(sqlite_err)?;
    stmt.execute(params![key]).map_err(sqlite_err)?;
    Ok(())
}

/// Lists all `(key, value)` pairs in `meta` whose key starts with `prefix`.
pub fn list_meta_by_prefix(conn: &Connection, prefix: &str) -> T3Result<Vec<(String, String)>> {
    let mut escaped = String::with_capacity(prefix.len() + 4);
    for ch in prefix.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    let mut stmt = conn
        .prepare_cached(
            "SELECT key, value FROM meta WHERE key LIKE ?1 ESCAPE '\\' ORDER BY key ASC",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(params![escaped], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(sqlite_err)?);
    }
    Ok(out)
}

/// Parses a module string from SQLite into [`MemoryModule`].
#[must_use]
pub fn parse_module(raw: &str) -> MemoryModule {
    match raw.trim().to_ascii_lowercase().as_str() {
        "constraints" => MemoryModule::Constraints,
        "architecture" => MemoryModule::Architecture,
        "pitfalls" => MemoryModule::Pitfalls,
        _ => MemoryModule::Topics,
    }
}

/// Parses a raw `memory_scope` value from SQLite into [`MemoryScope`].
///
/// Strictly accepts only `None` / `""` / `"shared"` -> `Shared` and `"worktree"` -> `Worktree`.
/// Rejects `"global"`, `"_global"`, and any unknown scope value with [`T3Error::InvalidProjectScope`].
pub fn parse_scope_strict(raw: Option<&str>) -> T3Result<MemoryScope> {
    let s = raw.unwrap_or("shared").trim().to_ascii_lowercase();
    match s.as_str() {
        "" | "shared" => Ok(MemoryScope::Shared),
        "worktree" => Ok(MemoryScope::Worktree),
        "global" | "_global" => Err(T3Error::InvalidProjectScope(
            "global memory scope is unavailable".to_owned(),
        )),
        other => Err(T3Error::InvalidProjectScope(format!(
            "unsupported memory scope: {other}"
        ))),
    }
}

/// Parses and normalizes revision history JSON (capped at 10 entries, filling
/// deterministic legacy `revisionId` matching Node's `JSON.stringify([id || null, idx, entry])`).
#[must_use]
pub fn parse_history_json(mem_id: &str, raw: &str) -> Vec<MemoryRevision> {
    parse_history_json_with_extras(mem_id, raw).0
}

pub(crate) fn history_has_secret_branch(extras: &HistoryUnknownFields) -> bool {
    extras.values().flatten().any(|(key, value)| {
        matches!(key.as_str(), "branch" | "branchName" | "branch_name")
            && value.as_str().is_some_and(contains_secret)
    })
}

/// Parses revision history JSON and simultaneously extracts any unknown fields
/// attached to each history entry (keyed by `revision_id`) so round-trips never
/// drop unknown fields or alter legacy selectors.
#[must_use]
pub fn parse_history_json_with_extras(
    mem_id: &str,
    raw: &str,
) -> (Vec<MemoryRevision>, HistoryUnknownFields) {
    let raw_elements = split_compact_json_array_elements(raw);
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) else {
        return (Vec::new(), HashMap::new());
    };
    let start = arr.len().saturating_sub(10);
    let raw_slice: Option<&[String]> = raw_elements
        .as_deref()
        .filter(|elems| elems.len() == arr.len())
        .map(|elems| &elems[start..]);

    let mut out = Vec::with_capacity(arr.len().saturating_sub(start));
    let mut extras_map: HistoryUnknownFields = HashMap::new();

    for (idx, val) in arr[start..].iter().enumerate() {
        let Some(obj) = val.as_object() else {
            continue;
        };
        let version = obj
            .get("version")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
            .unwrap_or(1);
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let content = obj
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let updated_at = obj
            .get("updatedAt")
            .or_else(|| obj.get("updated_at"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let agent = obj
            .get("agent")
            .and_then(Value::as_str)
            .unwrap_or("user")
            .to_owned();
        let reason = obj.get("reason").and_then(Value::as_str).map(str::to_owned);
        let revision_id = obj
            .get("revisionId")
            .or_else(|| obj.get("revision_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let compact_entry = raw_slice
                    .and_then(|s| s.get(idx))
                    .cloned()
                    .unwrap_or_else(|| serde_json::to_string(val).unwrap_or_default());
                deterministic_legacy_revision_id(Some(mem_id), idx, &compact_entry)
            });

        let mut extras = Vec::new();
        for (k, v) in obj {
            if !KNOWN_REVISION_KEYS.contains(&k.as_str()) {
                extras.push((k.clone(), v.clone()));
            }
        }
        if !extras.is_empty() {
            extras_map.insert(revision_id.clone(), extras);
        }

        out.push(MemoryRevision {
            revision_id,
            version,
            title,
            content,
            updated_at,
            agent,
            reason,
        });
    }
    (out, extras_map)
}

/// Serializes bounded revision history into a JSON array while re-attaching any
/// preserved unknown fields keyed by `revision_id`.
pub fn serialize_history_preserving_extras(
    history: &[MemoryRevision],
    extras_by_rev: &HistoryUnknownFields,
) -> T3Result<Value> {
    let bounded: &[MemoryRevision] = if history.len() > 10 {
        &history[history.len() - 10..]
    } else {
        history
    };
    let mut arr = Vec::with_capacity(bounded.len());
    for rev in bounded {
        let mut obj = match serde_json::to_value(rev)
            .map_err(|e| T3Error::Other(format!("failed to serialize revision: {e}")))?
        {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        if let Some(extras) = extras_by_rev.get(&rev.revision_id) {
            for (k, v) in extras {
                obj.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        arr.push(Value::Object(obj));
    }
    Ok(Value::Array(arr))
}

/// Parses a `tags_json` column value into `Vec<String>`.
#[must_use]
pub fn parse_tags_json(raw: &str) -> Vec<String> {
    match serde_json::from_str::<Vec<Value>>(raw) {
        Ok(arr) => arr
            .into_iter()
            .map(|v| match v {
                Value::String(s) => s,
                other => other.to_string(),
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Canonical SQL column list for selecting full [`MemoryRecord`] rows.
pub const MEMORY_SELECT_COLS: &str = "id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at, version, hit_count, last_recalled_at, history_json, supersedes_id, memory_scope, worktree_id, branch_name";

// Flattenable projection shared by the v3 read path and the external read-only view.
pub(crate) const RECORD_SOURCE: &str =
    "(SELECT r.id,s.project_slug,s.canonical_root AS project_root,
    r.legacy_module AS module,r.kind,r.title,r.statement AS content,r.agent,r.tags_json,
    coalesce(r.legacy_content_hash,r.norm_hash) AS content_hash,r.created_at,r.updated_at,
    r.version,r.hit_count,r.last_recalled_at,r.history_json,r.supersedes_id,
    CASE WHEN s.worktree_id='' THEN 'shared' ELSE 'worktree' END AS memory_scope,
    s.worktree_id,r.branch_name,r.lifecycle_state,r.vault_tier,r.subsystem,r.record_type,r.protected
    FROM records r JOIN scopes s USING(scope_key) WHERE NOT r.deleted
    AND lower(trim(s.project_slug)) NOT IN ('','global','_global'))";

/// A strictly read-only connection may still be looking at a pre-upgrade database.
pub(crate) fn read_source(c: &Connection) -> T3Result<&'static str> {
    if c.column_exists(None, "records", "history_json")
        .map_err(sqlite_err)?
    {
        Ok(RECORD_SOURCE)
    } else if engineering::available(c)? {
        Ok(
            "(SELECT m.*,r.lifecycle_state,r.vault_tier,r.subsystem,r.record_type,r.protected
            FROM memories m JOIN records r USING(id))",
        )
    } else {
        Ok("memories")
    }
}

/// Canonical qualified SQL column list for `memories m`.
pub const MEMORY_SELECT_COLS_M: &str = "m.id, m.project_slug, m.project_root, m.module, m.kind, m.title, m.content, m.agent, m.tags_json, m.content_hash, m.created_at, m.updated_at, m.version, m.hit_count, m.last_recalled_at, m.history_json, m.supersedes_id, m.memory_scope, m.worktree_id, m.branch_name";

/// Converts a SQLite row selected with [`MEMORY_SELECT_COLS`] into a [`MemoryRecord`].
///
/// Strictly rejects `"global"` / `"_global"` project slugs and any non-project
/// or unknown `memory_scope` value rather than silently coercing them to `Shared`.
pub fn row_to_record(row: &Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let id: String = row.get(0)?;
    let project_slug: String = row.get(1)?;
    if is_global_identifier(&project_slug) {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            1,
            rusqlite::types::Type::Text,
            Box::new(T3Error::InvalidProjectScope(
                "global memory record is unavailable".to_owned(),
            )),
        ));
    }
    let project_root: Option<String> = row.get(2)?;
    let module_raw: String = row.get(3)?;
    let kind: String = row.get(4)?;
    let title: String = row.get(5)?;
    let content: String = row.get(6)?;
    let agent: String = row.get(7)?;
    let tags_json: String = row.get(8)?;
    let content_hash: String = row.get(9)?;
    let created_at: String = row.get(10)?;
    let updated_at: String = row.get(11)?;
    let version_raw: i64 = row.get(12).unwrap_or(1);
    let hit_count_raw: i64 = row.get(13).unwrap_or(0);
    let last_recalled_at: Option<String> = row.get(14).unwrap_or(None);
    let history_json: String = row.get(15).unwrap_or_else(|_| "[]".to_owned());
    let supersedes_id: Option<String> = row.get(16).unwrap_or(None);
    let scope_raw: Option<String> = row.get(17)?;
    let worktree_id: String = row.get(18).unwrap_or_default();
    let branch_name: String = row.get(19).unwrap_or_default();

    let scope = parse_scope_strict(scope_raw.as_deref()).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(17, rusqlite::types::Type::Text, Box::new(err))
    })?;

    let version = u32::try_from(version_raw)
        .ok()
        .filter(|&v| v > 0)
        .unwrap_or(1);
    let hit_count = u64::try_from(hit_count_raw).unwrap_or(0);
    let history = parse_history_json(&id, &history_json);
    let tags = parse_tags_json(&tags_json);

    Ok(MemoryRecord {
        id,
        project_slug,
        project_root,
        module: parse_module(&module_raw),
        kind,
        title,
        content,
        agent,
        tags,
        content_hash: Some(content_hash),
        created_at,
        updated_at,
        scope,
        worktree_id,
        branch_name,
        version,
        hit_count,
        last_recalled_at: last_recalled_at.filter(|s| !s.is_empty()),
        supersedes_id: supersedes_id.filter(|s| !s.is_empty()),
        history,
        spec: Default::default(),
        score: None,
    })
}

/// Deletes an entry from `memories_fts` in O(log N) time via `memories_fts_map`
/// without triggering a full-table scan on `memories_fts`.
pub fn delete_fts_entry_by_id(conn: &Connection, id: &str) -> T3Result<()> {
    let mapped_rowid: Option<i64> = {
        let mut lookup = conn
            .prepare_cached("SELECT fts_rowid FROM memories_fts_map WHERE id = ?1")
            .map_err(sqlite_err)?;
        lookup
            .query_row(params![id], |r| r.get(0))
            .optional()
            .map_err(sqlite_err)?
    };

    if let Some(fts_rowid) = mapped_rowid {
        let mut del_fts = conn
            .prepare_cached("DELETE FROM memories_fts WHERE rowid = ?1")
            .map_err(sqlite_err)?;
        del_fts.execute(params![fts_rowid]).map_err(sqlite_err)?;

        let mut del_map = conn
            .prepare_cached("DELETE FROM memories_fts_map WHERE id = ?1")
            .map_err(sqlite_err)?;
        del_map.execute(params![id]).map_err(sqlite_err)?;
    }

    Ok(())
}

/// Inserts or updates a [`MemoryRecord`] in `records` and refreshes `memories_fts`
/// and `memories_fts_map` while preserving unknown fields in existing `history_json`.
pub fn upsert_record(conn: &Connection, record: &MemoryRecord) -> T3Result<()> {
    upsert_record_with_history_extras(conn, record, None)
}

/// Inserts or updates a [`MemoryRecord`], merging any caller-supplied unknown
/// history fields with existing DB history unknown fields for lossless persistence.
pub fn upsert_record_with_history_extras(
    conn: &Connection,
    record: &MemoryRecord,
    caller_extras: Option<&HistoryUnknownFields>,
) -> T3Result<()> {
    run_in_immediate_tx(conn, |c| {
        store_record(c, record, caller_extras, &RecordSpec::default())
    })
}

fn store_record(
    conn: &Connection,
    record: &MemoryRecord,
    caller_extras: Option<&HistoryUnknownFields>,
    spec: &RecordSpec,
) -> T3Result<()> {
    use engineering::valid_name;
    let inferred = record
        .tags
        .iter()
        .find_map(|s| s.strip_prefix("subsystem:").filter(|s| valid_name(s)))
        .or_else(|| {
            spec.anchors.as_ref()?.iter().find_map(|a| {
                a.path
                    .split_once('/')
                    .map(|p| p.0)
                    .filter(|s| valid_name(s))
            })
        });
    let subsystem = spec.subsystem.as_deref().or(inferred);
    let payload = spec.payload.as_ref().map(ToString::to_string);
    let anchors = spec
        .anchors
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| T3Error::Protocol(e.to_string()))?;
    let has_v2_structured = spec.record_type.is_some()
        || spec.subsystem.is_some()
        || spec.evidence_state.is_some()
        || spec.vault_tier.is_some()
        || spec.payload.is_some()
        || spec.anchors.is_some()
        || spec.edges.is_some();
    let tier = if !has_v2_structured {
        None
    } else if matches!(spec.evidence_state, None | Some(EvidenceState::Unverified)) {
        Some("candidate")
    } else {
        spec.vault_tier.map(VaultTier::as_str)
    };
    if is_global_identifier(&record.project_slug) || record.project_slug.trim().is_empty() {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }

    let tags_json = serde_json::to_string(&record.tags)
        .map_err(|e| T3Error::Other(format!("failed to serialize tags: {e}")))?;

    let mut merged_extras: HistoryUnknownFields = {
        let existing_hist_raw: Option<String> = conn
            .prepare_cached("SELECT history_json FROM records WHERE id = ?1")
            .map_err(sqlite_err)?
            .query_row(params![record.id], |r| r.get(0))
            .optional()
            .map_err(sqlite_err)?;
        match existing_hist_raw {
            Some(raw) => parse_history_json_with_extras(&record.id, &raw).1,
            None => HashMap::new(),
        }
    };
    if contains_secret(&record.branch_name)
        || history_has_secret_branch(&merged_extras)
        || caller_extras.is_some_and(history_has_secret_branch)
    {
        return Err(T3Error::SecretDetected {
            context: SECRET_ERROR.to_owned(),
        });
    }
    if let Some(extra) = caller_extras {
        for (rev_id, pairs) in extra {
            merged_extras.insert(rev_id.clone(), pairs.clone());
        }
    }

    let history_val = serialize_history_preserving_extras(&record.history, &merged_extras)?;
    let history_json = serde_json::to_string(&history_val)
        .map_err(|e| T3Error::Other(format!("failed to serialize history: {e}")))?;

    let ch = content_hash_for(&record.content);
    let version = i64::from(record.version.max(1));
    let hit_count = i64::try_from(record.hit_count).unwrap_or(i64::MAX);
    let tags_text = record.tags.join(" ");

    let key = ensure_scope(conn, record)?;
    let primitive = match record.module.as_str() {
        "pitfalls" => "regression",
        "constraints" => "contract",
        "topics" | "architecture" => "decision",
        _ => match record.kind.as_str() {
            "pitfall" => "regression",
            "constraint" => "contract",
            _ => "decision",
        },
    };
    let changed = conn
        .prepare_cached(include_str!("schema/upsert.sql"))
        .map_err(sqlite_err)?
        .execute(params![
            record.id,
            key,
            record.module.as_str(),
            record.kind,
            record.title,
            record.content,
            record.agent,
            tags_json,
            ch,
            t3_core::sha256_hex(record.content.as_bytes()),
            record.created_at,
            record.updated_at,
            version,
            hit_count,
            record.last_recalled_at,
            history_json,
            record.supersedes_id,
            record.branch_name,
            t3_protocol::memory::is_pinned_or_core(record),
            crate::time::generate_revision_id(),
            subsystem,
            spec.record_type.map(|x| x.as_str()),
            primitive,
            spec.lifecycle_state.map(|x| x.as_str()),
            spec.evidence_state.map(|x| x.as_str()),
            tier,
            payload,
            anchors,
            spec.source_origin.map(|x| x.as_str()),
            spec.defect_state.map(|x| x.as_str()),
            spec.severity.map(|x| x.as_str()),
            spec.release_blocker.map(i64::from),
            spec.evidence_ref.as_deref()
        ])
        .map_err(sqlite_err)?;
    if changed != 1 {
        return Err(T3Error::InvalidProjectScope("reserved record id".into()));
    }
    delete_fts_entry_by_id(conn, &record.id)?;

    index_document(
        conn,
        &record.id,
        &record.project_slug,
        &record.title,
        &record.content,
        &tags_text,
    )
}

pub(crate) fn ensure_scope(conn: &Connection, r: &MemoryRecord) -> T3Result<String> {
    let root = r
        .project_root
        .as_deref()
        .filter(|p| Path::new(p).is_absolute())
        .ok_or_else(|| T3Error::InvalidProjectScope("absolute project root required".into()))?;
    let key = match r.scope {
        MemoryScope::Shared if r.worktree_id.is_empty() => format!("{}::shared", r.project_slug),
        MemoryScope::Worktree if !r.worktree_id.is_empty() => {
            format!("{}::wt::{}", r.project_slug, r.worktree_id)
        }
        _ => {
            return Err(T3Error::InvalidProjectScope(
                "inconsistent worktree scope".into(),
            ));
        }
    };
    conn.prepare_cached(
        "INSERT INTO scopes(scope_key,project_slug,canonical_root,worktree_id,updated_at)
        VALUES(?1,?2,?3,?4,?5) ON CONFLICT(scope_key) DO NOTHING",
    )
    .map_err(sqlite_err)?
    .execute(params![
        key,
        r.project_slug,
        root,
        r.worktree_id,
        r.updated_at
    ])
    .map_err(sqlite_err)?;
    let mismatch =
        || T3Error::InvalidProjectScope("reserved id or scope ownership mismatch".into());
    let existing: String = conn
        .prepare_cached(
            "SELECT canonical_root FROM scopes WHERE scope_key=?1 AND project_slug=?2
         AND worktree_id=?3 AND NOT EXISTS(SELECT 1 FROM legacy_unmigrated WHERE id=?4)",
        )
        .map_err(sqlite_err)?
        .query_row(params![key, r.project_slug, r.worktree_id, r.id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(sqlite_err)?
        .ok_or_else(mismatch)?;
    if existing != root {
        let canonical = t3_core::normalize_project_root(Path::new(root));
        let previous = Path::new(&existing);
        if !previous.is_absolute() || t3_core::normalize_project_root(previous) != canonical {
            return Err(mismatch());
        }
        let changed = conn
            .execute(
                "UPDATE scopes SET canonical_root=?1 WHERE scope_key=?2 AND project_slug=?3
             AND worktree_id=?4 AND canonical_root=?5",
                params![
                    canonical.to_str().ok_or_else(mismatch)?,
                    key,
                    r.project_slug,
                    r.worktree_id,
                    existing
                ],
            )
            .map_err(sqlite_err)?;
        if changed != 1 {
            return Err(mismatch());
        }
    }
    Ok(key)
}

/// Keep immutable revisions and their parent tombstone, removing live indexes atomically.
pub fn delete_record_by_id(conn: &Connection, id: &str) -> T3Result<()> {
    retire_record(conn, id, None).map(|_| ())
}

/// Retire only shared rows or rows owned by the requested worktree.
pub fn delete_record_by_id_scoped(
    conn: &Connection,
    id: &str,
    project_slug: &str,
    worktree_id: &str,
) -> T3Result<bool> {
    if is_global_identifier(project_slug) || project_slug.trim().is_empty() {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".into(),
        ));
    }
    retire_record(conn, id, Some((project_slug, worktree_id)))
}

fn retire_record(conn: &Connection, id: &str, owner: Option<(&str, &str)>) -> T3Result<bool> {
    run_in_immediate_tx(conn, |c| {
        let changed=c.execute("UPDATE records SET deleted=1,lifecycle_state='retired',current_rev_id=?2,updated_at=?3
            WHERE id=?1 AND NOT deleted AND scope_key IN (SELECT scope_key FROM scopes
             WHERE lower(trim(project_slug)) NOT IN ('','global','_global')
             AND (?4 IS NULL OR (project_slug=?4 AND worktree_id IN ('',?5))))",
             params![id,crate::time::generate_revision_id(),crate::time::now_iso(),owner.map(|o|o.0),owner.map(|o|o.1)]).map_err(sqlite_err)?;
        if changed == 0 {
            return Ok(false);
        }
        delete_fts_entry_by_id(c, id)?;
        delete_vector(c, id)?;
        Ok(true)
    })
}

/// Stores a little-endian `f32` vector, returning false for empty, non-finite or zero input.
pub fn put_vector(
    conn: &Connection,
    id: &str,
    model_id: &str,
    vec: &[f32],
    updated_at: &str,
) -> T3Result<bool> {
    if vec.is_empty() || !vec.iter().all(|v| v.is_finite()) || !vec.iter().any(|&v| v != 0.0) {
        return Ok(false);
    }
    let mut blob = Vec::with_capacity(vec.len() * 4);
    for &f in vec {
        blob.extend_from_slice(&f.to_le_bytes());
    }
    let dim = i64::try_from(vec.len())
        .map_err(|_| T3Error::Other("vector dimension overflow".to_owned()))?;
    let mut stmt = conn
        .prepare_cached(
            "INSERT OR REPLACE INTO memory_vectors(id, model_id, dim, vec_f32, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .map_err(sqlite_err)?;
    stmt.execute(params![id, model_id, dim, blob, updated_at])
        .map_err(sqlite_err)?;
    Ok(true)
}

/// Writes a deferred embedding only while the computed snapshot is still
/// current. The SQLite writer lock covers both the comparison and the write.
pub(crate) fn put_vector_if_current(
    conn: &mut Connection,
    snapshot: &MemoryRecord,
    model: &str,
    vector: &[f32],
    updated_at: &str,
) -> T3Result<Option<(MemoryScope, String)>> {
    let source = read_source(conn)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sqlite_err)?;
    let current: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            &format!(
                "SELECT memory_scope, worktree_id FROM {source}
             WHERE id = ?1 AND project_slug = ?2 AND version = ?3 AND content_hash = ?4
               AND title = ?5 AND content = ?6"
            ),
            params![
                snapshot.id,
                snapshot.project_slug,
                snapshot.version,
                snapshot.content_hash,
                snapshot.title,
                snapshot.content,
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sqlite_err)?;
    let Some((scope, worktree_id)) = current else {
        return Ok(None);
    };
    let scope = parse_scope_strict(scope.as_deref())?;
    if !put_vector(&tx, &snapshot.id, model, vector, updated_at)? {
        return Ok(None);
    }
    tx.commit().map_err(sqlite_err)?;
    Ok(Some((scope, worktree_id.unwrap_or_default())))
}

/// Deletes a vector row by memory ID.
pub fn delete_vector(conn: &Connection, id: &str) -> T3Result<()> {
    let mut stmt = conn
        .prepare_cached("DELETE FROM memory_vectors WHERE id = ?1")
        .map_err(sqlite_err)?;
    stmt.execute(params![id]).map_err(sqlite_err)?;
    Ok(())
}

/// Preserve vectors belonging to excluded legacy rows even during startup cleanup.
pub fn cleanup_orphan_vectors(conn: &Connection) -> T3Result<usize> {
    let mut stmt = conn
        .prepare_cached("DELETE FROM memory_vectors WHERE id NOT IN (SELECT id FROM records WHERE NOT deleted UNION ALL SELECT id FROM legacy_unmigrated)")
        .map_err(sqlite_err)?;
    stmt.execute([]).map_err(sqlite_err)
}

/// Reads all valid non-global vector rows joined with their owning memory's
/// `project_slug`, `memory_scope`, and `worktree_id`.
pub fn load_all_vector_rows(conn: &Connection) -> T3Result<Vec<StoredVectorRow>> {
    load_vector_rows(conn, None)
}

pub fn load_project_vector_rows(conn: &Connection, slug: &str) -> T3Result<Vec<StoredVectorRow>> {
    load_vector_rows(conn, Some(slug))
}

fn load_vector_rows(conn: &Connection, slug: Option<&str>) -> T3Result<Vec<StoredVectorRow>> {
    let source = read_source(conn)?;
    let filter = if slug.is_some() {
        "AND m.project_slug = ?1"
    } else {
        ""
    };
    let mut stmt = conn
        .prepare_cached(
            &format!("SELECT v.id, m.project_slug, v.model_id, v.dim, v.vec_f32, m.memory_scope, m.worktree_id
             FROM {source} m
             CROSS JOIN memory_vectors v ON m.id = v.id
             WHERE LOWER(TRIM(m.project_slug)) NOT IN ('_global', 'global')
               AND LOWER(TRIM(COALESCE(m.memory_scope, 'shared'))) IN ('', 'shared', 'worktree') {filter}"),
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(slug), |row| {
            let id: String = row.get(0)?;
            let project_slug: String = row.get(1)?;
            let model_id: String = row.get(2)?;
            let dim_i64: i64 = row.get(3)?;
            let vec_f32: Vec<u8> = row.get(4)?;
            let scope_raw: Option<String> = row.get(5)?;
            let worktree_id: String = row.get(6).unwrap_or_default();
            Ok((
                id,
                project_slug,
                model_id,
                dim_i64,
                vec_f32,
                scope_raw,
                worktree_id,
            ))
        })
        .map_err(sqlite_err)?;

    let mut out = Vec::new();
    for item in rows {
        let (id, project_slug, model_id, dim_i64, vec_f32, scope_raw, worktree_id) =
            item.map_err(sqlite_err)?;
        if is_global_identifier(&project_slug) {
            continue;
        }
        let Ok(scope) = parse_scope_strict(scope_raw.as_deref()) else {
            continue;
        };
        let Ok(dim) = usize::try_from(dim_i64) else {
            continue;
        };
        if dim == 0 || vec_f32.len() != dim.saturating_mul(4) {
            continue;
        }
        out.push(StoredVectorRow {
            id,
            project_slug,
            model_id,
            dim,
            vec_f32,
            scope,
            worktree_id,
        });
    }
    Ok(out)
}

/// Reads raw `history_json` strings for a batch of memory IDs (used for lossless Markdown export).
pub fn get_raw_history_json_by_ids(
    conn: &Connection,
    ids: &[String],
) -> T3Result<HashMap<String, String>> {
    let source = read_source(conn)?;
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(200) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!("SELECT id, history_json FROM {source} WHERE id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?
                        .unwrap_or_else(|| "[]".to_owned()),
                ))
            })
            .map_err(sqlite_err)?;
        for row in rows {
            let (id, raw) = row.map_err(sqlite_err)?;
            out.insert(id, raw);
        }
    }
    Ok(out)
}

/// Reads the `vault_sync` snapshot for `file_path` (pure read query, compatible
/// with both migrated DBs and legacy read-only Node DBs lacking `file_size`).
pub fn get_vault_sync(conn: &Connection, file_path: &str) -> T3Result<Option<VaultSyncRow>> {
    let cols = table_columns(conn, "vault_sync")?;
    if cols.contains("file_size") {
        let mut stmt = conn
            .prepare_cached(
                "SELECT file_path, mtime_ms, content_hash, file_size FROM vault_sync WHERE file_path = ?1",
            )
            .map_err(sqlite_err)?;
        stmt.query_row(params![file_path], |row| {
            let sz_i64: Option<i64> = row.get(3)?;
            Ok(VaultSyncRow {
                file_path: row.get(0)?,
                mtime_ms: row.get(1)?,
                content_hash: row.get(2)?,
                file_size: sz_i64.and_then(|v| u64::try_from(v).ok()),
            })
        })
        .optional()
        .map_err(sqlite_err)
    } else {
        let mut stmt = conn
            .prepare_cached(
                "SELECT file_path, mtime_ms, content_hash FROM vault_sync WHERE file_path = ?1",
            )
            .map_err(sqlite_err)?;
        stmt.query_row(params![file_path], |row| {
            Ok(VaultSyncRow {
                file_path: row.get(0)?,
                mtime_ms: row.get(1)?,
                content_hash: row.get(2)?,
                file_size: None,
            })
        })
        .optional()
        .map_err(sqlite_err)
    }
}

/// Updates `vault_sync` for `file_path` including optional `file_size`.
pub fn put_vault_sync(
    conn: &Connection,
    file_path: &str,
    mtime_ms: f64,
    content_hash: &str,
    file_size: Option<u64>,
) -> T3Result<()> {
    let sz = file_size.and_then(|s| i64::try_from(s).ok());
    let mut stmt = conn
        .prepare_cached(
            "INSERT OR REPLACE INTO vault_sync(file_path, mtime_ms, content_hash, file_size)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .map_err(sqlite_err)?;
    stmt.execute(params![file_path, mtime_ms, content_hash, sz])
        .map_err(sqlite_err)?;
    Ok(())
}

/// Inspects raw ownership columns of a single memory row by ID without decoding
/// global records into a [`MemoryRecord`].
pub fn inspect_record_ownership(conn: &Connection, id: &str) -> T3Result<Option<RecordOwnership>> {
    let source = read_source(conn)?;
    if conn
        .table_exists(None, "legacy_unmigrated")
        .map_err(sqlite_err)?
        && conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM legacy_unmigrated WHERE id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sqlite_err)?
    {
        return Err(T3Error::InvalidProjectScope("reserved legacy id".into()));
    }
    let mut stmt = conn
        .prepare_cached(
            &format!("SELECT project_slug, project_root, memory_scope, worktree_id FROM {source} WHERE id = ?1"),
        )
        .map_err(sqlite_err)?;
    stmt.query_row(params![id], |row| {
        Ok(RecordOwnership {
            project_slug: row.get(0)?,
            project_root: row.get(1)?,
            memory_scope: row.get(2)?,
            worktree_id: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        })
    })
    .optional()
    .map_err(sqlite_err)
}

/// Fetches a single non-global [`MemoryRecord`] by exact ID.
///
/// Rejects global or unknown-scope records via [`row_to_record`].
pub fn get_record_by_id(conn: &Connection, id: &str) -> T3Result<Option<MemoryRecord>> {
    let source = read_source(conn)?;
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM {source}
         WHERE id = ?1
           AND LOWER(TRIM(project_slug)) NOT IN ('_global', 'global')
           AND LOWER(TRIM(COALESCE(memory_scope, 'shared'))) IN ('', 'shared', 'worktree')"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
    stmt.query_row(params![id], row_to_record)
        .optional()
        .map_err(sqlite_err)
}

/// Fetches a single [`MemoryRecord`] by exact ID strictly filtered at the SQL
/// layer to `(project_slug, worktree_id)` and excluding `global` rows.
pub fn get_scoped_record_by_id(
    conn: &Connection,
    id: &str,
    project_slug: &str,
    worktree_id: &str,
) -> T3Result<Option<MemoryRecord>> {
    let source = read_source(conn)?;
    if is_global_identifier(project_slug) {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM {source}
         WHERE id = ?1
           AND project_slug = ?2
           AND LOWER(TRIM(project_slug)) NOT IN ('_global', 'global')
           AND (
               LOWER(TRIM(COALESCE(memory_scope, 'shared'))) IN ('', 'shared')
               OR (LOWER(TRIM(memory_scope)) = 'worktree' AND worktree_id = ?3)
           )"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
    stmt.query_row(params![id, project_slug, worktree_id], row_to_record)
        .optional()
        .map_err(sqlite_err)
}

/// Fetches multiple memory records in batched `WHERE id IN (...)` queries
/// strictly enforcing project ownership, `scope_filter`, `worktree_id`, and
/// non-global constraints directly in SQL.
pub fn get_records_by_ids(
    conn: &Connection,
    ids: &[String],
    project_slug: &str,
    owners: &[String],
    scope_filter: ScopeFilter,
    worktree_id: &str,
) -> T3Result<HashMap<String, MemoryRecord>> {
    let source = read_source(conn)?;
    if is_global_identifier(project_slug) {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }
    if ids.is_empty() || owners.is_empty() {
        return Ok(HashMap::new());
    }

    let owner_placeholders = vec!["?"; owners.len()].join(", ");
    let scope_sql = match scope_filter {
        ScopeFilter::Shared => "LOWER(TRIM(COALESCE(memory_scope, 'shared'))) IN ('', 'shared')",
        ScopeFilter::Worktree => "(LOWER(TRIM(memory_scope)) = 'worktree' AND worktree_id = ?)",
        ScopeFilter::Auto | ScopeFilter::All => {
            "(LOWER(TRIM(COALESCE(memory_scope, 'shared'))) IN ('', 'shared') OR (LOWER(TRIM(memory_scope)) = 'worktree' AND worktree_id = ?))"
        }
    };

    let mut out = HashMap::with_capacity(ids.len());
    // SQLite default variable ceiling is >= 999; chunk conservatively at 200.
    for chunk in ids.chunks(200) {
        let id_placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT {MEMORY_SELECT_COLS} FROM {source}
             WHERE id IN ({id_placeholders})
               AND project_slug = ?
               AND LOWER(TRIM(project_slug)) NOT IN ('_global', 'global')
               AND project_root IN ({owner_placeholders})
               AND LOWER(TRIM(COALESCE(memory_scope, 'shared'))) != 'global'
               AND {scope_sql}"
        );

        let mut vals: Vec<SqlValue> = Vec::with_capacity(chunk.len() + owners.len() + 2);
        for id in chunk {
            vals.push(SqlValue::Text(id.clone()));
        }
        vals.push(SqlValue::Text(project_slug.to_owned()));
        for o in owners {
            vals.push(SqlValue::Text(o.clone()));
        }
        if matches!(
            scope_filter,
            ScopeFilter::Worktree | ScopeFilter::Auto | ScopeFilter::All
        ) {
            vals.push(SqlValue::Text(worktree_id.to_owned()));
        }

        let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals), row_to_record)
            .map_err(sqlite_err)?;
        for row in rows {
            let rec = row.map_err(sqlite_err)?;
            out.insert(rec.id.clone(), rec);
        }
    }
    Ok(out)
}

/// Checks if any non-global rows exist in `records` for `project_slug`.
pub fn slug_has_rows(conn: &Connection, slug: &str) -> T3Result<bool> {
    let source = read_source(conn)?;
    if is_global_identifier(slug) {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT 1 FROM {source} WHERE project_slug = ?1 LIMIT 1"
        ))
        .map_err(sqlite_err)?;
    let found: Option<i64> = stmt
        .query_row(params![slug], |r| r.get(0))
        .optional()
        .map_err(sqlite_err)?;
    Ok(found.is_some())
}

#[cfg(test)]
mod tests;
