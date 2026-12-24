//! `STRICT` SQLite schema, `DELETE`-journal initialization, and zero-write `t3_strict_ro` opening.

use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use t3_core::ro_vfs::{
    STRICT_RO_VFS_NAME, encode_sqlite_uri_with_query, ensure_strict_ro_vfs_registered,
};
use t3_core::{T3Error, T3Result};

/// Current CodeGraph SQLite schema version.
pub const SCHEMA_VERSION: u32 = 1;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS cg_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS cg_files (
    worktree_id TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    lang TEXT NOT NULL,
    content_sha TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL DEFAULT 0,
    line_count INTEGER NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0,
    indexed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (worktree_id, rel_path)
) STRICT;

CREATE INDEX IF NOT EXISTS idx_cg_files_rel ON cg_files (rel_path, worktree_id);

CREATE TABLE IF NOT EXISTS cg_symbols (
    id TEXT PRIMARY KEY,
    worktree_id TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    name TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    kind TEXT NOT NULL,
    signature TEXT NOT NULL,
    line_start INTEGER NOT NULL,
    line_end INTEGER NOT NULL,
    line_span INTEGER NOT NULL,
    param_count INTEGER NOT NULL DEFAULT 0,
    body_hash TEXT NOT NULL,
    visibility TEXT NOT NULL DEFAULT 'private',
    is_exported INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX IF NOT EXISTS idx_cg_symbols_wt_file ON cg_symbols (worktree_id, rel_path);
CREATE INDEX IF NOT EXISTS idx_cg_symbols_name ON cg_symbols (name);
CREATE INDEX IF NOT EXISTS idx_cg_symbols_qname ON cg_symbols (qualified_name);
CREATE INDEX IF NOT EXISTS idx_cg_symbols_body_hash ON cg_symbols (body_hash);
CREATE INDEX IF NOT EXISTS idx_cg_symbols_kind ON cg_symbols (kind);

CREATE VIRTUAL TABLE IF NOT EXISTS cg_symbols_fts USING fts5(
    symbol_id UNINDEXED,
    worktree_id UNINDEXED,
    name,
    qualified_name,
    rel_path,
    signature,
    tokenize="unicode61 tokenchars '_-'"
);

CREATE TABLE IF NOT EXISTS cg_edges (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    worktree_id TEXT NOT NULL,
    src_symbol_id TEXT NOT NULL,
    src_rel_path TEXT NOT NULL,
    dst_name TEXT NOT NULL,
    dst_symbol_id TEXT,
    dst_rel_path TEXT,
    edge_kind TEXT NOT NULL,
    line INTEGER NOT NULL,
    confidence REAL NOT NULL DEFAULT 0.8
) STRICT;

CREATE INDEX IF NOT EXISTS idx_cg_edges_wt_src ON cg_edges (worktree_id, src_symbol_id);
CREATE INDEX IF NOT EXISTS idx_cg_edges_wt_file ON cg_edges (worktree_id, src_rel_path);
CREATE INDEX IF NOT EXISTS idx_cg_edges_dst_id ON cg_edges (dst_symbol_id);
CREATE INDEX IF NOT EXISTS idx_cg_edges_dst_name ON cg_edges (dst_name);
CREATE INDEX IF NOT EXISTS idx_cg_edges_kind ON cg_edges (edge_kind);

CREATE TABLE IF NOT EXISTS cg_module_deps (
    worktree_id TEXT NOT NULL,
    src_module TEXT NOT NULL,
    dst_module TEXT NOT NULL,
    edge_count INTEGER NOT NULL,
    PRIMARY KEY (worktree_id, src_module, dst_module)
) STRICT;

CREATE TABLE IF NOT EXISTS cg_memory_links (
    worktree_id TEXT NOT NULL,
    memory_id TEXT NOT NULL,
    symbol_id TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    link_kind TEXT NOT NULL,
    PRIMARY KEY (worktree_id, memory_id, symbol_id)
) STRICT;
"#;

pub(crate) fn sqlite_err(err: rusqlite::Error) -> T3Error {
    T3Error::Sqlite(err.to_string())
}

/// Opens or initializes `graph.sqlite` in read-write `DELETE` journal mode (writers are
/// already serialized by `_state/codegraph.lock`, and `DELETE` mode lets offline readers
/// use real SQLite `SHARED` locks via `t3_strict_ro` with zero `-wal`/`-shm` sidecars and
/// without `immutable=1`) and applies schema DDL.
pub fn open_rw(db_path: &Path) -> T3Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).map_err(sqlite_err)?;
    conn.execute_batch(
        "PRAGMA journal_mode = DELETE;
         PRAGMA synchronous = NORMAL;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -64000;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(sqlite_err)?;
    conn.execute_batch(SCHEMA_SQL).map_err(sqlite_err)?;
    let has_mtime: bool = conn
        .prepare("PRAGMA table_info(cg_files)")
        .and_then(|mut stmt| {
            let cols = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(cols.iter().any(|c| c == "mtime_ns"))
        })
        .map_err(sqlite_err)?;
    if !has_mtime {
        conn.execute(
            "ALTER TABLE cg_files ADD COLUMN mtime_ns INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(sqlite_err)?;
    }
    conn.execute(
        "INSERT OR REPLACE INTO cg_meta (key, value) VALUES ('schema_version', ?1)",
        [SCHEMA_VERSION.to_string()],
    )
    .map_err(sqlite_err)?;
    Ok(conn)
}

fn sidecar_path(db_path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    std::path::PathBuf::from(os)
}

fn inspect_sidecar(path: &Path, label: &str) -> T3Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(T3Error::Sqlite(format!(
                    "refusing read-only open with unsafe {label} sidecar: {}",
                    path.display()
                )));
            }
            Ok(Some(meta))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(T3Error::Io(err)),
    }
}

/// Opens an existing `graph.sqlite` strictly read-only via `t3_strict_ro` with zero
/// writes, zero DDL, zero sidecar creation, and full SQLite `SHARED` locking (never
/// `immutable=1`, so concurrent writer commits remain ACID-consistent).
pub fn open_readonly_offline(db_path: &Path) -> T3Result<Connection> {
    let wal_meta = inspect_sidecar(&sidecar_path(db_path, "-wal"), "-wal")?;
    let shm_meta = inspect_sidecar(&sidecar_path(db_path, "-shm"), "-shm")?;
    let _journal_meta = inspect_sidecar(&sidecar_path(db_path, "-journal"), "-journal")?;
    let has_nonempty_wal = wal_meta.is_some_and(|m| m.len() > 0);
    let has_shm = shm_meta.is_some();

    if has_nonempty_wal && !has_shm {
        return Err(T3Error::Sqlite(format!(
            "refusing read-only open with non-empty -wal and missing -shm sidecar: {}",
            db_path.display()
        )));
    }

    ensure_strict_ro_vfs_registered()?;
    let uri = encode_sqlite_uri_with_query(db_path, "mode=ro&readonly_shm=1");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn =
        Connection::open_with_flags_and_vfs(&uri, flags, STRICT_RO_VFS_NAME).map_err(sqlite_err)?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -64000;
         PRAGMA busy_timeout = 500;",
    )
    .map_err(sqlite_err)?;
    let _schema_version: i64 = conn
        .query_row("PRAGMA schema_version;", [], |r| r.get(0))
        .map_err(sqlite_err)?;
    Ok(conn)
}
