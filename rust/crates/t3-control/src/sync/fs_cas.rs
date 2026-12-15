//! Dirfd-anchored CAS atomic publish and removal primitives for `t3-hub sync`.
//!
//! Ensures:
//! - Output size is validated against `MAX_RULE_FILE_BYTES` before any directory
//!   or temp file is touched.
//! - Target identity (`exists`, `dev`, `ino`, `len`, `sha256`) is re-verified
//!   inside the same pinned parent `dirfd` immediately before `renameat` / `unlinkat`.
//! - On successful publish, the temp file's real `(dev, ino, mode, sha256)` is
//!   returned directly so callers can record the exact published identity in the
//!   rollback journal before doing path readback verification.

#[cfg(not(unix))]
use super::blocks::read_file_snapshot;
use super::blocks::{
    DEFAULT_MARKDOWN_MODE, FileSnapshot, MAX_RULE_FILE_BYTES, assert_no_symlink_path,
};
use std::io;
use std::path::Path;
use t3_core::{SafePathGuard, T3Error, T3Result, sha256_hex};

#[cfg(unix)]
use std::ffi::{CStr, CString, OsStr};
#[cfg(unix)]
use std::fs::{self, File};
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
const MAX_TEMP_ATTEMPTS: usize = 32;

#[cfg(unix)]
static CAS_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Validates that a planned output byte slice does not exceed `MAX_RULE_FILE_BYTES`.
pub(super) fn validate_output_size(path: &Path, byte_len: usize) -> T3Result<()> {
    let actual = byte_len as u64;
    if actual > MAX_RULE_FILE_BYTES {
        return Err(T3Error::FileTooLarge {
            path: path.to_path_buf(),
            actual,
            limit: MAX_RULE_FILE_BYTES,
        });
    }
    Ok(())
}

fn split_parent_and_leaf(path: &Path) -> T3Result<(&Path, &std::ffi::OsStr)> {
    let parent = path.parent().ok_or_else(|| {
        T3Error::InvalidProjectScope(format!("path has no parent directory: {}", path.display()))
    })?;
    let leaf = path.file_name().ok_or_else(|| {
        T3Error::InvalidProjectScope(format!("path has no leaf filename: {}", path.display()))
    })?;
    Ok((parent, leaf))
}

/// Atomically publishes `content` to `path` with optional dirfd-pinned CAS check
/// against `expected_before` immediately before `renameat`.
///
/// Returns the exact [`FileSnapshot`] of the temp file just moved into place
/// (captured from the temp file's own `fstat` before `renameat`), without
/// re-reading from the path so callers can immediately journal the authentic
/// published identity before running a separate path readback check.
pub(super) fn publish_atomic_with_cas(
    path: &Path,
    content: &[u8],
    mode: u32,
    expected_before: Option<&FileSnapshot>,
    required_root: Option<&Path>,
) -> T3Result<FileSnapshot> {
    validate_output_size(path, content.len())?;
    let text = std::str::from_utf8(content).map_err(|err| {
        T3Error::Protocol(format!(
            "planned write payload is not valid UTF-8 ({}): {err}",
            path.display()
        ))
    })?;
    assert_no_symlink_path(path)?;
    let (parent, leaf) = split_parent_and_leaf(path)?;
    // An optional host's skills root must still exist at publish time. Pin it
    // before creating the package directory so discovery cannot race mkdir.
    let (guard, relative) = if let Some(root) = required_root {
        let relative = path
            .strip_prefix(root)
            .map_err(|_| T3Error::PathOutsideRoot {
                path: path.to_owned(),
                root: root.to_owned(),
            })?;
        (SafePathGuard::open_existing_dir_no_follow(root)?, relative)
    } else {
        (
            SafePathGuard::open_or_create_dir_no_follow(parent)?,
            Path::new(leaf),
        )
    };
    let effective_mode = if mode == 0 {
        DEFAULT_MARKDOWN_MODE
    } else {
        mode & 0o777
    };

    #[cfg(unix)]
    {
        publish_atomic_unix(
            &guard,
            relative,
            path,
            content,
            text,
            effective_mode,
            expected_before,
        )
    }

    #[cfg(not(unix))]
    {
        let _ = text;
        if let Some(expected) = expected_before {
            let cur = read_file_snapshot(path)?;
            if !cur.matches_cas(expected) {
                return Err(T3Error::Protocol(format!(
                    "CAS conflict before publish: {} changed concurrently",
                    path.display()
                )));
            }
        }
        guard.write_atomic_private(relative, content, effective_mode)?;
        read_file_snapshot(path)
    }
}

/// Safely removes a regular file at `path`, re-verifying `expected_before`
/// inside the same pinned parent `dirfd` immediately before `unlinkat`.
pub(super) fn remove_file_with_cas(path: &Path, expected_before: &FileSnapshot) -> T3Result<()> {
    if !expected_before.exists {
        return Err(T3Error::Protocol(format!(
            "CAS conflict before remove: expected existing file at {}",
            path.display()
        )));
    }
    assert_no_symlink_path(path)?;
    let (parent, leaf) = split_parent_and_leaf(path)?;

    #[cfg(unix)]
    {
        let guard = SafePathGuard::open_existing_dir_no_follow(parent)?;
        let (parent_fd, leaf_os) = guard.open_parent_dirfd(Path::new(leaf), false)?;
        let c_leaf = c_segment(&leaf_os)?;
        verify_leaf_at(parent_fd.as_fd(), &c_leaf, path, Some(expected_before))?;
        unlinkat_in_dir(parent_fd.as_fd(), &c_leaf)?;
        fsync_dir_best_effort(parent_fd.as_fd());
        Ok(())
    }

    #[cfg(not(unix))]
    {
        let cur = read_file_snapshot(path)?;
        if !cur.matches_cas(expected_before) {
            return Err(T3Error::Protocol(format!(
                "CAS conflict before remove: {} changed concurrently",
                path.display()
            )));
        }
        let guard = SafePathGuard::open_existing_dir_no_follow(parent)?;
        guard.remove_file_safe(Path::new(leaf))
    }
}

#[cfg(unix)]
fn publish_atomic_unix(
    guard: &SafePathGuard,
    relative: &Path,
    display_path: &Path,
    content: &[u8],
    text: &str,
    effective_mode: u32,
    expected_before: Option<&FileSnapshot>,
) -> T3Result<FileSnapshot> {
    let (parent_fd, leaf_os) = guard.open_parent_dirfd(relative, true)?;
    let c_leaf = c_segment(&leaf_os)?;

    // Fast preflight check inside the pinned dirfd before creating a temp file.
    verify_leaf_at(parent_fd.as_fd(), &c_leaf, display_path, expected_before)?;

    let (mut tmp_file, mut tmp_guard) =
        create_private_temp_file_at(parent_fd.as_fd(), display_path)?;
    tmp_file.write_all(content)?;
    tmp_file.sync_all()?;
    tmp_file.set_permissions(fs::Permissions::from_mode(effective_mode))?;

    let tmp_meta = tmp_file.metadata()?;
    let published = FileSnapshot {
        exists: true,
        dev: Some(tmp_meta.dev()),
        ino: Some(tmp_meta.ino()),
        mode: Some(tmp_meta.permissions().mode() & 0o777),
        sha256: sha256_hex(content),
        text: text.to_owned(),
    };
    drop(tmp_file);

    // Final CAS & symlink check inside the same dirfd immediately before renameat.
    verify_leaf_at(parent_fd.as_fd(), &c_leaf, display_path, expected_before)?;

    renameat_in_dir(parent_fd.as_fd(), &tmp_guard.name, &c_leaf)?;
    tmp_guard.disarm();
    fsync_dir_best_effort(parent_fd.as_fd());

    Ok(published)
}

#[cfg(unix)]
fn verify_leaf_at(
    parent_fd: BorrowedFd<'_>,
    c_leaf: &CStr,
    display_path: &Path,
    expected_before: Option<&FileSnapshot>,
) -> T3Result<()> {
    match fstatat_nofollow(parent_fd, c_leaf) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(exp) = expected_before
                && exp.exists
            {
                return Err(T3Error::Protocol(format!(
                    "CAS conflict before publish: {} was removed concurrently",
                    display_path.display()
                )));
            }
            Ok(())
        }
        Err(err) => Err(T3Error::Io(err)),
        Ok(st) => {
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFLNK {
                return Err(T3Error::SymlinkEscape {
                    path: display_path.to_path_buf(),
                });
            }
            if ftype == libc::S_IFDIR {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    format!("target is a directory: {}", display_path.display()),
                )));
            }
            if ftype != libc::S_IFREG {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("target is not a regular file: {}", display_path.display()),
                )));
            }

            let Some(exp) = expected_before else {
                return Ok(());
            };
            if !exp.exists {
                return Err(T3Error::Protocol(format!(
                    "CAS conflict before publish: {} appeared concurrently",
                    display_path.display()
                )));
            }

            // Fast identity & byte-length check before opening/hashing.
            let st_dev = u64::try_from(st.st_dev).ok();
            let st_ino = Some(st.st_ino);
            let st_len = u64::try_from(st.st_size).ok();
            if st_dev != exp.dev || st_ino != exp.ino || st_len != Some(exp.text.len() as u64) {
                return Err(T3Error::Protocol(format!(
                    "CAS conflict before publish: {} changed concurrently",
                    display_path.display()
                )));
            }

            // Open via the same pinned dirfd with O_NOFOLLOW to verify exact bytes (catches
            // in-place edits that kept dev/ino/len identical).
            let mut file = match open_regular_at(parent_fd, c_leaf, display_path) {
                Ok(f) => f,
                Err(T3Error::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                    return Err(T3Error::Protocol(format!(
                        "CAS conflict before publish: {} disappeared concurrently",
                        display_path.display()
                    )));
                }
                Err(err) => return Err(err),
            };
            let meta = file.metadata()?;
            if !meta.file_type().is_file() {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("target is not a regular file: {}", display_path.display()),
                )));
            }
            if Some(meta.dev()) != exp.dev
                || Some(meta.ino()) != exp.ino
                || meta.len() != exp.text.len() as u64
            {
                return Err(T3Error::Protocol(format!(
                    "CAS conflict before publish: {} changed concurrently",
                    display_path.display()
                )));
            }

            let expected_len = exp.text.len() as u64;
            let mut bytes = Vec::with_capacity(exp.text.len().min(64 * 1024));
            Read::by_ref(&mut file)
                .take(expected_len.saturating_add(1))
                .read_to_end(&mut bytes)?;
            if bytes.len() != exp.text.len() || sha256_hex(&bytes) != exp.sha256 {
                return Err(T3Error::Protocol(format!(
                    "CAS conflict before publish: {} bytes changed concurrently",
                    display_path.display()
                )));
            }
            Ok(())
        }
    }
}

#[cfg(unix)]
struct TempFileGuard {
    parent_fd: OwnedFd,
    name: CString,
    armed: bool,
}

#[cfg(unix)]
impl TempFileGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(unix)]
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `self.parent_fd` is a valid open directory fd and `self.name`
            // is a NUL-terminated single-segment filename created inside it.
            let _ = unsafe { libc::unlinkat(self.parent_fd.as_raw_fd(), self.name.as_ptr(), 0) };
        }
    }
}

#[cfg(unix)]
fn create_private_temp_file_at(
    parent_fd: BorrowedFd<'_>,
    display_path: &Path,
) -> T3Result<(File, TempFileGuard)> {
    let pid = std::process::id();
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;

    for _ in 0..MAX_TEMP_ATTEMPTS {
        let seq = CAS_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!(".t3-sync-tmp-{pid}-{seq}-{nanos}");
        let c_name = CString::new(name.as_bytes()).map_err(|_| {
            T3Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "temp filename contains interior NUL",
            ))
        })?;

        let raw = loop {
            // SAFETY: `parent_fd` is a valid open directory fd, `c_name` is a
            // NUL-terminated single-segment filename, and `0o600 as libc::c_uint`
            // satisfies POSIX variadic mode promotion on Darwin and Linux.
            let fd = unsafe {
                libc::openat(
                    parent_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    flags,
                    0o600_u32 as libc::c_uint,
                )
            };
            if fd < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break fd;
        };

        if raw >= 0 {
            // SAFETY: `raw` is a newly created file descriptor returned by `openat`.
            let owned = unsafe { OwnedFd::from_raw_fd(raw) };
            let guard = TempFileGuard {
                parent_fd: parent_fd.try_clone_to_owned()?,
                name: c_name,
                armed: true,
            };
            return Ok((File::from(owned), guard));
        }

        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EEXIST) {
            continue;
        }
        return Err(T3Error::Io(err));
    }

    Err(T3Error::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "unable to allocate private temp file for {}",
            display_path.display()
        ),
    )))
}

#[cfg(unix)]
fn open_regular_at(
    parent_fd: BorrowedFd<'_>,
    c_leaf: &CStr,
    display_path: &Path,
) -> T3Result<File> {
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    loop {
        // SAFETY: `parent_fd` is a valid open directory fd, `c_leaf` is a
        // NUL-terminated single-segment name, and `flags` does not include `O_CREAT`.
        let raw = unsafe { libc::openat(parent_fd.as_raw_fd(), c_leaf.as_ptr(), flags) };
        if raw >= 0 {
            // SAFETY: `raw` is a newly opened owned descriptor returned by `openat`.
            return Ok(File::from(unsafe { OwnedFd::from_raw_fd(raw) }));
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ELOOP) => {
                return Err(T3Error::SymlinkEscape {
                    path: display_path.to_path_buf(),
                });
            }
            _ => return Err(T3Error::Io(err)),
        }
    }
}

#[cfg(unix)]
fn fstatat_nofollow(parent_fd: BorrowedFd<'_>, c_name: &CStr) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `parent_fd` is a valid open directory fd, `c_name` is NUL-terminated,
    // and `st` points to writable `libc::stat` storage.
    let rc = unsafe {
        libc::fstatat(
            parent_fd.as_raw_fd(),
            c_name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstatat` succeeded and initialized `st`.
    Ok(unsafe { st.assume_init() })
}

#[cfg(unix)]
fn renameat_in_dir(parent_fd: BorrowedFd<'_>, from: &CStr, to: &CStr) -> T3Result<()> {
    loop {
        // SAFETY: `parent_fd` is a valid open directory fd and `from`/`to` are
        // NUL-terminated single-segment names within that directory.
        let rc = unsafe {
            libc::renameat(
                parent_fd.as_raw_fd(),
                from.as_ptr(),
                parent_fd.as_raw_fd(),
                to.as_ptr(),
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(T3Error::Io(err));
    }
}

#[cfg(unix)]
fn unlinkat_in_dir(parent_fd: BorrowedFd<'_>, name: &CStr) -> T3Result<()> {
    loop {
        // SAFETY: `parent_fd` is a valid open directory fd and `name` is a
        // NUL-terminated single-segment filename within that directory.
        let rc = unsafe { libc::unlinkat(parent_fd.as_raw_fd(), name.as_ptr(), 0) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(T3Error::Io(err));
    }
}

#[cfg(unix)]
fn fsync_dir_best_effort(dir_fd: BorrowedFd<'_>) {
    // SAFETY: `dir_fd` is a valid open directory fd; ignoring unsupported fsync errors
    // matches POSIX best-effort directory durability semantics.
    let _ = unsafe { libc::fsync(dir_fd.as_raw_fd()) };
}

#[cfg(unix)]
fn c_segment(seg: &OsStr) -> T3Result<CString> {
    let bytes = seg.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'/') || bytes.contains(&0) {
        return Err(T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid single path segment",
        )));
    }
    CString::new(bytes).map_err(|_| {
        T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path segment contains interior NUL byte",
        ))
    })
}
