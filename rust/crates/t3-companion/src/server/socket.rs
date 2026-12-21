//! Private companiond socket creation and kernel peer credentials.
use super::{Error, Result, lock};
use std::{
    ffi::{CStr, CString},
    fs, io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::{
            ffi::OsStrExt,
            fs::MetadataExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::Path,
    sync::Mutex,
};
use t3_core::SafePathGuard;

/// Conservative `sockaddr_un.sun_path` byte limit (macOS is 104 bytes including NUL).
pub const MAX_UNIX_SOCK_PATH_BYTES: usize = 103;

pub(super) fn current_euid() -> libc::uid_t {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// Check before creating the CLI lock file as well as before touching a socket.
pub fn socket_dir(path: &Path) -> Result<SafePathGuard> {
    let parent = path.parent().ok_or(Error::Invalid)?;
    let guard = SafePathGuard::open_existing_dir_no_follow(parent)?;
    let meta = fs::symlink_metadata(parent)?;
    if !meta.is_dir()
        || meta.uid() != current_euid()
        || meta.mode() & 0o022 != 0
        || (meta.dev(), meta.ino()) != (guard.dev(), guard.ino())
    {
        return Err(Error::Unavailable);
    }
    Ok(guard)
}

static UMASK_LOCK: Mutex<()> = Mutex::new(());
struct RestoreMask(libc::mode_t);
impl Drop for RestoreMask {
    fn drop(&mut self) {
        // SAFETY: restore the mask saved under UMASK_LOCK before releasing it.
        unsafe {
            libc::umask(self.0);
        }
    }
}
fn bind_private(path: &Path) -> Result<UnixListener> {
    let _guard = lock(&UMASK_LOCK)?;
    // SAFETY: umask has no pointer arguments. The lock serializes companion
    // binds and the guard restores the process mask on all exit paths.
    let _mask = RestoreMask(unsafe { libc::umask(0o077) });
    Ok(UnixListener::bind(path)?)
}

fn socket_stat(dir: BorrowedFd<'_>, leaf: &CStr) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: dir is live, leaf is a NUL-terminated filename, and stat is writable.
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            leaf.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded and initialized stat.
    let stat = unsafe { stat.assume_init() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFSOCK || stat.st_uid != current_euid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(stat)
}

pub fn bind(path: &Path) -> Result<UnixListener> {
    let raw_len = path.as_os_str().as_bytes().len();
    if raw_len > MAX_UNIX_SOCK_PATH_BYTES {
        return Err(Error::SocketPathTooLong {
            actual: raw_len,
            max: MAX_UNIX_SOCK_PATH_BYTES,
        });
    }
    let guard = socket_dir(path)?;
    let leaf = path.file_name().ok_or(Error::Invalid)?;
    let (dir, name) = guard.open_parent_dirfd(Path::new(leaf), false)?;
    let name = CString::new(name.as_bytes()).map_err(|_| Error::Invalid)?;
    let path = guard.anchor().join(leaf);
    let canonical_len = path.as_os_str().as_bytes().len();
    if canonical_len > MAX_UNIX_SOCK_PATH_BYTES {
        return Err(Error::SocketPathTooLong {
            actual: canonical_len,
            max: MAX_UNIX_SOCK_PATH_BYTES,
        });
    }
    match socket_stat(dir.as_fd(), &name) {
        Ok(stale) => {
            if !matches!(UnixStream::connect(&path),Err(e) if e.kind()==io::ErrorKind::ConnectionRefused)
            {
                return Err(Error::Unavailable);
            }
            let current = socket_stat(dir.as_fd(), &name)?;
            if (current.st_dev, current.st_ino) != (stale.st_dev, stale.st_ino) {
                return Err(Error::Unavailable);
            }
            // SAFETY: dir is pinned and name is a checked, NUL-terminated socket leaf.
            if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let listener = bind_private(&path)?;
    let before = socket_stat(dir.as_fd(), &name)?;
    if before.st_mode & 0o077 != 0 {
        return Err(Error::Unavailable);
    }
    #[cfg(target_os = "macos")]
    let flags = libc::AT_SYMLINK_NOFOLLOW;
    #[cfg(not(target_os = "macos"))]
    let flags = 0;
    // SAFETY: dir is pinned and name is the verified socket leaf in this private directory.
    if unsafe { libc::fchmodat(dir.as_raw_fd(), name.as_ptr(), 0o600, flags) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let after = socket_stat(dir.as_fd(), &name)?;
    if after.st_mode & 0o7777 != 0o600
        || (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino)
    {
        return Err(Error::Unavailable);
    }
    listener.set_nonblocking(true)?;
    Ok(listener)
}

pub(super) fn admit_peer(stream: UnixStream, expected_uid: libc::uid_t) -> Result<UnixStream> {
    if read_peer_euid(&stream)? != expected_uid {
        return Err(Error::Unavailable);
    }
    Ok(stream)
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn read_peer_euid(stream: &UnixStream) -> io::Result<u32> {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `stream` is a live connected Unix domain socket fd, and `euid`/`egid`
    // point to valid writable stack locations.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(euid)
}

#[cfg(target_os = "linux")]
fn read_peer_euid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = std::mem::MaybeUninit::<libc::ucred>::zeroed();
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `stream` is a live connected Unix domain socket fd, `cred` points to writable
    // `libc::ucred` storage, and `len` is initialized to its byte size.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            cred.as_mut_ptr().cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if (len as usize) < std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short SO_PEERCRED payload",
        ));
    }
    // SAFETY: `getsockopt(SO_PEERCRED)` succeeded and filled `cred`.
    let cred = unsafe { cred.assume_init() };
    Ok(cred.uid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::fs::PermissionsExt,
    };
    #[test]
    fn peer_credentials_checked_before_reading() -> Result<()> {
        let uid = current_euid();
        let (mut client, server) = UnixStream::pair()?;
        let mut witness = server.try_clone()?;
        client.write_all(b"x")?;
        assert!(admit_peer(server, uid.wrapping_add(1)).is_err());
        witness.set_nonblocking(true)?;
        let mut byte = [0];
        witness.read_exact(&mut byte)?;
        assert_eq!(byte, *b"x");
        drop(witness);
        assert_eq!(client.read(&mut byte)?, 0);
        let (_client, server) = UnixStream::pair()?;
        admit_peer(server, uid)?;
        Ok(())
    }
    #[test]
    fn private_at_bind_before_chmod() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("companion-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("s");
        let _listener = bind_private(&path)?;
        let mode = path.symlink_metadata()?.permissions().mode();
        fs::remove_dir_all(dir)?;
        assert_eq!(mode & 0o077, 0);
        Ok(())
    }
    #[test]
    fn bind_enforces_103_byte_sun_path_limit() -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let short_dir = std::env::temp_dir().join(format!("c103-{}", std::process::id()));
        let _ = fs::remove_dir_all(&short_dir);
        fs::DirBuilder::new().mode(0o700).create(&short_dir)?;
        let short_sock = short_dir.join("s.sock");
        assert!(short_sock.as_os_str().as_bytes().len() <= MAX_UNIX_SOCK_PATH_BYTES);
        let listener = bind(&short_sock)?;
        drop(listener);
        let _ = fs::remove_dir_all(&short_dir);

        let overlong = Path::new("/tmp").join(format!("{}.sock", "x".repeat(105)));
        let actual_len = overlong.as_os_str().as_bytes().len();
        assert!(actual_len > MAX_UNIX_SOCK_PATH_BYTES);
        let err = match bind(&overlong) {
            Ok(_) => return Err(Error::Invalid),
            Err(e) => e,
        };
        assert!(matches!(
            err,
            Error::SocketPathTooLong {
                actual,
                max: MAX_UNIX_SOCK_PATH_BYTES
            } if actual == actual_len
        ));
        let msg = err.to_string();
        assert!(msg.contains(&actual_len.to_string()) && msg.contains("103"));
        Ok(())
    }
}
