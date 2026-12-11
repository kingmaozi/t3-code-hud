//! Unix `dirfd`-anchored low-level filesystem primitives for [`super::SafePathGuard`].

use super::{MAX_TEMP_ATTEMPTS, SafePathGuard, TEMP_SEQ};
use crate::error::{T3Error, T3Result};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn parse_strict_relative_segments<'a>(
    rel: &'a Path,
    anchor: &Path,
) -> T3Result<Vec<&'a OsStr>> {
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

fn c_path(path: &Path) -> T3Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains interior NUL byte",
        ))
    })
}

pub(super) fn c_segment(seg: &OsStr) -> T3Result<CString> {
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

pub(super) fn walk_abs_dir_no_follow(
    abs_path: &Path,
    create_missing: bool,
) -> T3Result<SafePathGuard> {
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

pub(super) fn open_anchor_dirfd(canonical: &Path) -> T3Result<OwnedFd> {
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

pub(super) fn fstat_dir_dev_ino(fd: BorrowedFd<'_>, display_path: &Path) -> T3Result<(u64, u64)> {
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

pub(super) fn fstatat_nofollow(parent: BorrowedFd<'_>, c_name: &CStr) -> io::Result<libc::stat> {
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

enum OpenDirAtErr {
    NotFound(io::Error),
    Fatal(T3Error),
}

pub(super) fn open_child_dir_nofollow(
    parent: BorrowedFd<'_>,
    name: &OsStr,
    display_path: &Path,
    create: bool,
) -> T3Result<OwnedFd> {
    open_child_dir_nofollow_track_created(parent, name, display_path, create).map(|(fd, _)| fd)
}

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

pub(super) fn open_regular_at(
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

pub(super) fn verify_writable_leaf_at(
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

pub(super) struct DirFdTempGuard<'a> {
    parent: BorrowedFd<'a>,
    pub(super) name: CString,
    armed: bool,
}

impl<'a> DirFdTempGuard<'a> {
    fn new(parent: BorrowedFd<'a>, name: CString) -> Self {
        Self {
            parent,
            name,
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DirFdTempGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `self.parent` is a valid open directory fd for `'a`, and
            // `self.name` is a valid NUL-terminated single-segment temp filename.
            let _ = unsafe { libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), 0) };
        }
    }
}

pub(super) fn create_private_temp_file_at<'a>(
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

pub(super) fn renameat_in_dir(parent: BorrowedFd<'_>, from: &CStr, to: &CStr) -> T3Result<()> {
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

pub(super) fn unlinkat_in_dir(parent: BorrowedFd<'_>, name: &CStr) -> T3Result<()> {
    // SAFETY: `parent` is a valid open directory fd and `name` is a valid NUL-terminated filename.
    let rc = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) };
    if rc != 0 {
        return Err(T3Error::Io(io::Error::last_os_error()));
    }
    Ok(())
}

pub(super) fn fsync_dir_best_effort(dir: BorrowedFd<'_>) {
    // SAFETY: `dir` is a valid open directory descriptor.
    let _ = unsafe { libc::fsync(dir.as_raw_fd()) };
}

pub(super) struct DirStream(NonNull<libc::DIR>);

impl DirStream {
    pub(super) fn open_from_dirfd(dir: BorrowedFd<'_>) -> T3Result<Self> {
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

    pub(super) fn read_names(&mut self) -> T3Result<Vec<OsString>> {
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

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an open `DIR*` owned exclusively by `self`.
        let _ = unsafe { libc::closedir(self.0.as_ptr()) };
    }
}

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
