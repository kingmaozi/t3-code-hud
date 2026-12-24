//! Single-instance Unix Domain Socket (`0600`) RPC server and client for `t3-daemon`.
//!
//! Security and resilience guarantees:
//! - Verifies the parent directory is non-symlink, owned by `geteuid()`, and has no
//!   group/other write bits (`mode & 0o022 == 0`, creating missing directories as `0o700`).
//! - Anchors socket directory with [`SafePathGuard`] and enforces single-instance
//!   ownership via non-blocking [`FlockGuard`].
//! - Safely removes stale (`S_IFSOCK`, unconnectable) sockets via dirfd-anchored `unlinkat`,
//!   while refusing symlinks, regular files, directories, and live listeners.
//! - Binds under a serialized `umask(0o077)`, applies dirfd-anchored `fchmodat(..., 0o600)`,
//!   and pins `(dev, ino)` ownership via `fstatat(AT_SYMLINK_NOFOLLOW)`.
//! - Verifies every accepted peer's effective UID (`getpeereid` on macOS/BSD, `SO_PEERCRED`
//!   on Linux) against `geteuid()` BEFORE reading or dispatching any RPC.
//! - Coordinates graceful in-flight worker draining via [`Condvar`] before unlinking the
//!   socket and releasing the instance flock.

use crate::router::HubRouter;
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result};

#[cfg(unix)]
use std::ffi::CString;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

/// Maximum concurrent Unix Domain Socket client handlers.
pub const MAX_UDS_WORKERS: usize = 16;
/// Maximum newline-delimited JSON request line length (`4 MiB`).
pub const MAX_UDS_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Per-read timeout for UDS client connections.
pub const UDS_READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Per-write timeout for UDS responses.
pub const UDS_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Default graceful shutdown drain ceiling for in-flight UDS workers (`1500ms`).
pub const UDS_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Short read-slice interval so idle UDS clients notice shutdown promptly.
#[cfg(unix)]
const UDS_READ_POLL_SLICE: Duration = Duration::from_millis(100);
/// Conservative `sockaddr_un.sun_path` byte limit (macOS is 104 bytes including NUL).
#[cfg(unix)]
const MAX_UNIX_SOCK_PATH_BYTES: usize = 103;

/// Serializes process-wide `umask(0o077)` adjustments while creating private Unix sockets.
#[cfg(unix)]
static UMASK_LOCK: Mutex<()> = Mutex::new(());

/// Condition-variable-backed tracker for bounded worker concurrency and graceful drain.
struct UdsDrainTracker {
    active: Mutex<usize>,
    drained: Condvar,
}

impl UdsDrainTracker {
    fn new() -> Self {
        Self {
            active: Mutex::new(0),
            drained: Condvar::new(),
        }
    }

    #[cfg(unix)]
    fn try_acquire(self: &Arc<Self>, limit: usize) -> Option<UdsWorkerPermit> {
        let mut count = self.active.lock().ok()?;
        if *count >= limit {
            return None;
        }
        *count += 1;
        Some(UdsWorkerPermit {
            tracker: Arc::clone(self),
        })
    }

    fn wait_drained(&self, deadline: Instant) {
        let Ok(mut count) = self.active.lock() else {
            return;
        };
        while *count > 0 {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            match self.drained.wait_timeout(count, remaining) {
                Ok((guard, _)) => count = guard,
                Err(_) => break,
            }
        }
    }
}

#[cfg(unix)]
struct UdsWorkerPermit {
    tracker: Arc<UdsDrainTracker>,
}

#[cfg(unix)]
impl Drop for UdsWorkerPermit {
    fn drop(&mut self) {
        if let Ok(mut count) = self.tracker.active.lock() {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.tracker.drained.notify_all();
            }
        }
    }
}

/// Running Unix Domain Socket server handle with RAII single-instance lock ownership.
pub struct UdsServerHandle {
    socket_path: PathBuf,
    sock_leaf: String,
    dir_guard: SafePathGuard,
    bound_dev_ino: (u64, u64),
    shutdown: Arc<AtomicBool>,
    drain: Arc<UdsDrainTracker>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
    accept_stopped: AtomicBool,
    cleaned_up: AtomicBool,
    /// Kept alive until after socket cleanup so no competing daemon races during shutdown.
    _instance_lock: Mutex<Option<FlockGuard>>,
}

impl UdsServerHandle {
    /// Binds a `0600` single-instance Unix Domain Socket at `socket_path` and starts serving RPCs.
    #[cfg(unix)]
    pub fn start(
        socket_path: impl AsRef<Path>,
        router: Arc<HubRouter>,
        shutdown: Arc<AtomicBool>,
    ) -> T3Result<Self> {
        let raw_path = socket_path.as_ref();
        let parent = raw_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                T3Error::InvalidProjectScope(format!(
                    "socket path must have a parent directory: {}",
                    raw_path.display()
                ))
            })?;
        let leaf = raw_path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\0'))
            .ok_or_else(|| {
                T3Error::InvalidProjectScope(format!(
                    "invalid socket filename: {}",
                    raw_path.display()
                ))
            })?
            .to_owned();

        // 1. Validate parent directory is non-symlink, owned by geteuid(), and not group/other writable.
        ensure_private_socket_dir(parent)?;
        let dir_guard = SafePathGuard::new(parent)?;
        verify_anchored_socket_dir(&dir_guard)?;
        let canonical_socket_path = dir_guard.anchor().join(&leaf);

        if canonical_socket_path.as_os_str().as_bytes().len() > MAX_UNIX_SOCK_PATH_BYTES {
            return Err(T3Error::Protocol(format!(
                "Unix socket path exceeds {} bytes ({} bytes): {}",
                MAX_UNIX_SOCK_PATH_BYTES,
                canonical_socket_path.as_os_str().as_bytes().len(),
                canonical_socket_path.display()
            )));
        }

        // 2. Acquire single-instance exclusive kernel flock before touching the socket.
        let lock_leaf = format!("{leaf}.lock");
        let instance_lock =
            FlockGuard::try_lock_exclusive_in_guard(&dir_guard, Path::new(&lock_leaf)).map_err(
                |err| match err {
                    T3Error::LockBusy { .. } => T3Error::LockBusy {
                        path: canonical_socket_path.clone(),
                    },
                    other => other,
                },
            )?;

        // 3. Verify no symlink escape and clean up any stale (dead) socket safely.
        let _ = dir_guard.assert_no_symlink_segments(Path::new(&leaf), true)?;
        prepare_socket_slot(&dir_guard, &leaf, &canonical_socket_path)?;

        // 4. Bind under restrictive umask(0o077), enforce 0o600 via dirfd-anchored fchmodat,
        //    and pin (dev, ino) inside the anchored SafePathGuard.
        let listener = bind_private_unix_listener(&canonical_socket_path)?;
        let bound_dev_ino = match lock_and_pin_socket(&dir_guard, &leaf) {
            Ok(dev_ino) => dev_ino,
            Err(err) => {
                drop(listener);
                let _ = unlink_socket_any_sock(&dir_guard, &leaf);
                return Err(err);
            }
        };

        let drain = Arc::new(UdsDrainTracker::new());
        let accept_shutdown = Arc::clone(&shutdown);
        let accept_drain = Arc::clone(&drain);
        let accept_thread = thread::Builder::new()
            .name("t3-daemon-uds-accept".to_owned())
            .spawn(move || {
                run_uds_accept_loop(listener, router, accept_shutdown, accept_drain);
            })
            .map_err(|err| T3Error::Other(format!("failed to spawn UDS accept thread: {err}")))?;

        Ok(Self {
            socket_path: canonical_socket_path,
            sock_leaf: leaf,
            dir_guard,
            bound_dev_ino,
            shutdown,
            drain,
            accept_thread: Mutex::new(Some(accept_thread)),
            accept_stopped: AtomicBool::new(false),
            cleaned_up: AtomicBool::new(false),
            _instance_lock: Mutex::new(Some(instance_lock)),
        })
    }

    /// Non-Unix compile guard.
    #[cfg(not(unix))]
    pub fn start(
        _socket_path: impl AsRef<Path>,
        _router: Arc<HubRouter>,
        _shutdown: Arc<AtomicBool>,
    ) -> T3Result<Self> {
        Err(T3Error::Other(
            "Unix Domain Socket server is only supported on Unix platforms".to_owned(),
        ))
    }

    /// Returns the canonical path to the bound Unix Domain Socket.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Signals shutdown, unblocks `UnixListener::accept()`, and joins the accept thread.
    pub fn signal_and_join_accept(&self) {
        if self.accept_stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shutdown.store(true, Ordering::Release);
        #[cfg(unix)]
        {
            // Connect once to unblock blocking `UnixListener::accept()`.
            let _ = UnixStream::connect(&self.socket_path);
        }
        if let Ok(mut guard) = self.accept_thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }

    /// Waits on the drain [`Condvar`] until all in-flight UDS workers finish or `deadline` elapses.
    pub fn wait_drained(&self, deadline: Instant) {
        self.drain.wait_drained(deadline);
    }

    /// Removes the socket only if `(dev, ino)` still matches our bound socket, then releases the flock.
    pub fn cleanup_socket_and_lock(&self) {
        if self.cleaned_up.swap(true, Ordering::AcqRel) {
            return;
        }
        #[cfg(unix)]
        {
            let _ = unlink_socket_if_owned(&self.dir_guard, &self.sock_leaf, self.bound_dev_ino);
        }
        if let Ok(mut lock_guard) = self._instance_lock.lock() {
            let _ = lock_guard.take();
        }
    }

    /// Signals shutdown, wakes the accept loop, drains active workers up to `1500ms`,
    /// removes the owned socket, and releases the single-instance flock.
    pub fn shutdown(&self) {
        self.signal_and_join_accept();
        self.wait_drained(Instant::now() + UDS_SHUTDOWN_DRAIN_TIMEOUT);
        self.cleanup_socket_and_lock();
    }
}

impl Drop for UdsServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Sends a single newline-delimited JSON RPC call over a Unix Domain Socket and returns `result`.
#[cfg(unix)]
pub fn uds_call(
    socket_path: impl AsRef<Path>,
    action: &str,
    payload: Value,
    timeout: Duration,
) -> T3Result<Value> {
    let mut stream = UnixStream::connect(socket_path.as_ref())?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let req = json!({
        "id": 1,
        "action": action,
        "payload": payload,
    });
    let mut encoded = serde_json::to_vec(&req)
        .map_err(|err| T3Error::Protocol(format!("failed to encode UDS request: {err}")))?;
    encoded.push(b'\n');
    stream.write_all(&encoded)?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line_buf = Vec::new();
    let n = read_line_limited(&mut reader, &mut line_buf, MAX_UDS_LINE_BYTES)
        .map_err(T3Error::Protocol)?;
    if n == 0 {
        return Err(T3Error::Protocol(
            "UDS server closed connection before responding".to_owned(),
        ));
    }
    let resp: Value = serde_json::from_slice(&line_buf)
        .map_err(|err| T3Error::Protocol(format!("invalid UDS JSON response: {err}")))?;
    if let Some(result) = resp.get("result") {
        Ok(result.clone())
    } else {
        Ok(resp)
    }
}

/// Non-Unix compile guard for [`uds_call`].
#[cfg(not(unix))]
pub fn uds_call(
    _socket_path: impl AsRef<Path>,
    _action: &str,
    _payload: Value,
    _timeout: Duration,
) -> T3Result<Value> {
    Err(T3Error::Other(
        "UDS client is only supported on Unix platforms".to_owned(),
    ))
}

#[cfg(unix)]
fn current_euid() -> u32 {
    // SAFETY: `geteuid()` has no preconditions and always succeeds.
    unsafe { libc::geteuid() }
}

/// Returns `true` iff `peer_euid` matches `expected_euid`.
#[cfg(unix)]
#[must_use]
fn peer_uid_matches(peer_euid: u32, expected_euid: u32) -> bool {
    peer_euid == expected_euid
}

/// Queries the kernel-verified effective UID of the connected Unix Domain Socket peer
/// and verifies it equals `libc::geteuid()`.
#[cfg(unix)]
fn verify_peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let expected_euid = current_euid();
    let peer_euid = read_peer_euid(stream)?;
    if !peer_uid_matches(peer_euid, expected_euid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("UDS peer UID {peer_euid} does not match daemon euid {expected_euid}"),
        ));
    }
    Ok(peer_euid)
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

#[cfg(unix)]
fn reject_overload(stream: &mut UnixStream) -> io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_millis(100)))?;
    write_jsonl(
        stream,
        &json!({
            "id": Value::Null,
            "result": { "ok": false, "code": "SERVER_BUSY", "error": "too many concurrent UDS clients" }
        }),
    )
}

#[cfg(unix)]
fn run_uds_accept_loop(
    listener: UnixListener,
    router: Arc<HubRouter>,
    shutdown: Arc<AtomicBool>,
    drain: Arc<UdsDrainTracker>,
) {
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let mut stream = match incoming {
            Ok(s) => s,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        // Mandatory kernel peer UID check BEFORE consuming a worker slot or reading any byte.
        if verify_peer_uid(&stream).is_err() {
            drop(stream);
            continue;
        }

        let Some(permit) = drain.try_acquire(MAX_UDS_WORKERS) else {
            let _ = reject_overload(&mut stream);
            continue;
        };

        let worker_router = Arc::clone(&router);
        let worker_shutdown = Arc::clone(&shutdown);
        let spawned = thread::Builder::new()
            .name("t3-daemon-uds-worker".to_owned())
            .spawn(move || {
                let _permit = permit;
                handle_uds_client(stream, &worker_router, &worker_shutdown);
            });
        if spawned.is_err() {
            // Permit drops automatically and notifies drain tracker.
        }
    }
}

#[cfg(unix)]
fn handle_uds_client(stream: UnixStream, router: &HubRouter, shutdown: &AtomicBool) {
    // Re-check peer UID inside worker as defense-in-depth before reading any request.
    if verify_peer_uid(&stream).is_err() {
        return;
    }

    let _ = stream.set_read_timeout(Some(UDS_READ_POLL_SLICE));
    let _ = stream.set_write_timeout(Some(UDS_WRITE_TIMEOUT));

    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line_buf = Vec::new();

    while !shutdown.load(Ordering::Acquire) {
        line_buf.clear();
        let bytes_read = match read_line_limited_with_shutdown(
            &mut reader,
            &mut line_buf,
            MAX_UDS_LINE_BYTES,
            UDS_READ_TIMEOUT,
            shutdown,
        ) {
            Ok(n) => n,
            Err(ReadLineError::Shutdown) => break,
            Err(ReadLineError::Error(msg)) => {
                let _ = write_jsonl(
                    &mut writer,
                    &json!({
                        "id": Value::Null,
                        "result": { "ok": false, "code": "INVALID_REQUEST", "error": msg }
                    }),
                );
                break;
            }
        };
        if bytes_read == 0 {
            break;
        }
        let line = match std::str::from_utf8(&line_buf) {
            Ok(s) => s.trim(),
            Err(err) => {
                let _ = write_jsonl(
                    &mut writer,
                    &json!({
                        "id": Value::Null,
                        "result": { "ok": false, "code": "INVALID_REQUEST", "error": format!("invalid UTF-8: {err}") }
                    }),
                );
                continue;
            }
        };
        if line.is_empty() {
            continue;
        }

        let response = dispatch_uds_line(router, line);
        if write_jsonl(&mut writer, &response).is_err() {
            break;
        }
    }
}

#[cfg(unix)]
fn dispatch_uds_line(router: &HubRouter, line: &str) -> Value {
    let raw: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => {
            return json!({
                "id": Value::Null,
                "result": { "ok": false, "code": "INVALID_REQUEST", "error": format!("invalid JSON: {err}") }
            });
        }
    };
    let Some(obj) = raw.as_object() else {
        return json!({
            "id": Value::Null,
            "result": { "ok": false, "code": "INVALID_REQUEST", "error": "UDS request must be a JSON object" }
        });
    };
    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    let Some(action) = obj
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return json!({
            "id": id,
            "result": { "ok": false, "code": "INVALID_REQUEST", "error": "missing action" }
        });
    };
    let payload = obj
        .get("payload")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    // Defense-in-depth: UDS calls also run without implicit local admin elevation.
    let result = router.dispatch_with_deadline(
        action,
        payload,
        false,
        Some(crate::router::rpc_deadline(action)),
    );
    json!({
        "id": id,
        "result": result,
    })
}

/// Ensures the socket parent directory exists (creating missing directories with `0o700`),
/// is NOT a symlink, and is a real directory.
#[cfg(unix)]
fn ensure_private_socket_dir(dir: &Path) -> T3Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: dir.to_path_buf(),
                });
            }
            if !meta.file_type().is_dir() {
                return Err(T3Error::InvalidProjectScope(format!(
                    "socket parent is not a directory: {}",
                    dir.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Err(err) => return Err(T3Error::Io(err)),
    }
    Ok(())
}

/// Verifies the dirfd-anchored socket directory via `fstat`: must be a real directory,
/// owned by `geteuid()`, and must have zero group/other write bits (`mode & 0o022 == 0`).
#[cfg(unix)]
fn verify_anchored_socket_dir(dir_guard: &SafePathGuard) -> T3Result<()> {
    let (dir_fd, _, _) = dir_guard.open_verified_dir(Path::new("."), false)?;
    let st = fstat_fd(dir_fd.as_fd())?;
    let ftype = st.st_mode & libc::S_IFMT;
    if ftype != libc::S_IFDIR {
        return Err(T3Error::InvalidProjectScope(format!(
            "socket parent is not a directory: {}",
            dir_guard.anchor().display()
        )));
    }
    let expected_uid = current_euid();
    if st.st_uid != expected_uid {
        return Err(T3Error::InvalidProjectScope(format!(
            "socket directory {} is owned by uid {}, expected {}",
            dir_guard.anchor().display(),
            st.st_uid,
            expected_uid
        )));
    }
    let perm_bits = st.st_mode & 0o777;
    if (perm_bits & 0o022) != 0 {
        return Err(T3Error::InvalidProjectScope(format!(
            "socket directory {} has unsafe group/other write permissions ({:04o})",
            dir_guard.anchor().display(),
            perm_bits
        )));
    }
    Ok(())
}

#[cfg(unix)]
struct UmaskGuard {
    previous: libc::mode_t,
}

#[cfg(unix)]
impl UmaskGuard {
    fn for_socket_bind() -> Self {
        // SAFETY: `umask()` is safe and always returns the previous process umask.
        // Callers hold `UMASK_LOCK` to avoid racing other threads binding sockets.
        let previous = unsafe { libc::umask(0o077) };
        Self { previous }
    }
}

#[cfg(unix)]
impl Drop for UmaskGuard {
    fn drop(&mut self) {
        // SAFETY: Restores the exact process umask captured on entry.
        unsafe {
            let _ = libc::umask(self.previous);
        }
    }
}

#[cfg(unix)]
fn bind_private_unix_listener(canonical_socket_path: &Path) -> T3Result<UnixListener> {
    let _guard = UMASK_LOCK
        .lock()
        .map_err(|_| T3Error::Other("umask lock poisoned".to_owned()))?;
    // umask is process-wide. Preserve owner traversal for directories created by
    // concurrent workers while denying all group/other access from bind onward.
    // lock_and_pin_socket sets and verifies 0600 before the accept thread starts.
    let _umask = UmaskGuard::for_socket_bind();
    Ok(UnixListener::bind(canonical_socket_path)?)
}

/// Applies dirfd-anchored `fchmodat(..., 0o600)` and verifies `(S_IFSOCK, uid, 0o600, dev, ino)`
/// inside `dir_guard` so a concurrent path swap cannot divert permissions or ownership.
#[cfg(unix)]
fn lock_and_pin_socket(dir_guard: &SafePathGuard, leaf: &str) -> T3Result<(u64, u64)> {
    let (parent_fd, leaf_os) = dir_guard.open_parent_dirfd(Path::new(leaf), false)?;
    let c_leaf = CString::new(leaf_os.as_bytes()).map_err(|_| {
        T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket name contains interior NUL",
        ))
    })?;

    let expected_uid = current_euid();
    let st_before = fstatat_nofollow(parent_fd.as_fd(), &c_leaf)?;
    let ftype_before = st_before.st_mode & libc::S_IFMT;
    if ftype_before == libc::S_IFLNK {
        return Err(T3Error::SymlinkEscape {
            path: dir_guard.anchor().join(leaf),
        });
    }
    if ftype_before != libc::S_IFSOCK || st_before.st_uid != expected_uid {
        return Err(T3Error::InvalidProjectScope(format!(
            "bound socket at {} failed ownership/type verification",
            dir_guard.anchor().join(leaf).display()
        )));
    }

    fchmodat_socket_in_dir(parent_fd.as_fd(), &c_leaf, 0o600)?;

    let st_after = fstatat_nofollow(parent_fd.as_fd(), &c_leaf)?;
    let ftype_after = st_after.st_mode & libc::S_IFMT;
    if ftype_after != libc::S_IFSOCK
        || st_after.st_uid != expected_uid
        || (st_after.st_mode & 0o777) != 0o600
        || st_after.st_dev != st_before.st_dev
        || st_after.st_ino != st_before.st_ino
    {
        return Err(T3Error::InvalidProjectScope(format!(
            "socket at {} drifted during permission lock",
            dir_guard.anchor().join(leaf).display()
        )));
    }

    let dev = u64::try_from(st_after.st_dev).unwrap_or(0);
    Ok((dev, st_after.st_ino))
}

#[cfg(unix)]
fn prepare_socket_slot(
    dir_guard: &SafePathGuard,
    leaf: &str,
    canonical_socket_path: &Path,
) -> T3Result<()> {
    let (parent_fd, leaf_os) = dir_guard.open_parent_dirfd(Path::new(leaf), false)?;
    let c_leaf = CString::new(leaf_os.as_bytes()).map_err(|_| {
        T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket name contains interior NUL",
        ))
    })?;

    match fstatat_nofollow(parent_fd.as_fd(), &c_leaf) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(T3Error::Io(err)),
        Ok(st) => {
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFLNK {
                return Err(T3Error::SymlinkEscape {
                    path: canonical_socket_path.to_path_buf(),
                });
            }
            if ftype != libc::S_IFSOCK {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to overwrite non-socket file at {}",
                        canonical_socket_path.display()
                    ),
                )));
            }
            // Existing socket file: check if a live daemon is listening on it.
            if UnixStream::connect(canonical_socket_path).is_ok() {
                return Err(T3Error::LockBusy {
                    path: canonical_socket_path.to_path_buf(),
                });
            }
            // Stale socket while we hold the exclusive flock: safely unlink via dirfd.
            unlinkat_in_dir(parent_fd.as_fd(), &c_leaf)?;
            Ok(())
        }
    }
}

#[cfg(unix)]
fn unlink_socket_any_sock(dir_guard: &SafePathGuard, leaf: &str) -> T3Result<()> {
    let (parent_fd, leaf_os) = dir_guard.open_parent_dirfd(Path::new(leaf), false)?;
    let c_leaf = CString::new(leaf_os.as_bytes()).map_err(|_| {
        T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket name contains interior NUL",
        ))
    })?;
    let st = match fstatat_nofollow(parent_fd.as_fd(), &c_leaf) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(T3Error::Io(err)),
    };
    if (st.st_mode & libc::S_IFMT) == libc::S_IFSOCK {
        unlinkat_in_dir(parent_fd.as_fd(), &c_leaf)?;
    }
    Ok(())
}

#[cfg(unix)]
fn unlink_socket_if_owned(
    dir_guard: &SafePathGuard,
    leaf: &str,
    expected_dev_ino: (u64, u64),
) -> T3Result<()> {
    let (parent_fd, leaf_os) = dir_guard.open_parent_dirfd(Path::new(leaf), false)?;
    let c_leaf = CString::new(leaf_os.as_bytes()).map_err(|_| {
        T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket name contains interior NUL",
        ))
    })?;
    let st = match fstatat_nofollow(parent_fd.as_fd(), &c_leaf) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(T3Error::Io(err)),
    };
    let ftype = st.st_mode & libc::S_IFMT;
    if ftype != libc::S_IFSOCK {
        return Ok(());
    }
    let dev = u64::try_from(st.st_dev).unwrap_or(0);
    let ino = st.st_ino;
    if (dev, ino) == expected_dev_ino {
        unlinkat_in_dir(parent_fd.as_fd(), &c_leaf)?;
    }
    Ok(())
}

#[cfg(unix)]
fn fstat_fd(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `fd` is a valid open file descriptor and `st` points to writable `libc::stat` storage.
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded and initialized `st`.
    Ok(unsafe { st.assume_init() })
}

#[cfg(unix)]
fn fstatat_nofollow(parent: BorrowedFd<'_>, c_name: &CString) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `parent` is a valid open directory fd, `c_name` is a NUL-terminated
    // single-segment filename, and `st` points to writable `libc::stat` storage.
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
fn fchmodat_socket_in_dir(
    parent: BorrowedFd<'_>,
    c_name: &CString,
    mode: libc::mode_t,
) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let flags = libc::AT_SYMLINK_NOFOLLOW;
    #[cfg(not(target_os = "macos"))]
    let flags = 0;
    // SAFETY: `parent` is a valid open directory fd, `c_name` is a NUL-terminated
    // single-segment filename already verified as `S_IFSOCK` via `fstatat(AT_SYMLINK_NOFOLLOW)`.
    let rc = unsafe { libc::fchmodat(parent.as_raw_fd(), c_name.as_ptr(), mode, flags) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn unlinkat_in_dir(parent: BorrowedFd<'_>, c_name: &CString) -> io::Result<()> {
    // SAFETY: `parent` is a valid open directory fd and `c_name` is a NUL-terminated
    // single-segment filename.
    let rc = unsafe { libc::unlinkat(parent.as_raw_fd(), c_name.as_ptr(), 0) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
    }
    Ok(())
}

#[cfg(unix)]
enum ReadLineError {
    Shutdown,
    Error(String),
}

#[cfg(unix)]
fn read_line_limited_with_shutdown<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
    total_timeout: Duration,
    shutdown: &AtomicBool,
) -> Result<usize, ReadLineError> {
    let deadline = Instant::now() + total_timeout;
    loop {
        if shutdown.load(Ordering::Acquire) && out.is_empty() {
            return Err(ReadLineError::Shutdown);
        }
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                if shutdown.load(Ordering::Acquire) && out.is_empty() {
                    return Err(ReadLineError::Shutdown);
                }
                if Instant::now() >= deadline {
                    return Err(ReadLineError::Error("UDS read timed out".to_owned()));
                }
                continue;
            }
            Err(err) => return Err(ReadLineError::Error(format!("UDS read error: {err}"))),
        };
        if available.is_empty() {
            return Ok(out.len());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len().saturating_add(take) > max_bytes {
                return Err(ReadLineError::Error(format!(
                    "UDS line exceeded {max_bytes} bytes"
                )));
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(out.len());
        }
        let len = available.len();
        if out.len().saturating_add(len) > max_bytes {
            return Err(ReadLineError::Error(format!(
                "UDS line exceeded {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

#[cfg(unix)]
fn read_line_limited<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize, String> {
    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                return Err("UDS read timed out".to_owned());
            }
            Err(err) => return Err(format!("UDS read error: {err}")),
        };
        if available.is_empty() {
            return Ok(out.len());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len().saturating_add(take) > max_bytes {
                return Err(format!("UDS line exceeded {max_bytes} bytes"));
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(out.len());
        }
        let len = available.len();
        if out.len().saturating_add(len) > max_bytes {
            return Err(format!("UDS line exceeded {max_bytes} bytes"));
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

#[cfg(unix)]
fn write_jsonl<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    let mut encoded =
        serde_json::to_vec(value).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    encoded.push(b'\n');
    writer.write_all(&encoded)?;
    writer.flush()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::router::{
        DaemonRuntimeMeta, GuardianDispatch, HubRouterServices, QuotaDispatch,
        TelemetryGuardDispatch, UpdaterDispatch,
    };
    use std::os::unix::fs::symlink;
    use std::sync::RwLock;
    use std::sync::atomic::AtomicUsize;
    use t3_control::{
        AgyQuotaConfig, AgyQuotaReader, ArtifactAccessService, DevinQuotaConfig, DevinQuotaReader,
        ExternalQuotaAggregator, GuardianConfig, GuardianManager, HudUpdater, HudUpdaterConfig,
        MockAgyCommandRunner, MockHttpTransport, MockLaunchd, MockMuseCommandRunner,
        MockProcessEnvInspector, MuseQuotaConfig, MuseQuotaReader, OpencodeGoQuotaConfig,
        OpencodeGoQuotaReader, TaskBoard, TaskBoardConfig, TelemetryGuardConfig,
        TelemetryGuardService, UnavailableUpdaterRuntime,
    };
    use t3_memory::{EmbedProvider, MemoryVault, NoopEmbedProvider};
    use t3_plugin_host::PluginHost;
    use t3_telemetry::{SharedTelemetryAggregator, TelemetryPaths};

    struct ShortTempDir(PathBuf);

    impl ShortTempDir {
        fn new(tag: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = PathBuf::from("/tmp").join(format!("t3u-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for ShortTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_minimal_router(root: &Path) -> T3Result<Arc<HubRouter>> {
        let hub_dir = root.join("hub");
        let plugin_dir = root.join("hud");
        let vault_dir = hub_dir.join("mem");
        let builtin = root.join("builtin");
        fs::create_dir_all(&hub_dir)?;
        fs::create_dir_all(&plugin_dir)?;
        fs::create_dir_all(&vault_dir)?;
        fs::create_dir_all(&builtin)?;

        let memory_vault = Arc::new(MemoryVault::open_offline(&vault_dir)?);
        let embed_provider: Arc<dyn EmbedProvider> = Arc::new(NoopEmbedProvider);
        let telemetry = Arc::new(SharedTelemetryAggregator::new(TelemetryPaths {
            statev2_db: root.join("statev2.sqlite"),
            model_rates_path: root.join("usage-model-rates.json"),
            muse_sessions_root: root.join("muse-sessions"),
            muse_index_db: root.join("muse-index.db"),
            codex_sessions_root: root.join("codex-sessions"),
            agy_providers_root: root.join("agy-providers"),
            devin_sessions_db: root.join("devin-sessions.db"),
        }));
        let plugin_host = Arc::new(PluginHost::new(&hub_dir, &builtin));
        let mut board_cfg = TaskBoardConfig::with_home_dir(root);
        board_cfg.hub_plans_dir = hub_dir.join("task-plans");
        board_cfg.t3_db_path = root.join("statev2.sqlite");
        let task_board = Arc::new(TaskBoard::new(board_cfg));
        let artifact_access = Arc::new(
            ArtifactAccessService::new(root, Vec::new()).with_board((*task_board).clone()),
        );
        let quota_aggregator: Arc<dyn QuotaDispatch> = Arc::new(ExternalQuotaAggregator::new(
            "env-uds-test",
            AgyQuotaReader::new(
                AgyQuotaConfig::with_base_dir(root.join(".t3")),
                MockAgyCommandRunner::new(),
            ),
            DevinQuotaReader::new(
                DevinQuotaConfig::with_home_dir(root),
                MockHttpTransport::new(),
            ),
            OpencodeGoQuotaReader::new(
                OpencodeGoQuotaConfig::with_home_dir(root),
                MockHttpTransport::new(),
            ),
            MuseQuotaReader::new(
                MuseQuotaConfig {
                    bin_path_override: Some(root.join("__no_muse_bin__")),
                    ..MuseQuotaConfig::with_home_dir(root)
                },
                MockMuseCommandRunner::default(),
            ),
        ));
        let telemetry_guard: Arc<dyn TelemetryGuardDispatch> =
            Arc::new(TelemetryGuardService::new(
                TelemetryGuardConfig {
                    plugin_dir: plugin_dir.clone(),
                    profile_file: root.join(".zshrc"),
                    policy_path: root.join("policy.json"),
                },
                MockProcessEnvInspector::new(),
            ));
        let guardian: Arc<dyn GuardianDispatch> = Arc::new(GuardianManager::new(
            GuardianConfig::with_home_dir(root, current_euid()),
            MockLaunchd::new(),
        ));
        let hud_updater: Arc<dyn UpdaterDispatch> = Arc::new(HudUpdater::new(
            HudUpdaterConfig::with_plugin_dir(&plugin_dir),
            MockHttpTransport::new(),
        ));
        let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid: std::process::id(),
            started_at: Instant::now(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            socket_path: root.join("run").join("hubd.sock"),
            http_url: "http://127.0.0.1:0".to_owned(),
            token: "test-token".to_owned(),
            http_socket_path: None,
        }));
        Ok(Arc::new(HubRouter::new(HubRouterServices {
            memory_vault,
            embed_provider,
            embed_url: "offline".to_owned(),
            telemetry,
            plugin_host,
            task_board,
            artifact_access,
            quota_aggregator,
            telemetry_guard,
            guardian,
            hud_updater,
            updater_runtime: Arc::new(UnavailableUpdaterRuntime),
            home_dir: root.to_path_buf(),
            hub_dir,
            plugin_dir,
            watch_pid: None,
            meta,
        })))
    }

    #[test]
    fn uds_rejects_group_or_world_writable_and_symlink_parent_dirs() -> T3Result<()> {
        let dir = ShortTempDir::new("perm")?;
        let router = make_minimal_router(&dir.0)?;
        let shutdown = Arc::new(AtomicBool::new(false));

        // 1. World-writable (0o777) parent directory must be refused.
        let wide_dir = dir.0.join("wide");
        fs::create_dir_all(&wide_dir)?;
        fs::set_permissions(&wide_dir, fs::Permissions::from_mode(0o777))?;
        let err = UdsServerHandle::start(
            wide_dir.join("hubd.sock"),
            Arc::clone(&router),
            Arc::clone(&shutdown),
        );
        assert!(matches!(err, Err(T3Error::InvalidProjectScope(_))));
        assert!(!wide_dir.join("hubd.sock").exists());

        // 2. Group-writable (0o770) parent directory must also be refused.
        let grp_dir = dir.0.join("grp");
        fs::create_dir_all(&grp_dir)?;
        fs::set_permissions(&grp_dir, fs::Permissions::from_mode(0o770))?;
        let err_grp = UdsServerHandle::start(
            grp_dir.join("hubd.sock"),
            Arc::clone(&router),
            Arc::clone(&shutdown),
        );
        assert!(matches!(err_grp, Err(T3Error::InvalidProjectScope(_))));

        // 3. Symlink parent directory must be refused with SymlinkEscape.
        let real_target = dir.0.join("real");
        fs::create_dir_all(&real_target)?;
        fs::set_permissions(&real_target, fs::Permissions::from_mode(0o700))?;
        let link_dir = dir.0.join("link");
        symlink(&real_target, &link_dir)?;
        let err_sym = UdsServerHandle::start(
            link_dir.join("hubd.sock"),
            Arc::clone(&router),
            Arc::clone(&shutdown),
        );
        assert!(matches!(err_sym, Err(T3Error::SymlinkEscape { .. })));

        Ok(())
    }

    #[test]
    fn socket_umask_keeps_concurrent_directories_private_and_traversable() -> T3Result<()> {
        let dir = ShortTempDir::new("mask")?;
        let path = dir.0.join("worker");
        {
            let _lock = UMASK_LOCK
                .lock()
                .map_err(|_| T3Error::Other("umask lock poisoned".into()))?;
            let _mask = UmaskGuard::for_socket_bind();
            fs::DirBuilder::new().mode(0o777).create(&path)?;
        }
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o700);
        Ok(())
    }

    #[test]
    fn busy_reply_times_out_on_a_full_send_buffer() -> io::Result<()> {
        let (mut stream, _unread) = UnixStream::pair()?;
        // Establish real backpressure first. A short JSONL reply normally fits even if
        // the peer never reads, so an idle connection alone cannot test timeout.
        stream.set_write_timeout(Some(Duration::from_millis(250)))?;
        let blocked = |err: &io::Error| {
            matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            )
        };
        let chunk = [0; 32 * 1024];
        loop {
            match stream.write_all(&chunk) {
                Ok(()) => {}
                Err(e) if blocked(&e) => break,
                Err(e) => return Err(e),
            }
        }
        assert!(reject_overload(&mut stream).is_err_and(|e| blocked(&e)));
        let timeout = stream
            .write_timeout()?
            .ok_or_else(|| io::Error::other("missing write timeout"))?;
        assert!(timeout >= Duration::from_millis(90) && timeout <= Duration::from_millis(120));
        Ok(())
    }

    #[test]
    fn full_uds_pool_rejects_unread_peer_and_keeps_accepting() -> T3Result<()> {
        use std::io::Read;
        let dir = ShortTempDir::new("full")?;
        let handle = UdsServerHandle::start(
            dir.0.join("priv/hubd.sock"),
            make_minimal_router(&dir.0)?,
            Arc::new(AtomicBool::new(false)),
        )?;
        let connect = || UnixStream::connect(handle.socket_path());
        let mut clients = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        for count in 1..=16 {
            clients.push(connect()?);
            while handle.drain.active.lock().ok().map(|v| *v) != Some(count) {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
            }
        }
        let stalled = connect()?;
        let next = connect()?;
        // Darwin can reject SO_RCVTIMEO once the server has closed a busy socket.
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for mut peer in [next, stalled] {
                let mut reply = String::new();
                let _ = tx.send(peer.read_to_string(&mut reply).map(|_| reply));
            }
        });
        for _ in 0..2 {
            let reply = rx
                .recv_timeout(Duration::from_secs(2))
                .map_err(|e| T3Error::Other(e.to_string()))??;
            assert!(reply.contains("SERVER_BUSY"));
        }
        assert_eq!(handle.drain.active.lock().ok().map(|v| *v), Some(16));
        handle.shutdown();
        Ok(())
    }

    #[test]
    fn uds_binds_0700_dir_verifies_peer_uid_and_drains_cleanly() -> T3Result<()> {
        let dir = ShortTempDir::new("ok")?;
        let router = make_minimal_router(&dir.0)?;
        let shutdown = Arc::new(AtomicBool::new(false));

        let priv_dir = dir.0.join("priv");
        fs::create_dir_all(&priv_dir)?;
        fs::set_permissions(&priv_dir, fs::Permissions::from_mode(0o700))?;

        let sock_path = priv_dir.join("hubd.sock");
        let handle = UdsServerHandle::start(&sock_path, router, shutdown)?;

        let sock_meta = fs::symlink_metadata(handle.socket_path())?;
        assert_eq!(sock_meta.permissions().mode() & 0o777, 0o600);

        // Peer UID check passes for same-UID local client and rejects mismatched UIDs.
        let stream = UnixStream::connect(handle.socket_path())?;
        let peer_uid = verify_peer_uid(&stream)?;
        assert_eq!(peer_uid, current_euid());
        assert!(peer_uid_matches(peer_uid, current_euid()));
        assert!(!peer_uid_matches(peer_uid.wrapping_add(1), current_euid()));
        drop(stream);

        let resp = uds_call(
            handle.socket_path(),
            "daemon:status",
            json!({}),
            Duration::from_secs(2),
        )?;
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["running"], true);

        handle.shutdown();
        assert!(!sock_path.exists());
        Ok(())
    }
}
