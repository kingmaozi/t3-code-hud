//! Sync-First loopback HTTP/1.1 + SSE server for `t3-daemon`.
//!
//! Security and resilience guarantees:
//! - Binds strictly to `127.0.0.1:<port>` (default port `0`).
//! - Bounded worker concurrency (`MAX_HTTP_WORKERS = 16`, `MAX_SSE_WORKERS = 8`).
//! - Authenticates `Origin` allowlist, constant-time `X-T3-Hud-Token`, and route/method
//!   IMMEDIATELY after reading headers and BEFORE reading any request body.
//! - Strict RFC 9112 framing validation: rejects duplicate/conflicting `Content-Length`,
//!   duplicate/conflicting `Transfer-Encoding`, non-exact `chunked` encodings, and
//!   incomplete chunked terminators (requiring terminating `\r\n` with an 8 KiB trailer cap).
//! - Serializes `POST /reload` `OriginPolicy` updates with atomic `hub-bridge*.json`
//!   publication under a single commit mutex; retains the previous policy and returns
//!   HTTP `500` (`BRIDGE_PUBLISH_FAILED`) on publication failure.
//! - Forces `trusted_local_admin = false` on all `POST /hub-rpc` calls.
//! - Coordinates graceful in-flight worker & SSE draining via [`Condvar`] (1500ms ceiling).

use crate::auth::{OriginPolicy, verify_token};
use crate::router::HubRouter;
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::{
    ffi::OsStrExt,
    fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    net::{UnixListener, UnixStream},
};

/// Conservative `sockaddr_un.sun_path` byte limit (macOS is 104 bytes including NUL).
pub const MAX_UNIX_SOCK_PATH_BYTES: usize = 103;

/// Maximum concurrent HTTP request workers.
pub const MAX_HTTP_WORKERS: usize = 16;
/// Maximum concurrent SSE event stream connections.
pub const MAX_SSE_WORKERS: usize = 8;
/// Maximum HTTP request header block size (`16 KiB`).
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Maximum number of parsed HTTP request headers.
pub const MAX_HEADERS: usize = 64;
/// Maximum HTTP request body size (`4 MiB`).
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum total bytes permitted in chunked trailer lines (`8 KiB`).
pub const MAX_TRAILER_BYTES: usize = 8 * 1024;
/// Total deadline to receive headers and body for a single HTTP request.
pub const DEFAULT_REQUEST_DEADLINE: Duration = Duration::from_secs(15);
/// Per-write socket timeout for HTTP responses.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// SSE keepalive comment heartbeat interval.
pub const SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// Default graceful shutdown drain ceiling for in-flight HTTP/SSE workers (`1500ms`).
pub const HTTP_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Callback invoked inside the serialized `/reload` commit lock whenever `OriginPolicy` changes
/// so bridge discovery records can be atomically republished BEFORE mutating in-memory policy.
pub type OriginChangedCallback = Arc<dyn Fn(&OriginPolicy) -> T3Result<()> + Send + Sync>;

/// Condition-variable-backed concurrency limiter and drain coordinator for HTTP and SSE workers.
struct HttpDrainTracker {
    counts: Mutex<(usize, usize)>,
    drained: Condvar,
}

impl HttpDrainTracker {
    fn new() -> Self {
        Self {
            counts: Mutex::new((0, 0)),
            drained: Condvar::new(),
        }
    }

    fn try_acquire_http(self: &Arc<Self>, limit: usize) -> Option<HttpWorkerPermit> {
        let mut counts = self.counts.lock().ok()?;
        if counts.0 >= limit {
            return None;
        }
        counts.0 += 1;
        Some(HttpWorkerPermit {
            tracker: Arc::clone(self),
            is_sse: false,
        })
    }

    fn try_acquire_sse(self: &Arc<Self>, limit: usize) -> Option<HttpWorkerPermit> {
        let mut counts = self.counts.lock().ok()?;
        if counts.1 >= limit {
            return None;
        }
        counts.1 += 1;
        Some(HttpWorkerPermit {
            tracker: Arc::clone(self),
            is_sse: true,
        })
    }

    fn wait_drained(&self, deadline: Instant) {
        let Ok(mut counts) = self.counts.lock() else {
            return;
        };
        while counts.0 > 0 || counts.1 > 0 {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            match self.drained.wait_timeout(counts, remaining) {
                Ok((guard, _)) => counts = guard,
                Err(_) => break,
            }
        }
    }
}

struct HttpWorkerPermit {
    tracker: Arc<HttpDrainTracker>,
    is_sse: bool,
}

impl Drop for HttpWorkerPermit {
    fn drop(&mut self) {
        if let Ok(mut counts) = self.tracker.counts.lock() {
            if self.is_sse {
                counts.1 = counts.1.saturating_sub(1);
            } else {
                counts.0 = counts.0.saturating_sub(1);
            }
            if counts.0 == 0 && counts.1 == 0 {
                self.tracker.drained.notify_all();
            }
        }
    }
}

enum HttpStream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl HttpStream {
    fn set_nodelay_if_tcp(&self) {
        if let Self::Tcp(s) = self {
            let _ = s.set_nodelay(true);
        }
    }

    fn set_read_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(dur),
            #[cfg(unix)]
            Self::Unix(s) => s.set_read_timeout(dur),
        }
    }

    fn set_write_timeout(&self, dur: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(dur),
            #[cfg(unix)]
            Self::Unix(s) => s.set_write_timeout(dur),
        }
    }

    #[allow(
        dead_code,
        reason = "symmetric stream shutdown delegation for TCP and Unix sockets"
    )]
    fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.shutdown(how),
            #[cfg(unix)]
            Self::Unix(s) => s.shutdown(how),
        }
    }
}

impl Read for HttpStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            #[cfg(unix)]
            Self::Unix(s) => s.read(buf),
        }
    }
}

impl Write for HttpStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            #[cfg(unix)]
            Self::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            #[cfg(unix)]
            Self::Unix(s) => s.flush(),
        }
    }
}

impl Write for &HttpStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match *self {
            HttpStream::Tcp(s) => (&*s).write(buf),
            #[cfg(unix)]
            HttpStream::Unix(s) => (&*s).write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match *self {
            HttpStream::Tcp(s) => (&*s).flush(),
            #[cfg(unix)]
            HttpStream::Unix(s) => (&*s).flush(),
        }
    }
}

struct UnixHttpSocketState {
    socket_path: PathBuf,
    #[cfg(unix)]
    bound_dev_ino: (u64, u64),
    _instance_lock: Mutex<Option<FlockGuard>>,
    cleaned_up: AtomicBool,
}

/// Running loopback TCP or Unix Domain Socket HTTP/1.1 + SSE server handle.
pub struct HttpServerHandle {
    addr: SocketAddr,
    url: String,
    unix_socket: Option<UnixHttpSocketState>,
    origin_policy: Arc<RwLock<OriginPolicy>>,
    shutdown: Arc<AtomicBool>,
    event_bus: Arc<crate::event_bus::EventBus>,
    drain: Arc<HttpDrainTracker>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
    accept_stopped: AtomicBool,
}

impl HttpServerHandle {
    /// Starts the loopback HTTP/1.1 + SSE server on `127.0.0.1:<port>`.
    pub fn start(
        port: u16,
        token: String,
        origin_policy: Arc<RwLock<OriginPolicy>>,
        router: Arc<HubRouter>,
        on_origin_changed: Option<OriginChangedCallback>,
        shutdown: Arc<AtomicBool>,
    ) -> T3Result<Self> {
        let bind_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;
        let url = format!("http://127.0.0.1:{}", addr.port());

        let drain = Arc::new(HttpDrainTracker::new());
        let event_bus = Arc::clone(&router.event_bus);

        let ctx = Arc::new(HttpContext {
            token,
            origin_policy: Arc::clone(&origin_policy),
            reload_commit_lock: Mutex::new(()),
            router,
            on_origin_changed,
            shutdown: Arc::clone(&shutdown),
            drain: Arc::clone(&drain),
            request_deadline: DEFAULT_REQUEST_DEADLINE,
            sse_heartbeat: SSE_HEARTBEAT_INTERVAL,
        });

        let accept_shutdown = Arc::clone(&shutdown);
        let accept_ctx = Arc::clone(&ctx);
        let accept_thread = thread::Builder::new()
            .name("t3-daemon-http-accept".to_owned())
            .spawn(move || {
                run_accept_loop(listener, accept_ctx, accept_shutdown);
            })
            .map_err(|err| T3Error::Other(format!("failed to spawn HTTP accept thread: {err}")))?;

        Ok(Self {
            addr,
            url,
            unix_socket: None,
            origin_policy,
            shutdown,
            event_bus,
            drain,
            accept_thread: Mutex::new(Some(accept_thread)),
            accept_stopped: AtomicBool::new(false),
        })
    }

    /// Starts the pure Unix Domain Socket HTTP/1.1 + SSE server at `socket_path` (`0600`)
    /// without binding any TCP port.
    #[cfg(unix)]
    pub fn start_unix(
        socket_path: &Path,
        token: String,
        origin_policy: Arc<RwLock<OriginPolicy>>,
        router: Arc<HubRouter>,
        on_origin_changed: Option<OriginChangedCallback>,
        shutdown: Arc<AtomicBool>,
    ) -> T3Result<Self> {
        let raw_len = socket_path.as_os_str().as_bytes().len();
        if raw_len > MAX_UNIX_SOCK_PATH_BYTES {
            return Err(T3Error::Protocol(format!(
                "Unix HTTP socket path exceeds {} bytes ({} bytes): {}",
                MAX_UNIX_SOCK_PATH_BYTES,
                raw_len,
                socket_path.display()
            )));
        }
        let parent = socket_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                T3Error::InvalidProjectScope(format!(
                    "HTTP socket path must have a parent directory: {}",
                    socket_path.display()
                ))
            })?;
        let leaf = socket_path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('\0'))
            .ok_or_else(|| {
                T3Error::InvalidProjectScope(format!(
                    "invalid HTTP socket filename: {}",
                    socket_path.display()
                ))
            })?
            .to_owned();

        ensure_private_http_socket_dir(parent)?;
        let dir_guard = SafePathGuard::new(parent)?;
        verify_private_http_socket_dir(&dir_guard)?;
        let canonical_socket_path = dir_guard.anchor().join(&leaf);

        let canonical_len = canonical_socket_path.as_os_str().as_bytes().len();
        if canonical_len > MAX_UNIX_SOCK_PATH_BYTES {
            return Err(T3Error::Protocol(format!(
                "Unix HTTP socket path exceeds {} bytes ({} bytes): {}",
                MAX_UNIX_SOCK_PATH_BYTES,
                canonical_len,
                canonical_socket_path.display()
            )));
        }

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

        let _ = dir_guard.assert_no_symlink_segments(Path::new(&leaf), true)?;
        prepare_http_unix_socket_slot(&canonical_socket_path)?;

        let listener = UnixListener::bind(&canonical_socket_path)?;
        let bound_dev_ino = match lock_and_verify_http_unix_socket(&canonical_socket_path) {
            Ok(dev_ino) => dev_ino,
            Err(err) => {
                drop(listener);
                let _ = remove_if_socket(&canonical_socket_path);
                return Err(err);
            }
        };

        let drain = Arc::new(HttpDrainTracker::new());
        let event_bus = Arc::clone(&router.event_bus);
        let ctx = Arc::new(HttpContext {
            token,
            origin_policy: Arc::clone(&origin_policy),
            reload_commit_lock: Mutex::new(()),
            router,
            on_origin_changed,
            shutdown: Arc::clone(&shutdown),
            drain: Arc::clone(&drain),
            request_deadline: DEFAULT_REQUEST_DEADLINE,
            sse_heartbeat: SSE_HEARTBEAT_INTERVAL,
        });

        let accept_shutdown = Arc::clone(&shutdown);
        let accept_ctx = Arc::clone(&ctx);
        let accept_thread = match thread::Builder::new()
            .name("t3-daemon-http-uds-accept".to_owned())
            .spawn(move || {
                run_unix_accept_loop(listener, accept_ctx, accept_shutdown);
            }) {
            Ok(h) => h,
            Err(err) => {
                let _ = remove_if_socket(&canonical_socket_path);
                return Err(T3Error::Other(format!(
                    "failed to spawn Unix HTTP accept thread: {err}"
                )));
            }
        };

        Ok(Self {
            addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
            url: String::new(),
            unix_socket: Some(UnixHttpSocketState {
                socket_path: canonical_socket_path,
                bound_dev_ino,
                _instance_lock: Mutex::new(Some(instance_lock)),
                cleaned_up: AtomicBool::new(false),
            }),
            origin_policy,
            shutdown,
            event_bus,
            drain,
            accept_thread: Mutex::new(Some(accept_thread)),
            accept_stopped: AtomicBool::new(false),
        })
    }

    /// Non-Unix compile guard for [`Self::start_unix`].
    #[cfg(not(unix))]
    pub fn start_unix(
        _socket_path: &Path,
        _token: String,
        _origin_policy: Arc<RwLock<OriginPolicy>>,
        _router: Arc<HubRouter>,
        _on_origin_changed: Option<OriginChangedCallback>,
        _shutdown: Arc<AtomicBool>,
    ) -> T3Result<Self> {
        Err(T3Error::Other(
            "Unix Domain Socket HTTP server is only supported on Unix platforms".to_owned(),
        ))
    }

    /// Returns the bound loopback socket address (or `0.0.0.0:0` in pure Unix socket mode).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the bound HTTP base URL (`http://127.0.0.1:<port>`, or `""` in pure Unix socket mode).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Returns the bound Unix Domain Socket path when running in pure UDS mode, or `None` in TCP mode.
    #[must_use]
    pub fn socket_path(&self) -> Option<&Path> {
        self.unix_socket.as_ref().map(|u| u.socket_path.as_path())
    }

    /// Returns a snapshot of the current [`OriginPolicy`].
    #[must_use]
    pub fn origin_policy_snapshot(&self) -> OriginPolicy {
        self.origin_policy
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Signals shutdown, wakes all SSE waiters and the accept listener, and joins the accept thread.
    pub fn signal_and_join_accept(&self) {
        if self.accept_stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shutdown.store(true, Ordering::Release);
        self.event_bus.notify_shutdown();
        match &self.unix_socket {
            Some(unix_state) => {
                #[cfg(unix)]
                {
                    let _ = UnixStream::connect(&unix_state.socket_path);
                }
                #[cfg(not(unix))]
                {
                    let _ = &unix_state.socket_path;
                }
            }
            None => {
                // Unblock blocking `TcpListener::accept()` immediately.
                let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
            }
        }
        if let Ok(mut guard) = self.accept_thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }

    /// Waits on the drain [`Condvar`] until all in-flight HTTP and SSE workers exit or `deadline` elapses.
    pub fn wait_drained(&self, deadline: Instant) {
        self.drain.wait_drained(deadline);
    }

    /// Removes the owned Unix HTTP socket (if `(dev, ino)` still matches) and releases its flock.
    pub fn cleanup_socket_and_lock(&self) {
        let Some(unix_state) = &self.unix_socket else {
            return;
        };
        if unix_state.cleaned_up.swap(true, Ordering::AcqRel) {
            return;
        }
        #[cfg(unix)]
        {
            if let Ok(meta) = fs::symlink_metadata(&unix_state.socket_path)
                && !meta.file_type().is_symlink()
                && meta.file_type().is_socket()
                && (meta.dev(), meta.ino()) == unix_state.bound_dev_ino
            {
                let _ = fs::remove_file(&unix_state.socket_path);
            }
        }
        if let Ok(mut lock_guard) = unix_state._instance_lock.lock() {
            let _ = lock_guard.take();
        }
    }

    /// Signals shutdown, wakes the accept loop, joins the accept thread, waits
    /// up to `1500ms` for in-flight workers and SSE streams to drain, and cleans up any Unix socket.
    pub fn shutdown(&self) {
        self.signal_and_join_accept();
        self.wait_drained(Instant::now() + HTTP_SHUTDOWN_DRAIN_TIMEOUT);
        self.cleanup_socket_and_lock();
    }
}

impl Drop for HttpServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct HttpContext {
    token: String,
    origin_policy: Arc<RwLock<OriginPolicy>>,
    reload_commit_lock: Mutex<()>,
    router: Arc<HubRouter>,
    on_origin_changed: Option<OriginChangedCallback>,
    shutdown: Arc<AtomicBool>,
    drain: Arc<HttpDrainTracker>,
    request_deadline: Duration,
    sse_heartbeat: Duration,
}

#[cfg(unix)]
fn ensure_private_http_socket_dir(dir: &Path) -> T3Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: dir.to_path_buf(),
                });
            }
            if !meta.file_type().is_dir() {
                return Err(T3Error::InvalidProjectScope(format!(
                    "HTTP socket parent is not a directory: {}",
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

#[cfg(unix)]
fn verify_private_http_socket_dir(dir_guard: &SafePathGuard) -> T3Result<()> {
    let _ = dir_guard.open_verified_dir(Path::new("."), false)?;
    let meta = fs::symlink_metadata(dir_guard.anchor())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "HTTP socket parent is not a directory: {}",
            dir_guard.anchor().display()
        )));
    }
    if (meta.dev(), meta.ino()) != (dir_guard.dev(), dir_guard.ino()) {
        return Err(T3Error::InvalidProjectScope(format!(
            "HTTP socket directory {} drifted during anchor verification",
            dir_guard.anchor().display()
        )));
    }
    let perm_bits = meta.mode() & 0o777;
    if (perm_bits & 0o022) != 0 {
        return Err(T3Error::InvalidProjectScope(format!(
            "HTTP socket directory {} has unsafe group/other write permissions ({:04o})",
            dir_guard.anchor().display(),
            perm_bits
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn prepare_http_unix_socket_slot(canonical_socket_path: &Path) -> T3Result<()> {
    match fs::symlink_metadata(canonical_socket_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(T3Error::Io(err)),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: canonical_socket_path.to_path_buf(),
                });
            }
            if !meta.file_type().is_socket() {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to overwrite non-socket file at {}",
                        canonical_socket_path.display()
                    ),
                )));
            }
            match UnixStream::connect(canonical_socket_path) {
                Ok(_) => Err(T3Error::LockBusy {
                    path: canonical_socket_path.to_path_buf(),
                }),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) =>
                {
                    if let Ok(cur) = fs::symlink_metadata(canonical_socket_path) {
                        if cur.file_type().is_symlink()
                            || !cur.file_type().is_socket()
                            || (cur.dev(), cur.ino()) != (meta.dev(), meta.ino())
                        {
                            return Err(T3Error::LockBusy {
                                path: canonical_socket_path.to_path_buf(),
                            });
                        }
                        fs::remove_file(canonical_socket_path)?;
                    }
                    Ok(())
                }
                Err(e) => Err(T3Error::Io(e)),
            }
        }
    }
}

#[cfg(unix)]
fn lock_and_verify_http_unix_socket(canonical_socket_path: &Path) -> T3Result<(u64, u64)> {
    let before = fs::symlink_metadata(canonical_socket_path)?;
    if before.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: canonical_socket_path.to_path_buf(),
        });
    }
    if !before.file_type().is_socket() {
        return Err(T3Error::InvalidProjectScope(format!(
            "bound HTTP socket at {} failed type verification",
            canonical_socket_path.display()
        )));
    }
    fs::set_permissions(canonical_socket_path, fs::Permissions::from_mode(0o600))?;
    let after = fs::symlink_metadata(canonical_socket_path)?;
    if after.file_type().is_symlink()
        || !after.file_type().is_socket()
        || (after.mode() & 0o777) != 0o600
        || (after.dev(), after.ino()) != (before.dev(), before.ino())
    {
        return Err(T3Error::InvalidProjectScope(format!(
            "HTTP socket at {} drifted during 0600 permission lock",
            canonical_socket_path.display()
        )));
    }
    Ok((after.dev(), after.ino()))
}

#[cfg(unix)]
fn remove_if_socket(canonical_socket_path: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(canonical_socket_path)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_socket()
    {
        fs::remove_file(canonical_socket_path)?;
    }
    Ok(())
}

#[cfg(test)]
fn reject_overload(stream: &TcpStream) -> io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_millis(100)))?;
    write_json_response(
        stream,
        503,
        "Service Unavailable",
        None,
        &json!({ "ok": false, "code": "SERVER_BUSY", "error": "too many concurrent HTTP requests" }),
    )
}

fn reject_overload_stream(stream: &HttpStream) -> io::Result<()> {
    stream.set_write_timeout(Some(Duration::from_millis(100)))?;
    write_json_response(
        stream,
        503,
        "Service Unavailable",
        None,
        &json!({ "ok": false, "code": "SERVER_BUSY", "error": "too many concurrent HTTP requests" }),
    )
}

fn spawn_http_worker(stream: HttpStream, ctx: &Arc<HttpContext>) {
    let Some(permit) = ctx.drain.try_acquire_http(MAX_HTTP_WORKERS) else {
        let _ = reject_overload_stream(&stream);
        return;
    };

    let worker_ctx = Arc::clone(ctx);
    let spawned = thread::Builder::new()
        .name("t3-daemon-http-worker".to_owned())
        .spawn(move || handle_connection(stream, worker_ctx, permit));
    if spawned.is_err() {
        ctx.router
            .counters
            .http_spawn_failures
            .fetch_add(1, Ordering::Relaxed);
    }
}

fn run_accept_loop(listener: TcpListener, ctx: Arc<HttpContext>, shutdown: Arc<AtomicBool>) {
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let stream = match incoming {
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
        spawn_http_worker(HttpStream::Tcp(stream), &ctx);
    }
}

#[cfg(unix)]
fn run_unix_accept_loop(listener: UnixListener, ctx: Arc<HttpContext>, shutdown: Arc<AtomicBool>) {
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let stream = match incoming {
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
        spawn_http_worker(HttpStream::Unix(stream), &ctx);
    }
}

struct ParsedHead {
    method: String,
    path: String,
    last_event_id: Option<u64>,
    origin_headers: Vec<String>,
    token_headers: Vec<String>,
    content_length_headers: Vec<String>,
    transfer_encoding_headers: Vec<String>,
    leftover: Vec<u8>,
}

enum BodyFraming {
    Empty,
    ContentLength(usize),
    Chunked,
}

enum ParseError {
    BadRequest(&'static str),
    HeadersTooLarge,
    PayloadTooLarge,
    Timeout,
    Closed,
}

fn write_parse_error(stream: &HttpStream, cors: Option<&str>, err: ParseError) {
    match err {
        ParseError::Closed => {}
        ParseError::Timeout => {
            let _ = write_json_response(
                stream,
                408,
                "Request Timeout",
                cors,
                &json!({ "ok": false, "error": "Request timeout" }),
            );
        }
        ParseError::HeadersTooLarge => {
            let _ = write_json_response(
                stream,
                431,
                "Request Header Fields Too Large",
                cors,
                &json!({ "ok": false, "error": "Request headers too large" }),
            );
        }
        ParseError::PayloadTooLarge => {
            let _ = write_json_response(
                stream,
                413,
                "Payload Too Large",
                cors,
                &json!({ "ok": false, "error": "Request body exceeds 4 MiB limit" }),
            );
        }
        ParseError::BadRequest(msg) => {
            let _ = write_json_response(
                stream,
                400,
                "Bad Request",
                cors,
                &json!({ "ok": false, "error": msg }),
            );
        }
    }
}

fn handle_connection(mut stream: HttpStream, ctx: Arc<HttpContext>, http_permit: HttpWorkerPermit) {
    stream.set_nodelay_if_tcp();
    let _ = stream.set_write_timeout(Some(DEFAULT_WRITE_TIMEOUT));

    let deadline = Instant::now() + ctx.request_deadline;

    // Phase 1: Read ONLY the request line and headers (never touch body yet).
    let head = match read_http_head(&mut stream, deadline) {
        Ok(h) => h,
        Err(err) => {
            write_parse_error(&stream, None, err);
            return;
        }
    };

    // Reject duplicate Origin headers before computing CORS.
    if head.origin_headers.len() > 1 {
        let _ = write_json_response(
            &stream,
            403,
            "Forbidden",
            None,
            &json!({ "ok": false, "error": "Forbidden origin" }),
        );
        return;
    }
    let req_origin = head.origin_headers.first().map(String::as_str);
    let policy_snap = ctx
        .origin_policy
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let cors = policy_snap.cors_header_for(req_origin);

    // 1. OPTIONS preflight responds 204 immediately without reading any body.
    if head.method == "OPTIONS" {
        let _ = write_empty_response(&stream, 204, "No Content", cors.as_deref());
        return;
    }

    // 2. Validate Origin allowlist BEFORE reading any request body.
    if let Some(origin) = req_origin
        && policy_snap.allowed_origin(origin).is_none()
    {
        let _ = write_json_response(
            &stream,
            403,
            "Forbidden",
            None,
            &json!({ "ok": false, "error": "Forbidden origin" }),
        );
        return;
    }

    // 3. Constant-time X-T3-Hud-Token verification BEFORE reading any request body.
    let provided_token = if head.token_headers.len() == 1 {
        head.token_headers.first().map(String::as_str)
    } else {
        None
    };
    if !verify_token(provided_token, &ctx.token) {
        let _ = write_json_response(
            &stream,
            403,
            "Forbidden",
            cors.as_deref(),
            &json!({ "ok": false, "error": "Forbidden" }),
        );
        return;
    }

    // 4. Validate route & method BEFORE reading any request body.
    enum Route {
        HubRpc,
        Reload,
        Events,
    }
    let route = match (head.method.as_str(), head.path.as_str()) {
        ("POST", "/hub-rpc") => Route::HubRpc,
        ("POST", "/reload") => Route::Reload,
        ("GET", "/events") => Route::Events,
        _ => {
            let _ = write_json_response(
                &stream,
                404,
                "Not Found",
                cors.as_deref(),
                &json!({ "ok": false, "error": "Not found" }),
            );
            return;
        }
    };

    // Phase 2: Strict RFC 9112 framing check & body read.
    let framing = match resolve_body_framing(&head) {
        Ok(f) => f,
        Err(err) => {
            write_parse_error(&stream, cors.as_deref(), err);
            return;
        }
    };

    if matches!(route, Route::Events) {
        if !matches!(framing, BodyFraming::Empty | BodyFraming::ContentLength(0)) {
            write_parse_error(
                &stream,
                cors.as_deref(),
                ParseError::BadRequest("GET /events does not accept a request body"),
            );
            return;
        }
        handle_sse(
            &mut stream,
            cors.as_deref(),
            &ctx,
            http_permit,
            head.last_event_id,
        );
        return;
    }

    let body = match read_http_body(&mut stream, framing, &head.leftover, deadline) {
        Ok(b) => b,
        Err(err) => {
            write_parse_error(&stream, cors.as_deref(), err);
            return;
        }
    };

    match route {
        Route::HubRpc => handle_hub_rpc(&stream, &body, cors.as_deref(), &ctx.router),
        Route::Reload => handle_reload(&stream, &body, cors.as_deref(), &ctx),
        Route::Events => {}
    }
}

fn handle_hub_rpc(stream: &HttpStream, body: &[u8], cors: Option<&str>, router: &HubRouter) {
    let parsed: Value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Object(Map::new())
    } else {
        match serde_json::from_slice(body) {
            Ok(v) => v,
            Err(err) => {
                let _ = write_json_response(
                    stream,
                    400,
                    "Bad Request",
                    cors,
                    &json!({ "ok": false, "error": format!("invalid JSON body: {err}") }),
                );
                return;
            }
        }
    };

    let Some(action) = parsed
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        let _ = write_json_response(
            stream,
            400,
            "Bad Request",
            cors,
            &json!({ "ok": false, "error": "missing action" }),
        );
        return;
    };

    let payload = parsed
        .get("payload")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    // Security invariant: HTTP RPC calls NEVER have trusted_local_admin privilege.
    let result = router.dispatch_with_deadline(
        action,
        payload,
        false,
        Some(crate::router::rpc_deadline(action)),
    );
    let _ = write_json_response(stream, 200, "OK", cors, &result);
}

fn handle_reload(stream: &HttpStream, body: &[u8], cors: Option<&str>, ctx: &HttpContext) {
    let parsed: Value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Object(Map::new())
    } else {
        match serde_json::from_slice(body) {
            Ok(Value::Object(map)) => Value::Object(map),
            Ok(_) => {
                let _ = write_json_response(
                    stream,
                    400,
                    "Bad Request",
                    cors,
                    &json!({ "ok": false, "error": "reload body must be a JSON object" }),
                );
                return;
            }
            Err(err) => {
                let _ = write_json_response(
                    stream,
                    400,
                    "Bad Request",
                    cors,
                    &json!({ "ok": false, "error": format!("invalid JSON body: {err}") }),
                );
                return;
            }
        }
    };

    // Serialize validate -> atomic bridge publish -> in-memory OriginPolicy swap under one mutex.
    let Ok(_commit_guard) = ctx.reload_commit_lock.lock() else {
        let _ = write_json_response(
            stream,
            500,
            "Internal Server Error",
            cors,
            &json!({ "ok": false, "code": "BRIDGE_PUBLISH_FAILED", "error": "reload commit lock poisoned" }),
        );
        return;
    };

    let mut next_policy = match ctx.origin_policy.read() {
        Ok(g) => g.clone(),
        Err(_) => {
            let _ = write_json_response(
                stream,
                500,
                "Internal Server Error",
                cors,
                &json!({ "ok": false, "code": "BRIDGE_PUBLISH_FAILED", "error": "origin policy lock poisoned" }),
            );
            return;
        }
    };
    let mut changed = false;

    if let Some(obj) = parsed.as_object() {
        if let Some(val) = obj.get("desktopOrigin") {
            let opt_str = match val {
                Value::Null => None,
                Value::String(s) => Some(s.as_str()),
                _ => {
                    let _ = write_json_response(
                        stream,
                        400,
                        "Bad Request",
                        cors,
                        &json!({ "ok": false, "code": "INVALID_ORIGIN", "error": "desktopOrigin must be string or null" }),
                    );
                    return;
                }
            };
            match next_policy.set_desktop_origin(opt_str) {
                Ok(c) => changed |= c,
                Err(msg) => {
                    let _ = write_json_response(
                        stream,
                        400,
                        "Bad Request",
                        cors,
                        &json!({ "ok": false, "code": "INVALID_ORIGIN", "error": msg }),
                    );
                    return;
                }
            }
        }

        if let Some(val) = obj.get("loopbackOrigin") {
            let opt_str = match val {
                Value::Null => None,
                Value::String(s) => Some(s.as_str()),
                _ => {
                    let _ = write_json_response(
                        stream,
                        400,
                        "Bad Request",
                        cors,
                        &json!({ "ok": false, "code": "INVALID_ORIGIN", "error": "loopbackOrigin must be string or null" }),
                    );
                    return;
                }
            };
            match next_policy.set_loopback_origin(opt_str) {
                Ok(c) => changed |= c,
                Err(msg) => {
                    let _ = write_json_response(
                        stream,
                        400,
                        "Bad Request",
                        cors,
                        &json!({ "ok": false, "code": "INVALID_ORIGIN", "error": msg }),
                    );
                    return;
                }
            }
        }
    }

    // Attempt atomic discovery-file publication BEFORE committing to in-memory OriginPolicy.
    if changed
        && let Some(cb) = &ctx.on_origin_changed
        && let Err(err) = cb(&next_policy)
    {
        let _ = write_json_response(
            stream,
            500,
            "Internal Server Error",
            cors,
            &json!({
                "ok": false,
                "code": "BRIDGE_PUBLISH_FAILED",
                "error": err.to_string(),
            }),
        );
        return;
    }

    if changed {
        let Ok(mut policy) = ctx.origin_policy.write() else {
            let _ = write_json_response(
                stream,
                500,
                "Internal Server Error",
                cors,
                &json!({ "ok": false, "code": "BRIDGE_PUBLISH_FAILED", "error": "origin policy lock poisoned" }),
            );
            return;
        };
        *policy = next_policy.clone();
    }

    let response = json!({
        "ok": true,
        "desktopOrigin": next_policy.stripped_desktop_origin(),
        "loopbackOrigin": next_policy.loopback_origin(),
    });
    let _ = write_json_response(stream, 200, "OK", cors, &response);
}

fn handle_sse(
    stream: &mut HttpStream,
    cors: Option<&str>,
    ctx: &HttpContext,
    http_permit: HttpWorkerPermit,
    last_event_id: Option<u64>,
) {
    use crate::event_bus::WaitResult;
    let Some(_sse_permit) = ctx.drain.try_acquire_sse(MAX_SSE_WORKERS) else {
        let _ = write_json_response(
            stream,
            503,
            "Service Unavailable",
            cors,
            &json!({ "ok": false, "code": "SSE_LIMIT_REACHED", "error": "too many active SSE clients" }),
        );
        return;
    };

    drop(http_permit);
    let bus = &ctx.router.event_bus;
    let mut cursor = last_event_id.unwrap_or_else(|| bus.latest_id());
    if stream
        .set_write_timeout(Some(Duration::from_millis(500)))
        .is_err()
    {
        return;
    }
    let mut header_block = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\nX-Accel-Buffering: no\r\n",
    );
    append_cors_headers(&mut header_block, cors);
    header_block.push_str("\r\n");

    if stream.write_all(header_block.as_bytes()).is_err() {
        return;
    }
    if stream
        .write_all(b"event: ready\ndata: {\"ok\":true}\n\n")
        .is_err()
        || stream.flush().is_err()
    {
        return;
    }

    let mut last_beat = Instant::now();
    loop {
        match bus.wait_after(
            cursor,
            &ctx.shutdown,
            ctx.sse_heartbeat.saturating_sub(last_beat.elapsed()),
        ) {
            WaitResult::Shutdown => return,
            WaitResult::Events(events) => {
                for item in events {
                    if ctx.shutdown.load(Ordering::Acquire) {
                        return;
                    }
                    let frame = format!(
                        "id: {}\nevent: {}\ndata: {}\n\n",
                        item.id, item.event, item.data
                    );
                    if stream.write_all(frame.as_bytes()).is_err() {
                        return;
                    }
                    cursor = item.id;
                }
            }
            WaitResult::Resync { latest_id } => {
                let data = json!({"latestEventId":latest_id});
                if stream
                    .write_all(format!("event: resync\ndata: {data}\n\n").as_bytes())
                    .is_err()
                {
                    return;
                }
                cursor = latest_id;
            }
            WaitResult::Heartbeat => {}
        }
        if last_beat.elapsed() >= ctx.sse_heartbeat {
            if stream.write_all(b": keepalive\n\n").is_err() {
                return;
            }
            last_beat = Instant::now();
        }
    }
}

fn read_http_head(stream: &mut HttpStream, deadline: Instant) -> Result<ParsedHead, ParseError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];

    let header_end = loop {
        if let Some(pos) = find_header_terminator(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(ParseError::HeadersTooLarge);
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(ParseError::Timeout);
        };
        if remaining.is_zero() {
            return Err(ParseError::Timeout);
        }
        let _ = stream.set_read_timeout(Some(remaining));
        let max_read = (MAX_HEADER_BYTES - buf.len()).min(chunk.len());
        match stream.read(&mut chunk[..max_read]) {
            Ok(0) => {
                if buf.is_empty() {
                    return Err(ParseError::Closed);
                }
                return Err(ParseError::BadRequest(
                    "unexpected EOF while reading headers",
                ));
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                return Err(ParseError::Timeout);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ParseError::Closed),
        }
    };

    let (header_bytes, leftover_slice) = (&buf[..header_end], &buf[header_end + 4..]);
    let header_text = std::str::from_utf8(header_bytes)
        .map_err(|_| ParseError::BadRequest("invalid UTF-8 headers"))?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or(ParseError::BadRequest("missing request line"))?;
    let mut parts = request_line.split(' ');
    let method = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(ParseError::BadRequest("missing HTTP method"))?
        .to_owned();
    let target = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(ParseError::BadRequest("missing HTTP target"))?;
    let version = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or(ParseError::BadRequest("missing HTTP version"))?;
    if parts.next().is_some() || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(ParseError::BadRequest("unsupported HTTP request line"));
    }

    let path = target.split('?').next().unwrap_or(target).to_owned();

    let mut last_event_id = target.split_once('?').and_then(|(_, query)| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix("lastEventId=")?.parse::<u64>().ok())
    });
    let mut origin_headers = Vec::new();
    let mut token_headers = Vec::new();
    let mut content_length_headers = Vec::new();
    let mut transfer_encoding_headers = Vec::new();
    let mut header_count = 0usize;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        header_count += 1;
        if header_count > MAX_HEADERS {
            return Err(ParseError::HeadersTooLarge);
        }
        let Some((raw_name, raw_val)) = line.split_once(':') else {
            return Err(ParseError::BadRequest("malformed HTTP header"));
        };
        if raw_name.is_empty()
            || raw_name
                .bytes()
                .any(|b| b <= 0x20 || b == 0x7f || b == b'\t')
        {
            return Err(ParseError::BadRequest("invalid HTTP header name"));
        }
        let name = raw_name.to_ascii_lowercase();
        let val = raw_val.trim().to_owned();
        match name.as_str() {
            "last-event-id" => last_event_id = val.parse::<u64>().ok().or(last_event_id),
            "origin" => origin_headers.push(val),
            "x-t3-hud-token" => token_headers.push(val),
            "content-length" => content_length_headers.push(val),
            "transfer-encoding" => transfer_encoding_headers.push(val),
            _ => {}
        }
    }

    Ok(ParsedHead {
        method,
        path,
        last_event_id,
        origin_headers,
        token_headers,
        content_length_headers,
        transfer_encoding_headers,
        leftover: leftover_slice.to_vec(),
    })
}

fn resolve_body_framing(head: &ParsedHead) -> Result<BodyFraming, ParseError> {
    if head.content_length_headers.len() > 1 {
        return Err(ParseError::BadRequest("duplicate Content-Length headers"));
    }
    if head.transfer_encoding_headers.len() > 1 {
        return Err(ParseError::BadRequest(
            "duplicate Transfer-Encoding headers",
        ));
    }
    if !head.transfer_encoding_headers.is_empty() && !head.content_length_headers.is_empty() {
        return Err(ParseError::BadRequest(
            "conflicting Transfer-Encoding and Content-Length",
        ));
    }

    if let Some(raw_te) = head.transfer_encoding_headers.first() {
        let tokens: Vec<String> = raw_te
            .split(',')
            .map(|tok| tok.trim().to_ascii_lowercase())
            .collect();
        if tokens.len() != 1 || tokens[0] != "chunked" {
            return Err(ParseError::BadRequest("unsupported Transfer-Encoding"));
        }
        return Ok(BodyFraming::Chunked);
    }

    if let Some(raw_cl) = head.content_length_headers.first() {
        if raw_cl.is_empty() || !raw_cl.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ParseError::BadRequest("invalid Content-Length"));
        }
        let parsed_len = raw_cl
            .parse::<usize>()
            .map_err(|_| ParseError::BadRequest("invalid Content-Length"))?;
        if parsed_len > MAX_BODY_BYTES {
            return Err(ParseError::PayloadTooLarge);
        }
        return Ok(BodyFraming::ContentLength(parsed_len));
    }

    Ok(BodyFraming::Empty)
}

fn read_http_body(
    stream: &mut HttpStream,
    framing: BodyFraming,
    leftover: &[u8],
    deadline: Instant,
) -> Result<Vec<u8>, ParseError> {
    match framing {
        BodyFraming::Empty => Ok(Vec::new()),
        BodyFraming::Chunked => read_chunked_body(stream, leftover, deadline),
        BodyFraming::ContentLength(len) => {
            let mut body = Vec::with_capacity(len.min(64 * 1024));
            let initial_take = leftover.len().min(len);
            body.extend_from_slice(&leftover[..initial_take]);
            let mut chunk = [0u8; 4096];
            while body.len() < len {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(ParseError::Timeout);
                };
                if remaining.is_zero() {
                    return Err(ParseError::Timeout);
                }
                let _ = stream.set_read_timeout(Some(remaining));
                let need = (len - body.len()).min(chunk.len());
                match stream.read(&mut chunk[..need]) {
                    Ok(0) => {
                        return Err(ParseError::BadRequest("unexpected EOF while reading body"));
                    }
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                    Err(err)
                        if err.kind() == io::ErrorKind::WouldBlock
                            || err.kind() == io::ErrorKind::TimedOut =>
                    {
                        return Err(ParseError::Timeout);
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return Err(ParseError::Closed),
                }
            }
            Ok(body)
        }
    }
}

fn read_chunked_body(
    stream: &mut HttpStream,
    initial: &[u8],
    deadline: Instant,
) -> Result<Vec<u8>, ParseError> {
    let mut raw = initial.to_vec();
    let mut out = Vec::new();
    let mut cursor = 0usize;

    loop {
        // Read chunk-size line terminated by CRLF.
        let line_end = loop {
            if let Some(rel) = find_crlf(&raw[cursor..]) {
                break cursor + rel;
            }
            if raw.len().saturating_sub(cursor) > 1024 {
                return Err(ParseError::BadRequest("invalid chunk size line"));
            }
            read_more_into(stream, &mut raw, deadline)?;
        };
        let size_line = std::str::from_utf8(&raw[cursor..line_end])
            .map_err(|_| ParseError::BadRequest("invalid UTF-8 chunk size"))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty() || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ParseError::BadRequest("invalid hex chunk size"));
        }
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| ParseError::BadRequest("invalid hex chunk size"))?;
        cursor = line_end + 2;

        if chunk_len == 0 {
            // RFC 9112 §7.1: MUST read trailer-section until the terminating empty line `\r\n`
            // (with an 8 KiB total trailer cap). Early EOF MUST fail closed with 400.
            let mut trailer_bytes: usize = 0;
            loop {
                let trailer_end = loop {
                    if let Some(rel) = find_crlf(&raw[cursor..]) {
                        break cursor + rel;
                    }
                    let buffered = raw.len().saturating_sub(cursor);
                    if trailer_bytes.saturating_add(buffered) > MAX_TRAILER_BYTES {
                        return Err(ParseError::BadRequest("chunked trailer section too large"));
                    }
                    read_more_into(stream, &mut raw, deadline)?;
                };
                let line_len = trailer_end - cursor;
                trailer_bytes = trailer_bytes.saturating_add(line_len).saturating_add(2);
                if trailer_bytes > MAX_TRAILER_BYTES {
                    return Err(ParseError::BadRequest("chunked trailer section too large"));
                }
                cursor = trailer_end + 2;
                if line_len == 0 {
                    return Ok(out);
                }
                if cursor > 8192 {
                    raw.drain(..cursor);
                    cursor = 0;
                }
            }
        }

        if out.len().saturating_add(chunk_len) > MAX_BODY_BYTES {
            return Err(ParseError::PayloadTooLarge);
        }

        let needed = cursor.saturating_add(chunk_len).saturating_add(2);
        while raw.len() < needed {
            read_more_into(stream, &mut raw, deadline)?;
        }
        if &raw[cursor + chunk_len..cursor + chunk_len + 2] != b"\r\n" {
            return Err(ParseError::BadRequest("missing CRLF after chunk payload"));
        }
        out.extend_from_slice(&raw[cursor..cursor + chunk_len]);
        cursor += chunk_len + 2;

        // Periodically compact consumed prefix.
        if cursor > 8192 {
            raw.drain(..cursor);
            cursor = 0;
        }
    }
}

fn read_more_into(
    stream: &mut HttpStream,
    buf: &mut Vec<u8>,
    deadline: Instant,
) -> Result<(), ParseError> {
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return Err(ParseError::Timeout);
    };
    if remaining.is_zero() {
        return Err(ParseError::Timeout);
    }
    let _ = stream.set_read_timeout(Some(remaining));
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => return Err(ParseError::BadRequest("unexpected EOF in chunked body")),
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                return Ok(());
            }
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                return Err(ParseError::Timeout);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ParseError::Closed),
        }
    }
}

fn find_header_terminator(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

fn append_cors_headers(buf: &mut String, cors: Option<&str>) {
    if let Some(origin) = cors {
        buf.push_str("Access-Control-Allow-Origin: ");
        buf.push_str(origin);
        buf.push_str(
            "\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, X-T3-Hud-Token, Last-Event-ID\r\nAccess-Control-Allow-Private-Network: true\r\nVary: Origin\r\n",
        );
    }
}

fn write_empty_response<W: Write>(
    mut stream: W,
    status: u16,
    reason: &str,
    cors: Option<&str>,
) -> io::Result<()> {
    let mut resp =
        format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n");
    append_cors_headers(&mut resp, cors);
    resp.push_str("\r\n");
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

fn write_json_response<W: Write>(
    mut stream: W,
    status: u16,
    reason: &str,
    cors: Option<&str>,
    body_val: &Value,
) -> io::Result<()> {
    let body = serde_json::to_vec(body_val).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    append_cors_headers(&mut head, cors);
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::{
        DaemonRuntimeMeta, GuardianDispatch, HubRouterServices, QuotaDispatch,
        TelemetryGuardDispatch, UpdaterDispatch,
    };
    use std::fs;
    use std::net::Shutdown;
    use std::path::{Path, PathBuf};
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

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("t3h-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_test_router(root: &Path) -> T3Result<Arc<HubRouter>> {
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
            "env-http-test",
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
            GuardianConfig::with_home_dir(root, 501),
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
            socket_path: root.join("hubd.sock"),
            http_url: "http://127.0.0.1:0".to_owned(),
            token: "tok".to_owned(),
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

    fn send_raw_and_read(
        addr: SocketAddr,
        raw: &str,
        half_close_write: bool,
    ) -> T3Result<(u16, String)> {
        let mut stream = TcpStream::connect(addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.write_all(raw.as_bytes())?;
        stream.flush()?;
        if half_close_write {
            let _ = stream.shutdown(Shutdown::Write);
        }
        let mut resp = String::new();
        let _ = stream.read_to_string(&mut resp)?;
        let (head, body) = resp
            .split_once("\r\n\r\n")
            .ok_or_else(|| T3Error::Protocol(format!("malformed response: {resp}")))?;
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split(' ').nth(1))
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| T3Error::Protocol("missing status".to_owned()))?;
        Ok((status, body.to_owned()))
    }

    #[test]
    fn busy_reply_times_out_on_a_full_send_buffer() -> io::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let _unread = TcpStream::connect(listener.local_addr()?)?;
        let (mut stream, _) = listener.accept()?;
        // Establish real backpressure first. A small 503 normally fits even if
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
        assert!(reject_overload(&stream).is_err_and(|e| blocked(&e)));
        let timeout = stream
            .write_timeout()?
            .ok_or_else(|| io::Error::other("missing write timeout"))?;
        assert!(timeout >= Duration::from_millis(90) && timeout <= Duration::from_millis(120));
        Ok(())
    }

    #[test]
    fn sse_delivers_live_config_and_replays_header_query_and_resync() -> T3Result<()> {
        use std::io::BufRead;
        fn frame(reader: &mut io::BufReader<TcpStream>) -> io::Result<String> {
            let mut data = String::new();
            loop {
                let n = reader.read_line(&mut data)?;
                assert_ne!(n, 0);
                if n == 1 || data.ends_with("\r\n\r\n") {
                    return Ok(data);
                }
            }
        }
        let dir = TestDir::new("sse-replay")?;
        let token = "a".repeat(64);
        let router = make_test_router(&dir.0)?;
        let server = HttpServerHandle::start(
            0,
            token.clone(),
            Arc::new(RwLock::new(OriginPolicy::new(None, None))),
            Arc::clone(&router),
            None,
            Arc::new(AtomicBool::new(false)),
        )?;
        let connect = |query: &str, header: &str| -> io::Result<_> {
            let mut stream = TcpStream::connect(server.local_addr())?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            write!(
                stream,
                "GET /events{query} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\n{header}\r\n"
            )?;
            let mut reader = io::BufReader::new(stream);
            assert!(frame(&mut reader)?.contains("text/event-stream"));
            assert_eq!(frame(&mut reader)?, "event: ready\ndata: {\"ok\":true}\n\n");
            Ok(reader)
        };
        let mut live = connect("", "")?;
        assert_eq!(
            router.dispatch("hub:config:set", json!({"updateFeedUrl":"invalid"}), false)["ok"],
            false
        );
        assert_eq!(
            router.dispatch("hub:config:set", json!({"defaultLang":"en"}), false)["ok"],
            true
        );
        assert_eq!(
            frame(&mut live)?,
            "id: 1\nevent: config:updated\ndata: {\"action\":\"hub:config:set\"}\n\n"
        );
        drop(live);
        router.event_bus.publish("plan:changed", json!({"n":2}));
        let expected = "id: 2\nevent: plan:changed\ndata: {\"n\":2}\n\n";
        assert_eq!(
            frame(&mut connect("?lastEventId=0", "Last-Event-ID: 1\r\n")?)?,
            expected
        );
        assert_eq!(frame(&mut connect("?lastEventId=1", "")?)?, expected);
        for _ in 0..256 {
            router.event_bus.publish("test", Value::Null);
        }
        let mut stale = connect("", "last-event-id: 1\r\n")?;
        assert_eq!(
            frame(&mut stale)?,
            "event: resync\ndata: {\"latestEventId\":258}\n\n"
        );
        router.event_bus.publish("test", Value::Null);
        assert_eq!(frame(&mut stale)?, "id: 259\nevent: test\ndata: null\n\n");
        let start = Instant::now();
        server.shutdown();
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(server.drain.counts.lock().ok().map(|v| *v), Some((0, 0)));
        Ok(())
    }

    #[test]
    fn eight_sse_clients_leave_sixteen_http_slots_and_overload_does_not_stall_accept()
    -> T3Result<()> {
        use std::io::BufRead;
        let dir = TestDir::new("full")?;
        let token = "a".repeat(64);
        let server = HttpServerHandle::start(
            0,
            token.clone(),
            Arc::new(RwLock::new(OriginPolicy::new(None, None))),
            make_test_router(&dir.0)?,
            None,
            Arc::new(AtomicBool::new(false)),
        )?;
        let connect = || -> io::Result<TcpStream> {
            let s = TcpStream::connect(server.local_addr())?;
            s.set_read_timeout(Some(Duration::from_secs(2)))?;
            Ok(s)
        };
        let mut events = Vec::new();
        for _ in 0..8 {
            let mut stream = connect()?;
            write!(
                stream,
                "GET /events HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\n\r\n"
            )?;
            let mut reader = io::BufReader::new(stream);
            let mut line = String::new();
            while !line.contains("event: ready") {
                assert_ne!(reader.read_line(&mut line)?, 0);
            }
            events.push(reader);
        }
        assert_eq!(server.drain.counts.lock().ok().map(|v| *v), Some((0, 8)));
        let clients = (0..16).map(|_| connect()).collect::<io::Result<Vec<_>>>()?;
        // Leave the 17th peer unread and verify the next connection is still accepted.
        let mut stalled = connect()?;
        let mut next = connect()?;
        for peer in [&mut next, &mut stalled] {
            let mut response = String::new();
            peer.read_to_string(&mut response)?;
            assert!(response.starts_with("HTTP/1.1 503 "));
            assert!(response.contains("SERVER_BUSY"));
        }
        assert_eq!(server.drain.counts.lock().ok().map(|v| *v), Some((16, 8)));
        drop(clients);
        server.shutdown();
        assert_eq!(server.drain.counts.lock().ok().map(|v| *v), Some((0, 0)));
        Ok(())
    }

    #[test]
    fn auth_rejects_before_reading_hanging_or_huge_body() -> T3Result<()> {
        let dir = TestDir::new("preauth")?;
        let router = make_test_router(&dir.0)?;
        let policy = Arc::new(RwLock::new(OriginPolicy::new(None, None)));
        let shutdown = Arc::new(AtomicBool::new(false));
        let token = "a".repeat(64);
        let server = HttpServerHandle::start(0, token.clone(), policy, router, None, shutdown)?;

        // 1. Missing token + declared 50 MiB hanging body (never sent!) MUST return 403 immediately.
        let t0 = Instant::now();
        let (status, _) = send_raw_and_read(
            server.local_addr(),
            "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 52428800\r\n\r\n",
            false,
        )?;
        assert_eq!(status, 403);
        assert!(t0.elapsed() < Duration::from_secs(1));

        // 2. Illegal Origin + valid token + hanging chunked body MUST return 403 immediately.
        let t1 = Instant::now();
        let (status, _) = send_raw_and_read(
            server.local_addr(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://evil.example:5173\r\nX-T3-Hud-Token: {token}\r\nTransfer-Encoding: chunked\r\n\r\n"
            ),
            false,
        )?;
        assert_eq!(status, 403);
        assert!(t1.elapsed() < Duration::from_secs(1));

        server.shutdown();
        Ok(())
    }

    #[test]
    fn strict_framing_rejects_smuggling_and_truncated_chunked_without_dispatch() -> T3Result<()> {
        let dir = TestDir::new("framing")?;
        let proj = dir.0.join("proj");
        fs::create_dir_all(&proj)?;
        let router = make_test_router(&dir.0)?;
        let policy = Arc::new(RwLock::new(OriginPolicy::new(None, None)));
        let shutdown = Arc::new(AtomicBool::new(false));
        let token = "b".repeat(64);
        let server = HttpServerHandle::start(
            0,
            token.clone(),
            policy,
            Arc::clone(&router),
            None,
            shutdown,
        )?;

        let payload = r#"{"action":"daemon:health","payload":{}}"#;

        // 1. Duplicate Content-Length (even identical values) -> 400
        let (s, _) = send_raw_and_read(
            server.local_addr(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\nContent-Length: {n}\r\nContent-Length: {n}\r\n\r\n{payload}",
                n = payload.len()
            ),
            true,
        )?;
        assert_eq!(s, 400);

        // 2. Duplicate Transfer-Encoding -> 400
        let (s, _) = send_raw_and_read(
            server.local_addr(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{payload}\r\n0\r\n\r\n",
                payload.len()
            ),
            true,
        )?;
        assert_eq!(s, 400);

        // 3. Non-exact Transfer-Encoding (substring / multi-coding) -> 400
        for bad_te in [
            "notchunked",
            "gzip, chunked",
            "chunked, chunked",
            "x-chunked",
        ] {
            let (s, _) = send_raw_and_read(
                server.local_addr(),
                &format!(
                    "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\nTransfer-Encoding: {bad_te}\r\n\r\n{:x}\r\n{payload}\r\n0\r\n\r\n",
                    payload.len()
                ),
                true,
            )?;
            assert_eq!(s, 400, "expected 400 for Transfer-Encoding: {bad_te}");
        }

        // 4. Both Transfer-Encoding and Content-Length -> 400
        let (s, _) = send_raw_and_read(
            server.local_addr(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\n\r\n0\r\n\r\n",
                payload.len()
            ),
            true,
        )?;
        assert_eq!(s, 400);

        // 5. Truncated chunked body (EOF right after `0\r\n`, missing final `\r\n`) -> 400
        //    AND write RPC (`board:update`) MUST NOT be dispatched!
        let write_payload = json!({
            "action": "board:update",
            "payload": {
                "threadId": "thr-truncated-chunk",
                "projectRoot": proj.to_string_lossy(),
                "title": "Must Not Persist",
                "steps": [{ "text": "Ghost step", "status": "pending" }]
            }
        })
        .to_string();
        let truncated_req = format!(
            "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{write_payload}\r\n0\r\n",
            write_payload.len()
        );
        let (s, _) = send_raw_and_read(server.local_addr(), &truncated_req, true)?;
        assert_eq!(s, 400);

        // Verify board:update did NOT execute.
        let snap = router.dispatch(
            "board:get",
            json!({ "threadId": "thr-truncated-chunk", "projectRoot": proj.to_string_lossy() }),
            false,
        );
        assert_eq!(snap["steps"].as_array().map_or(0, Vec::len), 0);

        // 6. Valid chunked body with trailer lines terminated by `\r\n` succeeds -> 200.
        let with_trailer = format!(
            "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{payload}\r\n0\r\nX-Trailer: ok\r\n\r\n",
            payload.len()
        );
        let (s, body) = send_raw_and_read(server.local_addr(), &with_trailer, true)?;
        assert_eq!(s, 200);
        assert!(body.contains("\"ok\":true"));

        // 7. Oversized chunked trailer (> 8 KiB) -> 400.
        let huge_trailer = "X-Pad: ".to_owned() + &"a".repeat(MAX_TRAILER_BYTES + 64);
        let oversized_trailer = format!(
            "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{payload}\r\n0\r\n{huge_trailer}\r\n\r\n",
            payload.len()
        );
        let (s, _) = send_raw_and_read(server.local_addr(), &oversized_trailer, true)?;
        assert_eq!(s, 400);

        server.shutdown();
        Ok(())
    }

    #[test]
    fn reload_publish_failure_returns_500_and_retains_previous_origin_policy() -> T3Result<()> {
        let dir = TestDir::new("reload-fail")?;
        let router = make_test_router(&dir.0)?;
        let policy = Arc::new(RwLock::new(OriginPolicy::new(
            None,
            Some("http://127.0.0.1:5173"),
        )));
        let shutdown = Arc::new(AtomicBool::new(false));
        let token = "c".repeat(64);

        let failing_cb: OriginChangedCallback = Arc::new(|_| {
            Err(T3Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "simulated read-only run_dir",
            )))
        });

        let server = HttpServerHandle::start(
            0,
            token.clone(),
            Arc::clone(&policy),
            router,
            Some(failing_cb),
            shutdown,
        )?;

        let reload_body = r#"{"loopbackOrigin":"http://127.0.0.1:5999"}"#;
        let (status, body) = send_raw_and_read(
            server.local_addr(),
            &format!(
                "POST /reload HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {token}\r\nContent-Length: {}\r\n\r\n{reload_body}",
                reload_body.len()
            ),
            true,
        )?;
        assert_eq!(status, 500);
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["code"], "BRIDGE_PUBLISH_FAILED");

        // In-memory policy MUST still retain the old value (5173), NOT 5999!
        let snap = server.origin_policy_snapshot();
        assert_eq!(snap.loopback_origin(), Some("http://127.0.0.1:5173"));

        // Old origin still accepted; new origin still rejected with 403.
        let rpc_body = r#"{"action":"daemon:health","payload":{}}"#;
        let (s_old, _) = send_raw_and_read(
            server.local_addr(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://127.0.0.1:5173\r\nX-T3-Hud-Token: {token}\r\nContent-Length: {}\r\n\r\n{rpc_body}",
                rpc_body.len()
            ),
            true,
        )?;
        assert_eq!(s_old, 200);

        let (s_new, _) = send_raw_and_read(
            server.local_addr(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://127.0.0.1:5999\r\nX-T3-Hud-Token: {token}\r\nContent-Length: {}\r\n\r\n{rpc_body}",
                rpc_body.len()
            ),
            true,
        )?;
        assert_eq!(s_new, 403);

        server.shutdown();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unix_http_server_serves_rpc_reload_sse_without_tcp_and_cleans_up_socket() -> T3Result<()> {
        use std::io::BufRead;

        fn send_raw_unix_and_read(
            sock: &Path,
            raw: &str,
            half_close_write: bool,
        ) -> T3Result<(u16, String)> {
            let mut stream = UnixStream::connect(sock)?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            stream.write_all(raw.as_bytes())?;
            stream.flush()?;
            if half_close_write {
                let _ = stream.shutdown(Shutdown::Write);
            }
            let mut resp = String::new();
            let _ = stream.read_to_string(&mut resp)?;
            let (head, body) = resp
                .split_once("\r\n\r\n")
                .ok_or_else(|| T3Error::Protocol(format!("malformed response: {resp}")))?;
            let status: u16 = head
                .lines()
                .next()
                .and_then(|l| l.split(' ').nth(1))
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| T3Error::Protocol("missing status".to_owned()))?;
            Ok((status, body.to_owned()))
        }

        let dir = TestDir::new("uds-http")?;
        let router = make_test_router(&dir.0)?;
        let token = "d".repeat(64);

        // 1. Overlong socket path (> 103 bytes) is rejected cleanly without panic.
        let overlong = dir.0.join(format!("{}.sock", "x".repeat(110)));
        assert!(overlong.as_os_str().as_bytes().len() > MAX_UNIX_SOCK_PATH_BYTES);
        assert!(
            HttpServerHandle::start_unix(
                &overlong,
                token.clone(),
                Arc::new(RwLock::new(OriginPolicy::new(None, None))),
                Arc::clone(&router),
                None,
                Arc::new(AtomicBool::new(false)),
            )
            .is_err()
        );

        let sock_dir = dir.0.join("run");
        fs::create_dir_all(&sock_dir)?;
        fs::set_permissions(&sock_dir, fs::Permissions::from_mode(0o700))?;
        let sock_path = sock_dir.join("http.sock");

        // 2. Existing regular file at socket_path MUST NOT be deleted and MUST return Err.
        fs::write(&sock_path, b"regular-file")?;
        assert!(
            HttpServerHandle::start_unix(
                &sock_path,
                token.clone(),
                Arc::new(RwLock::new(OriginPolicy::new(None, None))),
                Arc::clone(&router),
                None,
                Arc::new(AtomicBool::new(false)),
            )
            .is_err()
        );
        assert_eq!(fs::read(&sock_path)?, b"regular-file");
        fs::remove_file(&sock_path)?;

        // 3. Stale dead Unix socket IS safely cleaned up on bind.
        {
            let stale = UnixListener::bind(&sock_path)?;
            drop(stale);
        }
        assert!(sock_path.exists());

        let reload_hits = Arc::new(AtomicUsize::new(0));
        let reload_hits_cb = Arc::clone(&reload_hits);
        let on_changed: OriginChangedCallback = Arc::new(move |_| {
            reload_hits_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });

        let server = HttpServerHandle::start_unix(
            &sock_path,
            token.clone(),
            Arc::new(RwLock::new(OriginPolicy::new(None, None))),
            Arc::clone(&router),
            Some(on_changed),
            Arc::new(AtomicBool::new(false)),
        )?;

        // Pure UDS mode binds ZERO TCP port: url() is empty, local_addr().port() == 0, socket_path is Some.
        assert_eq!(server.url(), "");
        assert_eq!(server.local_addr().port(), 0);
        assert_eq!(server.socket_path(), Some(sock_path.as_path()));
        let mode = fs::symlink_metadata(&sock_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // 4. Competing start_unix on active socket is rejected WITHOUT deleting active socket!
        assert!(
            HttpServerHandle::start_unix(
                &sock_path,
                token.clone(),
                Arc::new(RwLock::new(OriginPolicy::new(None, None))),
                Arc::clone(&router),
                None,
                Arc::new(AtomicBool::new(false)),
            )
            .is_err()
        );
        assert!(sock_path.exists());

        // 5. Auth check (missing X-T3-Hud-Token -> 403) & valid POST /hub-rpc -> 200.
        let rpc_body = r#"{"action":"daemon:health","payload":{}}"#;
        let (s_unauth, _) = send_raw_unix_and_read(
            &sock_path,
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{rpc_body}",
                rpc_body.len()
            ),
            true,
        )?;
        assert_eq!(s_unauth, 403);

        let (s_rpc, body_rpc) = send_raw_unix_and_read(
            &sock_path,
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: localhost\r\nX-T3-Hud-Token: {token}\r\nContent-Length: {}\r\n\r\n{rpc_body}",
                rpc_body.len()
            ),
            true,
        )?;
        assert_eq!(s_rpc, 200);
        let v_rpc: Value =
            serde_json::from_str(&body_rpc).map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(v_rpc["ok"], true);

        // 6. POST /reload updates OriginPolicy & fires callback.
        let reload_body = r#"{"loopbackOrigin":"http://127.0.0.1:5173"}"#;
        let (s_rel, _) = send_raw_unix_and_read(
            &sock_path,
            &format!(
                "POST /reload HTTP/1.1\r\nHost: localhost\r\nX-T3-Hud-Token: {token}\r\nContent-Length: {}\r\n\r\n{reload_body}",
                reload_body.len()
            ),
            true,
        )?;
        assert_eq!(s_rel, 200);
        assert_eq!(reload_hits.load(Ordering::SeqCst), 1);

        // 7. GET /events SSE over Unix socket streams `event: ready` and live events.
        let mut sse_conn = UnixStream::connect(&sock_path)?;
        sse_conn.set_read_timeout(Some(Duration::from_secs(2)))?;
        write!(
            sse_conn,
            "GET /events HTTP/1.1\r\nHost: localhost\r\nX-T3-Hud-Token: {token}\r\n\r\n"
        )?;
        let mut sse_reader = io::BufReader::new(sse_conn);
        let mut sse_banner = String::new();
        while !sse_banner.contains("event: ready") {
            let n = sse_reader.read_line(&mut sse_banner)?;
            assert_ne!(n, 0);
        }
        router
            .event_bus
            .publish("plan:changed", json!({"uds": true}));
        let mut event_frame = String::new();
        while !event_frame.contains("event: plan:changed") {
            let n = sse_reader.read_line(&mut event_frame)?;
            assert_ne!(n, 0);
        }

        // 8. Shutdown wakes SSE + accept loop and deletes http.sock cleanly.
        server.shutdown();
        assert!(!sock_path.exists(), "http.sock must be removed on shutdown");
        assert_eq!(server.drain.counts.lock().ok().map(|v| *v), Some((0, 0)));
        Ok(())
    }
}
