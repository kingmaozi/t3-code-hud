//! Real host hot-reload controller (`DaemonUpdaterRuntime`) implementing
//! [`t3_control::UpdaterRuntime`] for `hub:update:apply`.
//!
//! Reads live runtime discovery files (`active.pid`, `rpc-<pid>.json`,
//! `hub-bridge-<pid>.json` / `hub-bridge.json`) safely via [`SafePathGuard`],
//! checks Electron main `/admin/status`, coordinates `/reload` + `/admin/reload-ui`,
//! and supports deterministic unit tests via [`HttpTransport`] injection.

use crate::daemon::is_pid_alive;
use crate::router::DaemonRuntimeMeta;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use t3_control::{
    BridgeInfo, CurlStdinTransport, HttpMethod, HttpRequest, HttpTransport, MAX_ASSET_BYTES,
    ParsedUrl, UpdaterRuntime, assemble_renderer, read_installed_version,
};
use t3_core::{SafePathGuard, T3Error, T3Result, sha256_hex};

const RUNTIME_HTTP_TIMEOUT: Duration = Duration::from_secs(7);
const MAX_RUNTIME_HTTP_BYTES: usize = 256 * 1024;
const MAX_DISCOVERY_JSON_BYTES: u64 = 32 * 1024;

#[derive(Debug, Clone)]
struct MainEndpoint {
    pid: u32,
    url: String,
    admin_token: String,
}

#[derive(Debug, Clone)]
struct BridgeEndpoint {
    pid: u32,
    watch_pid: u32,
    url: String,
    http_socket_path: Option<PathBuf>,
    token: String,
}

#[derive(Debug, Clone)]
struct LiveHudEndpoints {
    main: MainEndpoint,
    bridge: BridgeEndpoint,
}

/// Real [`UpdaterRuntime`] wired into [`crate::daemon::HubDaemon`].
pub struct DaemonUpdaterRuntime<T: HttpTransport = CurlStdinTransport> {
    plugin_dir: PathBuf,
    watch_pid: Option<u32>,
    meta: Arc<RwLock<DaemonRuntimeMeta>>,
    transport: T,
    pid_alive: Arc<dyn Fn(u32) -> bool + Send + Sync>,
}

impl DaemonUpdaterRuntime<CurlStdinTransport> {
    /// Creates a production [`DaemonUpdaterRuntime`] backed by [`CurlStdinTransport`]
    /// and OS `kill(pid, 0)` liveness checks.
    #[must_use]
    pub fn new(
        plugin_dir: PathBuf,
        watch_pid: Option<u32>,
        meta: Arc<RwLock<DaemonRuntimeMeta>>,
    ) -> Self {
        Self::with_transport(
            plugin_dir,
            watch_pid,
            meta,
            CurlStdinTransport::default(),
            Arc::new(is_pid_alive),
        )
    }
}

impl<T: HttpTransport> DaemonUpdaterRuntime<T> {
    /// Creates a [`DaemonUpdaterRuntime`] with an injectable HTTP transport and PID
    /// liveness predicate for zero-network, zero-IPC unit testing.
    #[must_use]
    pub fn with_transport(
        plugin_dir: PathBuf,
        watch_pid: Option<u32>,
        meta: Arc<RwLock<DaemonRuntimeMeta>>,
        transport: T,
        pid_alive: Arc<dyn Fn(u32) -> bool + Send + Sync>,
    ) -> Self {
        Self {
            plugin_dir,
            watch_pid,
            meta,
            transport,
            pid_alive,
        }
    }

    /// Reads and validates the live Electron main + bridge discovery records
    /// from `<plugin_dir>/run/`.
    fn read_live_endpoints(&self) -> T3Result<LiveHudEndpoints> {
        let run_dir = self.plugin_dir.join("run");
        let run_guard = SafePathGuard::open_existing_dir_no_follow(&run_dir)
            .map_err(|_| hud_unavailable("HUD run directory is unavailable"))?;

        let pid_bytes = run_guard
            .read_regular_limited(Path::new("active.pid"), 64)
            .map_err(|_| hud_unavailable("active.pid is unavailable"))?;
        let pid_text = std::str::from_utf8(&pid_bytes)
            .map_err(|_| hud_unavailable("active.pid is not UTF-8"))?
            .trim();
        if pid_text.is_empty()
            || pid_text.len() > 10
            || !pid_text.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(hud_unavailable("active.pid is invalid"));
        }
        let pid: u32 = pid_text
            .parse()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| hud_unavailable("active.pid is out of range"))?;

        if let Some(expected) = self.watch_pid.filter(|&p| p > 0)
            && expected != pid
        {
            return Err(hud_unavailable(
                "active.pid does not match watched host PID",
            ));
        }

        let rpc_name = format!("rpc-{pid}.json");
        let rpc_bytes = run_guard
            .read_regular_limited(Path::new(&rpc_name), MAX_DISCOVERY_JSON_BYTES)
            .map_err(|_| hud_unavailable("main RPC discovery file is unavailable"))?;
        let main_val: Value = serde_json::from_slice(&rpc_bytes)
            .map_err(|_| hud_unavailable("main RPC discovery JSON is invalid"))?;
        let main_pid = main_val
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let main_url = main_val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let main_token = main_val
            .get("adminToken")
            .or_else(|| main_val.get("token"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if main_pid != pid || !is_valid_loopback_endpoint(&main_url, &main_token) {
            return Err(hud_unavailable("main RPC endpoint failed validation"));
        }

        let bridge = read_matching_bridge(&run_guard, pid)
            .or_else(|| self.fallback_daemon_bridge(pid))
            .ok_or_else(|| hud_unavailable("bridge discovery record is unavailable"))?;
        if bridge.watch_pid != pid
            || bridge.pid == 0
            || bridge.pid == pid
            || !bridge_endpoint_valid(&bridge)
        {
            return Err(hud_unavailable("bridge endpoint failed validation"));
        }

        if !(self.pid_alive)(pid) || !(self.pid_alive)(bridge.pid) {
            return Err(hud_unavailable("HUD host or bridge process is not alive"));
        }

        Ok(LiveHudEndpoints {
            main: MainEndpoint {
                pid: main_pid,
                url: main_url,
                admin_token: main_token,
            },
            bridge,
        })
    }

    fn fallback_daemon_bridge(&self, watch_pid: u32) -> Option<BridgeEndpoint> {
        let meta = self.meta.read().ok()?;
        let candidate = if is_valid_loopback_endpoint(&meta.http_url, &meta.token) {
            BridgeEndpoint {
                pid: meta.pid,
                watch_pid,
                url: meta.http_url.clone(),
                http_socket_path: None,
                token: meta.token.clone(),
            }
        } else if meta.http_url.is_empty() {
            BridgeEndpoint {
                pid: meta.pid,
                watch_pid,
                url: String::new(),
                http_socket_path: meta.http_socket_path.clone(),
                token: meta.token.clone(),
            }
        } else {
            return None;
        };
        bridge_endpoint_valid(&candidate).then_some(candidate)
    }

    /// Assembles `<plugin_dir>/renderer-ui.js` from `renderer-base.js`,
    /// `hub-drawer-ui.js`, installed version, and current [`BridgeInfo`].
    pub fn assemble_current_renderer(&self) -> T3Result<String> {
        let plugin_guard = SafePathGuard::open_existing_dir_no_follow(&self.plugin_dir)?;
        let base_bytes = plugin_guard
            .read_regular_limited(Path::new("renderer-base.js"), MAX_ASSET_BYTES as u64)?;
        let base = String::from_utf8(base_bytes)
            .map_err(|_| T3Error::Protocol("renderer-base.js is not valid UTF-8".to_owned()))?;
        let drawer = match plugin_guard
            .read_regular_limited(Path::new("hub-drawer-ui.js"), MAX_ASSET_BYTES as u64)
        {
            Ok(bytes) => String::from_utf8(bytes).unwrap_or_default(),
            Err(_) => String::new(),
        };
        let version = read_installed_version(&self.plugin_dir);
        let bridge = self.bridge();
        Ok(assemble_renderer(
            &base,
            &drawer,
            version.as_deref(),
            bridge.as_ref(),
        ))
    }

    fn send_json(
        &self,
        base_url: &str,
        route: &str,
        method: HttpMethod,
        token: &str,
        body: Option<Value>,
    ) -> T3Result<Value> {
        let full_url = format!("{}{route}", base_url.trim_end_matches('/'));
        let mut req = match method {
            HttpMethod::Get => {
                HttpRequest::get(full_url, RUNTIME_HTTP_TIMEOUT, MAX_RUNTIME_HTTP_BYTES)
            }
            HttpMethod::Post => {
                let bytes = match body {
                    Some(v) => serde_json::to_vec(&v)
                        .map_err(|e| T3Error::Protocol(format!("serialize request failed: {e}")))?,
                    None => Vec::new(),
                };
                HttpRequest::post_json(
                    full_url,
                    bytes,
                    RUNTIME_HTTP_TIMEOUT,
                    MAX_RUNTIME_HTTP_BYTES,
                )
            }
        };
        req = req
            .with_header("X-T3-Hud-Token", token)
            .with_header("Content-Type", "application/json");

        // Older hosts restart rust-host even on uiOnly. Only the idempotent
        // runtime query may be retried, never either reload mutation.
        let mut remaining = if route == "/rpc" { 5 } else { 0 };
        let resp = loop {
            let result = self.transport.request(&req);
            let transient = match &result {
                Ok(response) => response.status == 503,
                Err(T3Error::Io(e)) => matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                ),
                Err(T3Error::Protocol(message)) => [7, 28, 52, 55, 56].iter().any(|code| {
                    message.starts_with(&format!("curl request failed (exit Some({code})):"))
                }),
                _ => false,
            };
            if !transient || remaining == 0 {
                break result.map_err(|_| hud_unavailable("HUD runtime HTTP request failed"))?;
            }
            remaining -= 1;
            std::thread::sleep(if cfg!(test) {
                Duration::ZERO
            } else {
                Duration::from_millis(200)
            });
        };
        if !resp.is_success() {
            return Err(hud_unavailable(
                "HUD runtime HTTP endpoint returned non-2xx",
            ));
        }
        let parsed: Value = serde_json::from_slice(&resp.body)
            .map_err(|_| hud_unavailable("HUD runtime HTTP response is not valid JSON"))?;
        if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(hud_unavailable(
                "HUD runtime HTTP response reported ok=false",
            ));
        }
        Ok(parsed)
    }

    fn check_main_status(&self, main: &MainEndpoint, require_not_loading: bool) -> T3Result<()> {
        let status = self.send_json(
            &main.url,
            "/admin/status",
            HttpMethod::Get,
            &main.admin_token,
            None,
        )?;
        let resp_pid = status
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        if resp_pid != Some(main.pid) {
            return Err(hud_unavailable("HUD main PID mismatch"));
        }
        if status.get("mounted").and_then(Value::as_bool) != Some(true) {
            return Err(hud_unavailable("HUD is not mounted"));
        }
        if has_nonempty_error(status.get("lastInjectError")) {
            return Err(hud_unavailable("HUD reported lastInjectError"));
        }
        if require_not_loading {
            let Some(windows) = status.get("windows").and_then(Value::as_array) else {
                return Err(hud_unavailable("HUD status missing windows list"));
            };
            if windows
                .iter()
                .any(|w| w.get("loading").and_then(Value::as_bool) == Some(true))
            {
                return Err(hud_unavailable("HUD window is currently loading"));
            }
        }
        Ok(())
    }
}

impl<T: HttpTransport> UpdaterRuntime for DaemonUpdaterRuntime<T> {
    fn bridge(&self) -> Option<BridgeInfo> {
        self.read_live_endpoints().ok().and_then(|rt| {
            (!rt.bridge.url.is_empty()).then_some(BridgeInfo {
                url: rt.bridge.url,
                token: rt.bridge.token,
            })
        })
    }

    fn ready(&self) -> T3Result<()> {
        let rt = self.read_live_endpoints()?;
        self.check_main_status(&rt.main, true)
    }

    fn reload(&self, expected_backend_hash: Option<&str>) -> T3Result<()> {
        let rt = self.read_live_endpoints()?;

        // Send `originOnly: true` so `hub-bridge.cjs` confirms bridge health without
        // sending SIGTERM to this in-flight Rust daemon before the update finishes.
        if !rt.bridge.url.is_empty() {
            let _ = self.send_json(
                &rt.bridge.url,
                "/reload",
                HttpMethod::Post,
                &rt.bridge.token,
                Some(json!({ "originOnly": true })),
            )?;
        } else if let Some(ref sock) = rt.bridge.http_socket_path {
            reload_via_unix_socket(sock, &rt.bridge.token)?;
        } else {
            return Err(hud_unavailable("bridge endpoint failed validation"));
        }

        // Hot updates replace JS and assets only. A full backend reload would
        // SIGTERM this rust-host mid-apply or mid-recovery, before journal cleanup.
        let reload_res = self.send_json(
            &rt.main.url,
            "/admin/reload-ui",
            HttpMethod::Post,
            &rt.main.admin_token,
            Some(json!({ "uiOnly": true })),
        )?;
        let results = reload_res
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| hud_unavailable("reload-ui missing results"))?;
        if results.is_empty()
            || results
                .iter()
                .any(|w| w.get("injected").and_then(Value::as_bool) != Some(true))
            || has_nonempty_error(reload_res.get("lastInjectError"))
        {
            return Err(hud_unavailable(
                "reload-ui did not confirm window injection",
            ));
        }

        if let Some(expected) = expected_backend_hash {
            let plugin_guard = SafePathGuard::open_existing_dir_no_follow(&self.plugin_dir)
                .map_err(|_| hud_unavailable("plugin directory unavailable for hash check"))?;
            let disk_hash = plugin_guard
                .read_regular_limited(Path::new("hub-bridge.cjs"), MAX_ASSET_BYTES as u64)
                .or_else(|_| {
                    plugin_guard
                        .read_regular_limited(Path::new("backend.cjs"), MAX_ASSET_BYTES as u64)
                })
                .map(|bytes| sha256_hex(&bytes))
                .map_err(|_| hud_unavailable("updated bridge file unreadable"))?;
            if disk_hash != expected {
                return Err(hud_unavailable("updated bridge SHA-256 mismatch"));
            }

            let main_rt = self.send_json(
                &rt.main.url,
                "/rpc",
                HttpMethod::Post,
                &rt.main.admin_token,
                Some(json!({ "method": "hubCall", "args": ["hub:update:runtime"] })),
            )?;
            let observed = main_rt
                .get("bridgeHash")
                .or_else(|| main_rt.get("backendHash"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if is_hex_64(observed) && observed != expected {
                return Err(hud_unavailable(
                    "main runtime reported mismatched bridge hash",
                ));
            }
        }

        self.check_main_status(&rt.main, false)
    }
}

fn read_matching_bridge(run_guard: &SafePathGuard, pid: u32) -> Option<BridgeEndpoint> {
    let per_pid = format!("hub-bridge-{pid}.json");
    for name in [per_pid.as_str(), "hub-bridge.json"] {
        let Ok(bytes) = run_guard.read_regular_limited(Path::new(name), MAX_DISCOVERY_JSON_BYTES)
        else {
            continue;
        };
        let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let watch_pid = val
            .get("watchPid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        if watch_pid != pid {
            continue;
        }
        let bpid = val
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let url = val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let token = val
            .get("token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let http_socket_path = val
            .get("httpSocketPath")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        return Some(BridgeEndpoint {
            pid: bpid,
            watch_pid,
            url,
            http_socket_path,
            token,
        });
    }
    None
}

fn bridge_endpoint_valid(b: &BridgeEndpoint) -> bool {
    if is_valid_loopback_endpoint(&b.url, &b.token) {
        return true;
    }
    b.url.is_empty()
        && !b.token.is_empty()
        && b.http_socket_path
            .as_ref()
            .is_some_and(|p| !p.as_os_str().is_empty())
}

#[cfg(unix)]
fn reload_via_unix_socket(sock: &Path, token: &str) -> T3Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    const RELOAD_BODY: &[u8] = br#"{"originOnly":true}"#;

    if sock.as_os_str().is_empty()
        || token.is_empty()
        || token.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
    {
        return Err(hud_unavailable("bridge UDS endpoint failed validation"));
    }

    let mut stream = UnixStream::connect(sock)
        .map_err(|_| hud_unavailable("HUD runtime HTTP request failed"))?;
    stream
        .set_read_timeout(Some(RUNTIME_HTTP_TIMEOUT))
        .map_err(|_| hud_unavailable("HUD runtime HTTP request failed"))?;
    stream
        .set_write_timeout(Some(RUNTIME_HTTP_TIMEOUT))
        .map_err(|_| hud_unavailable("HUD runtime HTTP request failed"))?;

    let head = format!(
        "POST /reload HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nX-T3-Hud-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        RELOAD_BODY.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(RELOAD_BODY))
        .and_then(|()| stream.flush())
        .map_err(|_| hud_unavailable("HUD runtime HTTP request failed"))?;

    let read_cap = u64::try_from(MAX_RUNTIME_HTTP_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut raw_resp = Vec::new();
    stream
        .take(read_cap)
        .read_to_end(&mut raw_resp)
        .map_err(|_| hud_unavailable("HUD runtime HTTP request failed"))?;
    if raw_resp.len() > MAX_RUNTIME_HTTP_BYTES {
        return Err(hud_unavailable(
            "HUD runtime HTTP response exceeded size limit",
        ));
    }

    let resp = t3_control::parse_curl_include_response(&raw_resp, MAX_RUNTIME_HTTP_BYTES)
        .map_err(|_| hud_unavailable("HUD runtime HTTP response is malformed"))?;
    if !resp.is_success() {
        return Err(hud_unavailable(
            "HUD runtime HTTP endpoint returned non-2xx",
        ));
    }
    let parsed: Value = serde_json::from_slice(&resp.body)
        .map_err(|_| hud_unavailable("HUD runtime HTTP response is not valid JSON"))?;
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(hud_unavailable(
            "HUD runtime HTTP response reported ok=false",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn reload_via_unix_socket(_sock: &Path, _token: &str) -> T3Result<()> {
    Err(hud_unavailable(
        "HUD runtime UDS HTTP transport is unsupported on this platform",
    ))
}

fn is_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_loopback_endpoint(url: &str, token: &str) -> bool {
    if !is_hex_64(token) {
        return false;
    }
    let Ok(parsed) = ParsedUrl::parse(url) else {
        return false;
    };
    parsed.scheme == "http"
        && parsed.host == "127.0.0.1"
        && parsed.port.is_some_and(|p| p > 0)
        && !parsed.has_userinfo
        && parsed.path_and_query == "/"
}

fn has_nonempty_error(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(_) => true,
    }
}

fn hud_unavailable(msg: &str) -> T3Error {
    T3Error::Protocol(format!("HUD_UNAVAILABLE: {msg}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;
    use t3_control::MockHttpTransport;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3d-upd-rt-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn seed_runtime_files(plugin_dir: &Path, main_pid: u32, bridge_pid: u32) -> T3Result<String> {
        let run_dir = plugin_dir.join("run");
        fs::create_dir_all(&run_dir)?;
        let main_tok = "a".repeat(64);
        let bridge_tok = "b".repeat(64);
        fs::write(run_dir.join("active.pid"), format!("{main_pid}\n"))?;
        fs::write(
            run_dir.join(format!("rpc-{main_pid}.json")),
            serde_json::to_string(&json!({
                "pid": main_pid,
                "url": "http://127.0.0.1:41001",
                "adminToken": main_tok,
            }))
            .map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;
        fs::write(
            run_dir.join(format!("hub-bridge-{main_pid}.json")),
            serde_json::to_string(&json!({
                "pid": bridge_pid,
                "watchPid": main_pid,
                "url": "http://127.0.0.1:41002",
                "token": bridge_tok,
            }))
            .map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;
        let bridge_code = b"// updated hub-bridge v2\n";
        fs::write(plugin_dir.join("hub-bridge.cjs"), bridge_code)?;
        fs::write(plugin_dir.join("renderer-base.js"), "// base\n")?;
        fs::write(plugin_dir.join("hub-drawer-ui.js"), "// drawer\n")?;
        fs::write(
            plugin_dir.join("hud-release.json"),
            "{\"version\":\"1.4.0\"}\n",
        )?;
        Ok(sha256_hex(bridge_code))
    }

    #[test]
    fn daemon_updater_runtime_ready_bridge_assemble_and_reload_succeed() -> T3Result<()> {
        let dir = TempDir::new("ok")?;
        let plugin_dir = dir.0.join("hud-plugin");
        let bridge_hash = seed_runtime_files(&plugin_dir, 4242, 4243)?;

        let http = MockHttpTransport::new();
        // 1. ready() -> GET /admin/status
        http.push_json(
            200,
            &json!({ "ok": true, "pid": 4242, "mounted": true, "windows": [{ "loading": false }] }),
        );
        // 2. reload() -> POST /reload (bridge), POST /admin/reload-ui (main), POST /rpc (runtime), GET /admin/status
        http.push_json(200, &json!({ "ok": true }));
        http.push_json(
            200,
            &json!({ "ok": true, "results": [{ "injected": true }] }),
        );
        http.push_json(200, &json!({ "ok": true, "bridgeHash": bridge_hash }));
        http.push_json(200, &json!({ "ok": true, "pid": 4242, "mounted": true }));

        let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid: 9999,
            started_at: Instant::now(),
            version: "0.1.0".to_owned(),
            socket_path: dir.0.join("hubd.sock"),
            http_url: "http://127.0.0.1:41009".to_owned(),
            token: "c".repeat(64),
            http_socket_path: None,
        }));
        let rt = DaemonUpdaterRuntime::with_transport(
            plugin_dir,
            Some(4242),
            meta,
            http,
            Arc::new(|pid| pid == 4242 || pid == 4243),
        );

        let br = rt
            .bridge()
            .ok_or_else(|| T3Error::Protocol("expected bridge info".to_owned()))?;
        assert_eq!(br.url, "http://127.0.0.1:41002");

        let assembled = rt.assemble_current_renderer()?;
        assert!(assembled.contains("window.__t3HubSidecarBridge"));
        assert!(assembled.contains("1.4.0"));

        rt.ready()?;
        rt.reload(Some(&bridge_hash))?;
        let requests = rt.transport.recorded_requests();
        let reload = &requests[2];
        assert_eq!(reload.method, HttpMethod::Post);
        assert_eq!(reload.url, "http://127.0.0.1:41001/admin/reload-ui");
        assert_eq!(
            reload.body.as_deref(),
            Some(br#"{"uiOnly":true}"#.as_slice())
        );
        Ok(())
    }

    #[test]
    fn legacy_host_restarts_during_runtime_hash_check() -> T3Result<()> {
        let dir = TempDir::new("legacy")?;
        let plugin_dir = dir.0.join("hud-plugin");
        let bridge_hash = seed_runtime_files(&plugin_dir, 4242, 4243)?;

        let http = MockHttpTransport::new();
        // 1. ready() -> GET /admin/status
        http.push_json(
            200,
            &json!({ "ok": true, "pid": 4242, "mounted": true, "windows": [{ "loading": false }] }),
        );
        // 2. reload() -> POST /reload (bridge), POST /admin/reload-ui (main), POST /rpc (runtime), GET /admin/status
        http.push_json(200, &json!({ "ok": true }));
        http.push_json(
            200,
            &json!({ "ok": true, "results": [{ "injected": true }] }),
        );
        http.push_result(Err(std::io::Error::from(
            std::io::ErrorKind::ConnectionReset,
        )
        .into()));
        http.push_json(503, &json!({"ok":false}));
        http.push_json(200, &json!({ "ok": true, "bridgeHash": bridge_hash }));
        http.push_json(200, &json!({ "ok": true, "pid": 4242, "mounted": true }));

        let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid: 9999,
            started_at: Instant::now(),
            version: "0.1.0".to_owned(),
            socket_path: dir.0.join("hubd.sock"),
            http_url: "http://127.0.0.1:41009".to_owned(),
            token: "c".repeat(64),
            http_socket_path: None,
        }));
        let rt = DaemonUpdaterRuntime::with_transport(
            plugin_dir,
            Some(4242),
            meta,
            http,
            Arc::new(|pid| pid == 4242 || pid == 4243),
        );

        let br = rt
            .bridge()
            .ok_or_else(|| T3Error::Protocol("expected bridge info".to_owned()))?;
        assert_eq!(br.url, "http://127.0.0.1:41002");

        let assembled = rt.assemble_current_renderer()?;
        assert!(assembled.contains("window.__t3HubSidecarBridge"));
        assert!(assembled.contains("1.4.0"));

        rt.ready()?;
        rt.reload(Some(&bridge_hash))?;
        let requests = rt.transport.recorded_requests();
        assert_eq!(
            requests.iter().filter(|r| r.url.ends_with("/rpc")).count(),
            3
        );
        assert_eq!(requests.len(), 7);
        for status in [400, 401, 403, 500, 200] {
            rt.transport.push_json(status, &json!({"ok":false}));
            assert!(
                rt.send_json("http://127.0.0.1", "/rpc", HttpMethod::Post, "", None)
                    .is_err()
            );
        }
        assert_eq!(rt.transport.recorded_requests().len(), 12);
        for _ in 0..7 {
            rt.transport.push_json(503, &json!({}));
        }
        assert!(
            rt.send_json("http://127.0.0.1", "/rpc", HttpMethod::Post, "", None)
                .is_err()
        );
        assert_eq!(rt.transport.recorded_requests().len(), 18);
        Ok(())
    }

    #[test]
    fn daemon_updater_runtime_fails_closed_when_runtime_missing() -> T3Result<()> {
        let dir = TempDir::new("missing")?;
        let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid: 9999,
            started_at: Instant::now(),
            version: "0.1.0".to_owned(),
            socket_path: dir.0.join("hubd.sock"),
            http_url: String::new(),
            token: String::new(),
            http_socket_path: None,
        }));
        let rt = DaemonUpdaterRuntime::with_transport(
            dir.0.join("hud-plugin"),
            None,
            meta,
            MockHttpTransport::new(),
            Arc::new(|_| false),
        );
        assert!(rt.bridge().is_none());
        assert!(rt.ready().is_err());
        Ok(())
    }

    struct ShortTempDir(PathBuf);

    impl ShortTempDir {
        fn new(tag: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            // Keep path short for macOS 104-byte Unix socket sun_path limit.
            let dir = PathBuf::from("/tmp").join(format!("t3r-{tag}-{}-{n}", std::process::id()));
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

    #[test]
    fn fallback_daemon_bridge_supports_uds_tcp_and_rejects_incomplete_meta() -> T3Result<()> {
        let dir = ShortTempDir::new("fb")?;
        let uds_sock = dir.0.join("http.sock");
        let tok = "c".repeat(64);

        let make_rt = |http_url: &str, token: &str, http_socket_path: Option<PathBuf>| {
            let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
                pid: 9999,
                started_at: Instant::now(),
                version: "0.1.0".to_owned(),
                socket_path: dir.0.join("hubd.sock"),
                http_url: http_url.to_owned(),
                token: token.to_owned(),
                http_socket_path,
            }));
            DaemonUpdaterRuntime::with_transport(
                dir.0.join("hud-plugin"),
                Some(4242),
                meta,
                MockHttpTransport::new(),
                Arc::new(|_| true),
            )
        };

        // 1. Pure UDS fallback: empty http_url + Some(socket) + non-empty token -> Some UDS endpoint.
        let rt_uds = make_rt("", &tok, Some(uds_sock.clone()));
        let ep_uds = rt_uds
            .fallback_daemon_bridge(4242)
            .ok_or_else(|| T3Error::Protocol("expected UDS fallback bridge".to_owned()))?;
        assert_eq!(ep_uds.pid, 9999);
        assert_eq!(ep_uds.watch_pid, 4242);
        assert_eq!(ep_uds.url, "");
        assert_eq!(ep_uds.http_socket_path.as_deref(), Some(uds_sock.as_path()));
        assert_eq!(ep_uds.token, tok);

        // 2. Valid loopback TCP fallback preserves original behavior.
        let rt_tcp = make_rt("http://127.0.0.1:41009", &tok, None);
        let ep_tcp = rt_tcp
            .fallback_daemon_bridge(4242)
            .ok_or_else(|| T3Error::Protocol("expected TCP fallback bridge".to_owned()))?;
        assert_eq!(ep_tcp.pid, 9999);
        assert_eq!(ep_tcp.watch_pid, 4242);
        assert_eq!(ep_tcp.url, "http://127.0.0.1:41009");
        assert!(ep_tcp.http_socket_path.is_none());
        assert_eq!(ep_tcp.token, tok);

        // 3. Empty token / missing socket path / empty socket path / invalid non-empty URL -> None.
        assert!(
            make_rt("", "", Some(uds_sock.clone()))
                .fallback_daemon_bridge(4242)
                .is_none()
        );
        assert!(
            make_rt("", &tok, None)
                .fallback_daemon_bridge(4242)
                .is_none()
        );
        assert!(
            make_rt("", &tok, Some(PathBuf::new()))
                .fallback_daemon_bridge(4242)
                .is_none()
        );
        assert!(
            make_rt("http://example.com:80", &tok, Some(uds_sock))
                .fallback_daemon_bridge(4242)
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn read_matching_bridge_parses_optional_http_socket_path() -> T3Result<()> {
        let dir = ShortTempDir::new("rmb")?;
        let run_dir = dir.0.join("run");
        fs::create_dir_all(&run_dir)?;
        let sock_path = run_dir.join("http.sock");
        let tok = "d".repeat(64);

        fs::write(
            run_dir.join("hub-bridge-4242.json"),
            serde_json::to_string(&json!({
                "pid": 4243,
                "watchPid": 4242,
                "url": "",
                "httpSocketPath": sock_path.to_string_lossy(),
                "token": tok,
            }))
            .map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;
        let guard = SafePathGuard::open_existing_dir_no_follow(&run_dir)?;
        let parsed = read_matching_bridge(&guard, 4242)
            .ok_or_else(|| T3Error::Protocol("expected matching bridge".to_owned()))?;
        assert_eq!(parsed.url, "");
        assert_eq!(
            parsed.http_socket_path.as_deref(),
            Some(sock_path.as_path())
        );
        assert_eq!(parsed.token, tok);
        assert!(bridge_endpoint_valid(&parsed));

        // Hybrid invalid non-empty URL + UDS socket must fail validation.
        let mut hybrid = parsed;
        hybrid.url = "http://evil.example:80".to_owned();
        assert!(!bridge_endpoint_valid(&hybrid));

        // Null or non-string httpSocketPath degrades cleanly to None without error.
        for bad in [Value::Null, json!(12345)] {
            fs::write(
                run_dir.join("hub-bridge-4242.json"),
                serde_json::to_string(&json!({
                    "pid": 4243,
                    "watchPid": 4242,
                    "url": "http://127.0.0.1:41002",
                    "httpSocketPath": bad,
                    "token": tok,
                }))
                .map_err(|e| T3Error::Protocol(e.to_string()))?,
            )?;
            let parsed_fallback = read_matching_bridge(&guard, 4242).ok_or_else(|| {
                T3Error::Protocol("expected bridge with non-string socket".to_owned())
            })?;
            assert!(parsed_fallback.http_socket_path.is_none());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reload_via_unix_socket_posts_origin_only_and_validates_response() -> T3Result<()> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::net::UnixListener;

        fn spawn_one_shot_reload_server(
            sock_path: &Path,
            expected_token: String,
            status_line: &'static str,
            resp_body: &'static str,
        ) -> T3Result<std::thread::JoinHandle<T3Result<()>>> {
            let listener = UnixListener::bind(sock_path)?;
            Ok(std::thread::spawn(move || -> T3Result<()> {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                let mut reader = BufReader::new(stream.try_clone()?);
                let mut raw_head = String::new();
                let mut content_len: usize = 0;
                let mut saw_token = false;
                loop {
                    let mut line = String::new();
                    let n = reader.read_line(&mut line)?;
                    if n == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("Content-Length") {
                            content_len = v
                                .trim()
                                .parse()
                                .map_err(|_| T3Error::Protocol("bad content-length".to_owned()))?;
                        } else if k.trim().eq_ignore_ascii_case("X-T3-Hud-Token") {
                            assert_eq!(v.trim(), expected_token);
                            saw_token = true;
                        }
                    }
                    raw_head.push_str(&line);
                }
                assert!(
                    raw_head.starts_with("POST /reload HTTP/1.1\r\n"),
                    "unexpected request line: {raw_head}"
                );
                assert!(saw_token, "missing X-T3-Hud-Token header");
                let mut body = vec![0_u8; content_len];
                reader.read_exact(&mut body)?;
                assert_eq!(body, br#"{"originOnly":true}"#);

                write!(
                    stream,
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                )?;
                stream.flush()?;
                Ok(())
            }))
        }

        let dir = ShortTempDir::new("uds-rel")?;
        let token = "e".repeat(64);

        // 1. 200 OK + {"ok":true} -> Ok(())
        let sock_ok = dir.0.join("ok.sock");
        let srv_ok = spawn_one_shot_reload_server(
            &sock_ok,
            token.clone(),
            "HTTP/1.1 200 OK",
            r#"{"ok":true}"#,
        )?;
        reload_via_unix_socket(&sock_ok, &token)?;
        srv_ok
            .join()
            .map_err(|_| T3Error::Protocol("fake UDS server panicked".to_owned()))??;

        // 2. 403 Forbidden -> Err(HUD_UNAVAILABLE) without leaking token
        let sock_403 = dir.0.join("403.sock");
        let srv_403 = spawn_one_shot_reload_server(
            &sock_403,
            token.clone(),
            "HTTP/1.1 403 Forbidden",
            r#"{"ok":false,"error":"Forbidden"}"#,
        )?;
        let Err(err_403) = reload_via_unix_socket(&sock_403, &token) else {
            return Err(T3Error::Protocol("403 response must return Err".to_owned()));
        };
        assert!(err_403.to_string().contains("HUD_UNAVAILABLE"));
        assert!(!err_403.to_string().contains(&token));
        srv_403
            .join()
            .map_err(|_| T3Error::Protocol("fake UDS server panicked".to_owned()))??;

        // 3. 200 OK + {"ok":false} -> Err(HUD_UNAVAILABLE) without leaking token
        let sock_false = dir.0.join("false.sock");
        let srv_false = spawn_one_shot_reload_server(
            &sock_false,
            token.clone(),
            "HTTP/1.1 200 OK",
            r#"{"ok":false}"#,
        )?;
        let Err(err_false) = reload_via_unix_socket(&sock_false, &token) else {
            return Err(T3Error::Protocol(
                "ok=false response must return Err".to_owned(),
            ));
        };
        assert!(err_false.to_string().contains("HUD_UNAVAILABLE"));
        assert!(!err_false.to_string().contains(&token));
        srv_false
            .join()
            .map_err(|_| T3Error::Protocol("fake UDS server panicked".to_owned()))??;

        // 4. Oversized response (> MAX_RUNTIME_HTTP_BYTES) -> Err(HUD_UNAVAILABLE)
        let sock_big = dir.0.join("big.sock");
        let listener_big = UnixListener::bind(&sock_big)?;
        let srv_big = std::thread::spawn(move || -> T3Result<()> {
            let (mut stream, _) = listener_big.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut req_buf = [0_u8; 512];
            let _ = stream.read(&mut req_buf)?;
            let oversized = vec![b'x'; MAX_RUNTIME_HTTP_BYTES + 32];
            stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")?;
            let _ = stream.write_all(&oversized);
            Ok(())
        });
        let Err(err_big) = reload_via_unix_socket(&sock_big, &token) else {
            return Err(T3Error::Protocol(
                "oversized response must return Err".to_owned(),
            ));
        };
        assert!(err_big.to_string().contains("HUD_UNAVAILABLE"));
        assert!(!err_big.to_string().contains(&token));
        srv_big
            .join()
            .map_err(|_| T3Error::Protocol("fake UDS server panicked".to_owned()))??;

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn daemon_updater_runtime_uds_mode_hides_browser_bridge_and_reloads_over_socket() -> T3Result<()>
    {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::net::UnixListener;

        let dir = ShortTempDir::new("uds-rt")?;
        let plugin_dir = dir.0.join("hud-plugin");
        let run_dir = plugin_dir.join("run");
        fs::create_dir_all(&run_dir)?;

        let main_tok = "a".repeat(64);
        let bridge_tok = "b".repeat(64);
        fs::write(run_dir.join("active.pid"), "4242\n")?;
        fs::write(
            run_dir.join("rpc-4242.json"),
            serde_json::to_string(&json!({
                "pid": 4242,
                "url": "http://127.0.0.1:41001",
                "adminToken": main_tok,
            }))
            .map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;
        // Intentionally NO hub-bridge-4242.json (skipSidecarBridge mode -> fallback_daemon_bridge).
        let bridge_code = b"// updated hub-bridge uds\n";
        let bridge_hash = sha256_hex(bridge_code);
        fs::write(plugin_dir.join("hub-bridge.cjs"), bridge_code)?;
        fs::write(plugin_dir.join("renderer-base.js"), "// base\n")?;
        fs::write(plugin_dir.join("hub-drawer-ui.js"), "// drawer\n")?;
        fs::write(
            plugin_dir.join("hud-release.json"),
            "{\"version\":\"1.4.0\"}\n",
        )?;

        let http_sock = run_dir.join("http.sock");
        let listener = UnixListener::bind(&http_sock)?;
        let expected_tok = bridge_tok.clone();
        let uds_srv = std::thread::spawn(move || -> T3Result<()> {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut reader = BufReader::new(stream.try_clone()?);
            let mut head = String::new();
            let mut len: usize = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("Content-Length") {
                        len = v
                            .trim()
                            .parse()
                            .map_err(|_| T3Error::Protocol("bad length".to_owned()))?;
                    } else if k.trim().eq_ignore_ascii_case("X-T3-Hud-Token") {
                        assert_eq!(v.trim(), expected_tok);
                    }
                }
                head.push_str(&line);
            }
            assert!(head.starts_with("POST /reload HTTP/1.1\r\n"));
            let mut body = vec![0_u8; len];
            reader.read_exact(&mut body)?;
            assert_eq!(body, br#"{"originOnly":true}"#);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{{\"ok\":true}}"
            )?;
            stream.flush()?;
            Ok(())
        });

        let http = MockHttpTransport::new();
        // 1. ready() -> GET /admin/status
        http.push_json(
            200,
            &json!({ "ok": true, "pid": 4242, "mounted": true, "windows": [{ "loading": false }] }),
        );
        // 2. reload() -> bridge POST /reload goes over UDS (NOT MockHttpTransport),
        //    then main POST /admin/reload-ui, POST /rpc, GET /admin/status over TCP.
        http.push_json(
            200,
            &json!({ "ok": true, "results": [{ "injected": true }] }),
        );
        http.push_json(200, &json!({ "ok": true, "bridgeHash": bridge_hash }));
        http.push_json(200, &json!({ "ok": true, "pid": 4242, "mounted": true }));

        let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid: 4243,
            started_at: Instant::now(),
            version: "0.1.0".to_owned(),
            socket_path: run_dir.join("hubd.sock"),
            http_url: String::new(),
            token: bridge_tok,
            http_socket_path: Some(http_sock),
        }));
        let rt = DaemonUpdaterRuntime::with_transport(
            plugin_dir,
            Some(4242),
            meta,
            http,
            Arc::new(|pid| pid == 4242 || pid == 4243),
        );

        // In UDS-only mode, bridge() MUST return None (no browser-reachable TCP URL).
        assert!(rt.bridge().is_none());
        let assembled = rt.assemble_current_renderer()?;
        assert!(!assembled.contains("window.__t3HubSidecarBridge"));
        assert!(assembled.contains("1.4.0"));

        rt.ready()?;
        rt.reload(Some(&bridge_hash))?;
        uds_srv
            .join()
            .map_err(|_| T3Error::Protocol("fake UDS server panicked".to_owned()))??;
        assert_eq!(rt.transport.recorded_requests().len(), 4);
        Ok(())
    }
}
