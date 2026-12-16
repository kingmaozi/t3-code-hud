//! Strict zero-write read-only SQLite connection opener, session PRAGMA hardening,
//! cached connection lifecycle, and low-level SQLite helpers.

use super::ro_vfs::{STRICT_RO_VFS_NAME, ensure_strict_ro_vfs_registered};
use crate::jsonl_tail::parse_iso8601_ms;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use t3_core::{T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// Session-level read-only PRAGMAs applied to every non-immutable read-only SQLite connection.
///
/// Strictly avoids mutating database headers or journal modes (`journal_mode` is never touched).
const READONLY_PRAGMAS: &str = "PRAGMA busy_timeout = 5000; PRAGMA query_only = ON; PRAGMA foreign_keys = ON; PRAGMA cache_size = -64000;";

/// Session-level read-only PRAGMAs applied to every `immutable=1` URI SQLite connection.
const IMMUTABLE_READONLY_PRAGMAS: &str = "PRAGMA query_only = ON; PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON; PRAGMA cache_size = -64000;";

pub(super) struct CachedReadOnlyConn {
    path: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    mtime: Option<SystemTime>,
    immutable: bool,
    pub(super) conn: Connection,
}

/// Opens a SQLite database strictly in zero-write read-only mode (`SQLITE_OPEN_READ_ONLY` +
/// `PRAGMA query_only = ON`, `busy_timeout = 5000`, `foreign_keys = ON`, `cache_size = -64000`),
/// guaranteeing that SQLite never creates or modifies `-shm` files in the source directory.
///
/// - When no active non-empty `-wal` sidecar exists, opens via SQLite URI
///   `file:<encoded>?immutable=1` (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_URI`) so even WAL-header
///   databases never create `-shm`.
/// - When a non-empty `-wal` sidecar exists alongside an existing `-shm`, opens via the
///   strict zero-write `t3_telemetry_strict_ro` VFS so live WAL frames are readable without
///   ever creating, truncating, or mutating `-wal`/`-shm` (dirty/unrecovered `-shm` fails closed).
/// - When a non-empty `-wal` exists but `-shm` is missing, refuses to touch the source directory
///   and returns an explicit [`T3Error::Sqlite`] error.
/// - Returns `Ok(None)` if `path` does not exist; never creates or writes any database file.
pub fn open_readonly_sqlite(path: impl AsRef<Path>) -> T3Result<Option<Connection>> {
    open_readonly_sqlite_with_mode(path.as_ref()).map(|opt| opt.map(|(conn, _)| conn))
}

pub(super) fn open_readonly_sqlite_with_mode(
    path_ref: &Path,
) -> T3Result<Option<(Connection, bool)>> {
    let sym_meta = match fs::symlink_metadata(path_ref) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if sym_meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: path_ref.to_path_buf(),
        });
    }
    if !sym_meta.file_type().is_file() {
        return Ok(None);
    }

    let (has_nonempty_wal, has_shm) = wal_sidecar_state(path_ref)?;

    let (conn, opened_immutable) = if !has_nonempty_wal {
        let uri = encode_sqlite_immutable_uri(path_ref);
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&uri, flags).map_err(|err| {
            T3Error::Sqlite(format!(
                "failed to open immutable {}: {err}",
                path_ref.display()
            ))
        })?;
        conn.execute_batch(IMMUTABLE_READONLY_PRAGMAS)
            .map_err(|err| {
                T3Error::Sqlite(format!("failed to set immutable read-only pragmas: {err}"))
            })?;
        (conn, true)
    } else if has_shm {
        ensure_strict_ro_vfs_registered()?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags_and_vfs(path_ref, flags, STRICT_RO_VFS_NAME)
            .map_err(|err| {
                T3Error::Sqlite(format!("failed to open {}: {err}", path_ref.display()))
            })?;
        conn.execute_batch(READONLY_PRAGMAS)
            .map_err(|err| T3Error::Sqlite(format!("failed to set read-only pragmas: {err}")))?;
        // Trigger a read-only WAL/SHM header check at open time so dirty/unrecovered sidecars
        // fail closed immediately with zero disk writes.
        let _: i64 = conn
            .query_row("PRAGMA schema_version", [], |row| row.get(0))
            .map_err(|err| {
                T3Error::Sqlite(format!(
                    "refusing dirty or unrecovered WAL/SHM for {}: {err}",
                    path_ref.display()
                ))
            })?;
        (conn, false)
    } else {
        return Err(T3Error::Sqlite(format!(
            "refusing to open WAL database with non-empty -wal and missing -shm without creating -shm: {}",
            path_ref.display()
        )));
    };

    Ok(Some((conn, opened_immutable)))
}

pub(super) fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn wal_sidecar_state(db_path: &Path) -> T3Result<(bool, bool)> {
    let wal_path = sidecar_path(db_path, "-wal");
    let has_nonempty_wal = match fs::symlink_metadata(&wal_path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(T3Error::SymlinkEscape { path: wal_path });
        }
        Ok(m) if m.file_type().is_file() => m.len() > 0,
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.into()),
    };

    let shm_path = sidecar_path(db_path, "-shm");
    let has_shm = match fs::symlink_metadata(&shm_path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(T3Error::SymlinkEscape { path: shm_path });
        }
        Ok(m) if m.file_type().is_file() => true,
        Ok(_) => false,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.into()),
    };

    Ok((has_nonempty_wal, has_shm))
}

fn encode_sqlite_immutable_uri(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    #[cfg(unix)]
    let raw_bytes = abs.as_os_str().as_bytes();
    #[cfg(not(unix))]
    let owned_utf8 = abs.to_string_lossy().replace('\\', "/");
    #[cfg(not(unix))]
    let raw_bytes = owned_utf8.as_bytes();

    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut uri = String::with_capacity(raw_bytes.len() + 24);
    uri.push_str("file:");
    for &b in raw_bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            uri.push(char::from(b));
        } else {
            uri.push('%');
            uri.push(char::from(HEX[usize::from(b >> 4)]));
            uri.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

pub(super) fn refresh_cached_conn(
    slot: &mut Option<CachedReadOnlyConn>,
    path: &Path,
) -> T3Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            *slot = None;
            return Err(T3Error::SymlinkEscape {
                path: path.to_path_buf(),
            });
        }
        Ok(m) if m.file_type().is_file() => m,
        Ok(_) => {
            *slot = None;
            return Ok(());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            *slot = None;
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };
    let (dev, ino) = file_identity(&meta);
    let len = meta.len();
    let mtime = meta.modified().ok();
    let (has_nonempty_wal, _) = wal_sidecar_state(path)?;
    if let Some(existing) = slot.as_ref()
        && existing.path == path
        && existing.dev == dev
        && existing.ino == ino
        && (!existing.immutable
            || (existing.len == len && existing.mtime == mtime && !has_nonempty_wal))
    {
        return Ok(());
    }
    *slot = None;
    if let Some((conn, immutable)) = open_readonly_sqlite_with_mode(path)? {
        *slot = Some(CachedReadOnlyConn {
            path: path.to_path_buf(),
            dev,
            ino,
            len,
            mtime,
            immutable,
            conn,
        });
    }
    Ok(())
}

pub(super) fn file_identity(meta: &fs::Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        (meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (0, 0)
    }
}

pub(super) fn table_columns(conn: &Connection, table: &str) -> T3Result<HashSet<String>> {
    // Allowlist table names to guarantee static PRAGMA safety.
    let valid = matches!(
        table,
        "steps"
            | "orchestration_v2_projection_threads"
            | "orchestration_v2_projection_provider_turns"
            | "orchestration_v2_projection_turn_items"
            | "orchestration_v2_projection_subagents"
            | "orchestration_v2_projection_messages"
    );
    if !valid {
        return Ok(HashSet::new());
    }
    let sql = format!("PRAGMA table_info(\"{table}\")");
    let mut stmt = conn
        .prepare_cached(&sql)
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut rows = stmt
        .query([])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut cols = HashSet::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        if let Ok(name) = row.get::<_, String>(1) {
            cols.insert(name);
        }
    }
    Ok(cols)
}

pub(super) fn is_missing_schema_error(err: &rusqlite::Error) -> bool {
    let msg = err.to_string().to_lowercase();
    msg.contains("no such table") || msg.contains("no such column")
}

pub(super) fn sqlite_value_to_ms(v: &rusqlite::types::Value) -> Option<f64> {
    match v {
        rusqlite::types::Value::Integer(i) => Some((*i as f64) * 1_000.0),
        rusqlite::types::Value::Real(f) if f.is_finite() => Some(f * 1_000.0),
        rusqlite::types::Value::Text(s) => parse_iso8601_ms(s),
        _ => None,
    }
}

pub(super) fn sqlite_value_to_key_part(v: &rusqlite::types::Value) -> String {
    match v {
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Real(f) => f.to_string(),
        rusqlite::types::Value::Text(s) => s.clone(),
        _ => String::new(),
    }
}
