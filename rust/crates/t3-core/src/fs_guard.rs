//! Zero-trust filesystem guards: dirfd-anchored symlink-free path containment,
//! TOCTOU-safe bounded reads, private atomic writes, safe deletion, and
//! depth-bounded tree copies.

use crate::error::{T3Error, T3Result};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(unix))]
use std::fs::OpenOptions;

#[cfg(unix)]
use std::ffi::{CStr, CString, OsStr, OsString};
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::ptr::NonNull;
#[cfg(unix)]
use std::sync::Arc;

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

#[cfg(unix)]
fn parse_strict_relative_segments<'a>(rel: &'a Path, anchor: &Path) -> T3Result<Vec<&'a OsStr>> {
    if rel.is_absolute() {
        return Err(T3Error::PathOutsideRoot {
            path: rel.to_path_buf(),
            root: anchor.to_path_buf(),
        });
    }

    let mut segments = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let bytes = seg.as_bytes();
                if bytes.is_empty() || bytes.contains(&b'/') || bytes.contains(&0) {
                    return Err(T3Error::InvalidProjectScope(format!(
                        "invalid path segment under anchor {}",
                        anchor.display()
                    )));
                }
                segments.push(seg);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(T3Error::PathOutsideRoot {
                    path: rel.to_path_buf(),
                    root: anchor.to_path_buf(),
                });
            }
        }
    }
    Ok(segments)
}

#[cfg(unix)]
fn c_path(path: &Path) -> T3Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains interior NUL byte",
        ))
    })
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

#[cfg(unix)]
fn open_root_dirfd() -> T3Result<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    loop {
        // SAFETY: `c"/"` is a valid NUL-terminated path literal and `flags` does not
        // include `O_CREAT`, so `open` takes two arguments.
        let raw = unsafe { libc::open(c"/".as_ptr(), flags) };
        if raw >= 0 {
            // SAFETY: `raw` is a newly opened owned descriptor returned by `open`.
            return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(T3Error::Io(err));
    }
}

#[cfg(unix)]
fn fchmod_dir_0700(fd: BorrowedFd<'_>) -> T3Result<()> {
    loop {
        // SAFETY: `fd` is a valid open directory file descriptor owned by the caller.
        let rc = unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) };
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
fn walk_abs_dir_no_follow(abs_path: &Path, create_missing: bool) -> T3Result<SafePathGuard> {
    if abs_path.as_os_str().is_empty() {
        return Err(T3Error::InvalidProjectScope(
            "directory path must not be empty".to_owned(),
        ));
    }
    if abs_path.as_os_str().as_bytes().contains(&0) {
        return Err(T3Error::InvalidProjectScope(
            "directory path must not contain NUL bytes".to_owned(),
        ));
    }
    if !abs_path.is_absolute() {
        return Err(T3Error::InvalidProjectScope(format!(
            "directory path must be absolute: {}",
            abs_path.display()
        )));
    }

    let mut raw_segments: Vec<&OsStr> = Vec::new();
    for comp in abs_path.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(seg) => {
                let bytes = seg.as_bytes();
                if bytes.is_empty() || bytes.contains(&b'/') || bytes.contains(&0) {
                    return Err(T3Error::InvalidProjectScope(format!(
                        "invalid path segment in {}",
                        abs_path.display()
                    )));
                }
                raw_segments.push(seg);
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(T3Error::PathOutsideRoot {
                    path: abs_path.to_path_buf(),
                    root: PathBuf::from("/"),
                });
            }
        }
    }

    let mut walk_segments: Vec<&OsStr> = Vec::with_capacity(raw_segments.len() + 1);
    #[cfg(target_os = "macos")]
    {
        if let Some(first) = raw_segments.first()
            && matches!(first.as_bytes(), b"tmp" | b"var")
        {
            walk_segments.push(OsStr::new("private"));
        }
    }
    walk_segments.extend(raw_segments);

    let mut cur_fd = open_root_dirfd()?;
    let mut canonical = PathBuf::from("/");
    for seg in walk_segments {
        canonical.push(seg);
        let (next_fd, created) =
            open_child_dir_nofollow_track_created(cur_fd.as_fd(), seg, &canonical, create_missing)?;
        if created {
            fchmod_dir_0700(next_fd.as_fd())?;
            fsync_dir_best_effort(cur_fd.as_fd());
        }
        cur_fd = next_fd;
    }

    let (dev, ino) = fstat_dir_dev_ino(cur_fd.as_fd(), &canonical)?;
    Ok(SafePathGuard {
        anchor: canonical,
        raw_anchor: abs_path.to_path_buf(),
        dev,
        ino,
        anchor_fd: Arc::new(cur_fd),
    })
}

#[cfg(unix)]
fn open_anchor_dirfd(canonical: &Path) -> T3Result<OwnedFd> {
    let c_root = c_path(canonical)?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    loop {
        // SAFETY: `c_root` is a valid NUL-terminated path and `flags` does not
        // include `O_CREAT`, so `open` takes two arguments.
        let raw = unsafe { libc::open(c_root.as_ptr(), flags) };
        if raw >= 0 {
            // SAFETY: `raw` is a newly opened owned descriptor returned by `open`.
            return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ELOOP) => {
                return Err(T3Error::SymlinkEscape {
                    path: canonical.to_path_buf(),
                });
            }
            Some(libc::ENOTDIR) => {
                return Err(T3Error::InvalidProjectScope(format!(
                    "anchor path is not a directory: {}",
                    canonical.display()
                )));
            }
            _ => return Err(T3Error::Io(err)),
        }
    }
}

#[cfg(unix)]
fn fstat_dir_dev_ino(fd: BorrowedFd<'_>, display_path: &Path) -> T3Result<(u64, u64)> {
    let dir_file = File::from(fd.try_clone_to_owned()?);
    let meta = dir_file.metadata()?;
    if !meta.file_type().is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "anchored descriptor is not a directory: {}",
            display_path.display()
        )));
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(unix)]
fn fstatat_nofollow(parent: BorrowedFd<'_>, c_name: &CStr) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `parent` is a valid open directory fd, `c_name` is NUL-terminated,
    // and `st` points to writable `libc::stat` storage.
    let rc = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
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
fn open_dir_at_once(
    parent: BorrowedFd<'_>,
    c_name: &CStr,
    display_path: &Path,
) -> Result<OwnedFd, OpenDirAtErr> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    loop {
        // SAFETY: `parent` is a valid open directory fd, `c_name` is a
        // NUL-terminated single-segment name, and `flags` does not include `O_CREAT`.
        let raw = unsafe { libc::openat(parent.as_raw_fd(), c_name.as_ptr(), flags) };
        if raw >= 0 {
            // SAFETY: `raw` is a newly opened owned descriptor returned by `openat`.
            return Ok(unsafe { OwnedFd::from_raw_fd(raw) });
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ENOENT) => return Err(OpenDirAtErr::NotFound(err)),
            Some(libc::ELOOP) => {
                return Err(OpenDirAtErr::Fatal(T3Error::SymlinkEscape {
                    path: display_path.to_path_buf(),
                }));
            }
            Some(libc::ENOTDIR) => {
                // On macOS, `O_DIRECTORY | O_NOFOLLOW` on a symlink can report ENOTDIR.
                if let Ok(st) = fstatat_nofollow(parent, c_name)
                    && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
                {
                    return Err(OpenDirAtErr::Fatal(T3Error::SymlinkEscape {
                        path: display_path.to_path_buf(),
                    }));
                }
                return Err(OpenDirAtErr::Fatal(T3Error::Io(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!(
                        "path segment is not a directory: {}",
                        display_path.display()
                    ),
                ))));
            }
            _ => return Err(OpenDirAtErr::Fatal(T3Error::Io(err))),
        }
    }
}

#[cfg(unix)]
enum OpenDirAtErr {
    NotFound(io::Error),
    Fatal(T3Error),
}

#[cfg(unix)]
fn open_child_dir_nofollow(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    display_path: &Path,
    create: bool,
) -> T3Result<OwnedFd> {
    open_child_dir_nofollow_track_created(parent, name, display_path, create).map(|(fd, _)| fd)
}

#[cfg(unix)]
fn open_child_dir_nofollow_track_created(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    display_path: &Path,
    create: bool,
) -> T3Result<(OwnedFd, bool)> {
    let c_name = c_segment(name)?;
    match open_dir_at_once(parent, &c_name, display_path) {
        Ok(fd) => Ok((fd, false)),
        Err(OpenDirAtErr::Fatal(err)) => Err(err),
        Err(OpenDirAtErr::NotFound(not_found)) => {
            if !create {
                return Err(T3Error::Io(not_found));
            }
            // SAFETY: `parent` is a valid open directory fd and `c_name` is a
            // NUL-terminated single-segment directory name.
            let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), c_name.as_ptr(), 0o700) };
            let created = if rc == 0 {
                true
            } else {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::EEXIST) {
                    return Err(T3Error::Io(err));
                }
                false
            };
            match open_dir_at_once(parent, &c_name, display_path) {
                Ok(fd) => Ok((fd, created)),
                Err(OpenDirAtErr::Fatal(err)) => Err(err),
                Err(OpenDirAtErr::NotFound(err)) => Err(T3Error::Io(err)),
            }
        }
    }
}

#[cfg(unix)]
fn open_regular_at(
    parent: BorrowedFd<'_>,
    leaf: &OsStr,
    display_path: &Path,
) -> T3Result<(File, fs::Metadata)> {
    let c_leaf = c_segment(leaf)?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let fd = loop {
        // SAFETY: `parent` is a valid open directory fd, `c_leaf` is a
        // NUL-terminated single-segment filename, and `flags` does not include `O_CREAT`.
        let raw = unsafe { libc::openat(parent.as_raw_fd(), c_leaf.as_ptr(), flags) };
        if raw >= 0 {
            // SAFETY: `raw` is a newly opened owned descriptor returned by `openat`.
            break unsafe { OwnedFd::from_raw_fd(raw) };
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
    };

    let file = File::from(fd);
    let fstat_meta = file.metadata()?;
    if !fstat_meta.file_type().is_file() {
        return Err(T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a regular file: {}", display_path.display()),
        )));
    }
    Ok((file, fstat_meta))
}

#[cfg(unix)]
fn verify_writable_leaf_at(
    parent: BorrowedFd<'_>,
    c_leaf: &CStr,
    display_path: &Path,
) -> T3Result<()> {
    match fstatat_nofollow(parent, c_leaf) {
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
                    format!("target path is a directory: {}", display_path.display()),
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(T3Error::Io(err)),
    }
}

#[cfg(unix)]
struct DirFdTempGuard<'a> {
    parent: BorrowedFd<'a>,
    name: CString,
    armed: bool,
}

#[cfg(unix)]
impl<'a> DirFdTempGuard<'a> {
    fn new(parent: BorrowedFd<'a>, name: CString) -> Self {
        Self {
            parent,
            name,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(unix)]
impl Drop for DirFdTempGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `self.parent` is a valid open directory fd for `'a`, and
            // `self.name` is a valid NUL-terminated single-segment temp filename.
            let _ = unsafe { libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), 0) };
        }
    }
}

#[cfg(unix)]
fn create_private_temp_file_at<'a>(
    parent: BorrowedFd<'a>,
    display_path: &Path,
) -> T3Result<(File, DirFdTempGuard<'a>)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;

    for _ in 0..MAX_TEMP_ATTEMPTS {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".t3tmp.{pid}.{nanos:x}.{seq:x}");
        let c_tmp = CString::new(tmp_name.as_bytes()).map_err(|_| {
            T3Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "temp filename contains NUL",
            ))
        })?;

        let raw = loop {
            // SAFETY: `parent` is a valid open directory fd, `c_tmp` is NUL-terminated,
            // and `0o600 as libc::c_uint` matches POSIX variadic `openat` mode promotion.
            let fd = unsafe {
                libc::openat(
                    parent.as_raw_fd(),
                    c_tmp.as_ptr(),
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
            // SAFETY: `raw` is a newly created owned descriptor returned by `openat`.
            let owned = unsafe { OwnedFd::from_raw_fd(raw) };
            let file = File::from(owned);
            let guard = DirFdTempGuard::new(parent, c_tmp);
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            return Ok((file, guard));
        }

        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EEXIST) => continue,
            Some(libc::ELOOP) => {
                return Err(T3Error::SymlinkEscape {
                    path: display_path.to_path_buf(),
                });
            }
            _ => return Err(T3Error::Io(err)),
        }
    }

    Err(T3Error::Other(format!(
        "failed to allocate unique temp file for {}",
        display_path.display()
    )))
}

#[cfg(unix)]
fn renameat_in_dir(parent: BorrowedFd<'_>, from: &CStr, to: &CStr) -> T3Result<()> {
    // SAFETY: `parent` is a valid open directory fd, and `from`/`to` are
    // valid NUL-terminated single-segment filenames inside `parent`.
    let rc = unsafe {
        libc::renameat(
            parent.as_raw_fd(),
            from.as_ptr(),
            parent.as_raw_fd(),
            to.as_ptr(),
        )
    };
    if rc != 0 {
        return Err(T3Error::Io(io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(unix)]
fn unlinkat_in_dir(parent: BorrowedFd<'_>, name: &CStr) -> T3Result<()> {
    // SAFETY: `parent` is a valid open directory fd and `name` is a valid NUL-terminated filename.
    let rc = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) };
    if rc != 0 {
        return Err(T3Error::Io(io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(unix)]
fn fsync_dir_best_effort(dir: BorrowedFd<'_>) {
    // SAFETY: `dir` is a valid open directory descriptor.
    let _ = unsafe { libc::fsync(dir.as_raw_fd()) };
}

#[cfg(unix)]
struct DirStream(NonNull<libc::DIR>);

#[cfg(unix)]
impl DirStream {
    fn open_from_dirfd(dir: BorrowedFd<'_>) -> T3Result<Self> {
        let dup = dir.try_clone_to_owned()?;
        let raw_fd = dup.into_raw_fd();
        // SAFETY: `raw_fd` is an owned open directory descriptor transferred to `fdopendir`.
        let ptr = unsafe { libc::fdopendir(raw_fd) };
        match NonNull::new(ptr) {
            Some(nn) => Ok(Self(nn)),
            None => {
                let err = io::Error::last_os_error();
                // SAFETY: `fdopendir` failed, so ownership of `raw_fd` remains ours to close.
                let _ = unsafe { libc::close(raw_fd) };
                Err(T3Error::Io(err))
            }
        }
    }

    fn read_names(&mut self) -> T3Result<Vec<OsString>> {
        let mut names = Vec::new();
        loop {
            clear_errno();
            // SAFETY: `self.0` is an active, exclusively borrowed `DIR*` stream.
            let entry = unsafe { libc::readdir(self.0.as_ptr()) };
            if entry.is_null() {
                let err = io::Error::last_os_error();
                if err.raw_os_error().unwrap_or(0) != 0 {
                    return Err(T3Error::Io(err));
                }
                break;
            }
            // SAFETY: `entry` is non-null and its `d_name` is NUL-terminated per POSIX.
            let c_name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let bytes = c_name.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            names.push(OsStr::from_bytes(bytes).to_os_string());
        }
        Ok(names)
    }
}

#[cfg(unix)]
impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an open `DIR*` owned exclusively by `self`.
        let _ = unsafe { libc::closedir(self.0.as_ptr()) };
    }
}

#[cfg(unix)]
fn clear_errno() {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `__error()` returns a valid thread-local pointer to `errno`.
        unsafe {
            *libc::__error() = 0;
        }
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `__errno_location()` returns a valid thread-local pointer to `errno`.
        unsafe {
            *libc::__errno_location() = 0;
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        // Fallback: no-op; platforms without standard errno pointer rely on `readdir` semantics.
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

/// Safely copies a directory tree from `src` to `dst` using dirfd-anchored
/// iterative traversal, strict depth/file-count/file-size limits, symlink
/// rejection, and `openat(..., O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)` reads.
#[cfg(unix)]
pub fn copy_tree_safe(
    src: &Path,
    dst: &Path,
    max_files: usize,
    max_file_bytes: u64,
    max_depth: usize,
) -> T3Result<CopyTreeStats> {
    let src_lstat = fs::symlink_metadata(src)?;
    if src_lstat.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: src.to_path_buf(),
        });
    }
    if !src_lstat.file_type().is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "copy source is not a directory: {}",
            src.display()
        )));
    }
    let src_guard = SafePathGuard::new(src)?;

    match fs::symlink_metadata(dst) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: dst.to_path_buf(),
                });
            }
            if !meta.file_type().is_dir() {
                return Err(T3Error::InvalidProjectScope(format!(
                    "copy destination is not a directory: {}",
                    dst.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dst)?;
            let created_meta = fs::symlink_metadata(dst)?;
            if created_meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: dst.to_path_buf(),
                });
            }
        }
        Err(err) => return Err(T3Error::Io(err)),
    }
    let dst_guard = SafePathGuard::new(dst)?;

    if dst_guard.anchor().starts_with(src_guard.anchor()) {
        return Err(T3Error::InvalidProjectScope(format!(
            "copy destination {} cannot be inside source {}",
            dst_guard.anchor().display(),
            src_guard.anchor().display()
        )));
    }

    let mut stats = CopyTreeStats::default();
    let src_root_fd = src_guard.anchor_fd.try_clone()?;
    let dst_root_fd = dst_guard.anchor_fd.try_clone()?;
    let mut stack: Vec<(OwnedFd, OwnedFd, PathBuf, usize)> =
        vec![(src_root_fd, dst_root_fd, PathBuf::new(), 0)];
    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];

    while let Some((cur_src_fd, cur_dst_fd, rel_dir, depth)) = stack.pop() {
        let mut stream = DirStream::open_from_dirfd(cur_src_fd.as_fd())?;
        let names = stream.read_names()?;
        drop(stream);

        for name in names {
            let entry_rel = rel_dir.join(&name);
            let entry_src = src_guard.anchor().join(&entry_rel);
            let entry_dst = dst_guard.anchor().join(&entry_rel);
            let c_name = c_segment(&name)?;

            let st = fstatat_nofollow(cur_src_fd.as_fd(), &c_name)?;
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFLNK {
                return Err(T3Error::SymlinkEscape { path: entry_src });
            }

            if ftype == libc::S_IFDIR {
                let next_depth = depth.saturating_add(1);
                if next_depth > max_depth {
                    return Err(T3Error::Other(format!(
                        "directory depth {next_depth} exceeds max_depth {max_depth} at {}",
                        entry_src.display()
                    )));
                }

                match fstatat_nofollow(cur_dst_fd.as_fd(), &c_name) {
                    Ok(dst_st) => {
                        let dst_type = dst_st.st_mode & libc::S_IFMT;
                        if dst_type == libc::S_IFLNK {
                            return Err(T3Error::SymlinkEscape { path: entry_dst });
                        }
                        if dst_type != libc::S_IFDIR {
                            return Err(T3Error::Io(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                format!(
                                    "destination conflict is not a directory: {}",
                                    entry_dst.display()
                                ),
                            )));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        // SAFETY: `cur_dst_fd` is a valid open directory fd and `c_name` is a single-segment name.
                        let rc = unsafe {
                            libc::mkdirat(cur_dst_fd.as_raw_fd(), c_name.as_ptr(), 0o700)
                        };
                        if rc != 0 {
                            return Err(T3Error::Io(io::Error::last_os_error()));
                        }
                        stats.dirs_created = stats.dirs_created.saturating_add(1);
                    }
                    Err(err) => return Err(T3Error::Io(err)),
                }

                let next_src_fd =
                    open_child_dir_nofollow(cur_src_fd.as_fd(), &name, &entry_src, false)?;
                let next_dst_fd =
                    open_child_dir_nofollow(cur_dst_fd.as_fd(), &name, &entry_dst, false)?;
                stack.push((next_src_fd, next_dst_fd, entry_rel, next_depth));
            } else if ftype == libc::S_IFREG {
                if stats.files_copied >= max_files {
                    return Err(T3Error::Other(format!(
                        "file count exceeds max_files ({max_files}) at {}",
                        entry_src.display()
                    )));
                }

                let (mut src_file, src_fstat) =
                    open_regular_at(cur_src_fd.as_fd(), &name, &entry_src)?;
                if src_fstat.len() > max_file_bytes {
                    return Err(T3Error::FileTooLarge {
                        path: entry_src,
                        actual: src_fstat.len(),
                        limit: max_file_bytes,
                    });
                }

                verify_writable_leaf_at(cur_dst_fd.as_fd(), &c_name, &entry_dst)?;
                let (mut tmp_file, mut tmp_guard) =
                    create_private_temp_file_at(cur_dst_fd.as_fd(), &entry_dst)?;

                let mut copied: u64 = 0;
                loop {
                    let n = src_file.read(&mut copy_buf)?;
                    if n == 0 {
                        break;
                    }
                    copied = copied.saturating_add(n as u64);
                    if copied > max_file_bytes {
                        return Err(T3Error::FileTooLarge {
                            path: entry_src,
                            actual: copied,
                            limit: max_file_bytes,
                        });
                    }
                    tmp_file.write_all(&copy_buf[..n])?;
                }

                tmp_file.sync_all()?;
                let safe_mode = src_fstat.mode() & 0o777;
                tmp_file.set_permissions(fs::Permissions::from_mode(safe_mode))?;
                drop(tmp_file);

                verify_writable_leaf_at(cur_dst_fd.as_fd(), &c_name, &entry_dst)?;
                renameat_in_dir(cur_dst_fd.as_fd(), &tmp_guard.name, &c_name)?;
                tmp_guard.disarm();

                stats.files_copied = stats.files_copied.saturating_add(1);
                stats.bytes_copied = stats.bytes_copied.saturating_add(copied);
            } else {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsupported special file: {}", entry_src.display()),
                )));
            }
        }

        fsync_dir_best_effort(cur_dst_fd.as_fd());
    }

    Ok(stats)
}

#[cfg(not(unix))]
fn resolve_anchor_dir_non_unix(anchor: &Path) -> T3Result<PathBuf> {
    let canonical = fs::canonicalize(anchor)?;
    let meta = fs::metadata(&canonical)?;
    if !meta.is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "anchor path is not a directory: {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

#[cfg(not(unix))]
fn walk_abs_dir_no_follow_non_unix(
    abs_path: &Path,
    create_missing: bool,
) -> T3Result<SafePathGuard> {
    if abs_path.as_os_str().is_empty() {
        return Err(T3Error::InvalidProjectScope(
            "directory path must not be empty".to_owned(),
        ));
    }
    if abs_path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(T3Error::InvalidProjectScope(
            "directory path must not contain NUL bytes".to_owned(),
        ));
    }
    if !abs_path.is_absolute() {
        return Err(T3Error::InvalidProjectScope(format!(
            "directory path must be absolute: {}",
            abs_path.display()
        )));
    }

    let mut cur = PathBuf::new();
    for comp in abs_path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(T3Error::PathOutsideRoot {
                    path: abs_path.to_path_buf(),
                    root: PathBuf::from("/"),
                });
            }
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(T3Error::SymlinkEscape { path: cur });
                        }
                        if !meta.file_type().is_dir() {
                            return Err(T3Error::Io(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                format!("path segment is not a directory: {}", cur.display()),
                            )));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        if !create_missing {
                            return Err(T3Error::Io(err));
                        }
                        fs::create_dir(&cur)?;
                    }
                    Err(err) => return Err(T3Error::Io(err)),
                }
            }
        }
    }

    SafePathGuard::new(&cur)
}

#[cfg(not(unix))]
fn extract_relative_components_non_unix<'a>(
    raw_anchor: &Path,
    canonical_anchor: &Path,
    target: &'a Path,
) -> T3Result<Vec<Component<'a>>> {
    let rel = if target.is_relative() {
        target
    } else if let Ok(stripped) = target.strip_prefix(canonical_anchor) {
        stripped
    } else if let Ok(stripped) = target.strip_prefix(raw_anchor) {
        stripped
    } else {
        return Err(T3Error::PathOutsideRoot {
            path: target.to_path_buf(),
            root: canonical_anchor.to_path_buf(),
        });
    };
    Ok(rel.components().collect())
}

#[cfg(not(unix))]
fn assert_no_symlink_segments_non_unix(
    raw_anchor: &Path,
    canonical_anchor: &Path,
    target: &Path,
    allow_missing_leaf: bool,
) -> T3Result<PathBuf> {
    let components = extract_relative_components_non_unix(raw_anchor, canonical_anchor, target)?;
    let mut current = canonical_anchor.to_path_buf();
    for (idx, comp) in components.iter().enumerate() {
        let is_last = idx + 1 == components.len();
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                current.push(seg);
                match fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(T3Error::SymlinkEscape { path: current });
                        }
                        if !is_last && !meta.file_type().is_dir() {
                            return Err(T3Error::Io(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                format!("path segment is not a directory: {}", current.display()),
                            )));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        if !(allow_missing_leaf && is_last) {
                            return Err(T3Error::Io(err));
                        }
                    }
                    Err(err) => return Err(T3Error::Io(err)),
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(T3Error::PathOutsideRoot {
                    path: target.to_path_buf(),
                    root: canonical_anchor.to_path_buf(),
                });
            }
        }
    }
    Ok(current)
}

#[cfg(not(unix))]
fn open_regular_no_follow_non_unix(path: &Path) -> T3Result<(File, fs::Metadata)> {
    let lstat_meta = fs::symlink_metadata(path)?;
    if lstat_meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: path.to_path_buf(),
        });
    }
    if !lstat_meta.file_type().is_file() {
        return Err(T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a regular file: {}", path.display()),
        )));
    }
    let file = File::open(path)?;
    let fstat_meta = file.metadata()?;
    if !fstat_meta.file_type().is_file() {
        return Err(T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "opened descriptor is not a regular file: {}",
                path.display()
            ),
        )));
    }
    Ok((file, fstat_meta))
}

#[cfg(not(unix))]
struct TempFileGuardNonUnix {
    path: PathBuf,
    armed: bool,
}

#[cfg(not(unix))]
impl TempFileGuardNonUnix {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(not(unix))]
impl Drop for TempFileGuardNonUnix {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(not(unix))]
fn create_private_temp_file_non_unix(
    parent: &Path,
) -> T3Result<(File, PathBuf, TempFileGuardNonUnix)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".t3tmp.{pid}.{nanos:x}.{seq:x}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => {
                let guard = TempFileGuardNonUnix::new(tmp_path.clone());
                return Ok((file, tmp_path, guard));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(T3Error::Io(err)),
        }
    }
    Err(T3Error::Other(format!(
        "failed to allocate unique temp file in {}",
        parent.display()
    )))
}

#[cfg(not(unix))]
fn ensure_parents_no_symlinks_non_unix(
    raw_anchor: &Path,
    canonical_anchor: &Path,
    target: &Path,
) -> T3Result<PathBuf> {
    let components = extract_relative_components_non_unix(raw_anchor, canonical_anchor, target)?;
    if components.is_empty() {
        return Err(T3Error::InvalidProjectScope(format!(
            "cannot overwrite anchor directory itself: {}",
            canonical_anchor.display()
        )));
    }
    let mut current = canonical_anchor.to_path_buf();
    let last_idx = components.len().saturating_sub(1);
    for (idx, comp) in components.iter().enumerate() {
        let is_leaf = idx == last_idx;
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                current.push(seg);
                if !is_leaf {
                    match fs::symlink_metadata(&current) {
                        Ok(meta) if meta.file_type().is_symlink() => {
                            return Err(T3Error::SymlinkEscape { path: current });
                        }
                        Ok(meta) if !meta.file_type().is_dir() => {
                            return Err(T3Error::Io(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                format!("parent segment is not a directory: {}", current.display()),
                            )));
                        }
                        Ok(_) => {}
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            fs::create_dir(&current)?;
                        }
                        Err(err) => return Err(T3Error::Io(err)),
                    }
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(T3Error::PathOutsideRoot {
                    path: target.to_path_buf(),
                    root: canonical_anchor.to_path_buf(),
                });
            }
        }
    }
    Ok(current)
}

#[cfg(not(unix))]
pub fn copy_tree_safe(
    src: &Path,
    dst: &Path,
    max_files: usize,
    max_file_bytes: u64,
    max_depth: usize,
) -> T3Result<CopyTreeStats> {
    let src_root = resolve_anchor_dir_non_unix(src)?;
    if !dst.exists() {
        fs::create_dir_all(dst)?;
    }
    let dst_root = resolve_anchor_dir_non_unix(dst)?;
    if dst_root.starts_with(&src_root) {
        return Err(T3Error::InvalidProjectScope(format!(
            "copy destination {} cannot be inside source {}",
            dst_root.display(),
            src_root.display()
        )));
    }
    let mut stats = CopyTreeStats::default();
    let mut stack = vec![(src_root.clone(), dst_root.clone(), 0usize)];
    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];
    while let Some((cur_src, cur_dst, depth)) = stack.pop() {
        for entry_res in fs::read_dir(&cur_src)? {
            let entry = entry_res?;
            let name = entry.file_name();
            let entry_src = cur_src.join(&name);
            let entry_dst = cur_dst.join(&name);
            let meta = fs::symlink_metadata(&entry_src)?;
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape { path: entry_src });
            }
            if meta.file_type().is_dir() {
                let next_depth = depth.saturating_add(1);
                if next_depth > max_depth {
                    return Err(T3Error::Other(format!(
                        "directory depth {next_depth} exceeds max_depth {max_depth}"
                    )));
                }
                if !entry_dst.exists() {
                    fs::create_dir(&entry_dst)?;
                    stats.dirs_created = stats.dirs_created.saturating_add(1);
                }
                stack.push((entry_src, entry_dst, next_depth));
            } else if meta.file_type().is_file() {
                if stats.files_copied >= max_files {
                    return Err(T3Error::Other(format!(
                        "file count exceeds max_files ({max_files})"
                    )));
                }
                let (mut src_file, src_meta) = open_regular_no_follow_non_unix(&entry_src)?;
                if src_meta.len() > max_file_bytes {
                    return Err(T3Error::FileTooLarge {
                        path: entry_src,
                        actual: src_meta.len(),
                        limit: max_file_bytes,
                    });
                }
                let (mut tmp_file, tmp_path, mut tmp_guard) =
                    create_private_temp_file_non_unix(&cur_dst)?;
                let mut copied: u64 = 0;
                loop {
                    let n = src_file.read(&mut copy_buf)?;
                    if n == 0 {
                        break;
                    }
                    copied = copied.saturating_add(n as u64);
                    if copied > max_file_bytes {
                        return Err(T3Error::FileTooLarge {
                            path: entry_src,
                            actual: copied,
                            limit: max_file_bytes,
                        });
                    }
                    tmp_file.write_all(&copy_buf[..n])?;
                }
                tmp_file.sync_all()?;
                drop(tmp_file);
                fs::rename(&tmp_path, &entry_dst)?;
                tmp_guard.disarm();
                stats.files_copied = stats.files_copied.saturating_add(1);
                stats.bytes_copied = stats.bytes_copied.saturating_add(copied);
            }
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3-core-fs-{label}-{}-{n}", std::process::id()));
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

    #[test]
    fn guard_rejects_missing_or_file_anchor() {
        let dir = TestDir::new("anchor");
        let missing = dir.0.join("does-not-exist");
        assert!(SafePathGuard::new(&missing).is_err());

        let file = dir.0.join("plain.txt");
        fs::write(&file, b"hello").unwrap();
        assert!(matches!(
            SafePathGuard::new(&file),
            Err(T3Error::InvalidProjectScope(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn blocks_symlink_segment_and_leaf_escape() {
        use std::os::unix::fs::symlink;

        let root = TestDir::new("symlink");
        let outside = TestDir::new("outside");
        let secret = outside.0.join("secret.txt");
        fs::write(&secret, b"top-secret").unwrap();

        let link_file = root.0.join("escape-file");
        symlink(&secret, &link_file).unwrap();

        let link_dir = root.0.join("escape-dir");
        symlink(&outside.0, &link_dir).unwrap();

        let guard = SafePathGuard::new(&root.0).unwrap();

        assert!(matches!(
            guard.assert_no_symlink_segments("escape-file", false),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            guard.assert_no_symlink_segments("escape-file", true),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            guard.assert_no_symlink_segments("escape-dir/secret.txt", false),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            guard.read_regular_limited("escape-file", 1024),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            guard.write_atomic_private("escape-dir/pwn.txt", b"x", 0o600),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            guard.write_atomic_private("escape-file", b"x", 0o600),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            guard.remove_file_safe("escape-file"),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            guard.assert_no_symlink_segments("../outside/secret.txt", false),
            Err(T3Error::PathOutsideRoot { .. })
        ));
        assert!(matches!(
            guard.open_parent_dirfd(Path::new("sub/../secret.txt"), false),
            Err(T3Error::PathOutsideRoot { .. })
        ));
        assert!(matches!(
            guard.open_parent_dirfd(Path::new("/etc/passwd"), false),
            Err(T3Error::PathOutsideRoot { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn dirfd_anchor_survives_ancestor_directory_swap_toctou() {
        let base = TestDir::new("dirfd-swap");
        let real_anchor = base.0.join("real");
        let decoy_anchor = base.0.join("decoy");
        let moved_real = base.0.join("real-relocated");
        fs::create_dir(&real_anchor).unwrap();
        fs::create_dir(&decoy_anchor).unwrap();

        let guard = SafePathGuard::new(&real_anchor).unwrap();
        assert_ne!(guard.ino(), 0);

        // Swap the directory at the path level with an attacker-controlled decoy.
        fs::rename(&real_anchor, &moved_real).unwrap();
        fs::rename(&decoy_anchor, &real_anchor).unwrap();

        // Writes, reads, verified dir opens, and removals MUST stay pinned to the original inode.
        guard
            .atomic_write_0600("sub/pinned.txt", b"original-inode-only")
            .unwrap();
        assert_eq!(
            fs::read(moved_real.join("sub/pinned.txt")).unwrap(),
            b"original-inode-only"
        );
        assert!(!real_anchor.join("sub/pinned.txt").exists());

        let bytes = guard.read_regular_limited("sub/pinned.txt", 1024).unwrap();
        assert_eq!(bytes, b"original-inode-only");

        let (_sub_fd, sub_dev, sub_ino) = guard.open_verified_dir(Path::new("sub"), false).unwrap();
        let moved_sub_meta = fs::symlink_metadata(moved_real.join("sub")).unwrap();
        assert_eq!(sub_dev, moved_sub_meta.dev());
        assert_eq!(sub_ino, moved_sub_meta.ino());

        guard.remove_file_safe("sub/pinned.txt").unwrap();
        assert!(!moved_real.join("sub/pinned.txt").exists());
    }

    #[test]
    fn read_regular_limited_enforces_size_limit() {
        let root = TestDir::new("read-limit");
        let guard = SafePathGuard::new(&root.0).unwrap();
        guard
            .write_atomic_private("data/payload.bin", b"0123456789", 0o600)
            .unwrap();

        let ok = guard.read_regular_limited("data/payload.bin", 10).unwrap();
        assert_eq!(ok, b"0123456789");

        let too_big = guard.read_regular_limited("data/payload.bin", 9);
        assert!(matches!(
            too_big,
            Err(T3Error::FileTooLarge {
                actual: 10,
                limit: 9,
                ..
            })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_private_enforces_0600_mode_and_leaves_no_temp_files() {
        let root = TestDir::new("atomic-mode");
        let guard = SafePathGuard::new(&root.0).unwrap();

        guard
            .write_atomic_private("nested/dir/secret.json", br#"{"ok":true}"#, 0o600)
            .unwrap();

        let target = guard.anchor().join("nested/dir/secret.json");
        let meta = fs::symlink_metadata(&target).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert_eq!(fs::read(&target).unwrap(), br#"{"ok":true}"#);

        let entries: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["secret.json"]);
    }

    #[test]
    fn copy_tree_safe_enforces_depth_and_file_limits() {
        let src = TestDir::new("copy-src");
        let dst_ok = TestDir::new("copy-dst-ok");
        let dst_deep = TestDir::new("copy-dst-deep");
        let dst_many = TestDir::new("copy-dst-many");

        // Create depth 3: src/a/b/c/file.txt
        let deep_dir = src.0.join("a/b/c");
        fs::create_dir_all(&deep_dir).unwrap();
        fs::write(src.0.join("root.txt"), b"root").unwrap();
        fs::write(deep_dir.join("leaf.txt"), b"leaf").unwrap();

        let stats = copy_tree_safe(&src.0, &dst_ok.0, 10, 1024, 3).unwrap();
        assert_eq!(stats.files_copied, 2);
        assert_eq!(stats.bytes_copied, 8);
        assert_eq!(stats.dirs_created, 3);
        assert_eq!(fs::read(dst_ok.0.join("a/b/c/leaf.txt")).unwrap(), b"leaf");

        // Depth 2 must reject a/b/c (depth 3)
        let err_depth = copy_tree_safe(&src.0, &dst_deep.0, 10, 1024, 2);
        assert!(err_depth.is_err());

        // Max files = 1 must reject 2 files
        let err_files = copy_tree_safe(&src.0, &dst_many.0, 1, 1024, 5);
        assert!(err_files.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn copy_tree_safe_rejects_symlinks_inside_tree() {
        use std::os::unix::fs::symlink;

        let src = TestDir::new("copy-sym-src");
        let dst = TestDir::new("copy-sym-dst");
        let outside = TestDir::new("copy-sym-out");
        fs::write(outside.0.join("x.txt"), b"x").unwrap();
        symlink(outside.0.join("x.txt"), src.0.join("bad-link")).unwrap();

        let err = copy_tree_safe(&src.0, &dst.0, 10, 1024, 3);
        assert!(matches!(err, Err(T3Error::SymlinkEscape { .. })));
    }

    #[cfg(unix)]
    #[test]
    fn read_regular_limited_rejects_fifo_without_blocking() {
        let root = TestDir::new("fifo");
        let fifo_path = root.0.join("trap.fifo");
        let c_path = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated path string and `0o600` is a valid mode.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0);

        let guard = SafePathGuard::new(&root.0).unwrap();
        let err = guard.read_regular_limited("trap.fifo", 1024);
        assert!(matches!(err, Err(T3Error::Io(_))));
    }

    #[cfg(unix)]
    #[test]
    fn open_or_create_dir_no_follow_creates_0700_pins_dirfd_and_rejects_symlinks() -> T3Result<()> {
        use std::os::unix::fs::symlink;

        let root = TestDir::new("open-or-create");
        let canonical_root = fs::canonicalize(&root.0)?;

        // 1. Creates nested missing directories with 0700 mode and pins dirfd + (dev, ino).
        let nested = canonical_root.join("level1/level2/target");
        let guard = SafePathGuard::open_or_create_dir_no_follow(&nested)?;
        assert_eq!(guard.anchor(), nested.as_path());
        let meta = fs::symlink_metadata(&nested)?;
        assert!(meta.file_type().is_dir());
        assert_eq!(meta.mode() & 0o777, 0o700);
        assert_eq!(guard.dev(), meta.dev());
        assert_eq!(guard.ino(), meta.ino());

        // 2. Survives subsequent directory swap TOCTOU (dirfd remains pinned to original inode).
        let decoy = canonical_root.join("decoy");
        let relocated = canonical_root.join("relocated");
        fs::create_dir(&decoy)?;
        fs::rename(&nested, &relocated)?;
        fs::rename(&decoy, &nested)?;
        guard.atomic_write_0600("pinned.txt", b"safe")?;
        assert_eq!(fs::read(relocated.join("pinned.txt"))?, b"safe");
        assert!(!nested.join("pinned.txt").exists());

        // 3. Rejects leaf symlink and intermediate symlink with SymlinkEscape.
        let real_dir = canonical_root.join("real-dir");
        fs::create_dir(&real_dir)?;
        let sym_dir = canonical_root.join("sym-dir");
        symlink(&real_dir, &sym_dir)?;
        assert!(matches!(
            SafePathGuard::open_or_create_dir_no_follow(&sym_dir),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(matches!(
            SafePathGuard::open_or_create_dir_no_follow(&sym_dir.join("child/grandchild")),
            Err(T3Error::SymlinkEscape { .. })
        ));
        assert!(!real_dir.join("child").exists());

        // 4. Rejects non-directory segment, relative path, and `..` traversal.
        let regular_file = canonical_root.join("plain-file");
        fs::write(&regular_file, b"x")?;
        assert!(SafePathGuard::open_or_create_dir_no_follow(&regular_file).is_err());
        assert!(SafePathGuard::open_or_create_dir_no_follow(&regular_file.join("sub")).is_err());
        assert!(SafePathGuard::open_or_create_dir_no_follow(Path::new("relative/dir")).is_err());
        assert!(matches!(
            SafePathGuard::open_or_create_dir_no_follow(&canonical_root.join("a/../b")),
            Err(T3Error::PathOutsideRoot { .. })
        ));

        // 5. `open_existing_dir_no_follow` does not create missing dirs and rejects symlinks.
        let missing_dir = canonical_root.join("must-not-create");
        assert!(SafePathGuard::open_existing_dir_no_follow(&missing_dir).is_err());
        assert!(!missing_dir.exists());
        assert!(matches!(
            SafePathGuard::open_existing_dir_no_follow(&sym_dir),
            Err(T3Error::SymlinkEscape { .. })
        ));

        // 6. On macOS, `/tmp/...` and `/var/...` aliases map to `/private/...` while user symlinks inside are still blocked.
        #[cfg(target_os = "macos")]
        {
            if let Ok(rel_var) = canonical_root.strip_prefix("/private/var") {
                let var_alias_target = Path::new("/var").join(rel_var).join("via-var-alias/nested");
                let var_guard = SafePathGuard::open_or_create_dir_no_follow(&var_alias_target)?;
                assert!(var_guard.anchor().starts_with("/private/var/"));
                assert!(var_guard.anchor().ends_with("via-var-alias/nested"));
            }

            let tmp_alias_base =
                PathBuf::from(format!("/tmp/t3-core-macos-alias-{}", std::process::id()));
            let _ = fs::remove_dir_all(&tmp_alias_base);
            let tmp_alias_target = tmp_alias_base.join("nested/out");
            let alias_guard = SafePathGuard::open_or_create_dir_no_follow(&tmp_alias_target)?;
            assert!(alias_guard.anchor().starts_with("/private/tmp/"));
            assert!(alias_guard.anchor().ends_with("nested/out"));

            let user_sym = tmp_alias_base.join("user-link");
            symlink(&real_dir, &user_sym)?;
            let sym_res = SafePathGuard::open_or_create_dir_no_follow(&user_sym.join("sub"));
            let _ = fs::remove_dir_all(&tmp_alias_base);
            assert!(matches!(sym_res, Err(T3Error::SymlinkEscape { .. })));
        }

        Ok(())
    }
}
