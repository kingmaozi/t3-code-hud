//! Zero-trust filesystem guards: dirfd-anchored symlink-free path containment,
//! TOCTOU-safe bounded reads, private atomic writes, safe deletion, and
//! depth-bounded tree copies.

mod copy_tree;
#[cfg(not(unix))]
mod non_unix;
#[cfg(test)]
mod tests;
#[cfg(unix)]
mod unix_ops;

pub use copy_tree::copy_tree_safe;

use crate::error::{T3Error, T3Result};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

#[cfg(unix)]
use std::ffi::OsString;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use unix_ops::{
    c_segment, create_private_temp_file_at, fstat_dir_dev_ino, fstatat_nofollow,
    fsync_dir_best_effort, open_anchor_dirfd, open_child_dir_nofollow, open_regular_at,
    parse_strict_relative_segments, renameat_in_dir, unlinkat_in_dir, verify_writable_leaf_at,
    walk_abs_dir_no_follow,
};

#[cfg(not(unix))]
use non_unix::{
    assert_no_symlink_segments_non_unix, create_private_temp_file_non_unix,
    ensure_parents_no_symlinks_non_unix, open_regular_no_follow_non_unix,
    resolve_anchor_dir_non_unix, walk_abs_dir_no_follow_non_unix,
};

const COPY_BUF_SIZE: usize = 64 * 1024;
const MAX_TEMP_ATTEMPTS: usize = 32;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Summary metrics returned by [`copy_tree_safe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CopyTreeStats {
    /// Number of regular files copied.
    pub files_copied: usize,
    /// Total number of bytes copied across regular files.
    pub bytes_copied: u64,
    /// Number of subdirectories created or traversed under destination.
    pub dirs_created: usize,
}

/// Dirfd-anchored filesystem boundary guard.
///
/// On Unix, pins an `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` file
/// descriptor (`OwnedFd`) to the canonicalized anchor directory on construction
/// along with its `(dev, ino)`. All subsequent traversal, reads, atomic writes,
/// removals, and lock opens anchor directly at that `dirfd` via `openat` /
/// `mkdirat` / `renameat` / `unlinkat`, eliminating ancestor-swap TOCTOU races.
#[derive(Debug, Clone)]
pub struct SafePathGuard {
    anchor: PathBuf,
    raw_anchor: PathBuf,
    dev: u64,
    ino: u64,
    #[cfg(unix)]
    anchor_fd: Arc<OwnedFd>,
}

impl SafePathGuard {
    /// Creates a new guard anchored to an existing directory `anchor`.
    #[cfg(unix)]
    pub fn new(anchor: impl AsRef<Path>) -> T3Result<Self> {
        let raw_anchor = anchor.as_ref().to_path_buf();
        let canonical = fs::canonicalize(&raw_anchor)?;
        let owned_fd = open_anchor_dirfd(&canonical)?;
        let (dev, ino) = fstat_dir_dev_ino(owned_fd.as_fd(), &canonical)?;
        Ok(Self {
            anchor: canonical,
            raw_anchor,
            dev,
            ino,
            anchor_fd: Arc::new(owned_fd),
        })
    }

    /// Creates a new guard anchored to an existing directory `anchor` (non-Unix fallback).
    #[cfg(not(unix))]
    pub fn new(anchor: impl AsRef<Path>) -> T3Result<Self> {
        let raw_anchor = anchor.as_ref().to_path_buf();
        let canonical = resolve_anchor_dir_non_unix(&raw_anchor)?;
        Ok(Self {
            anchor: canonical,
            raw_anchor,
            dev: 0,
            ino: 0,
        })
    }

    /// Walks `abs_dest` component-by-component from `/` using `openat(...,
    /// O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`, creating any missing
    /// directories via `mkdirat(..., 0o700)` + `fchmod(fd, 0o700)`, and constructs
    /// a [`SafePathGuard`] directly from the final pinned `OwnedFd` + `fstat`.
    ///
    /// On macOS, normalizes the leading system aliases `/tmp` -> `/private/tmp`
    /// and `/var` -> `/private/var` before walking so every subsequent user path
    /// segment is opened with strict `O_NOFOLLOW`, rejecting any symbolic link
    /// without TOCTOU races.
    #[cfg(unix)]
    pub fn open_or_create_dir_no_follow(abs_dest: &Path) -> T3Result<Self> {
        walk_abs_dir_no_follow(abs_dest, true)
    }

    /// Opens or creates `abs_dest` without traversing symbolic links (non-Unix fallback).
    #[cfg(not(unix))]
    pub fn open_or_create_dir_no_follow(abs_dest: &Path) -> T3Result<Self> {
        walk_abs_dir_no_follow_non_unix(abs_dest, true)
    }

    /// Walks an existing absolute directory `abs_dir` component-by-component from
    /// `/` using `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` (without
    /// creating missing directories) and constructs a [`SafePathGuard`] directly
    /// from the pinned `OwnedFd` + `fstat`.
    #[cfg(unix)]
    pub fn open_existing_dir_no_follow(abs_dir: &Path) -> T3Result<Self> {
        walk_abs_dir_no_follow(abs_dir, false)
    }

    /// Opens an existing absolute directory without traversing symbolic links
    /// (non-Unix fallback).
    #[cfg(not(unix))]
    pub fn open_existing_dir_no_follow(abs_dir: &Path) -> T3Result<Self> {
        walk_abs_dir_no_follow_non_unix(abs_dir, false)
    }

    /// Returns the canonicalized anchor root directory.
    #[must_use]
    pub fn anchor(&self) -> &Path {
        &self.anchor
    }

    /// Returns the pinned anchor directory's filesystem device ID (`0` on non-Unix).
    #[must_use]
    pub const fn dev(&self) -> u64 {
        self.dev
    }

    /// Returns the pinned anchor directory's inode number (`0` on non-Unix).
    #[must_use]
    pub const fn ino(&self) -> u64 {
        self.ino
    }

    /// Walks each intermediate segment of relative path `rel` starting from this
    /// guard's pinned anchor `dirfd` using `openat(..., O_RDONLY | O_DIRECTORY |
    /// O_NOFOLLOW | O_CLOEXEC)` (creating missing directories via `mkdirat(..., 0o700)`
    /// when `create_dirs` is `true`), returning `(parent_dirfd, leaf_name)`.
    ///
    /// Strictly rejects absolute paths, `..` components, empty/leaf-less paths,
    /// and any symlink segment.
    #[cfg(unix)]
    pub fn open_parent_dirfd(
        &self,
        rel: &Path,
        create_dirs: bool,
    ) -> T3Result<(OwnedFd, OsString)> {
        let segments = parse_strict_relative_segments(rel, &self.anchor)?;
        let Some((leaf, parents)) = segments.split_last() else {
            return Err(T3Error::InvalidProjectScope(format!(
                "path must include a leaf segment under anchor: {}",
                self.anchor.display()
            )));
        };

        let mut cur_fd = self.anchor_fd.try_clone()?;
        let mut display_path = self.anchor.clone();
        for seg in parents {
            display_path.push(seg);
            cur_fd = open_child_dir_nofollow(cur_fd.as_fd(), seg, &display_path, create_dirs)?;
        }

        Ok((cur_fd, (*leaf).to_os_string()))
    }

    /// Walks every segment of relative directory path `rel` from the pinned anchor
    /// `dirfd` using `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, creating missing
    /// subdirectories with mode `0o700` when `create` is `true`, and returns the
    /// verified `(dirfd, dev, ino)`.
    ///
    /// Passing `""` or `"."` returns a cloned descriptor and `(dev, ino)` of the
    /// anchor directory itself. Strictly rejects absolute paths, `..`, and symlinks.
    #[cfg(unix)]
    pub fn open_verified_dir(&self, rel: &Path, create: bool) -> T3Result<(OwnedFd, u64, u64)> {
        let segments = parse_strict_relative_segments(rel, &self.anchor)?;
        let mut cur_fd = self.anchor_fd.try_clone()?;
        let mut display_path = self.anchor.clone();
        for seg in segments {
            display_path.push(seg);
            cur_fd = open_child_dir_nofollow(cur_fd.as_fd(), seg, &display_path, create)?;
        }
        let (dev, ino) = fstat_dir_dev_ino(cur_fd.as_fd(), &display_path)?;
        Ok((cur_fd, dev, ino))
    }

    /// Verifies `target` stays inside this guard's anchor without traversing any symlink.
    ///
    /// When `allow_missing_leaf` is `true`, the final segment may not exist yet;
    /// an existing symlink leaf still returns [`T3Error::SymlinkEscape`].
    #[cfg(unix)]
    pub fn assert_no_symlink_segments(
        &self,
        target: impl AsRef<Path>,
        allow_missing_leaf: bool,
    ) -> T3Result<PathBuf> {
        let rel = self.strip_anchor_if_absolute(target.as_ref())?;
        let segments = parse_strict_relative_segments(rel, &self.anchor)?;
        let Some((leaf, parents)) = segments.split_last() else {
            return Ok(self.anchor.clone());
        };

        let mut cur_fd = self.anchor_fd.try_clone()?;
        let mut display_path = self.anchor.clone();
        for seg in parents {
            display_path.push(seg);
            cur_fd = open_child_dir_nofollow(cur_fd.as_fd(), seg, &display_path, false)?;
        }

        display_path.push(leaf);
        let c_leaf = c_segment(leaf)?;
        match fstatat_nofollow(cur_fd.as_fd(), &c_leaf) {
            Ok(st) => {
                if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
                    return Err(T3Error::SymlinkEscape { path: display_path });
                }
                Ok(display_path)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if allow_missing_leaf {
                    Ok(display_path)
                } else {
                    Err(T3Error::Io(err))
                }
            }
            Err(err) => Err(T3Error::Io(err)),
        }
    }

    /// Verifies `target` stays inside this guard's anchor without traversing any symlink
    /// (non-Unix fallback).
    #[cfg(not(unix))]
    pub fn assert_no_symlink_segments(
        &self,
        target: impl AsRef<Path>,
        allow_missing_leaf: bool,
    ) -> T3Result<PathBuf> {
        assert_no_symlink_segments_non_unix(
            &self.raw_anchor,
            &self.anchor,
            target.as_ref(),
            allow_missing_leaf,
        )
    }

    /// Opens a regular file inside this guard's anchor via `openat(..., O_RDONLY |
    /// O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)` and verifies via `fstat` that the
    /// opened descriptor refers to a regular file.
    #[cfg(unix)]
    pub fn open_regular_nofollow(&self, path: impl AsRef<Path>) -> T3Result<File> {
        let rel = self.strip_anchor_if_absolute(path.as_ref())?;
        let (parent_fd, leaf) = self.open_parent_dirfd(rel, false)?;
        let display_path = self.anchor.join(rel);
        open_regular_at(parent_fd.as_fd(), &leaf, &display_path).map(|(file, _)| file)
    }

    /// Opens a regular file inside this guard's anchor (non-Unix fallback).
    #[cfg(not(unix))]
    pub fn open_regular_nofollow(&self, path: impl AsRef<Path>) -> T3Result<File> {
        let resolved = self.assert_no_symlink_segments(path.as_ref(), false)?;
        open_regular_no_follow_non_unix(&resolved).map(|(file, _)| file)
    }

    /// Reads a regular file inside this guard's anchor with symlink, FIFO, TOCTOU,
    /// and byte-limit protections.
    pub fn read_regular_limited(
        &self,
        path: impl AsRef<Path>,
        max_bytes: u64,
    ) -> T3Result<Vec<u8>> {
        let rel = self.strip_anchor_if_absolute(path.as_ref())?;
        let display_path = self.anchor.join(rel);
        let file = self.open_regular_nofollow(rel)?;
        let fstat_meta = file.metadata()?;

        if fstat_meta.len() > max_bytes {
            return Err(T3Error::FileTooLarge {
                path: display_path,
                actual: fstat_meta.len(),
                limit: max_bytes,
            });
        }

        let initial_cap = usize::try_from(fstat_meta.len().min(1024 * 1024)).unwrap_or(0);
        let mut buf = Vec::with_capacity(initial_cap);
        let mut limited = file.take(max_bytes.saturating_add(1));
        limited.read_to_end(&mut buf)?;

        if buf.len() as u64 > max_bytes {
            return Err(T3Error::FileTooLarge {
                path: display_path,
                actual: buf.len() as u64,
                limit: max_bytes,
            });
        }

        Ok(buf)
    }

    /// Atomically writes `bytes` to `path` inside this guard's anchor with strict
    /// `0600` permissions via dirfd-anchored `openat` + `fsync` + `renameat` + parent `fsync`.
    pub fn atomic_write_0600(&self, path: impl AsRef<Path>, bytes: &[u8]) -> T3Result<()> {
        self.write_atomic_private(path, bytes, 0o600)
    }

    /// Atomically writes `bytes` to `path` inside this guard's anchor using a
    /// private `0600` temporary file (`openat(..., O_WRONLY | O_CREAT | O_EXCL |
    /// O_NOFOLLOW | O_CLOEXEC)`), `sync_all`, `fchmod` to `mode`, atomic
    /// `renameat` within the pinned parent `dirfd`, and parent directory `fsync`.
    #[cfg(unix)]
    pub fn write_atomic_private(
        &self,
        path: impl AsRef<Path>,
        bytes: &[u8],
        mode: u32,
    ) -> T3Result<()> {
        let rel = self.strip_anchor_if_absolute(path.as_ref())?;
        let (parent_fd, leaf) = self.open_parent_dirfd(rel, true)?;
        let display_path = self.anchor.join(rel);
        let c_leaf = c_segment(&leaf)?;

        verify_writable_leaf_at(parent_fd.as_fd(), &c_leaf, &display_path)?;

        let (mut tmp_file, mut tmp_guard) =
            create_private_temp_file_at(parent_fd.as_fd(), &display_path)?;
        tmp_file.write_all(bytes)?;
        tmp_file.sync_all()?;

        let effective_mode = if mode == 0 { 0o600 } else { mode & 0o777 };
        tmp_file.set_permissions(fs::Permissions::from_mode(effective_mode))?;
        drop(tmp_file);

        // Re-check leaf right before atomic publish so a raced symlink is never silently replaced.
        verify_writable_leaf_at(parent_fd.as_fd(), &c_leaf, &display_path)?;

        renameat_in_dir(parent_fd.as_fd(), &tmp_guard.name, &c_leaf)?;
        tmp_guard.disarm();
        fsync_dir_best_effort(parent_fd.as_fd());

        Ok(())
    }

    /// Atomically writes `bytes` to `path` inside this guard's anchor (non-Unix fallback).
    #[cfg(not(unix))]
    pub fn write_atomic_private(
        &self,
        path: impl AsRef<Path>,
        bytes: &[u8],
        mode: u32,
    ) -> T3Result<()> {
        let _ = mode;
        let candidate =
            ensure_parents_no_symlinks_non_unix(&self.raw_anchor, &self.anchor, path.as_ref())?;
        let resolved = self.assert_no_symlink_segments(&candidate, true)?;
        let parent = resolved.parent().ok_or_else(|| {
            T3Error::InvalidProjectScope(format!("target has no parent: {}", resolved.display()))
        })?;
        let (mut tmp_file, tmp_path, mut tmp_guard) = create_private_temp_file_non_unix(parent)?;
        tmp_file.write_all(bytes)?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        fs::rename(&tmp_path, &resolved)?;
        tmp_guard.disarm();
        Ok(())
    }

    /// Safely removes a regular file inside this guard's anchor via dirfd-anchored
    /// `fstatat(..., AT_SYMLINK_NOFOLLOW)` + `unlinkat` + parent `fsync`.
    ///
    /// Rejects symlinks, directories, and non-regular files.
    #[cfg(unix)]
    pub fn remove_file_safe(&self, path: impl AsRef<Path>) -> T3Result<()> {
        let rel = self.strip_anchor_if_absolute(path.as_ref())?;
        let (parent_fd, leaf) = self.open_parent_dirfd(rel, false)?;
        let display_path = self.anchor.join(rel);
        let c_leaf = c_segment(&leaf)?;

        let st = fstatat_nofollow(parent_fd.as_fd(), &c_leaf)?;
        let ftype = st.st_mode & libc::S_IFMT;
        if ftype == libc::S_IFLNK {
            return Err(T3Error::SymlinkEscape { path: display_path });
        }
        if ftype == libc::S_IFDIR {
            return Err(T3Error::Io(io::Error::new(
                io::ErrorKind::IsADirectory,
                format!(
                    "cannot remove directory as file: {}",
                    display_path.display()
                ),
            )));
        }
        if ftype != libc::S_IFREG {
            return Err(T3Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a regular file: {}", display_path.display()),
            )));
        }

        unlinkat_in_dir(parent_fd.as_fd(), &c_leaf)?;
        fsync_dir_best_effort(parent_fd.as_fd());
        Ok(())
    }

    /// Safely removes a regular file inside this guard's anchor (non-Unix fallback).
    #[cfg(not(unix))]
    pub fn remove_file_safe(&self, path: impl AsRef<Path>) -> T3Result<()> {
        let resolved = self.assert_no_symlink_segments(path.as_ref(), false)?;
        let meta = fs::symlink_metadata(&resolved)?;
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape { path: resolved });
        }
        if meta.file_type().is_dir() {
            return Err(T3Error::Io(io::Error::new(
                io::ErrorKind::IsADirectory,
                format!("cannot remove directory as file: {}", resolved.display()),
            )));
        }
        if !meta.file_type().is_file() {
            return Err(T3Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a regular file: {}", resolved.display()),
            )));
        }
        fs::remove_file(&resolved)?;
        Ok(())
    }

    /// Opens or creates a private (`0600`) regular lock file inside this guard's
    /// pinned directory tree via dirfd-anchored `openat` with `O_NOFOLLOW |
    /// O_NONBLOCK | O_CLOEXEC`.
    ///
    /// Uses an open-existing -> `O_CREAT | O_EXCL` retry loop rather than bare
    /// `O_CREAT | O_NOFOLLOW` to avoid a macOS XNU/APFS kernel race where
    /// concurrent `openat(..., O_CREAT | O_NOFOLLOW)` returns spurious `ENOENT`.
    #[cfg(unix)]
    pub(crate) fn open_lock_file_in_guard(
        &self,
        rel: &Path,
        display_path: &Path,
    ) -> T3Result<File> {
        const MAX_LOCK_OPEN_ATTEMPTS: usize = 16;

        let (parent_fd, leaf) = self.open_parent_dirfd(rel, false)?;
        let c_leaf = c_segment(&leaf)?;
        let open_existing_flags =
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let create_excl_flags = libc::O_CREAT
            | libc::O_EXCL
            | libc::O_RDWR
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | libc::O_CLOEXEC;

        let mut opened: Option<OwnedFd> = None;
        for _ in 0..MAX_LOCK_OPEN_ATTEMPTS {
            // 1. Try opening an existing lock file without following symlinks.
            let raw_existing = loop {
                // SAFETY: `parent_fd` is a valid open directory fd, `c_leaf` is a
                // NUL-terminated single-segment path, and `open_existing_flags` does
                // not include `O_CREAT`.
                let fd = unsafe {
                    libc::openat(parent_fd.as_raw_fd(), c_leaf.as_ptr(), open_existing_flags)
                };
                if fd < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break fd;
            };
            if raw_existing >= 0 {
                // SAFETY: `raw_existing` is a newly opened owned descriptor returned by `openat`.
                opened = Some(unsafe { OwnedFd::from_raw_fd(raw_existing) });
                break;
            }
            let err_existing = io::Error::last_os_error();
            match err_existing.raw_os_error() {
                Some(libc::ELOOP) => {
                    return Err(T3Error::SymlinkEscape {
                        path: display_path.to_path_buf(),
                    });
                }
                Some(libc::ENOENT) => {}
                _ => return Err(T3Error::Io(err_existing)),
            }

            // 2. Atomically create the lock file with `O_CREAT | O_EXCL` (`0o600`).
            let raw_created = loop {
                // SAFETY: `parent_fd` is a valid open directory fd, `c_leaf` is a
                // NUL-terminated single-segment path, and `0o600 as libc::c_uint`
                // satisfies POSIX variadic mode promotion rules on Darwin and Linux.
                let fd = unsafe {
                    libc::openat(
                        parent_fd.as_raw_fd(),
                        c_leaf.as_ptr(),
                        create_excl_flags,
                        0o600_u32 as libc::c_uint,
                    )
                };
                if fd < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break fd;
            };
            if raw_created >= 0 {
                // SAFETY: `raw_created` is a newly created owned descriptor returned by `openat`.
                opened = Some(unsafe { OwnedFd::from_raw_fd(raw_created) });
                break;
            }
            let err_created = io::Error::last_os_error();
            match err_created.raw_os_error() {
                Some(libc::EEXIST) => continue,
                Some(libc::ELOOP) => {
                    return Err(T3Error::SymlinkEscape {
                        path: display_path.to_path_buf(),
                    });
                }
                _ => return Err(T3Error::Io(err_created)),
            }
        }

        let Some(fd) = opened else {
            return Err(T3Error::Other(format!(
                "exceeded concurrent lock-open retry limit for {}",
                display_path.display()
            )));
        };

        let file = File::from(fd);
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(T3Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "lock target is not a regular file: {}",
                    display_path.display()
                ),
            )));
        }
        Ok(file)
    }

    fn strip_anchor_if_absolute<'a>(&self, target: &'a Path) -> T3Result<&'a Path> {
        if target.is_relative() {
            Ok(target)
        } else if let Ok(stripped) = target.strip_prefix(&self.anchor) {
            Ok(stripped)
        } else if let Ok(stripped) = target.strip_prefix(&self.raw_anchor) {
            Ok(stripped)
        } else {
            Err(T3Error::PathOutsideRoot {
                path: target.to_path_buf(),
                root: self.anchor.clone(),
            })
        }
    }
}

/// Validates that every path segment of `target` under `anchor` is containment-safe
/// and contains no symbolic links.
///
/// When `allow_missing_leaf` is `true`, the final path segment is permitted not to
/// exist yet; if it does exist as a symlink, [`T3Error::SymlinkEscape`] is still returned.
pub fn assert_no_symlink_segments(
    anchor: &Path,
    target: &Path,
    allow_missing_leaf: bool,
) -> T3Result<PathBuf> {
    let guard = SafePathGuard::new(anchor)?;
    guard.assert_no_symlink_segments(target, allow_missing_leaf)
}

/// Reads a regular file within `anchor` up to `max_bytes` via dirfd-anchored
/// `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` open and `fstat` verification.
pub fn read_regular_limited(anchor: &Path, path: &Path, max_bytes: u64) -> T3Result<Vec<u8>> {
    let guard = SafePathGuard::new(anchor)?;
    guard.read_regular_limited(path, max_bytes)
}

/// Atomically writes `bytes` to `path` under `anchor` with strict `0600` permissions.
pub fn atomic_write_0600(anchor: &Path, path: &Path, bytes: &[u8]) -> T3Result<()> {
    let guard = SafePathGuard::new(anchor)?;
    guard.atomic_write_0600(path, bytes)
}

/// Atomically writes `bytes` to `path` under `anchor` with `mode` permissions.
pub fn write_atomic_private(anchor: &Path, path: &Path, bytes: &[u8], mode: u32) -> T3Result<()> {
    let guard = SafePathGuard::new(anchor)?;
    guard.write_atomic_private(path, bytes, mode)
}

/// Safely removes a regular file under `anchor` via dirfd-anchored `unlinkat`.
pub fn remove_file_safe(anchor: &Path, path: &Path) -> T3Result<()> {
    let guard = SafePathGuard::new(anchor)?;
    guard.remove_file_safe(path)
}
