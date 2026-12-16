//! T3 Code Upgrade Anti-Drop Guardian with compile-time [`LaunchdBackend`]
//! isolation so unit tests never touch host `launchctl`.
//!
//! The live handoff keeps the same lock through process replacement and verification.

mod handoff;
mod runtime;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result};

/// LaunchAgent label for the T3 HUD Update Guardian.
pub const LAUNCH_AGENT_LABEL: &str = "com.t3hud.guardian";
/// Maximum process age (seconds) considered a fresh cold boot after upgrade.
pub const COLD_BOOT_MAX_AGE_SEC: u64 = 18;
/// Minimum interval between automatic relaunch attempts (45s).
pub const COOLDOWN_MIN_INTERVAL_MS: u64 = 45_000;
/// Failure counting window for the same app bundle version (10m).
pub const COOLDOWN_FAILURE_WINDOW_MS: u64 = 10 * 60 * 1000;
/// Consecutive failure threshold inside [`COOLDOWN_FAILURE_WINDOW_MS`] that pauses auto-reattach.
pub const COOLDOWN_MAX_FAILURES: u32 = 2;
/// Persisted guardian state filename under `<plugin_dir>/run/`.
pub const GUARDIAN_STATE_FILE: &str = "guardian-state.json";

/// Authenticated local HUD IPC for Guardian probes and daemon reloads.
/// This transport never handles downloads or consults the configured release feed.
pub struct HudLoopbackTransport;

impl crate::HttpTransport for HudLoopbackTransport {
    fn request(&self, req: &crate::HttpRequest) -> T3Result<crate::HttpResponse> {
        use crate::HttpMethod::{Get, Post};
        use std::io::{Read, Write};
        use std::net::{Ipv4Addr, TcpStream};

        let invalid = || T3Error::Protocol("invalid local HUD request".into());
        let url = crate::ParsedUrl::parse(&req.url)?;
        let port = url.port.filter(|p| *p > 0).ok_or_else(invalid)?;
        let route = url.path_and_query.as_str();
        if req.allow_redirects
            || req.url != format!("http://127.0.0.1:{port}{route}")
            || !matches!(
                (req.method, route),
                (Get, "/admin/status") | (Post, "/admin/reload-ui" | "/reload" | "/rpc")
            )
        {
            return Err(invalid());
        }
        let token = req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("X-T3-Hud-Token"))
            .map(|(_, v)| v)
            .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(invalid)?;
        if req.timeout.is_zero() {
            return Err(
                std::io::Error::new(std::io::ErrorKind::TimedOut, "HUD request timed out").into(),
            );
        }
        let deadline = std::time::Instant::now() + req.timeout;
        let mut stream =
            TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), req.timeout)?;
        stream.set_write_timeout(Some(req.timeout))?;
        let body = req.body.as_deref().unwrap_or_default();
        write!(
            stream,
            "{} {route} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nX-T3-Hud-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            req.method.as_str(),
            body.len()
        )?;
        stream.write_all(body)?;
        let mut response = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "HUD read timed out",
                )
                .into());
            }
            stream.set_read_timeout(Some(rem))?;
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                return crate::parse_curl_include_response(&response, req.max_bytes);
            }
            if response.len() + n > req.max_bytes.saturating_add(65536) {
                return Err(invalid());
            }
            response.extend_from_slice(&chunk[..n]);
        }
    }
}

/// Pluggable launchd control backend.
///
/// Production code injects [`SystemLaunchd`]; tests inject [`MockLaunchd`],
/// preventing test suites from ever invoking host `/bin/launchctl`.
pub trait LaunchdBackend: Send + Sync {
    /// Checks whether `label` is loaded in `domain_target` (e.g. `gui/501/com.t3hud.guardian`).
    fn is_loaded(&self, domain_target: &str, label: &str) -> T3Result<bool>;

    /// Bootstraps the LaunchAgent plist into `domain` (e.g. `gui/501`).
    fn bootstrap(&self, domain: &str, plist_path: &Path) -> T3Result<()>;

    /// Boots out (unloads) the LaunchAgent from `domain_target`.
    fn bootout(&self, domain_target: &str, plist_path: &Path) -> T3Result<()>;
}

/// Production [`LaunchdBackend`] calling macOS `/bin/launchctl`.
#[derive(Debug, Default, Clone)]
pub struct SystemLaunchd;

/// Interprets the exit status and stderr of `launchctl bootout`.
///
/// Returns `Ok(())` on exit 0 or when launchd confirms the service was already
/// unloaded (exit 3 / `No such process` / `Could not find service`). All other
/// failures are propagated as `Err`.
pub fn classify_launchctl_bootout(exit_code: Option<i32>, stderr: &str) -> T3Result<()> {
    if exit_code == Some(0) {
        return Ok(());
    }
    let low = stderr.to_ascii_lowercase();
    let confirmed_not_loaded = exit_code == Some(3)
        || low.contains("could not find service")
        || low.contains("no such process");
    if confirmed_not_loaded {
        return Ok(());
    }
    let msg = stderr.trim();
    Err(T3Error::Other(format!(
        "launchctl bootout failed (exit {exit_code:?}): {msg}"
    )))
}

impl LaunchdBackend for SystemLaunchd {
    fn is_loaded(&self, domain_target: &str, _label: &str) -> T3Result<bool> {
        if std::env::var("T3_HUD_SKIP_LAUNCHCTL").ok().as_deref() == Some("1") {
            return Ok(false);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = domain_target;
            return Ok(false);
        }
        #[cfg(target_os = "macos")]
        {
            let output = Command::new("/bin/launchctl")
                .args(["print", domain_target])
                .output()?;
            Ok(output.status.success())
        }
    }

    fn bootstrap(&self, domain: &str, plist_path: &Path) -> T3Result<()> {
        if std::env::var("T3_HUD_SKIP_LAUNCHCTL").ok().as_deref() == Some("1") {
            return Err(T3Error::Other("launchctl_skipped".to_owned()));
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (domain, plist_path);
            return Err(T3Error::Other("unsupported_platform".to_owned()));
        }
        #[cfg(target_os = "macos")]
        {
            let output = Command::new("/bin/launchctl")
                .arg("bootstrap")
                .arg(domain)
                .arg(plist_path)
                .output()?;
            if output.status.success() {
                Ok(())
            } else {
                let msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                Err(T3Error::Other(format!("launchctl bootstrap failed: {msg}")))
            }
        }
    }

    fn bootout(&self, domain_target: &str, _plist_path: &Path) -> T3Result<()> {
        if std::env::var("T3_HUD_SKIP_LAUNCHCTL").ok().as_deref() == Some("1") {
            return Ok(());
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = domain_target;
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            let output = Command::new("/bin/launchctl")
                .args(["bootout", domain_target])
                .output()?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            classify_launchctl_bootout(output.status.code(), &stderr)
        }
    }
}

/// Recorded operation observed by [`MockLaunchd`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockLaunchdCall {
    /// `is_loaded(domain_target, label)`.
    IsLoaded(String, String),
    /// `bootstrap(domain, plist_path)`.
    Bootstrap(String, PathBuf),
    /// `bootout(domain_target, plist_path)`.
    Bootout(String, PathBuf),
}

#[derive(Debug, Default)]
struct MockLaunchdState {
    loaded: HashSet<String>,
    calls: Vec<MockLaunchdCall>,
    fail_bootstrap: Option<String>,
    fail_bootout: Option<String>,
}

/// In-memory [`LaunchdBackend`] for zero-host-effect unit testing.
#[derive(Debug, Default)]
pub struct MockLaunchd {
    state: Mutex<MockLaunchdState>,
}

impl MockLaunchd {
    /// Creates an empty mock launchd backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures `bootstrap` to fail with `err_msg` (or `None` to succeed).
    pub fn set_fail_bootstrap(&self, err_msg: Option<String>) {
        if let Ok(mut st) = self.state.lock() {
            st.fail_bootstrap = err_msg;
        }
    }

    /// Configures `bootout` to fail with `err_msg` (or `None` to succeed).
    pub fn set_fail_bootout(&self, err_msg: Option<String>) {
        if let Ok(mut st) = self.state.lock() {
            st.fail_bootout = err_msg;
        }
    }

    /// Directly sets whether `domain_target` is loaded in the mock launchd state.
    pub fn set_loaded(&self, domain_target: &str, loaded: bool) {
        if let Ok(mut st) = self.state.lock() {
            if loaded {
                st.loaded.insert(domain_target.to_owned());
            } else {
                st.loaded.remove(domain_target);
            }
        }
    }

    /// Returns a snapshot of all recorded calls.
    #[must_use]
    pub fn calls(&self) -> Vec<MockLaunchdCall> {
        self.state
            .lock()
            .map(|st| st.calls.clone())
            .unwrap_or_default()
    }
}

impl LaunchdBackend for MockLaunchd {
    fn is_loaded(&self, domain_target: &str, label: &str) -> T3Result<bool> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| T3Error::Other("MockLaunchd mutex poisoned".to_owned()))?;
        st.calls.push(MockLaunchdCall::IsLoaded(
            domain_target.to_owned(),
            label.to_owned(),
        ));
        Ok(st.loaded.contains(domain_target))
    }

    fn bootstrap(&self, domain: &str, plist_path: &Path) -> T3Result<()> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| T3Error::Other("MockLaunchd mutex poisoned".to_owned()))?;
        st.calls.push(MockLaunchdCall::Bootstrap(
            domain.to_owned(),
            plist_path.to_path_buf(),
        ));
        if let Some(err) = &st.fail_bootstrap {
            return Err(T3Error::Other(err.clone()));
        }
        let target = format!("{domain}/{LAUNCH_AGENT_LABEL}");
        st.loaded.insert(target);
        Ok(())
    }

    fn bootout(&self, domain_target: &str, plist_path: &Path) -> T3Result<()> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| T3Error::Other("MockLaunchd mutex poisoned".to_owned()))?;
        st.calls.push(MockLaunchdCall::Bootout(
            domain_target.to_owned(),
            plist_path.to_path_buf(),
        ));
        if let Some(err) = &st.fail_bootout {
            return Err(T3Error::Other(err.clone()));
        }
        st.loaded.remove(domain_target);
        Ok(())
    }
}

/// Parameters for generating the `com.t3hud.guardian` LaunchAgent XML plist.
#[derive(Debug, Clone)]
pub struct PlistSpec {
    /// Path to `t3-hud` CLI entrypoint.
    pub cli_path: PathBuf,
    /// HUD plugin directory (`T3_HUD_DIR`).
    pub plugin_dir: PathBuf,
    /// Watched paths triggering LaunchAgent wakeup (`Info.plist`, `SingletonLock`).
    pub watch_paths: Vec<PathBuf>,
    /// Log path for stdout and stderr.
    pub log_path: PathBuf,
    /// Optional `T3_APP_PATH` override.
    pub env_app_path: Option<PathBuf>,
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Renders the `com.t3hud.guardian.plist` XML document.
#[must_use]
pub fn build_launch_agent_plist(spec: &PlistSpec) -> String {
    let watch_items = spec
        .watch_paths
        .iter()
        .map(|p| format!("    <string>{}</string>", escape_xml(&p.to_string_lossy())))
        .collect::<Vec<_>>()
        .join("\n");

    let mut env_entries = vec![
        "    <key>PATH</key>\n    <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>".to_owned(),
        format!(
            "    <key>T3_HUD_DIR</key>\n    <string>{}</string>",
            escape_xml(&spec.plugin_dir.to_string_lossy())
        ),
    ];
    if let Some(app) = &spec.env_app_path {
        env_entries.push(format!(
            "    <key>T3_APP_PATH</key>\n    <string>{}</string>",
            escape_xml(&app.to_string_lossy())
        ));
    }

    let cli_xml = escape_xml(&spec.cli_path.to_string_lossy());
    let log_xml = escape_xml(&spec.log_path.to_string_lossy());

    let env_joined = env_entries.join("\n");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCH_AGENT_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/bin/bash</string>
    <string>{cli_xml}</string>
    <string>guardian</string>
    <string>--mode=auto-follow</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
{env_joined}
  </dict>
  <key>WatchPaths</key>
  <array>
{watch_items}
  </array>
  <key>ThrottleInterval</key>
  <integer>2</integer>
  <key>RunAtLoad</key>
  <true/>
  <key>StartInterval</key>
  <integer>45</integer>
  <key>StandardOutPath</key>
  <string>{log_xml}</string>
  <key>StandardErrorPath</key>
  <string>{log_xml}</string>
</dict>
</plist>
"#
    )
}

/// Parses `ps -o etime=` strings (`MM:SS`, `HH:MM:SS`, `DD-HH:MM:SS`) into seconds.
#[must_use]
pub fn parse_etime_seconds(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (days, rest) = match trimmed.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0u64, trimmed),
    };
    let parts: Vec<u64> = rest
        .split(':')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    match parts.as_slice() {
        [m, s] => Some(days * 86_400 + m * 60 + s),
        [h, m, s] => Some(days * 86_400 + h * 3600 + m * 60 + s),
        _ => None,
    }
}

/// Fail-safe active work detector against T3 `statev2.sqlite`.
///
/// Returns `true` (assume busy — never interrupt!) whenever the DB is missing,
/// unreadable, lacks expected orchestration tables, or contains any active run/session.
#[must_use]
pub fn has_active_t3_work(db_path: &Path) -> bool {
    if !db_path.is_file() {
        return true;
    }
    let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return true;
    };

    let session_states = "'running','starting','busy'";
    let mut found_projection = false;
    for (table, states) in [
        (
            "orchestration_v2_projection_runs",
            "'running','starting','queued','preparing'",
        ),
        (
            "orchestration_v2_projection_provider_sessions",
            session_states,
        ),
        ("projection_thread_sessions", session_states),
        ("orchestration_v2_projection_sessions", session_states),
    ] {
        match conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name = ?1)",
            [table],
            |row| row.get::<_, bool>(0),
        ) {
            Ok(false) => continue,
            Ok(true) => found_projection = true,
            Err(_) => return true,
        }
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE status IN ({states}))");
        if conn
            .query_row(&sql, [], |row| row.get::<_, bool>(0))
            .unwrap_or(true)
        {
            return true;
        }
    }
    !found_projection
}

/// Persisted `guardian-state.json` cooldown and failure tracking record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardianState {
    /// Bundle version key (`<app>|<shortVer>|<build>|<mtimeMs>`).
    pub bundle_key: String,
    /// Epoch milliseconds of the last reattach attempt.
    pub last_attempt_at: u64,
    /// Consecutive failed attempts for `bundle_key`.
    pub consecutive_failures: u32,
    /// Last automatic notification, independent of the relaunch cooldown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_notified_pid: Option<i32>,
    /// Reason paired with the last notified PID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_notified_reason: Option<String>,
}

/// Status returned by [`GuardianManager::get_status`] and [`GuardianManager::set_enabled`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardianStatus {
    /// Whether the operation succeeded.
    pub ok: bool,
    /// Whether the LaunchAgent plist file is installed.
    pub enabled: bool,
    /// Whether the LaunchAgent is currently loaded in launchd.
    pub loaded: bool,
    /// LaunchAgent label (`com.t3hud.guardian`).
    pub label: String,
    /// Installed plist file path.
    pub plist_path: PathBuf,
    /// Monitored `WatchPaths`.
    pub watch_paths: Vec<PathBuf>,
    /// Optional launchd load error message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
}

/// Runtime observation fed into [`GuardianManager::evaluate_handoff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffObservation {
    /// Whether another HUD bootstrap is currently running.
    pub bootstrap_in_progress: bool,
    /// Observed running T3 main process PID (`None` if T3 is not running).
    pub pid: Option<i32>,
    /// Elapsed runtime of the T3 process in seconds.
    pub elapsed_sec: Option<u64>,
    /// Whether T3 was launched with `--remote-debugging-port=`.
    pub has_remote_debugging_port: bool,
    /// Whether HUD is already mounted in the observed PID.
    pub mounted: bool,
    /// Whether T3 has active work (fail-safe: `true` if unknown/unreadable).
    pub busy: bool,
    /// Stable bundle identity key for failure-window grouping.
    pub bundle_key: String,
}

/// Deterministic decision returned by [`GuardianManager::evaluate_handoff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffDecision {
    /// Another handoff evaluation holds `handoff.lock`.
    HandoffInProgress,
    /// A live bootstrap is already in progress.
    BootstrapInProgress,
    /// T3 is not running.
    NotRunning,
    /// HUD is already mounted; failure counter reset.
    AlreadyMounted,
    /// Fresh T3 process already has `--remote-debugging-port=`; avoid double-kill.
    HudBootingSkipped,
    /// Process is not a fresh cold boot or has active tasks; notify user only.
    NotifiedOnly {
        /// Whether process age was within `COLD_BOOT_MAX_AGE_SEC`.
        cold_boot: bool,
        /// Whether active work was detected.
        busy: bool,
    },
    /// Within 45s short cooldown or `>= 2` consecutive failures in 10m window.
    CooldownNotified {
        /// Current consecutive failure count.
        consecutive_failures: u32,
    },
    /// All safety conditions passed (idle, unmounted, outside cooldown and eligible for this mode);
    /// caller may safely quit and relaunch T3 with HUD.
    TriggerRelaunch {
        /// Next recorded failure count (reset to 0 via [`GuardianManager::record_reattach_success`]).
        recorded_attempt_count: u32,
    },
}

/// Configuration for [`GuardianManager`].
#[derive(Debug, Clone)]
pub struct GuardianConfig {
    /// Home directory root (`~/Library/LaunchAgents/com.t3hud.guardian.plist`).
    pub home_dir: PathBuf,
    /// HUD plugin directory (`~/.t3/hud-plugin`).
    pub plugin_dir: PathBuf,
    /// Path to `t3-hud` CLI executable.
    pub cli_path: PathBuf,
    /// Explicit watch paths (defaults to standard T3 app `Info.plist` paths when empty).
    pub watch_paths: Vec<PathBuf>,
    /// Optional explicit `T3_APP_PATH`.
    pub env_app_path: Option<PathBuf>,
    /// Effective numeric UID for `gui/<uid>` launchd domain.
    pub uid: u32,
    /// Cold boot max age in seconds (default 18s).
    pub cold_boot_max_age_sec: u64,
}

impl GuardianConfig {
    /// Creates an isolated guardian config rooted under `home_dir`.
    #[must_use]
    pub fn with_home_dir(home_dir: impl AsRef<Path>, uid: u32) -> Self {
        let home = home_dir.as_ref();
        Self {
            home_dir: home.to_path_buf(),
            plugin_dir: home.join(".t3").join("hud-plugin"),
            cli_path: home.join(".t3").join("bin").join("t3-hud"),
            watch_paths: Vec::new(),
            env_app_path: None,
            uid,
            cold_boot_max_age_sec: COLD_BOOT_MAX_AGE_SEC,
        }
    }
}

/// Update Guardian manager generic over [`LaunchdBackend`].
pub struct GuardianManager<B: LaunchdBackend> {
    config: GuardianConfig,
    backend: B,
}

impl<B: LaunchdBackend> GuardianManager<B> {
    /// Creates a new [`GuardianManager`] backed by `backend`.
    #[must_use]
    pub fn new(config: GuardianConfig, backend: B) -> Self {
        Self { config, backend }
    }

    /// Returns a reference to the launchd backend (useful in tests).
    #[must_use]
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns the LaunchAgent plist file path.
    #[must_use]
    pub fn plist_path(&self) -> PathBuf {
        self.config
            .home_dir
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{LAUNCH_AGENT_LABEL}.plist"))
    }

    fn run_dir(&self) -> PathBuf {
        self.config.plugin_dir.join("run")
    }

    fn domain(&self) -> String {
        format!("gui/{}", self.config.uid)
    }

    fn domain_target(&self) -> String {
        format!("gui/{}/{LAUNCH_AGENT_LABEL}", self.config.uid)
    }

    fn resolve_watch_paths(&self) -> Vec<PathBuf> {
        if !self.config.watch_paths.is_empty() {
            return self.config.watch_paths.clone();
        }
        let mut paths = if let Some(app) = &self.config.env_app_path {
            vec![app.join("Contents").join("Info.plist")]
        } else {
            vec![
                PathBuf::from("/Applications/T3 Code.app/Contents/Info.plist"),
                PathBuf::from("/Applications/T3 Code (Beta).app/Contents/Info.plist"),
            ]
        };
        let app_support = self
            .config
            .home_dir
            .join("Library")
            .join("Application Support")
            .join("t3code-v2");
        paths.push(app_support.join("SingletonLock"));
        paths
    }

    /// Returns the current Guardian installation & launchd load status.
    ///
    /// Independently queries [`LaunchdBackend::is_loaded`] even when the plist file
    /// is absent, so orphaned running launchd jobs are reported truthfully.
    pub fn get_status(&self) -> T3Result<GuardianStatus> {
        let plist_path = self.plist_path();
        let enabled = fs::symlink_metadata(&plist_path)
            .map(|m| !m.file_type().is_symlink() && m.is_file())
            .unwrap_or(false);
        let loaded = self
            .backend
            .is_loaded(&self.domain_target(), LAUNCH_AGENT_LABEL)?;
        Ok(GuardianStatus {
            ok: true,
            enabled,
            loaded,
            label: LAUNCH_AGENT_LABEL.to_owned(),
            plist_path,
            watch_paths: self.resolve_watch_paths(),
            load_error: None,
        })
    }

    /// Enables or disables the Guardian LaunchAgent using [`LaunchdBackend`],
    /// serialized per label via an exclusive [`FlockGuard`].
    pub fn set_enabled(&self, enabled: bool) -> T3Result<GuardianStatus> {
        let run_dir = self.run_dir();
        if !run_dir.exists() {
            fs::create_dir_all(&run_dir)?;
        }
        let run_guard = SafePathGuard::new(&run_dir)?;
        let lock_name = format!("guardian-{LAUNCH_AGENT_LABEL}.lock");
        let _control_lock = FlockGuard::lock_exclusive_in_guard(&run_guard, Path::new(&lock_name))?;

        let plist_path = self.plist_path();
        let domain = self.domain();
        let domain_target = self.domain_target();

        if !enabled {
            self.backend.bootout(&domain_target, &plist_path)?;
            if let Some(parent) = plist_path.parent()
                && let Some(file_name) = plist_path.file_name()
            {
                match fs::symlink_metadata(parent) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(T3Error::SymlinkEscape {
                            path: parent.to_path_buf(),
                        });
                    }
                    Ok(meta) if meta.is_dir() => {
                        let guard = SafePathGuard::new(parent)?;
                        match guard.remove_file_safe(Path::new(file_name)) {
                            Ok(()) => {}
                            Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(_) => {
                        return Err(T3Error::InvalidProjectScope(format!(
                            "LaunchAgents parent is not a directory: {}",
                            parent.display()
                        )));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(T3Error::Io(e)),
                }
            }
            return self.get_status();
        }

        if let Some(parent) = plist_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let watch_paths = self.resolve_watch_paths();
        let log_path = run_dir.join("guardian.log");
        let xml = build_launch_agent_plist(&PlistSpec {
            cli_path: self.config.cli_path.clone(),
            plugin_dir: self.config.plugin_dir.clone(),
            watch_paths,
            log_path,
            env_app_path: self.config.env_app_path.clone(),
        });

        if let Some(parent) = plist_path.parent()
            && let Some(file_name) = plist_path.file_name()
        {
            let guard = SafePathGuard::new(parent)?;
            guard.write_atomic_private(Path::new(file_name), xml.as_bytes(), 0o644)?;
        }

        self.backend.bootout(&domain_target, &plist_path)?;
        let load_err = self.backend.bootstrap(&domain, &plist_path).err();
        let mut st = self.get_status()?;
        st.ok = st.enabled && st.loaded && load_err.is_none();
        st.load_error = load_err.map(|e| e.to_string());
        Ok(st)
    }

    /// Reads `guardian-state.json` safely, returning defaults if absent/invalid.
    #[must_use]
    pub fn read_state(&self) -> GuardianState {
        let Ok(guard) = SafePathGuard::new(self.run_dir()) else {
            return GuardianState::default();
        };
        let Ok(bytes) = guard.read_regular_limited(Path::new(GUARDIAN_STATE_FILE), 64 * 1024)
        else {
            return GuardianState::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// Persists `guardian-state.json` atomically with `0600` permissions.
    pub fn write_state(&self, state: &GuardianState) -> T3Result<()> {
        let run_dir = self.run_dir();
        if !run_dir.exists() {
            fs::create_dir_all(&run_dir)?;
        }
        let guard = SafePathGuard::new(&run_dir)?;
        let mut bytes = serde_json::to_vec(state)
            .map_err(|e| T3Error::Protocol(format!("serialize guardian state failed: {e}")))?;
        bytes.push(b'\n');
        guard.atomic_write_0600(Path::new(GUARDIAN_STATE_FILE), &bytes)
    }

    /// Evaluates whether an automatic upgrade handoff relaunch is permitted.
    ///
    /// Strictly allows relaunch ONLY when:
    /// `!mounted && age <= cold_boot_max_age_sec (18s) && !busy && !cooldown`.
    pub fn evaluate_handoff(
        &self,
        obs: &HandoffObservation,
        now_ms: u64,
    ) -> T3Result<HandoffDecision> {
        self.evaluate_for_mode("plist-changed", obs, now_ms)
    }

    fn evaluate_for_mode(
        &self,
        mode: &str,
        obs: &HandoffObservation,
        now_ms: u64,
    ) -> T3Result<HandoffDecision> {
        let Some(_lock) = self.try_handoff_lock()? else {
            return Ok(HandoffDecision::HandoffInProgress);
        };
        let decision = self.decide_locked(mode, obs, now_ms)?;
        if let HandoffDecision::TriggerRelaunch {
            recorded_attempt_count,
        } = decision
        {
            self.record_attempt(obs, now_ms, recorded_attempt_count)?;
        }
        Ok(decision)
    }

    fn try_handoff_lock(&self) -> T3Result<Option<FlockGuard>> {
        let run_dir = self.run_dir();
        fs::create_dir_all(&run_dir)?;
        let guard = SafePathGuard::new(run_dir)?;
        match FlockGuard::try_lock_exclusive_in_guard(&guard, "handoff.lock") {
            Ok(lock) => Ok(Some(lock)),
            Err(T3Error::LockBusy { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    // Defer charging live attempts until the last safety checks pass.
    fn decide_locked(
        &self,
        mode: &str,
        obs: &HandoffObservation,
        now_ms: u64,
    ) -> T3Result<HandoffDecision> {
        if obs.bootstrap_in_progress {
            return Ok(HandoffDecision::BootstrapInProgress);
        }
        let mut state = self.read_state();
        let notified = state.last_notified_pid.is_some() || state.last_notified_reason.is_some();
        if obs.pid.is_none() {
            if notified {
                state.last_notified_pid = None;
                state.last_notified_reason = None;
                self.write_state(&state)?;
            }
            return Ok(HandoffDecision::NotRunning);
        }

        if obs.mounted {
            if state.consecutive_failures > 0 || notified {
                self.record_reattach_success(&obs.bundle_key, state.last_attempt_at)?;
            }
            return Ok(HandoffDecision::AlreadyMounted);
        }

        let cold_boot = obs
            .elapsed_sec
            .is_some_and(|age| age <= self.config.cold_boot_max_age_sec);
        if cold_boot && obs.has_remote_debugging_port {
            return Ok(HandoffDecision::HudBootingSkipped);
        }
        if obs.busy || (!cold_boot && mode != "auto-follow") {
            return Ok(HandoffDecision::NotifiedOnly {
                cold_boot,
                busy: obs.busy,
            });
        }

        let has_prev = state.last_attempt_at > 0 && now_ms >= state.last_attempt_at;
        let elapsed_since_attempt = if has_prev {
            now_ms - state.last_attempt_at
        } else {
            u64::MAX
        };
        let in_short_cooldown = has_prev && elapsed_since_attempt < COOLDOWN_MIN_INTERVAL_MS;
        let same_bundle_in_window = state.bundle_key == obs.bundle_key
            && elapsed_since_attempt < COOLDOWN_FAILURE_WINDOW_MS;
        let too_many_failures =
            same_bundle_in_window && state.consecutive_failures >= COOLDOWN_MAX_FAILURES;

        if in_short_cooldown || too_many_failures {
            return Ok(HandoffDecision::CooldownNotified {
                consecutive_failures: state.consecutive_failures,
            });
        }

        let next_failures = if same_bundle_in_window {
            state.consecutive_failures.saturating_add(1)
        } else {
            1
        };
        Ok(HandoffDecision::TriggerRelaunch {
            recorded_attempt_count: next_failures,
        })
    }

    fn record_attempt(&self, obs: &HandoffObservation, now_ms: u64, count: u32) -> T3Result<()> {
        self.write_state(&GuardianState {
            bundle_key: obs.bundle_key.clone(),
            last_attempt_at: now_ms,
            consecutive_failures: count,
            ..GuardianState::default()
        })
    }

    /// Resets `consecutive_failures` to 0 after a confirmed mount following relaunch.
    pub fn record_reattach_success(&self, bundle_key: &str, now_ms: u64) -> T3Result<()> {
        self.write_state(&GuardianState {
            bundle_key: bundle_key.to_owned(),
            last_attempt_at: now_ms,
            consecutive_failures: 0,
            ..GuardianState::default()
        })
    }

    /// Evaluates a live upgrade handoff mode (`auto-follow`, `plist-changed` or `upgrade-handoff`)
    /// using an observed [`HandoffObservation`] and returns a structured report.
    pub fn evaluate_handoff_report(
        &self,
        mode: &str,
        obs: &HandoffObservation,
        now_ms: u64,
    ) -> T3Result<GuardianHandoffReport> {
        let decision = self.evaluate_for_mode(mode, obs, now_ms)?;
        Ok(self.report(mode, obs, decision))
    }

    fn report(
        &self,
        mode: &str,
        obs: &HandoffObservation,
        decision: HandoffDecision,
    ) -> GuardianHandoffReport {
        let action = match &decision {
            HandoffDecision::HandoffInProgress => "handoff_in_progress",
            HandoffDecision::BootstrapInProgress => "bootstrap_in_progress",
            HandoffDecision::NotRunning => "not_running",
            HandoffDecision::AlreadyMounted => "already_mounted",
            HandoffDecision::HudBootingSkipped => "hud_booting_skipped",
            HandoffDecision::NotifiedOnly { .. } => "notified_only",
            HandoffDecision::CooldownNotified { .. } => "cooldown_notified",
            HandoffDecision::TriggerRelaunch { .. } => "trigger_relaunch",
        };
        let state = self.read_state();
        GuardianHandoffReport {
            ok: true,
            mode: mode.to_owned(),
            action: action.to_owned(),
            decision,
            pid: obs.pid,
            new_pid: None,
            reason: None,
            mounted: obs.mounted,
            busy: obs.busy,
            elapsed_sec: obs.elapsed_sec,
            bundle_key: obs.bundle_key.clone(),
            state,
        }
    }
}

/// Structured report returned by [`GuardianManager::evaluate_handoff_report`]
/// and `t3-hub guardian --mode=<auto-follow|plist-changed|upgrade-handoff>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardianHandoffReport {
    /// Whether evaluation succeeded cleanly.
    pub ok: bool,
    /// Invoked guardian mode (`auto-follow`, `plist-changed` or `upgrade-handoff`).
    pub mode: String,
    /// Snake-case action label matching legacy `update-guardian.cjs`.
    pub action: String,
    /// Structured [`HandoffDecision`].
    pub decision: HandoffDecision,
    /// Observed T3 main PID, if running.
    pub pid: Option<i32>,
    /// Replacement process observed after bootstrap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_pid: Option<i32>,
    /// Machine-readable failure detail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether HUD was confirmed mounted for the reported action.
    pub mounted: bool,
    /// Whether active T3 work was detected (fail-safe: `true` if unknown).
    pub busy: bool,
    /// Process elapsed runtime in seconds, if known.
    pub elapsed_sec: Option<u64>,
    /// Bundle version key used for failure-window tracking.
    pub bundle_key: String,
    /// Persisted [`GuardianState`] after evaluation.
    pub state: GuardianState,
}

fn compute_bundle_key(app_bundle: &Path) -> String {
    let plist = app_bundle.join("Contents").join("Info.plist");
    let mtime_ms = fs::metadata(&plist)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{}|{mtime_ms}", app_bundle.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(super) struct TempDir(pub(super) PathBuf);

    impl TempDir {
        pub(super) fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "t3-control-guardian-{label}-{}-{n}",
                std::process::id()
            ));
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

    #[test]
    fn mock_launchd_enable_disable_writes_valid_plist_without_touching_host() -> T3Result<()> {
        let dir = TempDir::new("mock-launchd")?;
        let cfg = GuardianConfig::with_home_dir(&dir.0, 501);
        let mgr = GuardianManager::new(cfg, MockLaunchd::new());

        let initial = mgr.get_status()?;
        assert!(!initial.enabled);
        assert!(!initial.loaded);

        let enabled = mgr.set_enabled(true)?;
        assert!(enabled.ok);
        assert!(enabled.enabled);
        assert!(enabled.loaded);
        assert!(enabled.plist_path.is_file());

        let plist_xml = fs::read_to_string(&enabled.plist_path)?;
        assert!(plist_xml.contains("<string>com.t3hud.guardian</string>"));
        assert!(plist_xml.contains("<key>WatchPaths</key>"));
        assert!(plist_xml.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(plist_xml.contains("<key>StartInterval</key>\n  <integer>45</integer>"));
        assert!(plist_xml.contains("<key>ThrottleInterval</key>\n  <integer>2</integer>"));
        assert!(plist_xml.contains("<string>--mode=auto-follow</string>"));
        assert!(plist_xml.contains("SingletonLock</string>"));
        assert!(plist_xml.contains("Info.plist</string>"));

        let disabled = mgr.set_enabled(false)?;
        assert!(disabled.ok);
        assert!(!disabled.enabled);
        assert!(!disabled.loaded);
        assert!(!disabled.plist_path.exists());

        let calls = mgr.backend().calls();
        assert!(
            calls
                .iter()
                .any(|c| matches!(c, MockLaunchdCall::Bootstrap(_, _)))
        );
        assert!(
            calls
                .iter()
                .any(|c| matches!(c, MockLaunchdCall::Bootout(_, _)))
        );
        Ok(())
    }

    #[test]
    fn evaluate_handoff_enforces_cold_boot_idle_45s_and_two_failure_cooldowns() -> T3Result<()> {
        let dir = TempDir::new("handoff")?;
        let cfg = GuardianConfig::with_home_dir(&dir.0, 501);
        let mgr = GuardianManager::new(cfg, MockLaunchd::new());

        let base_obs = HandoffObservation {
            bootstrap_in_progress: false,
            pid: Some(9001),
            elapsed_sec: Some(5),
            has_remote_debugging_port: false,
            mounted: false,
            busy: false,
            bundle_key: "T3.app|1.0.0|100|999".to_owned(),
        };

        // Busy process -> notify only, never relaunch.
        let mut busy_obs = base_obs.clone();
        busy_obs.busy = true;
        assert_eq!(
            mgr.evaluate_handoff(&busy_obs, 1_000_000)?,
            HandoffDecision::NotifiedOnly {
                cold_boot: true,
                busy: true
            }
        );

        // Old process (> 18s) -> notify only, never relaunch.
        let mut old_obs = base_obs.clone();
        old_obs.elapsed_sec = Some(19);
        assert_eq!(
            mgr.evaluate_handoff(&old_obs, 1_000_000)?,
            HandoffDecision::NotifiedOnly {
                cold_boot: false,
                busy: false
            }
        );

        // Attempt 1: eligible (`unmounted && age <= 18s && idle && !cooldown`).
        assert_eq!(
            mgr.evaluate_handoff(&base_obs, 1_000_000)?,
            HandoffDecision::TriggerRelaunch {
                recorded_attempt_count: 1
            }
        );

        // Within 45s short cooldown -> blocked!
        assert_eq!(
            mgr.evaluate_handoff(&base_obs, 1_000_000 + 30_000)?,
            HandoffDecision::CooldownNotified {
                consecutive_failures: 1
            }
        );

        // After 45s -> Attempt 2 allowed (reaches failure count 2).
        assert_eq!(
            mgr.evaluate_handoff(&base_obs, 1_000_000 + 50_000)?,
            HandoffDecision::TriggerRelaunch {
                recorded_attempt_count: 2
            }
        );

        // After another 60s (still within 10m window, failures == 2) -> blocked!
        assert_eq!(
            mgr.evaluate_handoff(&base_obs, 1_000_000 + 120_000)?,
            HandoffDecision::CooldownNotified {
                consecutive_failures: 2
            }
        );

        // Already mounted resets failure counter.
        let mut mounted_obs = base_obs;
        mounted_obs.mounted = true;
        assert_eq!(
            mgr.evaluate_handoff(&mounted_obs, 1_000_000 + 130_000)?,
            HandoffDecision::AlreadyMounted
        );
        assert_eq!(mgr.read_state().consecutive_failures, 0);
        Ok(())
    }

    #[test]
    fn auto_follow_retries_idle_hosts_but_obeys_busy_and_both_cooldowns() -> T3Result<()> {
        let dir = TempDir::new("auto-follow")?;
        let mgr = GuardianManager::new(
            GuardianConfig::with_home_dir(&dir.0, 501),
            MockLaunchd::new(),
        );
        let mut obs = HandoffObservation {
            bootstrap_in_progress: false,
            pid: Some(99),
            elapsed_sec: Some(60),
            has_remote_debugging_port: false,
            mounted: false,
            busy: true,
            bundle_key: "fixture".to_owned(),
        };
        let decision = |obs: &HandoffObservation, elapsed: u64| -> T3Result<HandoffDecision> {
            Ok(mgr
                .evaluate_handoff_report("auto-follow", obs, 1_000_000 + elapsed)?
                .decision)
        };
        assert_eq!(
            decision(&obs, 0)?,
            HandoffDecision::NotifiedOnly {
                cold_boot: false,
                busy: true
            }
        );
        obs.busy = false;
        assert_eq!(
            mgr.evaluate_handoff_report("plist-changed", &obs, 1_000_000)?
                .action,
            "notified_only"
        );
        assert_eq!(
            decision(&obs, 0)?,
            HandoffDecision::TriggerRelaunch {
                recorded_attempt_count: 1
            }
        );
        assert_eq!(
            decision(&obs, 44_999)?,
            HandoffDecision::CooldownNotified {
                consecutive_failures: 1
            }
        );
        assert_eq!(
            decision(&obs, 45_000)?,
            HandoffDecision::TriggerRelaunch {
                recorded_attempt_count: 2
            }
        );
        assert_eq!(
            decision(&obs, 90_000)?,
            HandoffDecision::CooldownNotified {
                consecutive_failures: 2
            }
        );
        Ok(())
    }

    #[test]
    fn parse_etime_and_fail_safe_active_work_check() -> T3Result<()> {
        assert_eq!(parse_etime_seconds("00:12"), Some(12));
        assert_eq!(parse_etime_seconds("01:02:03"), Some(3723));
        assert_eq!(parse_etime_seconds("2-00:01:00"), Some(2 * 86_400 + 60));
        assert_eq!(parse_etime_seconds("bad"), None);

        // Missing DB must fail safe (`true` = assume busy).
        let dir = TempDir::new("work-db")?;
        assert!(has_active_t3_work(&dir.0.join("missing.sqlite")));

        // DB with idle runs/sessions returns `false`.
        let db_path = dir.0.join("statev2.sqlite");
        let conn = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE orchestration_v2_projection_runs (id TEXT, status TEXT);
             CREATE TABLE orchestration_v2_projection_sessions (id TEXT, status TEXT);
             INSERT INTO orchestration_v2_projection_runs VALUES ('r1', 'completed');",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        assert!(!has_active_t3_work(&db_path));

        // Insert a running job -> returns `true`.
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs VALUES ('r2', 'running')",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        assert!(has_active_t3_work(&db_path));
        Ok(())
    }

    #[test]
    fn active_work_checks_all_session_tables_and_fails_safe_on_schema_errors() -> T3Result<()> {
        let dir = TempDir::new("work-sessions")?;
        let db = dir.0.join("statev2.sqlite");
        let conn = Connection::open(&db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        assert!(has_active_t3_work(&db));
        for table in [
            "orchestration_v2_projection_provider_sessions",
            "projection_thread_sessions",
            "orchestration_v2_projection_sessions",
        ] {
            conn.execute_batch(&format!(
                "CREATE TABLE {table} (status TEXT) STRICT;
                 INSERT INTO {table} VALUES ('busy');"
            ))
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            assert!(has_active_t3_work(&db));
            conn.execute(&format!("UPDATE {table} SET status='idle'"), [])
                .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            assert!(!has_active_t3_work(&db));
        }
        conn.execute(
            "CREATE TABLE orchestration_v2_projection_runs (id TEXT) STRICT",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        assert!(has_active_t3_work(&db));
        Ok(())
    }

    #[test]
    fn bootout_classification_and_independent_loaded_and_error_propagation() -> T3Result<()> {
        // 1. classify_launchctl_bootout distinguishes "not loaded" from real errors.
        classify_launchctl_bootout(Some(0), "")?;
        classify_launchctl_bootout(Some(3), "Boot-out failed: 3: No such process")?;
        classify_launchctl_bootout(
            Some(113),
            "Could not find service \"com.t3hud.guardian\" in domain for user gui: 501",
        )?;
        assert!(
            classify_launchctl_bootout(Some(5), "Boot-out failed: 5: Input/output error").is_err()
        );
        assert!(classify_launchctl_bootout(Some(1), "Operation not permitted").is_err());
        assert!(classify_launchctl_bootout(None, "terminated by signal").is_err());

        // 2. Orphaned running launchd job without plist still reports loaded = true.
        let dir = TempDir::new("guardian-p1-13")?;
        let cfg = GuardianConfig::with_home_dir(&dir.0, 501);
        let mgr = GuardianManager::new(cfg, MockLaunchd::new());
        mgr.backend().set_loaded("gui/501/com.t3hud.guardian", true);

        let orphan = mgr.get_status()?;
        assert!(!orphan.enabled);
        assert!(orphan.loaded);

        // 3. Disabling propagates bootout error instead of silently reporting success.
        mgr.backend()
            .set_fail_bootout(Some("launchctl I/O error".to_owned()));
        assert!(mgr.set_enabled(false).is_err());
        assert!(mgr.get_status()?.loaded);

        // 4. Disabling propagates unsafe symlink plist removal failure.
        mgr.backend().set_fail_bootout(None);
        #[cfg(unix)]
        {
            let plist_path = mgr.plist_path();
            if let Some(parent) = plist_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let outside = dir.0.join("outside.plist");
            fs::write(&outside, "secret")?;
            std::os::unix::fs::symlink(&outside, &plist_path)?;
            let err = mgr.set_enabled(false);
            assert!(matches!(err, Err(T3Error::SymlinkEscape { .. })));
        }
        Ok(())
    }
}
