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
            || !is_valid_loopback_endpoint(&bridge.url, &bridge.token)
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
        if !is_valid_loopback_endpoint(&meta.http_url, &meta.token) {
            return None;
        }
        Some(BridgeEndpoint {
            pid: meta.pid,
            watch_pid,
            url: meta.http_url.clone(),
            token: meta.token.clone(),
        })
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
        self.read_live_endpoints().ok().map(|rt| BridgeInfo {
            url: rt.bridge.url,
            token: rt.bridge.token,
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
        let _ = self.send_json(
            &rt.bridge.url,
            "/reload",
            HttpMethod::Post,
            &rt.bridge.token,
            Some(json!({ "originOnly": true })),
        )?;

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
        return Some(BridgeEndpoint {
            pid: bpid,
            watch_pid,
            url,
            token,
        });
    }
    None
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
}
