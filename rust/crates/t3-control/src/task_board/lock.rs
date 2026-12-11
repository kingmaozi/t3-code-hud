use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result, sha256_hex};

/// Maximum Markdown artifact preview size (256 KiB).
pub const MAX_ARTIFACT_PREVIEW_BYTES: u64 = 256 * 1024;
/// Maximum Antigravity brain plan file size (512 KiB).
pub const MAX_AGY_PLAN_BYTES: u64 = 512 * 1024;
/// Unified maximum size for Hub plan JSON files (1 MiB) enforced on both write and read.
pub const MAX_PLAN_BYTES: usize = 1024 * 1024;
/// Shared `flock` lock filename under `<taskPlansDir>` exported for `t3-cli` parity.
pub const TASK_BOARD_LOCK_FILE: &str = ".task-board.lock";
/// Error code prefix returned when CAS `expectedRevision` / `expectedUpdatedAt` fails.
pub const PLAN_CONFLICT_CODE: &str = "PLAN_CONFLICT";

const PLAN_LOCK_DEFAULT_TIMEOUT_MS: u64 = 5_000;

/// Returns the Node-compatible per-scope SQLite lock filename matching
/// `withPlansLock` in `src/hub-task-board.cjs:103`.
#[must_use]
pub fn plan_write_lock_sqlite_name(plan_key: &str) -> String {
    format!(
        ".plan-write-lock.{}.sqlite",
        sha256_hex(plan_key.as_bytes())
    )
}

/// RAII guard holding BOTH the shared Rust `FlockGuard` ([`TASK_BOARD_LOCK_FILE`])
/// and the Node-compatible SQLite `BEGIN IMMEDIATE` write lock
/// (`.plan-write-lock.<sha256(key)>.sqlite` from `src/hub-task-board.cjs:94`).
pub struct TaskBoardLockGuard {
    sqlite_conn: Option<Connection>,
    _flock: FlockGuard,
}

impl Drop for TaskBoardLockGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.sqlite_conn.take() {
            let _ = conn.execute_batch("ROLLBACK");
        }
    }
}

#[cfg(test)]
impl TaskBoardLockGuard {
    pub(super) fn sqlite_busy_timeout_ms(&self) -> T3Result<i64> {
        let Some(conn) = self.sqlite_conn.as_ref() else {
            return Err(T3Error::Sqlite("plan lock connection missing".to_owned()));
        };
        conn.query_row("PRAGMA busy_timeout;", [], |row| row.get::<_, i64>(0))
            .map_err(|e| T3Error::Sqlite(format!("failed to read busy_timeout: {e}")))
    }
}

/// Acquires cross-process serialization for task board plan mutations under `plans_guard`:
/// 1. Exclusive `FlockGuard` on [`TASK_BOARD_LOCK_FILE`] (shared with `t3-cli`).
/// 2. SQLite `BEGIN IMMEDIATE` transaction on `.plan-write-lock.<sha256(plan_key)>.sqlite`
///    (shared with Node `src/hub-task-board.cjs:94`).
pub fn acquire_task_board_lock(
    plans_guard: &SafePathGuard,
    plan_key: &str,
) -> T3Result<TaskBoardLockGuard> {
    acquire_task_board_lock_with_timeout(
        plans_guard,
        plan_key,
        Duration::from_millis(PLAN_LOCK_DEFAULT_TIMEOUT_MS),
    )
}

pub(super) fn acquire_task_board_lock_with_timeout(
    plans_guard: &SafePathGuard,
    plan_key: &str,
    timeout: Duration,
) -> T3Result<TaskBoardLockGuard> {
    let flock = FlockGuard::lock_exclusive_in_guard(plans_guard, Path::new(TASK_BOARD_LOCK_FILE))?;
    let sqlite_name = plan_write_lock_sqlite_name(plan_key);
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let rel_name = format!("{sqlite_name}{suffix}");
        let entry_path = plans_guard.assert_no_symlink_segments(Path::new(&rel_name), true)?;
        match fs::symlink_metadata(&entry_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(T3Error::SymlinkEscape { path: entry_path });
                }
                if !meta.is_file() {
                    return Err(T3Error::InvalidProjectScope(format!(
                        "unsafe plan lock path: {}",
                        entry_path.display()
                    )));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(T3Error::Io(e)),
        }
    }

    let sqlite_path = plans_guard.anchor().join(&sqlite_name);
    let conn = Connection::open_with_flags(
        &sqlite_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| T3Error::Sqlite(format!("failed to open plan lock db: {e}")))?;
    let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(PLAN_LOCK_DEFAULT_TIMEOUT_MS);
    let busy_pragma = if timeout_ms == PLAN_LOCK_DEFAULT_TIMEOUT_MS {
        "PRAGMA busy_timeout=5000;".to_owned()
    } else {
        format!("PRAGMA busy_timeout={timeout_ms};")
    };
    conn.execute_batch(&busy_pragma)
        .map_err(|e| T3Error::Sqlite(format!("failed to configure plan lock busy_timeout: {e}")))?;
    if let Err(err) = conn.execute_batch("BEGIN IMMEDIATE") {
        let is_busy = matches!(
            err.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        ) || err.to_string().to_ascii_lowercase().contains("locked");
        if is_busy {
            return Err(T3Error::LockBusy { path: sqlite_path });
        }
        return Err(T3Error::Sqlite(format!(
            "failed to acquire plan lock transaction: {err}"
        )));
    }
    Ok(TaskBoardLockGuard {
        sqlite_conn: Some(conn),
        _flock: flock,
    })
}
