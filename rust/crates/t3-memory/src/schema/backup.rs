//! Safe `VACUUM INTO` SQLite backup support and `vault_backups` STRICT ledger.
//!
//! Security properties:
//! - Pins the target parent directory with [`SafePathGuard`] (rejecting symlinks
//!   and `..` traversal) and creates an exclusive `0700` private staging directory
//!   inside that pinned `dirfd` before running parameterized `VACUUM INTO ?1`.
//! - Hardens the staged file via `O_NOFOLLOW` open -> `fchmod(0600)` -> `fsync`
//!   -> `(dev, ino)` capture -> `64 KiB` streaming SHA-256 (never buffering the
//!   entire database in RAM).
//! - Atomically publishes the backup without overwrite via `linkat` between the
//!   pinned staging and parent `dirfd`s (`AlreadyExists` if target exists).
//! - Protects the post-publish `vault_backups` ledger write with a
//!   [`PublishedFileGuard`] that reclaims the published file on failure only after
//!   verifying `(dev, ino)` matches inside the pinned parent `dirfd`.

use super::{
    SIDECAR_SUFFIXES, VaultDb, retry_sqlite_busy, run_in_immediate_tx, sqlite_err,
    verify_parent_dir_unchanged,
};
use crate::time::{generate_backup_id, now_epoch_ms};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::project::sha256_counted as hash_file_streaming;
use t3_core::{SafePathGuard, T3Error, T3Result};

#[cfg(unix)]
use std::os::fd::{AsFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const MAX_STAGING_ATTEMPTS: usize = 32;
const STAGING_FILE_NAME: &str = "snapshot.sqlite";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// Append-only idempotent `STRICT` table migration for managed `VACUUM INTO` backups.
pub(super) const VAULT_BACKUPS_STRICT_MIGRATION_SQL: &str = "
CREATE TABLE IF NOT EXISTS vault_backups(
    id TEXT PRIMARY KEY,
    created_at_ms INTEGER NOT NULL,
    backup_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256 TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_vault_backups_created_at
    ON vault_backups(created_at_ms DESC);
";

/// Receipt returned by [`VaultDb::backup_vacuum_into`] and `MemoryVault::backup_vacuum_into`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupReceipt {
    /// Unique backup ID recorded in `vault_backups`.
    pub id: String,
    /// UTC epoch timestamp in milliseconds when the backup completed.
    pub created_at_ms: i64,
    /// Verified canonical non-symlink destination path of the backup database.
    pub backup_path: PathBuf,
    /// Byte length of the generated backup SQLite file.
    pub size_bytes: u64,
    /// Lowercase SHA-256 hex digest of the generated backup SQLite file.
    pub sha256: String,
}

impl VaultDb {
    /// Creates an independent, defragmented SQLite backup at `dest_path` using
    /// a `0700` private staging directory, parameterized `VACUUM INTO ?1`,
    /// `0600` file permissions, `64 KiB` streaming SHA-256, non-overwriting
    /// dirfd-pinned atomic `linkat` publish, and `vault_backups` `STRICT`
    /// ledger insertion with `(dev, ino)`-verified rollback reclamation.
    pub fn backup_vacuum_into(&self, dest_path: &Path) -> T3Result<BackupReceipt> {
        if self.read_only {
            return Err(T3Error::InvalidProjectScope(
                "cannot run backup_vacuum_into on a read-only database".to_owned(),
            ));
        }

        let (receipt, mut guard) = backup_vacuum_into(&self.conn, &self.conn, dest_path)?;
        guard.disarm();
        Ok(receipt)
    }
}

// Migration holds BEGIN IMMEDIATE on the ledger. VACUUM must run on a
// separate connection to the same committed snapshot, outside a transaction.
pub(super) fn backup_vacuum_into(
    source: &rusqlite::Connection,
    ledger: &rusqlite::Connection,
    dest_path: &Path,
) -> T3Result<(BackupReceipt, PublishedFileGuard)> {
    let (parent_guard, leaf, resolved_dest) = validate_backup_destination(dest_path)?;
    let before_dev_ino = (parent_guard.dev(), parent_guard.ino());
    let dest_str = resolved_dest.to_str().ok_or_else(|| {
        T3Error::InvalidProjectScope(format!(
            "backup destination path is not valid UTF-8: {}",
            resolved_dest.display()
        ))
    })?;

    #[cfg(unix)]
    let (size_bytes, sha256, published_guard) = {
        let (parent_dirfd, parent_dev, parent_ino) =
            parent_guard.open_verified_dir(Path::new("."), false)?;
        if (parent_dev, parent_ino) != before_dev_ino {
            return Err(T3Error::InvalidProjectScope(format!(
                "backup parent directory identity drifted under {}",
                parent_guard.anchor().display()
            )));
        }

        let staging = create_private_staging_dir(&parent_guard, &parent_dirfd)?;
        let staging_file_path = parent_guard
            .anchor()
            .join(&staging.dir_name)
            .join(STAGING_FILE_NAME);
        let staging_str = staging_file_path.to_str().ok_or_else(|| {
            T3Error::InvalidProjectScope(format!(
                "backup staging path is not valid UTF-8: {}",
                staging_file_path.display()
            ))
        })?;

        retry_sqlite_busy(|| {
            source
                .execute("VACUUM INTO ?1", params![staging_str])
                .map_err(sqlite_err)?;
            Ok(())
        })?;

        verify_parent_dir_unchanged(&parent_guard, Path::new("."), before_dev_ino)?;
        let (_sfd, sdev, sino) =
            parent_guard.open_verified_dir(Path::new(&staging.dir_name), false)?;
        if (sdev, sino) != (staging.dir_dev, staging.dir_ino) {
            return Err(T3Error::InvalidProjectScope(format!(
                "backup staging directory identity drifted under {}",
                parent_guard.anchor().display()
            )));
        }

        let staging_rel = Path::new(&staging.dir_name).join(STAGING_FILE_NAME);
        let mut staged_file = parent_guard.open_regular_nofollow(&staging_rel)?;
        staged_file.set_permissions(fs::Permissions::from_mode(0o600))?;
        staged_file.sync_all()?;
        let meta = staged_file.metadata()?;
        let (expected_dev, expected_ino) = (meta.dev(), meta.ino());
        let (size_bytes, sha256) = hash_file_streaming(&mut staged_file)?;
        drop(staged_file);

        let c_leaf = unix_sys::c_segment(&leaf)?;
        unix_sys::linkat_non_overwrite(
            staging.staging_dirfd.as_fd(),
            &staging.c_file_name,
            parent_dirfd.as_fd(),
            &c_leaf,
        )?;

        let published_guard = PublishedFileGuard::new(
            parent_guard,
            parent_dirfd.try_clone()?,
            leaf,
            c_leaf,
            expected_dev,
            expected_ino,
        );
        drop(staging);
        unix_sys::fsync_dir_best_effort(parent_dirfd.as_fd());
        (size_bytes, sha256, published_guard)
    };

    #[cfg(not(unix))]
    let (size_bytes, sha256, published_guard) = {
        let staging = create_private_staging_dir_non_unix(parent_guard.anchor())?;
        let staging_file_path = staging.dir_path.join(STAGING_FILE_NAME);
        let staging_str = staging_file_path.to_str().ok_or_else(|| {
            T3Error::InvalidProjectScope(format!(
                "backup staging path is not valid UTF-8: {}",
                staging_file_path.display()
            ))
        })?;

        retry_sqlite_busy(|| {
            source
                .execute("VACUUM INTO ?1", params![staging_str])
                .map_err(sqlite_err)?;
            Ok(())
        })?;

        let mut staged_file = fs::File::open(&staging_file_path)?;
        staged_file.sync_all()?;
        let (size_bytes, sha256) = hash_file_streaming(&mut staged_file)?;
        drop(staged_file);

        fs::hard_link(&staging_file_path, &resolved_dest)?;
        let published_guard = PublishedFileGuard::new(parent_guard, leaf);
        drop(staging);
        (size_bytes, sha256, published_guard)
    };

    let size_bytes_i64 = i64::try_from(size_bytes)
        .map_err(|_| T3Error::Other("backup file size exceeds SQLite INTEGER".to_owned()))?;
    let id = generate_backup_id();
    let created_at_ms = now_epoch_ms();

    retry_sqlite_busy(|| {
        run_in_immediate_tx(ledger, |conn| {
            let mut stmt = conn
                .prepare_cached(
                    "INSERT INTO vault_backups(id, created_at_ms, backup_path, size_bytes, sha256)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(sqlite_err)?;
            let fields = params![id, created_at_ms, dest_str, size_bytes_i64, sha256];
            stmt.execute(fields).map_err(sqlite_err)?;
            let verified: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM vault_backups WHERE id=?1 AND created_at_ms=?2
                AND backup_path=?3 AND size_bytes=?4 AND sha256=?5)",
                    fields,
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            if !verified {
                return Err(T3Error::Sqlite("backup receipt missing or changed".into()));
            }
            Ok(())
        })
    })?;

    Ok((
        BackupReceipt {
            id,
            created_at_ms,
            backup_path: resolved_dest,
            size_bytes,
            sha256,
        },
        published_guard,
    ))
}

fn validate_backup_destination(dest_path: &Path) -> T3Result<(SafePathGuard, OsString, PathBuf)> {
    if dest_path.as_os_str().is_empty() {
        return Err(T3Error::InvalidProjectScope(
            "backup destination path must not be empty".to_owned(),
        ));
    }
    if !dest_path.is_absolute() {
        return Err(T3Error::InvalidProjectScope(format!(
            "backup destination must be an absolute path: {}",
            dest_path.display()
        )));
    }
    for comp in dest_path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(T3Error::InvalidProjectScope(format!(
                "backup destination must not contain '..' segments: {}",
                dest_path.display()
            )));
        }
    }
    let Some(leaf) = dest_path.file_name() else {
        return Err(T3Error::InvalidProjectScope(format!(
            "backup destination must include a filename: {}",
            dest_path.display()
        )));
    };
    if leaf.is_empty() || leaf == "." || leaf == ".." {
        return Err(T3Error::InvalidProjectScope(format!(
            "backup destination filename is invalid: {}",
            dest_path.display()
        )));
    }
    let Some(parent) = dest_path.parent() else {
        return Err(T3Error::InvalidProjectScope(format!(
            "backup destination must have a parent directory: {}",
            dest_path.display()
        )));
    };

    let parent_guard = SafePathGuard::open_or_create_dir_no_follow(parent)?;
    let resolved_dest = parent_guard.assert_no_symlink_segments(Path::new(leaf), true)?;

    match fs::symlink_metadata(&resolved_dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: resolved_dest,
                });
            }
            return Err(T3Error::Io(io::Error::new(
                ErrorKind::AlreadyExists,
                format!(
                    "backup destination already exists: {}",
                    resolved_dest.display()
                ),
            )));
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(T3Error::Io(err)),
    }

    for suffix in SIDECAR_SUFFIXES {
        let mut sidecar_name = leaf.to_os_string();
        sidecar_name.push(suffix);
        let resolved_sidecar =
            parent_guard.assert_no_symlink_segments(Path::new(&sidecar_name), true)?;
        if let Ok(meta) = fs::symlink_metadata(&resolved_sidecar)
            && meta.file_type().is_symlink()
        {
            return Err(T3Error::SymlinkEscape {
                path: resolved_sidecar,
            });
        }
    }

    Ok((parent_guard, leaf.to_os_string(), resolved_dest))
}

#[cfg(unix)]
struct StagingDirGuard {
    parent_dirfd: OwnedFd,
    staging_dirfd: OwnedFd,
    dir_name: OsString,
    c_dir_name: CString,
    c_file_name: CString,
    dir_dev: u64,
    dir_ino: u64,
}

#[cfg(unix)]
impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        let _ = unix_sys::unlinkat_file(self.staging_dirfd.as_fd(), &self.c_file_name);
        for suffix in SIDECAR_SUFFIXES {
            let sidecar = format!("{STAGING_FILE_NAME}{suffix}");
            if let Ok(c_sidecar) = CString::new(sidecar.as_bytes()) {
                let _ = unix_sys::unlinkat_file(self.staging_dirfd.as_fd(), &c_sidecar);
            }
        }
        let _ = unix_sys::unlinkat_dir(self.parent_dirfd.as_fd(), &self.c_dir_name);
    }
}

#[cfg(unix)]
fn create_private_staging_dir(
    parent_guard: &SafePathGuard,
    parent_dirfd: &OwnedFd,
) -> T3Result<StagingDirGuard> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let c_file_name = unix_sys::c_segment(OsStr::new(STAGING_FILE_NAME))?;

    for _ in 0..MAX_STAGING_ATTEMPTS {
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir_name = OsString::from(format!(".t3bak.{pid}.{nanos:x}.{seq:x}"));
        let c_dir_name = unix_sys::c_segment(&dir_name)?;

        match unix_sys::mkdirat_0700(parent_dirfd.as_fd(), &c_dir_name) {
            Ok(()) => {
                let (staging_dirfd, dir_dev, dir_ino) =
                    match parent_guard.open_verified_dir(Path::new(&dir_name), false) {
                        Ok(opened) => opened,
                        Err(err) => {
                            let _ = unix_sys::unlinkat_dir(parent_dirfd.as_fd(), &c_dir_name);
                            return Err(err);
                        }
                    };
                let guard = StagingDirGuard {
                    parent_dirfd: parent_dirfd.try_clone()?,
                    staging_dirfd: staging_dirfd.try_clone()?,
                    dir_name,
                    c_dir_name,
                    c_file_name,
                    dir_dev,
                    dir_ino,
                };
                File::from(staging_dirfd).set_permissions(fs::Permissions::from_mode(0o700))?;
                return Ok(guard);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(T3Error::Io(err)),
        }
    }

    Err(T3Error::Other(format!(
        "failed to allocate unique 0700 backup staging directory under {}",
        parent_guard.anchor().display()
    )))
}

#[cfg(not(unix))]
struct NonUnixStagingDirGuard {
    dir_path: PathBuf,
}

#[cfg(not(unix))]
impl Drop for NonUnixStagingDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir_path);
    }
}

#[cfg(not(unix))]
fn create_private_staging_dir_non_unix(parent: &Path) -> T3Result<NonUnixStagingDirGuard> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for _ in 0..MAX_STAGING_ATTEMPTS {
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir_path = parent.join(format!(".t3bak.{pid}.{nanos:x}.{seq:x}"));
        match fs::create_dir(&dir_path) {
            Ok(()) => return Ok(NonUnixStagingDirGuard { dir_path }),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(T3Error::Io(err)),
        }
    }
    Err(T3Error::Other(format!(
        "failed to allocate unique backup staging directory under {}",
        parent.display()
    )))
}

/// RAII rollback guard for an atomically published backup file.
///
/// If `vault_backups` ledger insertion fails before [`Self::disarm`] is called,
/// `Drop` verifies via the pinned parent `dirfd` (`O_NOFOLLOW` + `fstat`) that
/// the published path still refers to the exact `(dev, ino)` created by this
/// backup before calling `unlinkat`, ensuring external files are never deleted.
pub(super) struct PublishedFileGuard {
    parent_guard: SafePathGuard,
    #[cfg(unix)]
    parent_dirfd: OwnedFd,
    file_name: OsString,
    #[cfg(unix)]
    c_file_name: CString,
    #[cfg(unix)]
    expected_dev: u64,
    #[cfg(unix)]
    expected_ino: u64,
    armed: bool,
}

impl PublishedFileGuard {
    #[cfg(unix)]
    fn new(
        parent_guard: SafePathGuard,
        parent_dirfd: OwnedFd,
        file_name: OsString,
        c_file_name: CString,
        expected_dev: u64,
        expected_ino: u64,
    ) -> Self {
        Self {
            parent_guard,
            parent_dirfd,
            file_name,
            c_file_name,
            expected_dev,
            expected_ino,
            armed: true,
        }
    }

    #[cfg(not(unix))]
    fn new(parent_guard: SafePathGuard, file_name: OsString) -> Self {
        Self {
            parent_guard,
            file_name,
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PublishedFileGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        #[cfg(unix)]
        {
            if let Ok(file) = self
                .parent_guard
                .open_regular_nofollow(Path::new(&self.file_name))
                && let Ok(meta) = file.metadata()
                && meta.file_type().is_file()
                && meta.dev() == self.expected_dev
                && meta.ino() == self.expected_ino
            {
                drop(file);
                let _ = unix_sys::unlinkat_file(self.parent_dirfd.as_fd(), &self.c_file_name);
                unix_sys::fsync_dir_best_effort(self.parent_dirfd.as_fd());
            }
        }
        #[cfg(not(unix))]
        {
            let _ = self
                .parent_guard
                .remove_file_safe(Path::new(&self.file_name));
        }
    }
}

#[cfg(unix)]
mod unix_sys {
    use super::*;
    use core::ffi::{CStr, c_char, c_int};
    use std::os::fd::{AsRawFd, BorrowedFd};

    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    type ModeT = u16;
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "freebsd")))]
    type ModeT = u32;

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const AT_REMOVEDIR: c_int = 0x0080;
    #[cfg(any(target_os = "freebsd", target_os = "netbsd"))]
    const AT_REMOVEDIR: c_int = 0x0800;
    #[cfg(target_os = "openbsd")]
    const AT_REMOVEDIR: c_int = 0x0008;
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd"
    )))]
    const AT_REMOVEDIR: c_int = 0x0200;

    unsafe extern "C" {
        fn mkdirat(dirfd: c_int, path: *const c_char, mode: ModeT) -> c_int;
        fn linkat(
            olddirfd: c_int,
            oldpath: *const c_char,
            newdirfd: c_int,
            newpath: *const c_char,
            flag: c_int,
        ) -> c_int;
        fn unlinkat(dirfd: c_int, path: *const c_char, flag: c_int) -> c_int;
        fn fsync(fd: c_int) -> c_int;
    }

    pub(super) fn c_segment(seg: &OsStr) -> T3Result<CString> {
        let bytes = seg.as_bytes();
        if bytes.is_empty() || bytes.contains(&b'/') || bytes.contains(&0) {
            return Err(T3Error::Io(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid single path segment",
            )));
        }
        CString::new(bytes).map_err(|_| {
            T3Error::Io(io::Error::new(
                ErrorKind::InvalidInput,
                "path segment contains interior NUL byte",
            ))
        })
    }

    pub(super) fn mkdirat_0700(parent: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
        loop {
            // SAFETY: `parent` is an open directory fd and `name` is a valid NUL-terminated
            // single path segment.
            let rc = unsafe { mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700 as ModeT) };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }

    pub(super) fn linkat_non_overwrite(
        old_dir: BorrowedFd<'_>,
        old_name: &CStr,
        new_dir: BorrowedFd<'_>,
        new_name: &CStr,
    ) -> T3Result<()> {
        loop {
            // SAFETY: Both dirfds are valid open directory descriptors, both names are valid
            // NUL-terminated single-segment paths, and `flag = 0` performs an atomic,
            // non-overwriting, no-symlink-follow hard link (`EEXIST` if target exists).
            let rc = unsafe {
                linkat(
                    old_dir.as_raw_fd(),
                    old_name.as_ptr(),
                    new_dir.as_raw_fd(),
                    new_name.as_ptr(),
                    0,
                )
            };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(T3Error::Io(err));
        }
    }

    pub(super) fn unlinkat_file(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
        // SAFETY: `dir` is an open directory fd and `name` is a valid NUL-terminated filename.
        let rc = unsafe { unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn unlinkat_dir(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
        // SAFETY: `dir` is an open directory fd, `name` is a valid NUL-terminated directory name,
        // and `AT_REMOVEDIR` removes only an empty directory entry.
        let rc = unsafe { unlinkat(dir.as_raw_fd(), name.as_ptr(), AT_REMOVEDIR) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn fsync_dir_best_effort(dir: BorrowedFd<'_>) {
        // SAFETY: `dir` is an open directory fd.
        let _ = unsafe { fsync(dir.as_raw_fd()) };
    }
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;
