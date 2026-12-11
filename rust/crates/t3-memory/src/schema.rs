//! SQLite storage schema, persistent WAL connection management, and cached queries.
//!
//! 100% compatible with existing `~/.t3/hub/memory/index.sqlite` schema, FTS5
//! virtual table, indexes, and little-endian `f32` vector BLOB layout.

mod backup;
mod ro_vfs;
mod sha256_stream;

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
use t3_protocol::memory::{MemoryModule, MemoryRecord, MemoryRevision, MemoryScope, ScopeFilter};

const SCHEMA_BASE_SQL: &str = "
CREATE TABLE IF NOT EXISTS meta(
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS memories(
    id TEXT PRIMARY KEY,
    project_slug TEXT NOT NULL,
    project_root TEXT,
    module TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    agent TEXT NOT NULL,
    tags_json TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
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
CREATE INDEX IF NOT EXISTS idx_memories_project ON memories(project_slug);
CREATE INDEX IF NOT EXISTS idx_memories_module ON memories(project_slug, module);
CREATE INDEX IF NOT EXISTS idx_memories_hash ON memories(project_slug, module, content_hash);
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

const POST_MIGRATION_INDEXES_SQL: &str = "
CREATE INDEX IF NOT EXISTS idx_memories_slug_scope_updated
    ON memories(project_slug, memory_scope, updated_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_memories_slug_scope_wt_updated
    ON memories(project_slug, memory_scope, worktree_id, updated_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_memories_slug_mod_scope_wt
    ON memories(project_slug, module, memory_scope, worktree_id, updated_at DESC, id ASC);
CREATE INDEX IF NOT EXISTS idx_memories_slug_root
    ON memories(project_slug, project_root);
CREATE INDEX IF NOT EXISTS idx_memory_vectors_model_dim
    ON memory_vectors(model_id, dim);
";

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

/// Raw vector row fetched from `memory_vectors` joined with `memories`.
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
        retry_sqlite_busy(|| {
            configure_pragmas(&conn)?;
            ensure_schema(&conn)
        })?;
        Ok(Self {
            conn,
            db_path: resolved_path,
            read_only: false,
        })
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

fn ensure_schema(conn: &Connection) -> T3Result<()> {
    conn.execute_batch(SCHEMA_BASE_SQL).map_err(sqlite_err)?;

    let existing_cols = table_columns(conn, "memories")?;
    for (col_name, col_def) in MIGRATION_COLUMNS {
        if !existing_cols.contains(col_name) {
            let alter = format!("ALTER TABLE memories ADD COLUMN {col_name} {col_def}");
            if let Err(err) = conn.execute_batch(&alter) {
                let msg = err.to_string().to_ascii_lowercase();
                if !msg.contains("duplicate column name") {
                    return Err(sqlite_err(err));
                }
            }
        }
    }

    let sync_cols = table_columns(conn, "vault_sync")?;
    if !sync_cols.contains("file_size")
        && let Err(err) = conn.execute_batch("ALTER TABLE vault_sync ADD COLUMN file_size INTEGER")
    {
        let msg = err.to_string().to_ascii_lowercase();
        if !msg.contains("duplicate column name") {
            return Err(sqlite_err(err));
        }
    }

    conn.execute_batch(POST_MIGRATION_INDEXES_SQL)
        .map_err(sqlite_err)?;

    backfill_fts_map_idempotent(conn)?;
    conn.execute_batch(backup::VAULT_BACKUPS_STRICT_MIGRATION_SQL)
        .map_err(sqlite_err)?;
    Ok(())
}

fn backfill_fts_map_idempotent(conn: &Connection) -> T3Result<()> {
    // Only backfill if `memories_fts` has rows not mapped in `memories_fts_map`
    // or if `memories_fts_map` count disagrees with `memories_fts`.
    let fts_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM memories_fts", [], |r| r.get(0))
        .map_err(sqlite_err)?;
    let map_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM memories_fts_map", [], |r| r.get(0))
        .map_err(sqlite_err)?;
    let has_missing: bool = if fts_count > 0 && map_count == fts_count {
        conn.query_row(
            "SELECT 1 FROM memories_fts f
             LEFT JOIN memories_fts_map m ON m.id = f.id
             WHERE m.id IS NULL OR m.fts_rowid != f.rowid
             LIMIT 1",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(sqlite_err)?
        .is_some()
    } else {
        fts_count != map_count
    };

    if has_missing {
        run_in_immediate_tx(conn, |conn| {
            conn.execute("DELETE FROM memories_fts_map", [])
                .map_err(sqlite_err)?;
            conn.execute(
                "INSERT OR REPLACE INTO memories_fts_map(id, fts_rowid)
                 SELECT id, rowid FROM memories_fts",
                [],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })?;
    }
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

/// Inserts or updates a [`MemoryRecord`] in `memories` and refreshes `memories_fts`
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
    if is_global_identifier(&record.project_slug) {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }

    let tags_json = serde_json::to_string(&record.tags)
        .map_err(|e| T3Error::Other(format!("failed to serialize tags: {e}")))?;

    let mut merged_extras: HistoryUnknownFields = {
        let existing_hist_raw: Option<String> = conn
            .prepare_cached("SELECT history_json FROM memories WHERE id = ?1")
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

    delete_fts_entry_by_id(conn, &record.id)?;

    {
        let mut upsert_stmt = conn
            .prepare_cached(
                "INSERT INTO memories(
                    id, project_slug, project_root, module, kind, title, content, agent,
                    tags_json, content_hash, created_at, updated_at,
                    version, hit_count, last_recalled_at, history_json, supersedes_id,
                    memory_scope, worktree_id, branch_name
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12,
                    ?13, ?14, ?15, ?16, ?17,
                    ?18, ?19, ?20
                )
                ON CONFLICT(id) DO UPDATE SET
                    project_slug = excluded.project_slug,
                    project_root = excluded.project_root,
                    module = excluded.module,
                    kind = excluded.kind,
                    title = excluded.title,
                    content = excluded.content,
                    agent = excluded.agent,
                    tags_json = excluded.tags_json,
                    content_hash = excluded.content_hash,
                    updated_at = excluded.updated_at,
                    version = excluded.version,
                    hit_count = excluded.hit_count,
                    last_recalled_at = excluded.last_recalled_at,
                    history_json = excluded.history_json,
                    supersedes_id = excluded.supersedes_id,
                    memory_scope = excluded.memory_scope,
                    worktree_id = excluded.worktree_id,
                    branch_name = excluded.branch_name",
            )
            .map_err(sqlite_err)?;

        upsert_stmt
            .execute(params![
                record.id,
                record.project_slug,
                record.project_root,
                record.module.as_str(),
                record.kind,
                record.title,
                record.content,
                record.agent,
                tags_json,
                ch,
                record.created_at,
                record.updated_at,
                version,
                hit_count,
                record.last_recalled_at,
                history_json,
                record.supersedes_id,
                record.scope.as_str(),
                record.worktree_id,
                record.branch_name,
            ])
            .map_err(sqlite_err)?;
    }

    {
        let mut ins_fts = conn
            .prepare_cached(
                "INSERT INTO memories_fts(id, title, content, tags) VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(sqlite_err)?;
        ins_fts
            .execute(params![record.id, record.title, record.content, tags_text])
            .map_err(sqlite_err)?;
        let fts_rowid = conn.last_insert_rowid();

        let mut ins_map = conn
            .prepare_cached(
                "INSERT OR REPLACE INTO memories_fts_map(id, fts_rowid) VALUES (?1, ?2)",
            )
            .map_err(sqlite_err)?;
        ins_map
            .execute(params![record.id, fts_rowid])
            .map_err(sqlite_err)?;
    }

    Ok(())
}

/// Deletes a memory record from `memories`, `memories_fts`, `memories_fts_map`,
/// and `memory_vectors`, strictly propagating all SQLite errors.
pub fn delete_record_by_id(conn: &Connection, id: &str) -> T3Result<()> {
    {
        let mut stmt = conn
            .prepare_cached("DELETE FROM memories WHERE id = ?1")
            .map_err(sqlite_err)?;
        stmt.execute(params![id]).map_err(sqlite_err)?;
    }
    delete_fts_entry_by_id(conn, id)?;
    {
        let mut stmt = conn
            .prepare_cached("DELETE FROM memory_vectors WHERE id = ?1")
            .map_err(sqlite_err)?;
        stmt.execute(params![id]).map_err(sqlite_err)?;
    }
    Ok(())
}

/// Deletes a memory record ONLY if it belongs to `(project_slug, worktree_id)`
/// and is non-global, removing its rows from `memories`, `memories_fts`,
/// `memories_fts_map`, and `memory_vectors` while strictly propagating all errors.
pub fn delete_record_by_id_scoped(
    conn: &Connection,
    id: &str,
    project_slug: &str,
    worktree_id: &str,
) -> T3Result<bool> {
    if is_global_identifier(project_slug) {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }
    let deleted_rows = {
        let mut stmt = conn
            .prepare_cached(
                "DELETE FROM memories
                 WHERE id = ?1
                   AND project_slug = ?2
                   AND LOWER(TRIM(project_slug)) NOT IN ('_global', 'global')
                   AND (
                       LOWER(TRIM(COALESCE(memory_scope, 'shared'))) IN ('', 'shared')
                       OR (LOWER(TRIM(memory_scope)) = 'worktree' AND worktree_id = ?3)
                   )",
            )
            .map_err(sqlite_err)?;
        stmt.execute(params![id, project_slug, worktree_id])
            .map_err(sqlite_err)?
    };
    if deleted_rows == 0 {
        return Ok(false);
    }
    delete_fts_entry_by_id(conn, id)?;
    {
        let mut stmt = conn
            .prepare_cached("DELETE FROM memory_vectors WHERE id = ?1")
            .map_err(sqlite_err)?;
        stmt.execute(params![id]).map_err(sqlite_err)?;
    }
    Ok(true)
}

/// Stores a little-endian `f32` embedding vector in `memory_vectors`.
pub fn put_vector(
    conn: &Connection,
    id: &str,
    model_id: &str,
    vec: &[f32],
    updated_at: &str,
) -> T3Result<()> {
    if vec.is_empty() || !vec.iter().all(|v| v.is_finite()) || !vec.iter().any(|&v| v != 0.0) {
        return Ok(());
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
    Ok(())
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
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sqlite_err)?;
    let current: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT memory_scope, worktree_id FROM memories
             WHERE id = ?1 AND project_slug = ?2 AND version = ?3 AND content_hash = ?4
               AND title = ?5 AND content = ?6",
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
    put_vector(&tx, &snapshot.id, model, vector, updated_at)?;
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

/// Removes orphan vectors whose memory ID no longer exists in `memories`.
pub fn cleanup_orphan_vectors(conn: &Connection) -> T3Result<usize> {
    let mut stmt = conn
        .prepare_cached("DELETE FROM memory_vectors WHERE id NOT IN (SELECT id FROM memories)")
        .map_err(sqlite_err)?;
    stmt.execute([]).map_err(sqlite_err)
}

/// Reads all valid non-global vector rows joined with their owning memory's
/// `project_slug`, `memory_scope`, and `worktree_id`.
pub fn load_all_vector_rows(conn: &Connection) -> T3Result<Vec<StoredVectorRow>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT v.id, m.project_slug, v.model_id, v.dim, v.vec_f32, m.memory_scope, m.worktree_id
             FROM memory_vectors v
             JOIN memories m ON m.id = v.id
             WHERE LOWER(TRIM(m.project_slug)) NOT IN ('_global', 'global')
               AND LOWER(TRIM(COALESCE(m.memory_scope, 'shared'))) IN ('', 'shared', 'worktree')",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map([], |row| {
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
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(200) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!("SELECT id, history_json FROM memories WHERE id IN ({placeholders})");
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
    let mut stmt = conn
        .prepare_cached(
            "SELECT project_slug, project_root, memory_scope, worktree_id FROM memories WHERE id = ?1",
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
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM memories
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
    if is_global_identifier(project_slug) {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM memories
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
            "SELECT {MEMORY_SELECT_COLS} FROM memories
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

/// Checks if any non-global rows exist in `memories` for `project_slug`.
pub fn slug_has_rows(conn: &Connection, slug: &str) -> T3Result<bool> {
    if is_global_identifier(slug) {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }
    let mut stmt = conn
        .prepare_cached("SELECT 1 FROM memories WHERE project_slug = ?1 LIMIT 1")
        .map_err(sqlite_err)?;
    let found: Option<i64> = stmt
        .query_row(params![slug], |r| r.get(0))
        .optional()
        .map_err(sqlite_err)?;
    Ok(found.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("t3-mem-schema-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn explain_plan(conn: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(3)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    #[test]
    fn opens_wal_mode_creates_all_tables_and_composite_indexes() {
        let dir = TestDir::new("wal");
        let db_path = dir.0.join("index.sqlite");
        let db = VaultDb::open(&db_path).unwrap();

        let mode: String = db
            .conn()
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");

        let fk: i64 = db
            .conn()
            .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);

        for expected_idx in [
            "idx_memory_vectors_model_dim",
            "idx_memories_slug_scope_wt_updated",
            "idx_memories_slug_mod_scope_wt",
        ] {
            let idx: Option<String> = db
                .conn()
                .query_row(
                    "SELECT name FROM sqlite_master WHERE type='index' AND name=?1",
                    params![expected_idx],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            assert_eq!(idx.as_deref(), Some(expected_idx), "missing {expected_idx}");
        }

        let cols = table_columns(db.conn(), "memories").unwrap();
        for (name, _) in MIGRATION_COLUMNS {
            assert!(cols.contains(name), "missing migrated column {name}");
        }
    }

    #[test]
    fn upgrades_v1_schema_idempotently_backfills_fts_map_and_cleans_orphan_vectors() {
        let dir = TestDir::new("v1-upgrade");
        let db_path = dir.0.join("index.sqlite");

        // Create a v1-only memories table + legacy FTS row without memories_fts_map.
        {
            let raw = Connection::open(&db_path).unwrap();
            raw.execute_batch(
                "
                CREATE TABLE memories(
                    id TEXT PRIMARY KEY,
                    project_slug TEXT NOT NULL,
                    project_root TEXT,
                    module TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    title TEXT NOT NULL,
                    content TEXT NOT NULL,
                    agent TEXT NOT NULL,
                    tags_json TEXT NOT NULL,
                    content_hash TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE VIRTUAL TABLE memories_fts USING fts5(id UNINDEXED, title, content, tags, tokenize='unicode61');
                CREATE TABLE memory_vectors(id TEXT PRIMARY KEY, model_id TEXT NOT NULL, dim INTEGER NOT NULL, vec_f32 BLOB NOT NULL, updated_at TEXT NOT NULL);
                CREATE TABLE vault_sync(file_path TEXT PRIMARY KEY, mtime_ms REAL NOT NULL, content_hash TEXT NOT NULL);
                INSERT INTO memories(id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at)
                VALUES ('mem_legacy1', 'proj', '/repo', 'constraints', 'constraint', 'Legacy', 'Body', 'user', '[]', 'h1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                INSERT INTO memories_fts(id, title, content, tags) VALUES ('mem_legacy1', 'Legacy', 'Body', '');
                INSERT INTO memory_vectors(id, model_id, dim, vec_f32, updated_at) VALUES ('orphan_1', 'local', 2, X'0000803F00000000', '2026-01-01T00:00:00Z');
                ",
            )
            .unwrap();
        }

        let db = VaultDb::open(&db_path).unwrap();
        let cols = table_columns(db.conn(), "memories").unwrap();
        assert!(cols.contains("memory_scope"));
        assert!(cols.contains("worktree_id"));
        assert!(cols.contains("history_json"));

        // Verify memories_fts_map was backfilled from memories_fts!
        let mapped: Option<i64> = db
            .conn()
            .query_row(
                "SELECT fts_rowid FROM memories_fts_map WHERE id = 'mem_legacy1'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert!(mapped.is_some());

        // Deleting via delete_record_by_id removes FTS row via rowid without scan.
        delete_record_by_id(db.conn(), "mem_legacy1").unwrap();
        let fts_left: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM memories_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_left, 0);

        let removed = cleanup_orphan_vectors(db.conn()).unwrap();
        assert_eq!(removed, 1);
    }

    #[test]
    fn explain_query_plan_verifies_no_table_scans_for_fts_delete_worktree_list_and_module_export() {
        let dir = TestDir::new("eqp");
        let db = VaultDb::open(dir.0.join("index.sqlite")).unwrap();

        // 1. FTS map lookup + FTS delete by rowid:
        //    - memories_fts_map lookup uses PK index (no SCAN memories_fts_map).
        //    - FTS5 rowid delete uses `VIRTUAL TABLE INDEX 0:=` (exact rowid seek),
        //      NOT `VIRTUAL TABLE INDEX 0:` (full virtual table scan like `WHERE id = ?`).
        let fts_map_plan = explain_plan(
            db.conn(),
            "SELECT fts_rowid FROM memories_fts_map WHERE id = 'mem_1'",
        );
        assert!(
            fts_map_plan
                .iter()
                .all(|l| !l.contains("SCAN memories_fts_map")),
            "unexpected scan in fts_map_plan: {fts_map_plan:?}"
        );
        let fts_del_plan = explain_plan(db.conn(), "DELETE FROM memories_fts WHERE rowid = 1");
        assert!(
            fts_del_plan
                .iter()
                .any(|l| l.contains("VIRTUAL TABLE INDEX 0:=")),
            "expected FTS5 rowid index seek (`VIRTUAL TABLE INDEX 0:=`), got: {fts_del_plan:?}"
        );
        // Counterexample: unindexed `WHERE id = ?` causes a full scan (`VIRTUAL TABLE INDEX 0:` with no `=`).
        let bad_fts_plan = explain_plan(db.conn(), "DELETE FROM memories_fts WHERE id = 'mem_1'");
        assert!(
            bad_fts_plan
                .iter()
                .all(|l| !l.contains("VIRTUAL TABLE INDEX 0:=")),
            "expected unindexed id delete to lack rowid seek: {bad_fts_plan:?}"
        );

        // 2. Worktree-filtered list query: uses idx_memories_slug_scope_wt_updated, no SCAN memories.
        let wt_list_plan = explain_plan(
            db.conn(),
            "SELECT id FROM memories
             WHERE project_slug = 'proj' AND memory_scope = 'worktree' AND worktree_id = '~wt1'
             ORDER BY updated_at DESC, id ASC
             LIMIT 50",
        );
        assert!(
            wt_list_plan.iter().all(|l| !l.contains("SCAN memories")),
            "unexpected scan in wt_list_plan: {wt_list_plan:?}"
        );
        assert!(
            wt_list_plan
                .iter()
                .any(|l| l.contains("idx_memories_slug_scope_wt_updated")),
            "expected composite worktree index in wt_list_plan: {wt_list_plan:?}"
        );

        // 3. Module Markdown export query: uses idx_memories_slug_mod_scope_wt, no SCAN memories.
        let mod_export_plan = explain_plan(
            db.conn(),
            "SELECT id FROM memories
             WHERE project_slug = 'proj' AND module = 'constraints'
               AND memory_scope = 'worktree' AND worktree_id = '~wt1'
             ORDER BY updated_at DESC, id ASC",
        );
        assert!(
            mod_export_plan.iter().all(|l| !l.contains("SCAN memories")),
            "unexpected scan in mod_export_plan: {mod_export_plan:?}"
        );
        assert!(
            mod_export_plan
                .iter()
                .any(|l| l.contains("idx_memories_slug_mod_scope_wt")),
            "expected composite module index in mod_export_plan: {mod_export_plan:?}"
        );
    }

    #[test]
    fn rejects_global_scope_and_unknown_scope_in_decoder_vectors_and_batched_ids() {
        let dir = TestDir::new("global-reject");
        let db = VaultDb::open(dir.0.join("index.sqlite")).unwrap();

        // Directly insert forbidden global and unknown-scope rows + vectors into SQLite.
        db.conn()
            .execute_batch(
                "
                INSERT INTO memories(id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at, memory_scope, worktree_id)
                VALUES
                  ('mem_g1', '_global', '/repo', 'constraints', 'constraint', 'G1', 'Body', 'user', '[]', 'h1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'global', ''),
                  ('mem_g2', 'proj', '/repo', 'constraints', 'constraint', 'G2', 'Body', 'user', '[]', 'h2', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'global', ''),
                  ('mem_u1', 'proj', '/repo', 'constraints', 'constraint', 'U1', 'Body', 'user', '[]', 'h3', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'weird_scope', ''),
                  ('mem_ok', 'proj', '/repo', 'constraints', 'constraint', 'OK', 'Body', 'user', '[]', 'h4', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'shared', ''),
                  ('mem_other', 'proj2', '/repo2', 'constraints', 'constraint', 'Other', 'Body', 'user', '[]', 'h5', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'shared', '');
                INSERT INTO memory_vectors(id, model_id, dim, vec_f32, updated_at)
                VALUES
                  ('mem_g1', 'm1', 2, X'0000803F00000000', '2026-01-01T00:00:00Z'),
                  ('mem_g2', 'm1', 2, X'0000803F00000000', '2026-01-01T00:00:00Z'),
                  ('mem_u1', 'm1', 2, X'0000803F00000000', '2026-01-01T00:00:00Z'),
                  ('mem_ok', 'm1', 2, X'0000803F00000000', '2026-01-01T00:00:00Z');
                ",
            )
            .unwrap();

        // Decoder strictly rejects global and unknown scopes.
        assert!(parse_scope_strict(Some("global")).is_err());
        assert!(parse_scope_strict(Some("_global")).is_err());
        assert!(parse_scope_strict(Some("weird_scope")).is_err());
        let raw_sql = format!("SELECT {MEMORY_SELECT_COLS} FROM memories WHERE id = ?1");
        assert!(
            db.conn()
                .query_row(&raw_sql, params!["mem_g2"], row_to_record)
                .is_err()
        );
        assert!(
            db.conn()
                .query_row(&raw_sql, params!["mem_u1"], row_to_record)
                .is_err()
        );

        // Vector loader excludes global and unknown rows.
        let vecs = load_all_vector_rows(db.conn()).unwrap();
        assert_eq!(vecs.len(), 1);
        assert_eq!(vecs[0].id, "mem_ok");
        assert_eq!(vecs[0].scope, MemoryScope::Shared);

        // get_records_by_ids filters out global and cross-project rows in SQL.
        let ids = vec![
            "mem_g1".to_owned(),
            "mem_g2".to_owned(),
            "mem_u1".to_owned(),
            "mem_ok".to_owned(),
            "mem_other".to_owned(),
        ];
        let fetched = get_records_by_ids(
            db.conn(),
            &ids,
            "proj",
            &["/repo".to_owned()],
            ScopeFilter::Auto,
            "",
        )
        .unwrap();
        assert_eq!(fetched.len(), 1);
        assert!(fetched.contains_key("mem_ok"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_parent_db_and_sidecars_on_open_and_open_readonly() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new("symlink-db");
        let outside = TestDir::new("symlink-db-out");

        // 1. Symlink parent directory rejected.
        let sym_dir = dir.0.join("evil-parent");
        symlink(&outside.0, &sym_dir).unwrap();
        assert!(matches!(
            VaultDb::open(sym_dir.join("index.sqlite")),
            Err(T3Error::SymlinkEscape { .. })
        ));

        // 2. Create real DB, then plant symlink -wal sidecar.
        let real_db = dir.0.join("real.sqlite");
        {
            let _db = VaultDb::open(&real_db).unwrap();
        }
        let wal_path = dir.0.join("real.sqlite-wal");
        let _ = fs::remove_file(&wal_path);
        let outside_wal = outside.0.join("fake-wal");
        fs::write(&outside_wal, b"evil").unwrap();
        symlink(&outside_wal, &wal_path).unwrap();

        assert!(matches!(
            VaultDb::open(&real_db),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            VaultDb::open_readonly(&real_db),
            Err(T3Error::SymlinkEscape { .. })
        ));
        fs::remove_file(&wal_path).unwrap();

        // 3. open_readonly succeeds on clean DB and blocks writes.
        let ro = VaultDb::open_readonly(&real_db).unwrap();
        assert!(ro.is_read_only());
        assert!(put_meta(ro.conn(), "k", "v").is_err());
    }

    #[test]
    fn preserves_unknown_history_fields_losslessly_across_upsert() {
        let dir = TestDir::new("lossless-history");
        let db = VaultDb::open(dir.0.join("index.sqlite")).unwrap();

        let legacy_hist = r#"[{"version":1,"title":"Old","content":"Body","updatedAt":"2026-01-01T00:00:00Z","agent":"user","customMeta":{"authorNote":"keep-me"}}]"#;
        db.conn()
            .execute(
                "INSERT INTO memories(id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at, version, history_json, memory_scope, worktree_id)
                 VALUES ('mem_hist1', 'proj', '/repo', 'constraints', 'constraint', 'Now', 'Now body', 'user', '[]', 'h1', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z', 2, ?1, 'shared', '')",
                params![legacy_hist],
            )
            .unwrap();

        let mut rec = get_record_by_id(db.conn(), "mem_hist1").unwrap().unwrap();
        assert_eq!(rec.history.len(), 1);
        let original_rev_id = rec.history[0].revision_id.clone();

        // Upsert record back (e.g. after editing tags) and verify unknown field & selector survive!
        rec.tags.push("verified".to_owned());
        upsert_record(db.conn(), &rec).unwrap();

        let stored_raw: String = db
            .conn()
            .query_row(
                "SELECT history_json FROM memories WHERE id = 'mem_hist1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(stored_raw.contains("customMeta"));
        assert!(stored_raw.contains("keep-me"));
        assert!(stored_raw.contains(&original_rev_id));

        let reread = get_record_by_id(db.conn(), "mem_hist1").unwrap().unwrap();
        assert_eq!(reread.history[0].revision_id, original_rev_id);
    }

    #[test]
    fn run_in_immediate_tx_rolls_back_on_deferred_fk_commit_failure_and_restores_autocommit() {
        let dir = TestDir::new("deferred-fk-commit-fail");
        let db_path = dir.0.join("index.sqlite");
        {
            let db = VaultDb::open(&db_path).unwrap();
            db.conn()
                .execute_batch(
                    "
                    CREATE TABLE fk_parent(id INTEGER PRIMARY KEY);
                    CREATE TABLE fk_child(
                        id INTEGER PRIMARY KEY,
                        parent_id INTEGER NOT NULL REFERENCES fk_parent(id)
                    );
                    ",
                )
                .unwrap();

            assert!(db.conn().is_autocommit());

            // Defer FK enforcement until COMMIT so the INSERT succeeds inside the
            // transaction body and the error fires strictly inside `tx.commit()`.
            let commit_res = run_in_immediate_tx(db.conn(), |conn| {
                conn.execute_batch("PRAGMA defer_foreign_keys = ON;")
                    .map_err(sqlite_err)?;
                conn.execute("INSERT INTO fk_child(id, parent_id) VALUES (1, 999)", [])
                    .map_err(sqlite_err)?;
                Ok(())
            });
            assert!(
                matches!(commit_res, Err(T3Error::Sqlite(_))),
                "deferred FK violation must fail at COMMIT, got: {commit_res:?}"
            );
            assert!(
                db.conn().is_autocommit(),
                "connection MUST return to autocommit after failed COMMIT"
            );

            let child_count: i64 = db
                .conn()
                .query_row("SELECT COUNT(*) FROM fk_child", [], |r| r.get(0))
                .unwrap();
            assert_eq!(child_count, 0, "failed COMMIT must roll back inserted row");

            // Subsequent write in `run_in_immediate_tx` must actually commit (not stay
            // stranded in a leaked transaction!).
            run_in_immediate_tx(db.conn(), |conn| {
                put_meta(conn, "post_failed_commit", "durably-committed")
            })
            .unwrap();
            assert!(db.conn().is_autocommit());

            // When already inside an outer transaction, `run_in_immediate_tx` must
            // execute directly without taking over the outer commit/rollback lifecycle.
            db.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
            assert!(!db.conn().is_autocommit());
            run_in_immediate_tx(db.conn(), |conn| {
                put_meta(conn, "outer_tx_rolled_back", "should-not-persist")
            })
            .unwrap();
            assert!(!db.conn().is_autocommit());
            db.conn().execute_batch("ROLLBACK").unwrap();
            assert!(db.conn().is_autocommit());
        }

        // Reopen a brand-new connection and verify the subsequent write persisted
        // while the rolled-back outer transaction did not.
        let reopened = VaultDb::open(&db_path).unwrap();
        assert_eq!(
            get_meta(reopened.conn(), "post_failed_commit")
                .unwrap()
                .as_deref(),
            Some("durably-committed")
        );
        assert_eq!(
            get_meta(reopened.conn(), "outer_tx_rolled_back").unwrap(),
            None
        );
    }
}
