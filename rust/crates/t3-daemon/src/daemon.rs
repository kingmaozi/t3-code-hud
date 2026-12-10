//! Single-instance `HubDaemon` lifecycle manager coordinating UDS, loopback HTTP/SSE,
//! `hub-bridge*.json` atomic publication, `watchPid` liveness monitoring, and
//! `SIGINT`/`SIGTERM` graceful shutdown.

use crate::auth::{OriginPolicy, generate_token};
use crate::http_server::{HttpServerHandle, OriginChangedCallback};
use crate::router::{DaemonRuntimeMeta, HubRouter, HubRouterServices};
use crate::uds_server::UdsServerHandle;
use crate::updater_runtime::DaemonUpdaterRuntime;
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use t3_control::{
    AgyQuotaConfig, AgyQuotaReader, ArtifactAccessService, CurlStdinTransport, DEFAULT_POLICY_PATH,
    DevinQuotaConfig, DevinQuotaReader, ExternalQuotaAggregator, GuardianConfig, GuardianManager,
    HudUpdater, HudUpdaterConfig, NativeProcessEnvInspector, OpencodeGoQuotaConfig,
    OpencodeGoQuotaReader, SystemAgyCommandRunner, SystemLaunchd, TaskBoard, TaskBoardConfig,
    TelemetryGuardConfig, TelemetryGuardService, read_t3_environment_id,
};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result, normalize_project_root};
use t3_memory::{
    DEFAULT_EMBED_URL, EmbedProvider, LoopbackHttpEmbedClient, MemoryVault, NoopEmbedProvider,
    VaultConfig,
};
use t3_plugin_host::PluginHost;
use t3_telemetry::{TelemetryAggregator, TelemetryPaths};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const BRIDGE_LOCK_FILE: &str = "hub-bridge.lock";
const SHARED_BRIDGE_FILE: &str = "hub-bridge.json";
const DEFAULT_WATCH_INTERVAL_MS: u64 = 2_000;
const MIN_WATCH_INTERVAL_MS: u64 = 50;
const MAX_WATCH_INTERVAL_MS: u64 = 60_000;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Global async-signal-safe termination flag set by `SIGINT`/`SIGTERM`.
static SIGNAL_SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    SIGNAL_SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

/// Installs async-signal-safe `SIGINT` and `SIGTERM` handlers that flag graceful shutdown.
pub fn install_signal_handlers() {
    SIGNAL_SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
    #[cfg(unix)]
    {
        // SAFETY: `handle_termination_signal` only performs an async-signal-safe atomic store.
        unsafe {
            let _ = libc::signal(
                libc::SIGINT,
                handle_termination_signal as *const () as libc::sighandler_t,
            );
            let _ = libc::signal(
                libc::SIGTERM,
                handle_termination_signal as *const () as libc::sighandler_t,
            );
        }
    }
}

/// Returns `true` if a `SIGINT` or `SIGTERM` signal has been observed.
#[must_use]
pub fn signal_shutdown_requested() -> bool {
    SIGNAL_SHUTDOWN_REQUESTED.load(Ordering::Acquire)
}

/// Configuration for starting [`HubDaemon`].
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Home directory root used to isolate default paths.
    pub home_dir: PathBuf,
    /// Hub data directory (`~/.t3/hub`).
    pub hub_dir: PathBuf,
    /// HUD plugin directory (`~/.t3/hud-plugin`).
    pub plugin_dir: PathBuf,
    /// Runtime state directory holding `hubd.sock` and `hub-bridge*.json`.
    pub run_dir: PathBuf,
    /// Memory Vault directory (`<hub_dir>/memory`).
    pub vault_dir: PathBuf,
    /// Built-in official plugins directory (`<plugin_dir>/plugins`).
    pub builtin_plugins_dir: PathBuf,
    /// Unix Domain Socket path (`<run_dir>/hubd.sock`).
    pub socket_path: PathBuf,
    /// Loopback HTTP listen port (`0` = OS-assigned ephemeral port).
    pub http_port: u16,
    /// Optional host PID to monitor; daemon shuts down automatically when this PID exits.
    pub watch_pid: Option<u32>,
    /// Polling cadence for `watch_pid` liveness checks (ms, clamped `50..=60000`).
    pub watch_interval_ms: u64,
    /// Optional initial desktop Origin (`t3code://app` or `t3code-dev://app`).
    pub desktop_origin: Option<String>,
    /// Optional initial loopback Origin (`http://127.0.0.1:<port>` / `localhost` / `[::1]`).
    pub loopback_origin: Option<String>,
    /// Optional embedding service URL (pass `"offline"` to disable network probes).
    pub embed_url: Option<String>,
    /// Forces offline `NoopEmbedProvider` regardless of `T3_EMBED_URL`.
    pub force_offline_embed: bool,
}

impl DaemonConfig {
    /// Constructs a [`DaemonConfig`] from environment variables and standard T3 defaults.
    #[must_use]
    pub fn from_env() -> Self {
        let home_dir = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(env::temp_dir);

        let hub_dir = env_path("T3_HUB_DIR").unwrap_or_else(|| home_dir.join(".t3").join("hub"));
        let plugin_dir =
            env_path("T3_HUD_DIR").unwrap_or_else(|| home_dir.join(".t3").join("hud-plugin"));
        let run_dir = plugin_dir.join("run");
        let vault_dir = env_path("T3_MEMORY_VAULT_DIR")
            .or_else(|| env_path("T3_HUB_MEMORY_DIR"))
            .unwrap_or_else(|| hub_dir.join("memory"));
        let builtin_plugins_dir = plugin_dir.join("plugins");
        let socket_path = run_dir.join("hubd.sock");

        let watch_pid = env::var("T3_WATCH_PID")
            .ok()
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .filter(|&pid| pid > 0);
        let watch_interval_ms = env::var("T3_BRIDGE_WATCH_MS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|&ms| (MIN_WATCH_INTERVAL_MS..=MAX_WATCH_INTERVAL_MS).contains(&ms))
            .unwrap_or(DEFAULT_WATCH_INTERVAL_MS);

        let desktop_origin = env::var("T3_DESKTOP_ORIGIN")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let loopback_origin = env::var("T3_ALLOWED_LOOPBACK_ORIGIN")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let embed_url = env::var("T3_EMBED_URL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        Self {
            home_dir,
            hub_dir,
            plugin_dir,
            run_dir,
            vault_dir,
            builtin_plugins_dir,
            socket_path,
            http_port: 0,
            watch_pid,
            watch_interval_ms,
            desktop_origin,
            loopback_origin,
            embed_url,
            force_offline_embed: false,
        }
    }
}

/// Entry point for starting the unified T3 Hub daemon.
pub struct HubDaemon;

impl HubDaemon {
    /// Starts the single-instance UDS + loopback HTTP/SSE daemon, writes atomic `0600`
    /// `hub-bridge*.json` discovery records, and optionally monitors `watch_pid`.
    pub fn start(config: DaemonConfig) -> T3Result<DaemonHandle> {
        ensure_private_dir(&config.hub_dir)?;
        ensure_private_dir(&config.plugin_dir)?;
        ensure_private_dir(&config.run_dir)?;
        ensure_private_dir(&config.vault_dir)?;

        let pid = std::process::id();
        let token = generate_token()?;
        let origin_policy = Arc::new(RwLock::new(OriginPolicy::new(
            config.desktop_origin.as_deref(),
            config.loopback_origin.as_deref(),
        )));

        let (embed_provider, embed_label) =
            build_embed_provider(config.embed_url.as_deref(), config.force_offline_embed)?;
        let mut vault_cfg = VaultConfig::new(&config.vault_dir);
        vault_cfg.forbidden_roots = build_forbidden_roots(&config.home_dir, &config.hub_dir);
        let memory_vault = Arc::new(MemoryVault::open_with_config(
            vault_cfg,
            Arc::clone(&embed_provider),
        )?);

        let t3_base = config.home_dir.join(".t3");
        let t3_userdata = env_path("T3CODE_HOME").unwrap_or_else(|| t3_base.join("userdata"));
        let telemetry_paths = build_telemetry_paths(&config.home_dir, &t3_userdata);
        let telemetry = Arc::new(Mutex::new(TelemetryAggregator::new(telemetry_paths)));

        let plugin_host = Arc::new(PluginHost::new(
            &config.hub_dir,
            &config.builtin_plugins_dir,
        ));

        let mut board_cfg = TaskBoardConfig::with_home_dir(&config.home_dir);
        board_cfg.hub_plans_dir = config.hub_dir.join("task-plans");
        board_cfg.t3_db_path = t3_userdata.join("statev2.sqlite");
        let task_board = Arc::new(TaskBoard::new(board_cfg));
        let artifact_access = Arc::new(
            ArtifactAccessService::new(&config.home_dir, Vec::new())
                .with_board((*task_board).clone()),
        );

        let local_env_id = read_t3_environment_id(&t3_userdata);
        let mut agy_cfg = AgyQuotaConfig::with_base_dir(&t3_base);
        agy_cfg.user_data_dir = t3_userdata;
        agy_cfg.plugin_dir = config.plugin_dir.clone();
        let agy_reader = AgyQuotaReader::new(agy_cfg, SystemAgyCommandRunner);
        let devin_reader = DevinQuotaReader::new(
            DevinQuotaConfig::with_home_dir(&config.home_dir),
            CurlStdinTransport::default(),
        );
        let opencode_reader = OpencodeGoQuotaReader::new(
            OpencodeGoQuotaConfig::with_home_dir(&config.home_dir),
            CurlStdinTransport::default(),
        );
        let quota_aggregator = Arc::new(ExternalQuotaAggregator::new(
            local_env_id,
            agy_reader,
            devin_reader,
            opencode_reader,
        ));

        let telemetry_guard = Arc::new(TelemetryGuardService::new(
            TelemetryGuardConfig {
                plugin_dir: config.plugin_dir.clone(),
                profile_file: config.home_dir.join(".zshrc"),
                policy_path: PathBuf::from(DEFAULT_POLICY_PATH),
            },
            NativeProcessEnvInspector,
        ));

        let guardian = Arc::new(GuardianManager::new(
            GuardianConfig::with_home_dir(&config.home_dir, current_uid()),
            SystemLaunchd,
        ));

        let hud_updater = Arc::new(HudUpdater::new(
            HudUpdaterConfig::with_plugin_dir(&config.plugin_dir),
            CurlStdinTransport::default(),
        ));

        let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid,
            started_at: Instant::now(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            socket_path: config.socket_path.clone(),
            http_url: String::new(),
            token: token.clone(),
        }));

        let watch_pid_i32 = config
            .watch_pid
            .and_then(|p| i32::try_from(p).ok())
            .filter(|&p| p > 0);

        let router = Arc::new(HubRouter::new(HubRouterServices {
            memory_vault,
            embed_provider,
            embed_url: embed_label,
            telemetry,
            plugin_host,
            task_board,
            artifact_access,
            quota_aggregator,
            telemetry_guard,
            guardian,
            hud_updater,
            updater_runtime: Arc::new(DaemonUpdaterRuntime::new(
                config.plugin_dir.clone(),
                config.watch_pid,
                Arc::clone(&meta),
            )),
            home_dir: config.home_dir.clone(),
            hub_dir: config.hub_dir.clone(),
            plugin_dir: config.plugin_dir.clone(),
            watch_pid: watch_pid_i32,
            meta: Arc::clone(&meta),
        }));

        let shutdown = Arc::new(AtomicBool::new(false));

        // 1. Start UDS first so single-instance flock rejects duplicates immediately.
        let uds_server = UdsServerHandle::start(
            &config.socket_path,
            Arc::clone(&router),
            Arc::clone(&shutdown),
        )?;
        let bound_socket_path = uds_server.socket_path().to_path_buf();

        let run_guard = SafePathGuard::new(&config.run_dir)?;
        let publisher = Arc::new(BridgeRecordPublisher {
            run_guard,
            pid,
            watch_pid: config.watch_pid.unwrap_or(0),
            token: token.clone(),
            socket_path: bound_socket_path.clone(),
            http_url: RwLock::new(String::new()),
        });

        let publisher_cb = Arc::clone(&publisher);
        let on_origin_changed: OriginChangedCallback =
            Arc::new(move |policy: &OriginPolicy| publisher_cb.publish(policy));

        // 2. Start loopback HTTP/1.1 + SSE server.
        let http_server = match HttpServerHandle::start(
            config.http_port,
            token.clone(),
            Arc::clone(&origin_policy),
            Arc::clone(&router),
            Some(on_origin_changed),
            Arc::clone(&shutdown),
        ) {
            Ok(srv) => srv,
            Err(err) => {
                uds_server.shutdown();
                return Err(err);
            }
        };

        let http_url = http_server.url().to_owned();
        if let Ok(mut m) = meta.write() {
            m.socket_path = bound_socket_path.clone();
            m.http_url = http_url.clone();
        }
        if let Ok(mut u) = publisher.http_url.write() {
            *u = http_url.clone();
        }

        // 3. Publish atomic 0600 `hub-bridge.json` & `hub-bridge-<watchPid>.json`.
        let initial_policy = http_server.origin_policy_snapshot();
        if let Err(err) = publisher.publish(&initial_policy) {
            http_server.shutdown();
            uds_server.shutdown();
            return Err(err);
        }

        // 4. Optional `watchPid` liveness monitor thread.
        let watch_thread = if let Some(wpid) = config.watch_pid.filter(|&p| p > 0) {
            let interval = Duration::from_millis(
                config
                    .watch_interval_ms
                    .clamp(MIN_WATCH_INTERVAL_MS, MAX_WATCH_INTERVAL_MS),
            );
            let watch_shutdown = Arc::clone(&shutdown);
            let handle = thread::Builder::new()
                .name("t3-daemon-watch-pid".to_owned())
                .spawn(move || {
                    run_watch_pid_loop(wpid, interval, &watch_shutdown);
                })
                .map_err(|err| {
                    T3Error::Other(format!("failed to spawn watchPid monitor thread: {err}"))
                })?;
            Some(handle)
        } else {
            None
        };

        Ok(DaemonHandle {
            pid,
            http_url,
            token,
            socket_path: bound_socket_path,
            run_dir: config.run_dir,
            shutdown,
            cleaned_up: AtomicBool::new(false),
            http_server,
            uds_server,
            publisher,
            watch_thread: Mutex::new(watch_thread),
        })
    }
}

/// Lifecycle handle for a running [`HubDaemon`].
///
/// Automatically performs graceful shutdown and ownership-checked file cleanup on [`Drop`].
pub struct DaemonHandle {
    pid: u32,
    http_url: String,
    token: String,
    socket_path: PathBuf,
    run_dir: PathBuf,
    shutdown: Arc<AtomicBool>,
    cleaned_up: AtomicBool,
    http_server: HttpServerHandle,
    uds_server: UdsServerHandle,
    publisher: Arc<BridgeRecordPublisher>,
    watch_thread: Mutex<Option<JoinHandle<()>>>,
}

impl DaemonHandle {
    /// Returns the daemon's OS PID.
    #[must_use]
    pub const fn pid(&self) -> u32 {
        self.pid
    }

    /// Returns the bound loopback HTTP base URL (`http://127.0.0.1:<port>`).
    #[must_use]
    pub fn http_url(&self) -> &str {
        &self.http_url
    }

    /// Returns the 64-char CSPRNG authentication token.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Returns the canonical Unix Domain Socket path (`<run_dir>/hubd.sock`).
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Returns the runtime directory path.
    #[must_use]
    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    /// Returns `true` once shutdown has been requested (via signal, `watchPid`, or [`Self::shutdown`]).
    #[must_use]
    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire) || signal_shutdown_requested()
    }

    /// Blocks until a termination signal (`SIGINT`/`SIGTERM`), `watchPid` exit, or [`Self::shutdown`]
    /// occurs, then executes graceful cleanup.
    pub fn wait_until_shutdown(&self) {
        while !self.is_shutdown() {
            thread::sleep(Duration::from_millis(50));
        }
        self.shutdown();
    }

    /// Gracefully stops HTTP, UDS, and `watchPid` threads, waits up to `1500ms` for
    /// in-flight RPCs to drain, and then cleans up owned `hubd.sock` and `hub-bridge*.json`.
    pub fn shutdown(&self) {
        if self.cleaned_up.swap(true, Ordering::AcqRel) {
            return;
        }
        let drain_deadline = Instant::now() + SHUTDOWN_DRAIN_TIMEOUT;
        self.shutdown.store(true, Ordering::Release);

        if let Ok(mut guard) = self.watch_thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
        self.http_server.signal_and_join_accept();
        self.uds_server.signal_and_join_accept();
        self.http_server.wait_drained(drain_deadline);
        self.uds_server.wait_drained(drain_deadline);
        self.uds_server.cleanup_socket_and_lock();
        self.publisher.cleanup_if_owned();
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct BridgeRecordPublisher {
    run_guard: SafePathGuard,
    pid: u32,
    watch_pid: u32,
    token: String,
    socket_path: PathBuf,
    http_url: RwLock<String>,
}

impl BridgeRecordPublisher {
    fn instance_file_name(&self) -> Option<String> {
        if self.watch_pid > 0 {
            Some(format!("hub-bridge-{}.json", self.watch_pid))
        } else {
            None
        }
    }

    fn publish(&self, policy: &OriginPolicy) -> T3Result<()> {
        let url = self.http_url.read().map(|g| g.clone()).unwrap_or_default();
        if url.is_empty() {
            return Err(T3Error::Other(
                "cannot publish bridge record before HTTP server binds".to_owned(),
            ));
        }
        let payload = json!({
            "url": url,
            "token": self.token,
            "pid": self.pid,
            "watchPid": self.watch_pid,
            "desktopOrigin": policy.stripped_desktop_origin(),
            "loopbackOrigin": policy.loopback_origin(),
            "socketPath": self.socket_path.to_string_lossy(),
        });
        let encoded = serde_json::to_vec(&payload)
            .map_err(|err| T3Error::Protocol(format!("serialize bridge record failed: {err}")))?;

        let _lock =
            FlockGuard::lock_exclusive_in_guard(&self.run_guard, Path::new(BRIDGE_LOCK_FILE))?;
        if let Some(inst_name) = self.instance_file_name() {
            self.run_guard
                .atomic_write_0600(Path::new(&inst_name), &encoded)?;
        }
        if self.can_update_shared_bridge() {
            self.run_guard
                .atomic_write_0600(Path::new(SHARED_BRIDGE_FILE), &encoded)?;
        }
        Ok(())
    }

    fn can_update_shared_bridge(&self) -> bool {
        let Some(existing) = self.read_json_record(SHARED_BRIDGE_FILE) else {
            return true;
        };
        let existing_pid = existing
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        if existing_pid == 0 || existing_pid == self.pid || !is_pid_alive(existing_pid) {
            return true;
        }
        let existing_watch = existing
            .get("watchPid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        if self.watch_pid > 0 && existing_watch == self.watch_pid {
            return true;
        }
        existing_watch > 0 && !is_pid_alive(existing_watch)
    }

    fn cleanup_if_owned(&self) {
        let Ok(_lock) =
            FlockGuard::lock_exclusive_in_guard(&self.run_guard, Path::new(BRIDGE_LOCK_FILE))
        else {
            return;
        };
        if let Some(inst_name) = self.instance_file_name() {
            self.unlink_if_owned(&inst_name);
        }
        self.unlink_if_owned(SHARED_BRIDGE_FILE);
    }

    fn unlink_if_owned(&self, file_name: &str) {
        let Some(record) = self.read_json_record(file_name) else {
            return;
        };
        let rec_pid = record
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        let rec_token = record.get("token").and_then(Value::as_str);
        if rec_pid == Some(self.pid) && rec_token == Some(self.token.as_str()) {
            let _ = self.run_guard.remove_file_safe(Path::new(file_name));
        }
    }

    fn read_json_record(&self, file_name: &str) -> Option<Value> {
        let bytes = self
            .run_guard
            .read_regular_limited(Path::new(file_name), 64 * 1024)
            .ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

fn run_watch_pid_loop(watch_pid: u32, interval: Duration, shutdown: &AtomicBool) {
    while !shutdown.load(Ordering::Acquire) {
        if !is_pid_alive(watch_pid) {
            shutdown.store(true, Ordering::Release);
            break;
        }
        let sleep_deadline = Instant::now() + interval;
        while Instant::now() < sleep_deadline {
            if shutdown.load(Ordering::Acquire) {
                return;
            }
            let remaining = sleep_deadline.saturating_duration_since(Instant::now());
            thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }
}

/// Checks whether a process `pid` is alive using `kill(pid, 0)`.
#[must_use]
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: `kill(pid, 0)` performs only an existence/permission check and sends no signal.
        let rc = unsafe { libc::kill(raw_pid, 0) };
        if rc == 0 {
            return true;
        }
        matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        )
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: `getuid()` has no preconditions and always succeeds.
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn ensure_private_dir(dir: &Path) -> T3Result<()> {
    if !dir.exists() {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: dir.to_path_buf(),
        });
    }
    if !meta.file_type().is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "expected directory at {}",
            dir.display()
        )));
    }
    Ok(())
}

fn build_forbidden_roots(home_dir: &Path, hub_dir: &Path) -> Vec<PathBuf> {
    vec![
        normalize_project_root(home_dir),
        normalize_project_root(&home_dir.join(".t3")),
        normalize_project_root(&home_dir.join(".t3").join("hub")),
        normalize_project_root(hub_dir),
    ]
}

fn build_telemetry_paths(home_dir: &Path, t3_userdata: &Path) -> TelemetryPaths {
    let xdg_data_home = env_path("XDG_DATA_HOME");
    let muse_data_root = env_path("MUSE_DATA_DIR")
        .or_else(|| xdg_data_home.as_ref().map(|d| d.join("muse")))
        .unwrap_or_else(|| home_dir.join(".local").join("share").join("muse"));
    let codex_home = env_path("CODEX_HOME").unwrap_or_else(|| home_dir.join(".codex"));
    let devin_data_root = env_path("DEVIN_DATA_DIR")
        .or_else(|| xdg_data_home.as_ref().map(|d| d.join("devin")))
        .unwrap_or_else(|| home_dir.join(".local").join("share").join("devin"));

    TelemetryPaths {
        statev2_db: t3_userdata.join("statev2.sqlite"),
        model_rates_path: t3_userdata.join("usage-model-rates.json"),
        muse_sessions_root: muse_data_root.join("sessions"),
        muse_index_db: muse_data_root.join("session-index.db"),
        codex_sessions_root: codex_home.join("sessions"),
        agy_providers_root: t3_userdata.join("providers").join("antigravity"),
        devin_sessions_db: devin_data_root.join("cli").join("sessions.db"),
    }
}

fn build_embed_provider(
    explicit_url: Option<&str>,
    force_offline: bool,
) -> T3Result<(Arc<dyn EmbedProvider>, String)> {
    if force_offline {
        return Ok((Arc::new(NoopEmbedProvider), "offline".to_owned()));
    }
    let env_url = env::var("T3_EMBED_URL").ok();
    let chosen = explicit_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| env_url.as_deref().map(str::trim).filter(|s| !s.is_empty()));

    let url = match chosen {
        Some(raw) => {
            let low = raw.to_ascii_lowercase();
            if matches!(low.as_str(), "none" | "offline" | "disabled" | "off") {
                return Ok((Arc::new(NoopEmbedProvider), "offline".to_owned()));
            }
            raw
        }
        None => DEFAULT_EMBED_URL,
    };
    let client = LoopbackHttpEmbedClient::new(url)?;
    Ok((Arc::new(client), url.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uds_server::uds_call;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::atomic::AtomicUsize;

    struct ShortTempDir(PathBuf);

    impl ShortTempDir {
        fn new(tag: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            // Keep path short for macOS 104-byte Unix socket sun_path limit.
            let dir = PathBuf::from("/tmp").join(format!("t3d-{tag}-{}-{n}", std::process::id()));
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

    fn test_config(root: &Path) -> DaemonConfig {
        let hub_dir = root.join("hub");
        let plugin_dir = root.join("hud");
        let run_dir = root.join("run");
        let vault_dir = hub_dir.join("mem");
        let builtin_plugins_dir = root.join("builtin");
        let socket_path = run_dir.join("hubd.sock");
        DaemonConfig {
            home_dir: root.to_path_buf(),
            hub_dir,
            plugin_dir,
            run_dir,
            vault_dir,
            builtin_plugins_dir,
            socket_path,
            http_port: 0,
            watch_pid: None,
            watch_interval_ms: 100,
            desktop_origin: None,
            loopback_origin: None,
            embed_url: Some("offline".to_owned()),
            force_offline_embed: true,
        }
    }

    fn raw_http(url: &str, raw_request: &str) -> T3Result<(u16, String, String)> {
        let addr = url
            .strip_prefix("http://")
            .ok_or_else(|| T3Error::Protocol("bad test url".to_owned()))?;
        let mut stream = TcpStream::connect(addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.write_all(raw_request.as_bytes())?;
        stream.flush()?;
        let mut resp = String::new();
        let _ = stream.read_to_string(&mut resp)?;
        let (head, body) = resp
            .split_once("\r\n\r\n")
            .ok_or_else(|| T3Error::Protocol("malformed HTTP response".to_owned()))?;
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split(' ').nth(1))
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| T3Error::Protocol("missing HTTP status code".to_owned()))?;
        Ok((status, head.to_owned(), body.to_owned()))
    }

    #[test]
    fn daemon_full_http_sse_uds_single_instance_and_cleanup() -> T3Result<()> {
        let dir = ShortTempDir::new("full")?;
        let cfg = test_config(&dir.0);
        let handle = HubDaemon::start(cfg.clone())?;

        // 1. Socket permissions must be strictly 0600; bridge record exists & 0600.
        #[cfg(unix)]
        {
            let sock_mode = fs::symlink_metadata(handle.socket_path())?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(sock_mode, 0o600);
            let bridge_path = handle.run_dir().join(SHARED_BRIDGE_FILE);
            let bridge_mode = fs::symlink_metadata(&bridge_path)?.permissions().mode() & 0o777;
            assert_eq!(bridge_mode, 0o600);
        }

        // 2. Second start on same socket must be rejected (single-instance lock).
        let dup = HubDaemon::start(cfg);
        assert!(matches!(dup, Err(T3Error::LockBusy { .. })));

        // 3. OPTIONS returns 204 with CORS headers.
        let (status, head, _) = raw_http(
            handle.http_url(),
            "OPTIONS /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: t3code://app\r\n\r\n",
        )?;
        assert_eq!(status, 204);
        assert!(head.contains("Access-Control-Allow-Origin: t3code://app"));
        assert!(head.contains("Access-Control-Allow-Headers: Content-Type, X-T3-Hud-Token"));

        // 4. Missing token / wrong token / illegal Origin all return 403.
        let body = r#"{"action":"hud:modelRates","payload":{}}"#;
        let (status, _, _) = raw_http(
            handle.http_url(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )?;
        assert_eq!(status, 403);

        let (status, _, _) = raw_http(
            handle.http_url(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: wrong\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )?;
        assert_eq!(status, 403);

        let (status, _, _) = raw_http(
            handle.http_url(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://evil.com:5173\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{body}",
                handle.token(),
                body.len()
            ),
        )?;
        assert_eq!(status, 403);

        // 5. Valid POST /hub-rpc returns 200 with model rates.
        let (status, _, resp_body) = raw_http(
            handle.http_url(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: t3code://app\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{body}",
                handle.token(),
                body.len()
            ),
        )?;
        assert_eq!(status, 200);
        let parsed: Value =
            serde_json::from_str(&resp_body).map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(parsed["ok"], true);

        // 6. POST /reload validates & updates loopbackOrigin and updates hub-bridge.json.
        let reload_body = r#"{"loopbackOrigin":"http://127.0.0.1:5173"}"#;
        let (status, _, resp_body) = raw_http(
            handle.http_url(),
            &format!(
                "POST /reload HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{reload_body}",
                handle.token(),
                reload_body.len()
            ),
        )?;
        assert_eq!(status, 200);
        let reload_json: Value =
            serde_json::from_str(&resp_body).map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(reload_json["ok"], true);
        assert_eq!(reload_json["loopbackOrigin"], "http://127.0.0.1:5173");

        // Now Origin: http://127.0.0.1:5173 is allowed!
        let (status, _, _) = raw_http(
            handle.http_url(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://127.0.0.1:5173\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{body}",
                handle.token(),
                body.len()
            ),
        )?;
        assert_eq!(status, 200);

        // 7. GET /events SSE emits initial `event: ready`.
        let addr = handle
            .http_url()
            .strip_prefix("http://")
            .ok_or_else(|| T3Error::Protocol("bad url".to_owned()))?;
        let mut sse_stream = TcpStream::connect(addr)?;
        sse_stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        sse_stream.write_all(
            format!(
                "GET /events HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {}\r\n\r\n",
                handle.token()
            )
            .as_bytes(),
        )?;
        let mut sse_buf = [0u8; 512];
        let n = sse_stream.read(&mut sse_buf)?;
        let sse_text = String::from_utf8_lossy(&sse_buf[..n]);
        assert!(sse_text.contains("200 OK"));
        assert!(sse_text.contains("text/event-stream"));
        assert!(sse_text.contains("event: ready"));
        drop(sse_stream);

        // 8. UDS direct call succeeds.
        let uds_status = uds_call(
            handle.socket_path(),
            "daemon:status",
            json!({}),
            Duration::from_secs(2),
        )?;
        assert_eq!(uds_status["ok"], true);
        assert_eq!(uds_status["pid"], handle.pid());

        // 9. Graceful shutdown cleans up hubd.sock and hub-bridge.json.
        let sock_path = handle.socket_path().to_path_buf();
        let bridge_path = handle.run_dir().join(SHARED_BRIDGE_FILE);
        handle.shutdown();
        assert!(!sock_path.exists());
        assert!(!bridge_path.exists());
        Ok(())
    }

    #[test]
    fn daemon_watch_pid_triggers_automatic_shutdown_when_target_exits() -> T3Result<()> {
        let dir = ShortTempDir::new("watch")?;
        let mut cfg = test_config(&dir.0);
        // Spawn a trivial child that exits immediately so we get a guaranteed-dead PID.
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()?;
        let dead_pid = child.id();
        let _ = child.wait()?;

        cfg.watch_pid = Some(dead_pid);
        cfg.watch_interval_ms = 50;
        let handle = HubDaemon::start(cfg)?;

        let deadline = Instant::now() + Duration::from_secs(2);
        while !handle.is_shutdown() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(handle.is_shutdown());
        handle.shutdown();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn daemon_recovers_stale_socket_rejects_symlink_and_enforces_http_limits() -> T3Result<()> {
        use std::os::unix::fs::symlink;
        use std::os::unix::net::UnixListener;

        let dir = ShortTempDir::new("stale")?;
        let cfg = test_config(&dir.0);
        fs::create_dir_all(&cfg.run_dir)?;

        // 1. Symlink at socket path must be strictly rejected.
        let decoy = dir.0.join("decoy");
        fs::write(&decoy, b"do-not-delete")?;
        symlink(&decoy, &cfg.socket_path)?;
        let symlink_err = HubDaemon::start(cfg.clone());
        assert!(matches!(symlink_err, Err(T3Error::SymlinkEscape { .. })));
        fs::remove_file(&cfg.socket_path)?;
        assert!(decoy.exists());

        // 2. Dead stale socket is cleaned up safely on startup.
        {
            let stale_listener = UnixListener::bind(&cfg.socket_path)?;
            drop(stale_listener);
        }
        assert!(cfg.socket_path.exists());
        let handle = HubDaemon::start(cfg)?;

        // 3. Invalid /reload origin returns 400 INVALID_ORIGIN.
        let bad_reload = r#"{"loopbackOrigin":"http://127.0.0.1"}"#;
        let (status, _, body) = raw_http(
            handle.http_url(),
            &format!(
                "POST /reload HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{bad_reload}",
                handle.token(),
                bad_reload.len()
            ),
        )?;
        assert_eq!(status, 400);
        assert!(body.contains("INVALID_ORIGIN"));

        // 4. Unknown route returns 404.
        let (status, _, _) = raw_http(
            handle.http_url(),
            &format!(
                "GET /does-not-exist HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {}\r\n\r\n",
                handle.token()
            ),
        )?;
        assert_eq!(status, 404);

        // 5. Declared Content-Length > 4 MiB returns 413.
        let (status, _, _) = raw_http(
            handle.http_url(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {}\r\nContent-Length: 5000000\r\n\r\n",
                handle.token()
            ),
        )?;
        assert_eq!(status, 413);

        // 6. Chunked transfer encoding works on POST /hub-rpc.
        let chunk_payload = r#"{"action":"daemon:health","payload":{}}"#;
        let chunk_req = format!(
            "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            handle.token(),
            chunk_payload.len(),
            chunk_payload
        );
        let (status, _, resp_body) = raw_http(handle.http_url(), &chunk_req)?;
        assert_eq!(status, 200);
        let parsed: Value =
            serde_json::from_str(&resp_body).map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(parsed["ok"], true);

        handle.shutdown();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn daemon_reload_readonly_run_dir_fails_closed_and_keeps_old_policy() -> T3Result<()> {
        struct ModeRestore(PathBuf);
        impl Drop for ModeRestore {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            }
        }

        let dir = ShortTempDir::new("ro-reload")?;
        let mut cfg = test_config(&dir.0);
        cfg.loopback_origin = Some("http://127.0.0.1:5173".to_owned());
        let handle = HubDaemon::start(cfg)?;

        let run_dir = handle.run_dir().to_path_buf();
        let _restore = ModeRestore(run_dir.clone());
        fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o500))?;

        let reload_body = r#"{"loopbackOrigin":"http://127.0.0.1:5888"}"#;
        let (status, _, body) = raw_http(
            handle.http_url(),
            &format!(
                "POST /reload HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{reload_body}",
                handle.token(),
                reload_body.len()
            ),
        )?;
        assert_eq!(status, 500);
        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["code"], "BRIDGE_PUBLISH_FAILED");

        // Old origin still works; failed new origin is still rejected with 403.
        let rpc_body = r#"{"action":"daemon:health","payload":{}}"#;
        let (s_old, _, _) = raw_http(
            handle.http_url(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://127.0.0.1:5173\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{rpc_body}",
                handle.token(),
                rpc_body.len()
            ),
        )?;
        assert_eq!(s_old, 200);

        let (s_new, _, _) = raw_http(
            handle.http_url(),
            &format!(
                "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://127.0.0.1:5888\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{rpc_body}",
                handle.token(),
                rpc_body.len()
            ),
        )?;
        assert_eq!(s_new, 403);

        // Restore write permissions so shutdown can clean up hubd.sock and hub-bridge.json.
        fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700))?;
        let bridge_disk: Value =
            serde_json::from_slice(&fs::read(run_dir.join(SHARED_BRIDGE_FILE))?)
                .map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(bridge_disk["loopbackOrigin"], "http://127.0.0.1:5173");

        handle.shutdown();
        Ok(())
    }
}
