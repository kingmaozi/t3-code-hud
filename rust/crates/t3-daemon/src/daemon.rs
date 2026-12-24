//! Single-instance `HubDaemon` lifecycle manager coordinating UDS, loopback HTTP/SSE,
//! `hub-bridge*.json` atomic publication, `watchPid` liveness monitoring, and
//! `SIGINT`/`SIGTERM` graceful shutdown.

use crate::auth::{OriginPolicy, generate_token};
use crate::http_server::{HttpServerHandle, OriginChangedCallback};
use crate::router::{DaemonCounters, DaemonRuntimeMeta, HubRouter, HubRouterServices};
use crate::uds_server::UdsServerHandle;
use crate::updater_runtime::DaemonUpdaterRuntime;
use serde_json::{Value, json};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};
use t3_control::{
    AgyQuotaConfig, AgyQuotaReader, ArtifactAccessService, CurlStdinTransport, DEFAULT_POLICY_PATH,
    DevinQuotaConfig, DevinQuotaReader, ExternalQuotaAggregator, GuardianConfig, GuardianManager,
    HttpRequest, HttpResponse, HttpTransport, HudUpdater, HudUpdaterConfig, MuseQuotaConfig,
    MuseQuotaReader, NativeProcessEnvInspector, OpencodeGoQuotaConfig, OpencodeGoQuotaReader,
    RetentionPolicy, SystemAgyCommandRunner, SystemLaunchd, SystemMuseCommandRunner, TaskBoard,
    TaskBoardConfig, TelemetryGuardConfig, TelemetryGuardService, UpdateCheckStatus,
    UpdateErrorCode, UpdaterRuntime, read_t3_environment_id, run_retention_prune_with_cancel,
};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result, normalize_project_root};
use t3_memory::{
    DEFAULT_EMBED_URL, EmbedProvider, LoopbackHttpEmbedClient, MemoryVault, NoopEmbedProvider,
    VaultConfig,
};
use t3_plugin_host::PluginHost;
use t3_telemetry::{SharedTelemetryAggregator, TelemetryPaths};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const BRIDGE_LOCK_FILE: &str = "hub-bridge.lock";
const SHARED_BRIDGE_FILE: &str = "hub-bridge.json";
const DEFAULT_WATCH_INTERVAL_MS: u64 = 2_000;
const MIN_WATCH_INTERVAL_MS: u64 = 50;
const MAX_WATCH_INTERVAL_MS: u64 = 60_000;
const DEFAULT_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(24 * 3600);
const MIN_MAINTENANCE_INTERVAL: Duration = Duration::from_millis(50);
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
    /// Optional pure-UDS HTTP/1.1 + SSE socket path (`--http-socket <path>`).
    /// When `Some`, disables loopback TCP binding (`http_url == ""`) and serves HTTP/SSE over UDS.
    pub http_socket_path: Option<PathBuf>,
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
    /// Interval between background retention maintenance sweeps (default: 24 hours).
    pub maintenance_interval: Duration,
    /// Enables startup and periodic whitelist-only retention pruning (default: `true`).
    pub enable_retention_maintenance: bool,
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
            http_socket_path: None,
            http_port: 0,
            watch_pid,
            watch_interval_ms,
            desktop_origin,
            loopback_origin,
            embed_url,
            force_offline_embed: false,
            maintenance_interval: DEFAULT_MAINTENANCE_INTERVAL,
            enable_retention_maintenance: true,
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

        let (embed_provider, embed_label) = build_embed_provider(
            &config.hub_dir,
            config.embed_url.as_deref(),
            config.force_offline_embed,
        )?;
        let mut vault_cfg = VaultConfig::new(&config.vault_dir);
        vault_cfg.forbidden_roots = build_forbidden_roots(&config.home_dir, &config.hub_dir);
        let memory_vault = Arc::new(MemoryVault::open_with_config(
            vault_cfg,
            Arc::clone(&embed_provider),
        )?);

        let t3_base = config.home_dir.join(".t3");
        let t3_userdata = env_path("T3CODE_HOME").unwrap_or_else(|| t3_base.join("userdata"));
        let telemetry_paths = build_telemetry_paths(&config.home_dir, &t3_userdata);
        let telemetry = Arc::new(SharedTelemetryAggregator::new(telemetry_paths));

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
        agy_cfg.user_data_dir = t3_userdata.clone();
        agy_cfg.plugin_dir = config.plugin_dir.clone();
        let agy_reader = AgyQuotaReader::new(agy_cfg, SystemAgyCommandRunner);
        let (devin_cfg, opencode_cfg) = quota_configs(&config.home_dir, xdg_home("XDG_DATA_HOME"));
        let devin_reader = DevinQuotaReader::new(devin_cfg, CurlStdinTransport::default());
        let opencode_reader =
            OpencodeGoQuotaReader::new(opencode_cfg, CurlStdinTransport::default());
        let mut muse_cfg = MuseQuotaConfig::with_home_dir(&config.home_dir);
        muse_cfg.user_data_dir = Some(t3_userdata.clone());
        let muse_reader = MuseQuotaReader::new(muse_cfg, SystemMuseCommandRunner);
        let quota_aggregator = Arc::new(ExternalQuotaAggregator::new(
            local_env_id,
            agy_reader,
            devin_reader,
            opencode_reader,
            muse_reader,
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

        let shutdown = Arc::new(AtomicBool::new(false));
        let mut updater_config = HudUpdaterConfig::with_plugin_dir(&config.plugin_dir);
        updater_config.hub_dir = config.hub_dir.clone();
        updater_config.installed_native_version =
            Some(crate::assets::embedded_version().to_owned());
        let hud_updater = Arc::new(HudUpdater::new(
            updater_config,
            UpdateTransport(Arc::clone(&shutdown)),
        ));

        let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid,
            started_at: Instant::now(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            socket_path: config.socket_path.clone(),
            http_url: String::new(),
            token: token.clone(),
            http_socket_path: None,
        }));

        let watch_pid_i32 = config
            .watch_pid
            .and_then(|p| i32::try_from(p).ok())
            .filter(|&p| p > 0);

        let updater_runtime = Arc::new(DaemonUpdaterRuntime::with_transport(
            config.plugin_dir.clone(),
            config.watch_pid,
            Arc::clone(&meta),
            t3_control::guardian::HudLoopbackTransport,
            Arc::new(is_pid_alive),
        ));
        let router = Arc::new(HubRouter::new_in_run_dir(
            HubRouterServices {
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
                hud_updater: hud_updater.clone(),
                updater_runtime: updater_runtime.clone(),
                home_dir: config.home_dir.clone(),
                hub_dir: config.hub_dir.clone(),
                plugin_dir: config.plugin_dir.clone(),
                watch_pid: watch_pid_i32,
                meta: Arc::clone(&meta),
            },
            config.run_dir.clone(),
        ));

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
            http_socket_path: RwLock::new(None),
        });

        let publisher_cb = Arc::clone(&publisher);
        let on_origin_changed: OriginChangedCallback =
            Arc::new(move |policy: &OriginPolicy| publisher_cb.publish(policy));

        // 2. Start HTTP/1.1 + SSE server (pure UDS when `http_socket_path` is set, else loopback TCP).
        let started_http = match config.http_socket_path.as_deref() {
            Some(http_sock) => HttpServerHandle::start_unix(
                http_sock,
                token.clone(),
                Arc::clone(&origin_policy),
                Arc::clone(&router),
                Some(on_origin_changed),
                Arc::clone(&shutdown),
            ),
            None => HttpServerHandle::start(
                config.http_port,
                token.clone(),
                Arc::clone(&origin_policy),
                Arc::clone(&router),
                Some(on_origin_changed),
                Arc::clone(&shutdown),
            ),
        };
        let http_server = match started_http {
            Ok(srv) => srv,
            Err(err) => {
                uds_server.shutdown();
                return Err(err);
            }
        };

        let http_url = http_server.url().to_owned();
        let bound_http_socket = http_server.socket_path().map(Path::to_path_buf);
        if let Ok(mut m) = meta.write() {
            m.socket_path = bound_socket_path.clone();
            m.http_url = http_url.clone();
            m.http_socket_path = bound_http_socket.clone();
        }
        if let Ok(mut u) = publisher.http_url.write() {
            *u = http_url.clone();
        }
        if let Ok(mut hs) = publisher.http_socket_path.write() {
            *hs = bound_http_socket;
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

        // 5. Startup & periodic whitelist-only retention maintenance (non-fatal).
        let maintenance_thread = if config.enable_retention_maintenance {
            match resolve_daemon_retention_scope(&config) {
                Ok(scope) => {
                    let _ = run_retention_prune_with_cancel(
                        &scope.t3_root,
                        &scope.policy,
                        None,
                        Some(shutdown.as_ref()),
                    );
                    let interval = config.maintenance_interval.max(MIN_MAINTENANCE_INTERVAL);
                    let maint_shutdown = Arc::clone(&shutdown);
                    match thread::Builder::new()
                        .name("t3-daemon-maintenance".to_owned())
                        .spawn(move || {
                            run_retention_maintenance_loop(&scope, interval, &maint_shutdown);
                        }) {
                        Ok(handle) => Some(handle),
                        Err(err) => {
                            eprintln!(
                                "t3-hub daemon: warning: failed to spawn maintenance thread (continuing without periodic retention): {err}"
                            );
                            None
                        }
                    }
                }
                Err(reason) => {
                    eprintln!("t3-hub daemon: skipping automatic retention maintenance: {reason}");
                    None
                }
            }
        } else {
            None
        };

        let observer_thread = start_state_observer(
            t3_userdata,
            config.hub_dir.join("task-plans"),
            config.hub_dir.join("companion"),
            Arc::clone(&router.event_bus),
            Arc::clone(&shutdown),
        )
        .map_err(|err| eprintln!("t3-hub daemon: state observer unavailable: {err}"))
        .ok();

        let companion = Arc::clone(&router.companion);
        // Share the RPC updater's cache, update lock and authenticated reload runtime.
        let auto_update_thread = if env::var("T3_HUB_DISABLE_AUTO_UPDATE").as_deref() != Ok("1")
            && ((!cfg!(test) && watch_pid_i32.is_some())
                || env::var("T3_HUB_ENABLE_AUTO_UPDATE").as_deref() == Ok("1"))
        {
            let plugin = config.plugin_dir.clone();
            let stop = Arc::clone(&shutdown);
            let delay = update_delay("T3_HUB_AUTO_UPDATE_INITIAL_DELAY_SEC", 45);
            let interval =
                update_delay("T3_HUB_AUTO_UPDATE_INTERVAL_SEC", 1800).max(Duration::from_secs(1));
            thread::Builder::new()
                .name("t3-daemon-auto-update".to_owned())
                .spawn(move || {
                    run_auto_update_loop(&stop, delay, interval, || {
                        auto_update_once(
                            &plugin,
                            &hud_updater,
                            updater_runtime.as_ref(),
                            &stop,
                            &router.counters,
                        );
                    });
                })
                .map_err(|err| eprintln!("t3-hub daemon: auto-update worker unavailable: {err}"))
                .ok()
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
            companion,
            cleaned_up: AtomicBool::new(false),
            http_server,
            uds_server,
            publisher,
            observer_thread: Mutex::new(observer_thread),
            watch_thread: Mutex::new(watch_thread),
            maintenance_thread: Mutex::new(maintenance_thread),
            auto_update_thread: Mutex::new(auto_update_thread),
        })
    }
}

type FileMetaStamp = Option<(Option<SystemTime>, u64)>;

fn snapshot_companion_stores(companion_dir: &Path) -> Vec<(String, FileMetaStamp, FileMetaStamp)> {
    const MAX_SCANNED_ENTRIES: usize = 256;
    const MAX_WATCHED_PROJECTS: usize = 64;

    let Ok(root_meta) = fs::symlink_metadata(companion_dir) else {
        return Vec::new();
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(companion_dir) else {
        return Vec::new();
    };
    let mut subdirs: Vec<String> = entries
        .flatten()
        .take(MAX_SCANNED_ENTRIES)
        .filter(|entry| {
            entry
                .file_type()
                .ok()
                .is_some_and(|ft| ft.is_dir() && !ft.is_symlink())
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    subdirs.sort();
    subdirs.truncate(MAX_WATCHED_PROJECTS);

    let file_stamp = |path: PathBuf| -> FileMetaStamp {
        fs::symlink_metadata(&path)
            .ok()
            .filter(|m| m.file_type().is_file())
            .map(|m| (m.modified().ok(), m.len()))
    };

    subdirs
        .into_iter()
        .map(|name| {
            let proj = companion_dir.join(&name);
            let db_stamp = file_stamp(proj.join("companion.sqlite"));
            let wal_stamp = file_stamp(proj.join("companion.sqlite-wal"));
            (name, db_stamp, wal_stamp)
        })
        .collect()
}

fn snapshot_fleet_global(companion_dir: &Path) -> FileMetaStamp {
    let root_meta = fs::symlink_metadata(companion_dir).ok()?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return None;
    }
    fs::symlink_metadata(companion_dir.join("fleet-global.json"))
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|m| (m.modified().ok(), m.len()))
}

fn start_state_observer(
    userdata: PathBuf,
    plans: PathBuf,
    companion_dir: PathBuf,
    bus: Arc<crate::event_bus::EventBus>,
    shutdown: Arc<AtomicBool>,
) -> std::io::Result<JoinHandle<()>> {
    let paths = [
        userdata.join("statev2.sqlite"),
        userdata.join("statev2.sqlite-wal"),
    ];
    let snapshot = move || {
        let db = paths
            .each_ref()
            .map(|p| fs::metadata(p).ok().map(|m| (m.modified().ok(), m.len())));
        let plan = fs::metadata(&plans).and_then(|m| m.modified()).ok();
        let companion = (
            snapshot_fleet_global(&companion_dir),
            snapshot_companion_stores(&companion_dir),
        );
        (db, plan, companion)
    };
    let mut previous = snapshot();
    thread::Builder::new()
        .name("t3-daemon-observer".into())
        .spawn(move || {
            while !bus.wait_for_shutdown(&shutdown, Duration::from_millis(1500)) {
                let current = snapshot();
                if previous.0 != current.0 {
                    bus.publish("telemetry:changed", json!({}));
                }
                if previous.1 != current.1 {
                    bus.publish("plan:changed", json!({}));
                }
                if previous.2 != current.2 {
                    bus.publish("companion:fleet-changed", json!({}));
                }
                previous = current;
            }
        })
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
    companion: Arc<crate::companion_supervisor::Supervisor>,
    cleaned_up: AtomicBool,
    http_server: HttpServerHandle,
    uds_server: UdsServerHandle,
    publisher: Arc<BridgeRecordPublisher>,
    observer_thread: Mutex<Option<JoinHandle<()>>>,
    watch_thread: Mutex<Option<JoinHandle<()>>>,
    maintenance_thread: Mutex<Option<JoinHandle<()>>>,
    auto_update_thread: Mutex<Option<JoinHandle<()>>>,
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

    /// Returns the canonical HTTP/SSE Unix Domain Socket path when started with `--http-socket`.
    #[must_use]
    pub fn http_socket_path(&self) -> Option<&Path> {
        self.http_server.socket_path()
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
        let update = self
            .auto_update_thread
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(worker) = &update {
            worker.thread().unpark();
        }

        // Stop accepting new HTTP/UDS connections and drain in-flight RPCs before joining
        // background threads so maintenance work never blocks RPC drain.
        self.http_server.signal_and_join_accept();
        self.uds_server.signal_and_join_accept();
        self.companion.shutdown();
        self.http_server.wait_drained(drain_deadline);
        self.uds_server.wait_drained(drain_deadline);

        if let Ok(mut guard) = self.observer_thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
        if let Ok(mut guard) = self.watch_thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
        if let Ok(mut guard) = self.maintenance_thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
        // Never extend the drain deadline for a blocking curl call. A late
        // response is discarded by UpdateTransport before it reaches apply.
        if let Some(worker) = update
            && worker.is_finished()
        {
            let _ = worker.join();
        }
        self.http_server.cleanup_socket_and_lock();
        self.uds_server.cleanup_socket_and_lock();
        self.publisher.cleanup_if_owned();
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct UpdateTransport(Arc<AtomicBool>);

impl HttpTransport for UpdateTransport {
    fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
        let check = || {
            if self.0.load(Ordering::Acquire) {
                Err(T3Error::Other("daemon stopping".into()))
            } else {
                Ok(())
            }
        };
        check()?;
        let response = CurlStdinTransport::default().request(req)?;
        check()?;
        Ok(response)
    }
}

fn update_delay(key: &str, fallback: u64) -> Duration {
    Duration::from_secs(
        env::var(key)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(fallback),
    )
}

fn run_auto_update_loop(
    stop: &AtomicBool,
    mut delay: Duration,
    interval: Duration,
    mut tick: impl FnMut(),
) {
    loop {
        let start = Instant::now();
        while !stop.load(Ordering::Acquire) && start.elapsed() < delay {
            thread::park_timeout(delay.saturating_sub(start.elapsed()));
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        tick();
        delay = interval;
    }
}

fn auto_update_once(
    plugin: &Path,
    updater: &HudUpdater<impl HttpTransport>,
    runtime: &dyn UpdaterRuntime,
    stop: &AtomicBool,
    counters: &DaemonCounters,
) {
    // Recheck the same setting as the UI after a potentially slow metadata request.
    let enabled =
        || !stop.load(Ordering::Acquire) && t3_control::read_auto_hot_update_enabled(plugin);
    if !enabled() {
        return;
    }
    match t3_control::custom_feed_configured(plugin) {
        Ok(true) => {}
        Ok(false) => {
            counters
                .auto_update_rejections
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        Err(_) => {
            counters
                .auto_update_failures
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    let check = updater.check(true);
    if !check.ok {
        counters
            .auto_update_failures
            .fetch_add(1, Ordering::Relaxed);
        return;
    }
    if check.status == Some(UpdateCheckStatus::Available) && check.channel.is_none() {
        counters
            .auto_update_rejections
            .fetch_add(1, Ordering::Relaxed);
        return;
    }
    if check.status == Some(UpdateCheckStatus::Available)
        && matches!(check.mode.as_deref(), Some("hot" | "staged"))
        && let Some(version) = check.available_version
        && enabled()
    {
        let result = updater.apply(&version, true, runtime);
        if result.code == Some(UpdateErrorCode::AutoUpdateDisabled) {
            counters
                .auto_update_rejections
                .fetch_add(1, Ordering::Relaxed);
        } else if !result.ok && result.code != Some(UpdateErrorCode::AutoUpdateAlreadyAttempted) {
            counters
                .auto_update_failures
                .fetch_add(1, Ordering::Relaxed);
            eprintln!(
                "t3-hub daemon: auto-update {version} failed: {:?}",
                result.code
            );
        }
    }
}

struct BridgeRecordPublisher {
    run_guard: SafePathGuard,
    pid: u32,
    watch_pid: u32,
    token: String,
    socket_path: PathBuf,
    http_url: RwLock<String>,
    http_socket_path: RwLock<Option<PathBuf>>,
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
        let http_sock = self.http_socket_path.read().ok().and_then(|g| g.clone());
        if url.is_empty() && http_sock.is_none() {
            return Err(T3Error::Other(
                "cannot publish bridge record before HTTP server binds".to_owned(),
            ));
        }
        let mut payload = json!({
            "url": url,
            "token": self.token,
            "pid": self.pid,
            "watchPid": self.watch_pid,
            "desktopOrigin": policy.stripped_desktop_origin(),
            "loopbackOrigin": policy.loopback_origin(),
            "socketPath": self.socket_path.to_string_lossy(),
        });
        if let (Some(sock), Some(obj)) = (http_sock.as_ref(), payload.as_object_mut()) {
            obj.insert(
                "httpSocketPath".to_owned(),
                Value::String(sock.to_string_lossy().into_owned()),
            );
        }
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

struct DaemonRetentionScope {
    t3_root: PathBuf,
    policy: RetentionPolicy,
}

fn absolutize_for_guard(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        env::current_dir()
            .and_then(fs::canonicalize)
            .map(|cwd| cwd.join(path))
            .map_err(|err| format!("failed to resolve current directory: {err}"))
    }
}

fn resolve_daemon_retention_scope(config: &DaemonConfig) -> Result<DaemonRetentionScope, String> {
    if !config.enable_retention_maintenance {
        return Err("disabled by configuration".to_owned());
    }
    if config.hub_dir.file_name() != Some(OsStr::new("hub")) {
        return Err(format!(
            "hub_dir basename is not 'hub': {}",
            config.hub_dir.display()
        ));
    }
    if config.plugin_dir.file_name() != Some(OsStr::new("hud-plugin")) {
        return Err(format!(
            "hud_dir basename is not 'hud-plugin': {}",
            config.plugin_dir.display()
        ));
    }
    let hub_parent = config
        .hub_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("hub_dir has no parent: {}", config.hub_dir.display()))?;
    let hud_parent = config
        .plugin_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("hud_dir has no parent: {}", config.plugin_dir.display()))?;

    let hub_parent_abs = absolutize_for_guard(hub_parent)?;
    let hud_parent_abs = absolutize_for_guard(hud_parent)?;
    let hub_root_guard = SafePathGuard::open_existing_dir_no_follow(&hub_parent_abs)
        .map_err(|err| format!("hub_dir parent failed symlink/dir verification: {err}"))?;
    let hud_root_guard = SafePathGuard::open_existing_dir_no_follow(&hud_parent_abs)
        .map_err(|err| format!("hud_dir parent failed symlink/dir verification: {err}"))?;

    #[cfg(unix)]
    let same_root = hub_root_guard.dev() == hud_root_guard.dev()
        && hub_root_guard.ino() == hud_root_guard.ino();
    #[cfg(not(unix))]
    let same_root = hub_root_guard.anchor() == hud_root_guard.anchor();
    if !same_root {
        return Err(format!(
            "hub_dir ({}) and hud_dir ({}) do not share the same t3 root layout",
            config.hub_dir.display(),
            config.plugin_dir.display()
        ));
    }

    #[cfg(unix)]
    {
        hub_root_guard
            .open_verified_dir(Path::new("hub"), false)
            .map_err(|err| format!("hub_dir failed symlink/dir verification: {err}"))?;
        hub_root_guard
            .open_verified_dir(Path::new("hud-plugin"), false)
            .map_err(|err| format!("hud_dir failed symlink/dir verification: {err}"))?;
    }

    let mut excluded_paths = vec![
        config.vault_dir.clone(),
        config.vault_dir.join("index.sqlite"),
        config.run_dir.clone(),
        config.socket_path.clone(),
        config.builtin_plugins_dir.clone(),
        config.hub_dir.join("memory"),
        config.hub_dir.join("task-plans"),
        config.plugin_dir.join("config.json"),
    ];
    if let Some(ref http_sock) = config.http_socket_path {
        excluded_paths.push(http_sock.clone());
    }
    let policy = RetentionPolicy {
        excluded_paths,
        ..Default::default()
    };
    Ok(DaemonRetentionScope {
        t3_root: hub_root_guard.anchor().to_path_buf(),
        policy,
    })
}

fn run_retention_maintenance_loop(
    scope: &DaemonRetentionScope,
    interval: Duration,
    shutdown: &AtomicBool,
) {
    while !shutdown.load(Ordering::Acquire) {
        let sleep_deadline = Instant::now() + interval;
        while Instant::now() < sleep_deadline {
            if shutdown.load(Ordering::Acquire) {
                return;
            }
            let remaining = sleep_deadline.saturating_duration_since(Instant::now());
            thread::sleep(remaining.min(Duration::from_millis(50)));
        }
        if shutdown.load(Ordering::Acquire) {
            return;
        }
        let _ =
            run_retention_prune_with_cancel(&scope.t3_root, &scope.policy, None, Some(shutdown));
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

pub(crate) fn xdg_home(key: &str) -> Option<PathBuf> {
    env_path(key).filter(|p| p.is_absolute())
}

fn quota_configs(home: &Path, data: Option<PathBuf>) -> (DevinQuotaConfig, OpencodeGoQuotaConfig) {
    let mut devin = DevinQuotaConfig::with_home_dir(home);
    let mut opencode = OpencodeGoQuotaConfig::with_home_dir(home);
    devin.xdg_data_home = data.clone();
    opencode.xdg_data_home = data;
    (devin, opencode)
}

fn persisted_embed_url(hub_dir: &Path) -> Option<String> {
    // Older files may contain only url/port, without the preset's mode/modelId.
    let guard = SafePathGuard::open_existing_dir_no_follow(hub_dir).ok()?;
    let bytes = guard
        .read_regular_limited(Path::new("embed-config.json"), 64 * 1024)
        .ok()?;
    let cfg: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(url) = cfg.get("url").and_then(Value::as_str).map(str::trim)
        && t3_memory::parse_loopback_url(url).is_ok()
    {
        return Some(url.to_owned());
    }
    let port = u16::try_from(cfg.get("port")?.as_u64()?).ok()?;
    (port != 0).then(|| format!("http://127.0.0.1:{port}/v1/embeddings"))
}

fn build_embed_provider(
    hub_dir: &Path,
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

    let persisted;
    let url = match chosen {
        Some(raw) => {
            let low = raw.to_ascii_lowercase();
            if matches!(low.as_str(), "none" | "offline" | "disabled" | "off") {
                return Ok((Arc::new(NoopEmbedProvider), "offline".to_owned()));
            }
            raw
        }
        None => {
            persisted = persisted_embed_url(hub_dir);
            persisted.as_deref().unwrap_or(DEFAULT_EMBED_URL)
        }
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

    #[test]
    fn auto_update_defaults_on_fails_closed_and_shutdown_wakes_the_timer() -> T3Result<()> {
        struct Counter<'a>(&'a AtomicUsize);
        impl HttpTransport for Counter<'_> {
            fn request(&self, _: &HttpRequest) -> T3Result<HttpResponse> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(T3Error::Other("no network".into()))
            }
        }
        let dir = ShortTempDir::new("defaults")?;
        let counters = DaemonCounters::default();
        fs::write(dir.0.join("hud-release.json"), r#"{"version":"1.0.0"}"#)?;
        let count = AtomicUsize::new(0);
        let updater = HudUpdater::new(HudUpdaterConfig::with_plugin_dir(&dir.0), Counter(&count));
        let runtime = t3_control::MockUpdaterRuntime::new(None);
        let stop = Arc::new(AtomicBool::new(false));
        let config = dir.0.join("config.json");
        fs::write(&config, "{")?;
        auto_update_once(&dir.0, &updater, &runtime, &stop, &counters);
        #[cfg(unix)]
        {
            fs::remove_file(&config)?;
            std::os::unix::fs::symlink(dir.0.join("hud-release.json"), &config)?;
            auto_update_once(&dir.0, &updater, &runtime, &stop, &counters);
            fs::remove_file(&config)?;
        }
        for value in [json!(false), json!("true"), Value::Null] {
            fs::write(
                dir.0.join("config.json"),
                json!({"autoHotUpdate":value}).to_string(),
            )?;
            auto_update_once(&dir.0, &updater, &runtime, &stop, &counters);
        }
        assert_eq!(count.load(Ordering::Relaxed), 0);
        fs::remove_file(&config)?;
        auto_update_once(&dir.0, &updater, &runtime, &stop, &counters);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        fs::write(&config, "{}")?;
        auto_update_once(&dir.0, &updater, &runtime, &stop, &counters);
        assert_eq!(count.load(Ordering::Relaxed), 2);
        fs::write(&config, r#"{"autoHotUpdate":true}"#)?;
        auto_update_once(&dir.0, &updater, &runtime, &stop, &counters);
        assert_eq!(count.load(Ordering::Relaxed), 3);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_stop = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            run_auto_update_loop(
                &worker_stop,
                Duration::ZERO,
                Duration::from_secs(1800),
                || {
                    let _ = tx.send(());
                },
            );
        });
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|e| T3Error::Other(e.to_string()))?;
        let start = Instant::now();
        stop.store(true, Ordering::Release);
        worker.thread().unpark();
        worker
            .join()
            .map_err(|_| T3Error::Other("worker failed".into()))?;
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(rx.try_recv().is_err());
        auto_update_once(&dir.0, &updater, &runtime, &stop, &counters);
        assert_eq!(count.load(Ordering::Relaxed), 3);
        assert_eq!(counters.auto_update_failures.load(Ordering::Relaxed), 3);
        Ok(())
    }

    #[test]
    fn unsigned_github_rejected_for_auto_but_manual_reload_uses_authenticated_loopback()
    -> T3Result<()> {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use t3_control::{
            ASSET_NAME, MockHttpTransport, RELEASES_BASE_URL, read_installed_version,
        };

        let dir = ShortTempDir::new("github")?;
        let plugin = &dir.0;
        let run = plugin.join("run");
        fs::create_dir_all(&run)?;
        fs::write(plugin.join("hud-release.json"), r#"{"version":"1.0.0"}"#)?;
        fs::write(
            plugin.join("config.json"),
            r#"{"autoHotUpdate":true,"updateFeedUrl":"","allowUnsignedGithub":true}"#,
        )?;
        let asset = json!({"schema":1,"version":"2.0.0","files":{
            "hud-release.cjs":"// release","hub-bridge.cjs":"// bridge",
            "rust-daemon-bridge.cjs":"// daemon","renderer-base.js":"// renderer",
            "hub-drawer-ui.js":"// drawer"
        }})
        .to_string()
        .into_bytes();
        let release = json!({"tag_name":"v2.0.0","draft":false,"prerelease":false,"assets":[{
            "name":ASSET_NAME,"state":"uploaded","size":asset.len(),
            "digest":format!("sha256:{}", t3_core::sha256_hex(&asset)),
            "browser_download_url":format!("{RELEASES_BASE_URL}/download/v2.0.0/{ASSET_NAME}")
        }]});
        let transport = MockHttpTransport::new();
        transport.push_json(200, &release);
        transport.push_json(200, &release);
        transport.push_response(200, vec![], asset);
        let updater = HudUpdater::new(HudUpdaterConfig::with_plugin_dir(plugin), transport);
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let url = format!("http://{}", listener.local_addr()?);
        let token = "a".repeat(64);
        fs::write(run.join("active.pid"), "42")?;
        fs::write(
            run.join("rpc-42.json"),
            json!({"pid":42,"url":url,"adminToken":token}).to_string(),
        )?;
        let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid: 43,
            started_at: Instant::now(),
            version: "1.0.0".into(),
            socket_path: run.join("fixture.sock"),
            http_url: url,
            token: token.clone(),
            http_socket_path: None,
        }));
        let runtime = DaemonUpdaterRuntime::with_transport(
            plugin.clone(),
            Some(42),
            meta,
            t3_control::guardian::HudLoopbackTransport,
            Arc::new(|_| true),
        );
        let server = thread::spawn(move || -> std::io::Result<()> {
            for route in [
                "/admin/status",
                "/admin/status",
                "/reload",
                "/admin/reload-ui",
                "/rpc",
                "/admin/status",
            ] {
                let (mut socket, _) = listener.accept()?;
                socket.set_read_timeout(Some(Duration::from_secs(2)))?;
                let mut reader = BufReader::new(&socket);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") && reader.read_line(&mut header)? > 0 {}
                assert!(header.starts_with(&format!(
                    "{} {route} HTTP/",
                    if route == "/admin/status" {
                        "GET"
                    } else {
                        "POST"
                    }
                )));
                assert!(header.contains(&format!("X-T3-Hud-Token: {token}\r\n")));
                let len = header
                    .lines()
                    .find_map(|s| s.strip_prefix("Content-Length: ")?.parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0; len];
                reader.read_exact(&mut body)?;
                if route == "/reload" {
                    assert_eq!(body, br#"{"originOnly":true}"#);
                }
                let response = json!({"ok":true,"pid":42,"mounted":true,"windows":[],"results":[{"injected":true}],
                    "bridgeHash":t3_core::sha256_hex(b"// bridge")});
                write!(
                    socket,
                    "HTTP/1.0 200 OK\r\nConnection: close\r\n\r\n{response}"
                )?;
            }
            Ok(())
        });
        let counters = DaemonCounters::default();
        auto_update_once(
            plugin,
            &updater,
            &runtime,
            &AtomicBool::new(false),
            &counters,
        );
        assert_eq!(counters.auto_update_rejections.load(Ordering::Relaxed), 1);
        assert_eq!(counters.auto_update_failures.load(Ordering::Relaxed), 0);
        assert_eq!(read_installed_version(plugin).as_deref(), Some("1.0.0"));
        assert!(!run.join("hud-auto-update-attempted.json").exists());
        assert!(updater.check(false).ok);
        assert!(updater.apply("2.0.0", false, &runtime).ok);
        assert_eq!(read_installed_version(plugin).as_deref(), Some("2.0.0"));
        server
            .join()
            .map_err(|_| T3Error::Other("mock IPC failed".into()))??;
        Ok(())
    }

    #[test]
    fn auto_update_signed_hot_reloads_and_native_only_stages() -> T3Result<()> {
        use std::process::Command;
        use t3_control::{MockHttpTransport, MockUpdaterRuntime, read_installed_version};
        for staged in [false, true] {
            let dir = ShortTempDir::new("auto-update")?;
            let plugin = dir.0.join("hud-plugin");
            fs::create_dir_all(plugin.join("run"))?;
            fs::write(plugin.join("hud-release.json"), r#"{"version":"1.0.0"}"#)?;
            let asset = if staged {
                fs::create_dir(dir.0.join("scripts"))?;
                fs::write(dir.0.join("scripts/upgrade-hud.cjs"), "// offline fixture")?;
                fs::write(dir.0.join("hud-release.json"), r#"{"version":"2.0.0"}"#)?;
                let output = Command::new("tar")
                    .current_dir(&dir.0)
                    .env("COPYFILE_DISABLE", "1")
                    .args([
                        "--format=ustar",
                        "-czf",
                        "release.tar.gz",
                        "hud-release.json",
                        "scripts/upgrade-hud.cjs",
                    ])
                    .output()?;
                assert!(output.status.success());
                fs::read(dir.0.join("release.tar.gz"))?
            } else {
                json!({"schema":1,"version":"2.0.0","files":{
                    "hud-release.cjs":"// release","hub-bridge.cjs":"// bridge",
                    "rust-daemon-bridge.cjs":"// daemon","renderer-base.js":"// renderer",
                    "hub-drawer-ui.js":"// drawer"
                }})
                .to_string()
                .into_bytes()
            };
            // Sign a local manifest with an ephemeral key, without adding a second
            // signing or archive dependency to the daemon crate.
            let output = Command::new("node").current_dir(&dir.0).env_remove("NODE_OPTIONS")
                .args(["-e", r#"
                    const crypto = require("node:crypto");
                    const [staged, bytes, sha256] = process.argv.slice(1);
                    const {publicKey, privateKey} = crypto.generateKeyPairSync("ed25519");
                    const key = publicKey.export({type:"spki",format:"der"}).subarray(-32);
                    const feed = "https://updates.example.com";
                    require("node:fs").writeFileSync("hud-plugin/config.json", JSON.stringify({
                        autoHotUpdate:true, updateFeedUrl:feed, updatePublicKey:key.toString("base64")
                    }));
                    const asset = {bytes:Number(bytes), sha256, url:feed+"/asset"};
                    const manifest = {channel:"stable", ...(staged === "true"
                        ? {fullArchive:{[process.platform+"-"+process.arch]:asset}} : {hotBundle:asset}),
                        minNativeVersion:staged === "true" ? "2.0.0" : "1.0.0",
                        publishedAt:"2026-01-01T00:00:00Z", schema:2, version:"2.0.0"};
                    manifest.signature = crypto.sign(null, Buffer.from(JSON.stringify(manifest)),privateKey).toString("base64");
                    console.log(JSON.stringify(manifest));
                "#, &staged.to_string(), &asset.len().to_string(), &t3_core::sha256_hex(&asset)])
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let transport = MockHttpTransport::new();
            transport.push_response(200, vec![], output.stdout.clone());
            transport.push_response(200, vec![], output.stdout);
            transport.push_response(200, vec![], asset);
            let updater = HudUpdater::new(HudUpdaterConfig::with_plugin_dir(&plugin), transport);
            let runtime = MockUpdaterRuntime::new(None);
            auto_update_once(
                &plugin,
                &updater,
                &runtime,
                &AtomicBool::new(false),
                &DaemonCounters::default(),
            );
            let ready = dir.0.join("hub/staged/staged-ready.json");
            if staged {
                assert!(runtime.reloaded_hashes().is_empty());
                assert_eq!(read_installed_version(&plugin).as_deref(), Some("1.0.0"));
                let record: Value = serde_json::from_slice(&fs::read(ready)?)
                    .map_err(|e| T3Error::Other(e.to_string()))?;
                assert_eq!(record["version"], "2.0.0");
                assert!(
                    dir.0
                        .join("hub/staged/v2.0.0/scripts/upgrade-hud.cjs")
                        .is_file()
                );
                assert!(plugin.join("run/hud-auto-update-attempted.json").is_file());
            } else {
                assert_eq!(runtime.reloaded_hashes().len(), 1);
                assert_eq!(read_installed_version(&plugin).as_deref(), Some("2.0.0"));
                assert!(!ready.exists());
            }
        }
        Ok(())
    }

    #[test]
    fn embedding_config_accepts_loopback_url_or_port_and_explicit_offline() -> T3Result<()> {
        let dir = ShortTempDir::new("embed-cfg")?;
        let path = dir.0.join("embed-config.json");
        fs::write(
            &path,
            r#"{"url":"http://localhost:9000/custom","port":8002}"#,
        )?;
        assert_eq!(
            persisted_embed_url(&dir.0).as_deref(),
            Some("http://localhost:9000/custom")
        );
        fs::write(&path, r#"{"url":"https://outside.invalid","port":8002}"#)?;
        assert_eq!(
            persisted_embed_url(&dir.0).as_deref(),
            Some("http://127.0.0.1:8002/v1/embeddings")
        );
        assert_eq!(
            build_embed_provider(&dir.0, Some("offline"), false)?.1,
            "offline"
        );
        assert_eq!(
            build_embed_provider(&dir.0, Some("http://localhost:9876/v1/embeddings"), false)?.1,
            "http://localhost:9876/v1/embeddings"
        );
        for invalid in [r#"{"port":65536}"#, r#"{"port":0}"#, "broken"] {
            fs::write(&path, invalid)?;
            assert!(persisted_embed_url(&dir.0).is_none());
        }
        Ok(())
    }

    #[test]
    fn quota_configs_forward_xdg_data_directory() -> T3Result<()> {
        let dir = ShortTempDir::new("xdg")?;
        let data = dir.0.join("custom-data");
        let (devin, opencode) = quota_configs(&dir.0, Some(data.clone()));
        assert_eq!(devin.xdg_data_home.as_deref(), Some(data.as_path()));
        assert_eq!(opencode.xdg_data_home.as_deref(), Some(data.as_path()));
        Ok(())
    }

    #[test]
    fn observer_detects_wal_and_plan_metadata_and_stops_immediately() -> T3Result<()> {
        use crate::event_bus::{EventBus, WaitResult};
        let dir = ShortTempDir::new("watch-meta")?;
        let bus = Arc::new(EventBus::default());
        let stop = Arc::new(AtomicBool::new(false));
        let companion_proj = dir.0.join("companion").join("proj-a");
        let worker = start_state_observer(
            dir.0.clone(),
            dir.0.join("task-plans"),
            dir.0.join("companion"),
            Arc::clone(&bus),
            Arc::clone(&stop),
        )?;
        fs::write(dir.0.join("statev2.sqlite-wal"), b"fixture")?;
        fs::create_dir(dir.0.join("task-plans"))?;
        fs::create_dir_all(&companion_proj)?;
        fs::write(companion_proj.join("companion.sqlite-wal"), b"fleet-wal")?;
        let mut names = Vec::new();
        let mut cursor = 0;
        while names.len() < 3 {
            let WaitResult::Events(events) = bus.wait_after(cursor, &stop, Duration::from_secs(4))
            else {
                break;
            };
            for event in events {
                cursor = event.id;
                names.push(event.event);
            }
        }
        let start = Instant::now();
        stop.store(true, Ordering::Release);
        bus.notify_shutdown();
        assert!(worker.join().is_ok());
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(
            names,
            [
                "telemetry:changed",
                "plan:changed",
                "companion:fleet-changed"
            ]
        );
        Ok(())
    }

    #[test]
    fn observer_detects_fleet_global_json_changes() -> T3Result<()> {
        use crate::event_bus::{EventBus, WaitResult};
        let dir = ShortTempDir::new("watch-fleet-global")?;
        let companion_dir = dir.0.join("companion");
        fs::create_dir_all(&companion_dir)?;
        let bus = Arc::new(EventBus::default());
        let stop = Arc::new(AtomicBool::new(false));
        let worker = start_state_observer(
            dir.0.clone(),
            dir.0.join("task-plans"),
            companion_dir.clone(),
            Arc::clone(&bus),
            Arc::clone(&stop),
        )?;

        fs::write(
            companion_dir.join("fleet-global.json"),
            br#"{"globalPaused":true,"updatedAtMs":1735000000000}"#,
        )?;
        let WaitResult::Events(events) = bus.wait_after(0, &stop, Duration::from_secs(4)) else {
            stop.store(true, Ordering::Release);
            bus.notify_shutdown();
            let _ = worker.join();
            return Err(T3Error::Protocol(
                "missing companion:fleet-changed for fleet-global.json".to_owned(),
            ));
        };
        stop.store(true, Ordering::Release);
        bus.notify_shutdown();
        assert!(worker.join().is_ok());
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, "companion:fleet-changed");
        Ok(())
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
            http_socket_path: None,
            http_port: 0,
            watch_pid: None,
            watch_interval_ms: 100,
            desktop_origin: None,
            loopback_origin: None,
            embed_url: Some("offline".to_owned()),
            force_offline_embed: true,
            maintenance_interval: DEFAULT_MAINTENANCE_INTERVAL,
            enable_retention_maintenance: true,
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
        for key in [
            "httpSpawnFailures",
            "autoUpdateRejections",
            "autoUpdateFailures",
        ] {
            assert_eq!(uds_status[key], 0);
        }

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

    #[cfg(unix)]
    #[test]
    fn daemon_startup_retention_prunes_old_backups_preserves_memory_and_shuts_down_fast()
    -> T3Result<()> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;
        use std::time::{SystemTime, UNIX_EPOCH};

        fn set_mtime(path: &Path, epoch_secs: i64) -> T3Result<()> {
            let c_path = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| T3Error::Other("nul byte in path".to_owned()))?;
            let times = [
                libc::timespec {
                    tv_sec: epoch_secs,
                    tv_nsec: 0,
                },
                libc::timespec {
                    tv_sec: epoch_secs,
                    tv_nsec: 0,
                },
            ];
            // SAFETY: `c_path` is NUL-terminated and `times` is a valid 2-element `timespec` array.
            let rc = unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                return Err(T3Error::Io(std::io::Error::last_os_error()));
            }
            Ok(())
        }

        let dir = ShortTempDir::new("ret")?;
        let t3_root = dir.0.join(".t3");
        let hub_dir = t3_root.join("hub");
        let plugin_dir = t3_root.join("hud-plugin");
        let run_dir = plugin_dir.join("run");
        let vault_dir = hub_dir.join("memory");
        let backups_dir = hub_dir.join("backups");
        let retired_dir = hub_dir.join("retired-agents");
        for d in [&vault_dir, &backups_dir, &retired_dir, &run_dir] {
            fs::create_dir_all(d)?;
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1_800_000_000);
        let old = (now.saturating_sub(15 * 86_400)) as i64;

        let mem_sentinel = vault_dir.join("sentinel.md");
        fs::write(&mem_sentinel, b"memory-must-never-be-touched")?;
        set_mtime(&mem_sentinel, old)?;

        let cfg_sentinel = plugin_dir.join("config.json");
        fs::write(&cfg_sentinel, br#"{"defaultLang":"zh"}"#)?;
        set_mtime(&cfg_sentinel, old)?;

        for idx in 1..=7u64 {
            let hud_bak = plugin_dir.join(format!(".backup-snap-{idx}"));
            fs::create_dir_all(&hud_bak)?;
            fs::write(hud_bak.join("f.js"), b"old")?;
            set_mtime(&hud_bak, old + (idx as i64) * 60)?;

            let hub_bak = backups_dir.join(format!("bak-{idx}.tar"));
            fs::write(&hub_bak, b"bak")?;
            set_mtime(&hub_bak, old + (idx as i64) * 60)?;

            let ret_file = retired_dir.join(format!("retired-{idx}.md"));
            fs::write(&ret_file, b"ret")?;
            set_mtime(&ret_file, old + (idx as i64) * 60)?;
        }

        // Guardrail: non-"hub" hub_dir or symlinked parent must never resolve a retention root.
        let mut bad_hub_cfg = test_config(&dir.0);
        bad_hub_cfg.hub_dir = t3_root.join("custom-hub");
        bad_hub_cfg.plugin_dir = plugin_dir.clone();
        assert!(resolve_daemon_retention_scope(&bad_hub_cfg).is_err());

        let sym_root = dir.0.join("sym-t3");
        symlink(&t3_root, &sym_root)?;
        let mut sym_cfg = test_config(&dir.0);
        sym_cfg.hub_dir = sym_root.join("hub");
        sym_cfg.plugin_dir = sym_root.join("hud-plugin");
        assert!(resolve_daemon_retention_scope(&sym_cfg).is_err());

        let cfg = DaemonConfig {
            home_dir: dir.0.clone(),
            hub_dir,
            plugin_dir: plugin_dir.clone(),
            run_dir: run_dir.clone(),
            vault_dir,
            builtin_plugins_dir: plugin_dir.join("plugins"),
            socket_path: run_dir.join("hubd.sock"),
            http_socket_path: None,
            http_port: 0,
            watch_pid: None,
            watch_interval_ms: 100,
            desktop_origin: None,
            loopback_origin: None,
            embed_url: Some("offline".to_owned()),
            force_offline_embed: true,
            maintenance_interval: Duration::from_secs(24 * 3600),
            enable_retention_maintenance: true,
        };

        let handle = HubDaemon::start(cfg)?;

        // Startup retention sweep pruned oldest 2 per bucket (1..=2) and kept newest 5 (3..=7).
        assert!(!plugin_dir.join(".backup-snap-1").exists());
        assert!(!plugin_dir.join(".backup-snap-2").exists());
        assert!(plugin_dir.join(".backup-snap-3").exists());
        assert!(!backups_dir.join("bak-1.tar").exists());
        assert!(!backups_dir.join("bak-2.tar").exists());
        assert!(backups_dir.join("bak-3.tar").exists());
        assert!(!retired_dir.join("retired-1.md").exists());
        assert!(!retired_dir.join("retired-2.md").exists());
        assert!(retired_dir.join("retired-3.md").exists());

        // Memory and config files must be 100% untouched.
        assert_eq!(fs::read(&mem_sentinel)?, b"memory-must-never-be-touched");
        assert_eq!(fs::read(&cfg_sentinel)?, br#"{"defaultLang":"zh"}"#);

        // Shutdown must join the 24h maintenance thread promptly (well under 1s).
        let t0 = Instant::now();
        handle.shutdown();
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "shutdown took too long joining maintenance thread: {:?}",
            t0.elapsed()
        );
        Ok(())
    }

    #[cfg(unix)]
    fn set_test_mtime(path: &Path, epoch_secs: i64) -> T3Result<()> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| T3Error::Other("nul byte in path".to_owned()))?;
        let times = [libc::timespec {
            tv_sec: epoch_secs,
            tv_nsec: 0,
        }; 2];
        // SAFETY: `c_path` is NUL-terminated and `times` is a valid 2-element `timespec` array.
        let rc = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(T3Error::Io(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn daemon_skips_auto_retention_when_hub_and_hud_dirs_are_split() -> T3Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};

        let dir = ShortTempDir::new("split-ret")?;
        let side_a = dir.0.join("a/.t3");
        let side_b = dir.0.join("b/.t3");
        let hub_dir = side_a.join("hub");
        let plugin_dir = side_b.join("hud-plugin");
        let run_dir = plugin_dir.join("run");
        let vault_dir = hub_dir.join("memory");
        let a_hud = side_a.join("hud-plugin");
        let a_bak = hub_dir.join("backups");
        let b_bak = side_b.join("hub/backups");
        for d in [&vault_dir, &run_dir, &a_hud, &a_bak, &b_bak] {
            fs::create_dir_all(d)?;
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1_800_000_000);
        let old = (now.saturating_sub(25 * 86_400)) as i64;

        for idx in 1..=7u64 {
            let p_a_hud = a_hud.join(format!(".backup-a-{idx}"));
            fs::create_dir_all(&p_a_hud)?;
            set_test_mtime(&p_a_hud, old + (idx as i64) * 60)?;

            let p_a_bak = a_bak.join(format!("a-{idx}.bak"));
            fs::write(&p_a_bak, b"a")?;
            set_test_mtime(&p_a_bak, old + (idx as i64) * 60)?;

            let p_b_hud = plugin_dir.join(format!(".backup-b-{idx}"));
            fs::create_dir_all(&p_b_hud)?;
            set_test_mtime(&p_b_hud, old + (idx as i64) * 60)?;

            let p_b_bak = b_bak.join(format!("b-{idx}.bak"));
            fs::write(&p_b_bak, b"b")?;
            set_test_mtime(&p_b_bak, old + (idx as i64) * 60)?;
        }

        let cfg = DaemonConfig {
            home_dir: dir.0.clone(),
            hub_dir,
            plugin_dir: plugin_dir.clone(),
            run_dir: run_dir.clone(),
            vault_dir,
            builtin_plugins_dir: plugin_dir.join("plugins"),
            socket_path: run_dir.join("hubd.sock"),
            http_socket_path: None,
            http_port: 0,
            watch_pid: None,
            watch_interval_ms: 100,
            desktop_origin: None,
            loopback_origin: None,
            embed_url: Some("offline".to_owned()),
            force_offline_embed: true,
            maintenance_interval: Duration::from_secs(24 * 3600),
            enable_retention_maintenance: true,
        };
        assert!(resolve_daemon_retention_scope(&cfg).is_err());

        let handle = HubDaemon::start(cfg)?;
        // Neither side A nor side B may be touched when hub_dir and hud_dir are split.
        assert!(a_hud.join(".backup-a-1").exists());
        assert!(a_bak.join("a-1.bak").exists());
        assert!(plugin_dir.join(".backup-b-1").exists());
        assert!(b_bak.join("b-1.bak").exists());
        handle.shutdown();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn daemon_retention_protects_active_vault_inside_backups_while_pruning_other_old_backups()
    -> T3Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};

        let dir = ShortTempDir::new("vault-excl")?;
        let t3_root = dir.0.join(".t3");
        let hub_dir = t3_root.join("hub");
        let plugin_dir = t3_root.join("hud-plugin");
        let run_dir = plugin_dir.join("run");
        let backups_dir = hub_dir.join("backups");
        let active_vault = backups_dir.join("active-vault");
        for d in [&run_dir, &active_vault] {
            fs::create_dir_all(d)?;
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1_800_000_000);
        let very_old = (now.saturating_sub(35 * 86_400)) as i64;
        let old = (now.saturating_sub(15 * 86_400)) as i64;

        let vault_marker = active_vault.join("precious-notes.md");
        fs::write(&vault_marker, b"active-vault-data")?;
        set_test_mtime(&vault_marker, very_old)?;

        // 7 other expired backups -> oldest 2 (1..=2) must be pruned, 3..=7 kept.
        for idx in 1..=7u64 {
            let bak = backups_dir.join(format!("other-bak-{idx}.tar"));
            fs::write(&bak, b"old-backup")?;
            set_test_mtime(&bak, old + (idx as i64) * 60)?;
        }
        // Backdate active_vault dir itself > 30 days (oldest mtime in the directory!).
        set_test_mtime(&active_vault, very_old)?;

        let cfg = DaemonConfig {
            home_dir: dir.0.clone(),
            hub_dir,
            plugin_dir: plugin_dir.clone(),
            run_dir: run_dir.clone(),
            vault_dir: active_vault.clone(),
            builtin_plugins_dir: plugin_dir.join("plugins"),
            socket_path: run_dir.join("hubd.sock"),
            http_socket_path: None,
            http_port: 0,
            watch_pid: None,
            watch_interval_ms: 100,
            desktop_origin: None,
            loopback_origin: None,
            embed_url: Some("offline".to_owned()),
            force_offline_embed: true,
            maintenance_interval: Duration::from_millis(50),
            enable_retention_maintenance: true,
        };
        let scope = resolve_daemon_retention_scope(&cfg).map_err(T3Error::Protocol)?;
        assert!(scope.policy.excluded_paths.contains(&active_vault));
        assert!(
            scope
                .policy
                .excluded_paths
                .contains(&active_vault.join("index.sqlite"))
        );

        let handle = HubDaemon::start(cfg)?;

        // Backdate active_vault AFTER SQLite/WAL open so its mtime is strictly >30d during periodic sweep,
        // and add one more expired backup so we can observe the periodic sweep completing.
        set_test_mtime(&active_vault, very_old)?;
        let periodic_old = backups_dir.join("other-bak-0.tar");
        fs::write(&periodic_old, b"periodic-old")?;
        set_test_mtime(&periodic_old, old - 600)?;

        let deadline = Instant::now() + Duration::from_secs(3);
        while periodic_old.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !periodic_old.exists(),
            "periodic maintenance sweep did not prune other expired backup"
        );

        // Active vault must survive 100% intact even with mtime >30d (oldest entry in bucket).
        assert!(active_vault.is_dir());
        assert_eq!(fs::read(&vault_marker)?, b"active-vault-data");
        assert!(active_vault.join("index.sqlite").exists());

        // Other expired backups in the same directory must still be pruned normally.
        assert!(!backups_dir.join("other-bak-1.tar").exists());
        assert!(!backups_dir.join("other-bak-2.tar").exists());
        assert!(backups_dir.join("other-bak-3.tar").exists());
        assert!(backups_dir.join("other-bak-7.tar").exists());

        handle.shutdown();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn daemon_shutdown_cancels_in_progress_maintenance_without_blocking_drain() -> T3Result<()> {
        use std::time::{SystemTime, UNIX_EPOCH};

        let dir = ShortTempDir::new("cancel-maint")?;
        let t3_root = dir.0.join(".t3");
        let hub_dir = t3_root.join("hub");
        let plugin_dir = t3_root.join("hud-plugin");
        let run_dir = plugin_dir.join("run");
        let vault_dir = hub_dir.join("memory");
        let backups_dir = hub_dir.join("backups");
        for d in [&vault_dir, &run_dir, &backups_dir] {
            fs::create_dir_all(d)?;
        }

        // Start daemon with fast periodic cadence while backups_dir is empty so startup is instant.
        let cfg = DaemonConfig {
            home_dir: dir.0.clone(),
            hub_dir: hub_dir.clone(),
            plugin_dir: plugin_dir.clone(),
            run_dir: run_dir.clone(),
            vault_dir,
            builtin_plugins_dir: plugin_dir.join("plugins"),
            socket_path: run_dir.join("hubd.sock"),
            http_socket_path: None,
            http_port: 0,
            watch_pid: None,
            watch_interval_ms: 100,
            desktop_origin: None,
            loopback_origin: None,
            embed_url: Some("offline".to_owned()),
            force_offline_embed: true,
            maintenance_interval: Duration::from_millis(50),
            enable_retention_maintenance: true,
        };
        let handle = HubDaemon::start(cfg)?;

        // Populate many expired nested backup directories while daemon is running.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1_800_000_000);
        let old = (now.saturating_sub(20 * 86_400)) as i64;
        for idx in 1..=80u64 {
            let bak = backups_dir.join(format!("heavy-bak-{idx:03}"));
            fs::create_dir_all(&bak)?;
            for f in 0..40u32 {
                fs::write(bak.join(format!("f-{f:02}.dat")), b"payload")?;
            }
            set_test_mtime(&bak, old + (idx as i64))?;
        }

        // Wait until periodic maintenance acquires `.retention-prune.lock` (proving active prune).
        let lock_path = hub_dir.join(".retention-prune.lock");
        let wait_deadline = Instant::now() + Duration::from_secs(3);
        let mut observed_active_prune = false;
        while Instant::now() < wait_deadline {
            match FlockGuard::try_lock_exclusive(&lock_path) {
                Err(T3Error::LockBusy { .. }) => {
                    observed_active_prune = true;
                    break;
                }
                Ok(g) => {
                    drop(g);
                    if !backups_dir.join("heavy-bak-001").exists() {
                        observed_active_prune = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => thread::sleep(Duration::from_millis(2)),
            }
        }
        assert!(
            observed_active_prune,
            "maintenance sweep did not start within deadline"
        );

        // Trigger shutdown right in the middle of maintenance pruning.
        let sock_path = handle.socket_path().to_path_buf();
        let bridge_path = handle.run_dir().join(SHARED_BRIDGE_FILE);
        let t0 = Instant::now();
        handle.shutdown();
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "shutdown blocked by active maintenance: {elapsed:?}"
        );
        assert!(!sock_path.exists());
        assert!(!bridge_path.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn daemon_http_socket_mode_publishes_bridge_records_without_tcp_and_cleans_up() -> T3Result<()>
    {
        use std::os::unix::net::UnixStream;

        let dir = ShortTempDir::new("http-sock")?;
        let mut cfg = test_config(&dir.0);
        let http_sock_req = cfg.run_dir.join("http.sock");
        let self_pid = std::process::id();
        cfg.http_socket_path = Some(http_sock_req);
        cfg.watch_pid = Some(self_pid);

        let handle = HubDaemon::start(cfg)?;
        assert_eq!(handle.http_url(), "");
        let bound_http_sock = handle
            .http_socket_path()
            .ok_or_else(|| T3Error::Other("expected http_socket_path in UDS mode".to_owned()))?
            .to_path_buf();
        assert!(bound_http_sock.exists());

        // Both hub-bridge.json and hub-bridge-<watchPid>.json include `httpSocketPath` and `url: ""`.
        for fname in [
            SHARED_BRIDGE_FILE.to_owned(),
            format!("hub-bridge-{self_pid}.json"),
        ] {
            let raw = fs::read(handle.run_dir().join(&fname))?;
            let val: Value =
                serde_json::from_slice(&raw).map_err(|e| T3Error::Protocol(e.to_string()))?;
            assert_eq!(val["url"], "");
            assert_eq!(
                val["httpSocketPath"].as_str(),
                Some(bound_http_sock.to_string_lossy().as_ref())
            );
        }

        // POST /reload over http.sock updates loopbackOrigin and preserves httpSocketPath in bridge JSON.
        let reload_body = r#"{"loopbackOrigin":"http://127.0.0.1:5173"}"#;
        let mut stream = UnixStream::connect(&bound_http_sock)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        write!(
            stream,
            "POST /reload HTTP/1.1\r\nHost: localhost\r\nX-T3-Hud-Token: {}\r\nContent-Length: {}\r\n\r\n{reload_body}",
            handle.token(),
            reload_body.len()
        )?;
        stream.flush()?;
        let mut resp = String::new();
        let _ = stream.read_to_string(&mut resp)?;
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "reload resp: {resp}");

        let updated_bridge: Value =
            serde_json::from_slice(&fs::read(handle.run_dir().join(SHARED_BRIDGE_FILE))?)
                .map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(updated_bridge["loopbackOrigin"], "http://127.0.0.1:5173");
        assert_eq!(
            updated_bridge["httpSocketPath"].as_str(),
            Some(bound_http_sock.to_string_lossy().as_ref())
        );

        let uds_sock = handle.socket_path().to_path_buf();
        let run_dir = handle.run_dir().to_path_buf();
        handle.shutdown();
        assert!(!bound_http_sock.exists());
        assert!(!uds_sock.exists());
        assert!(!run_dir.join(SHARED_BRIDGE_FILE).exists());
        assert!(!run_dir.join(format!("hub-bridge-{self_pid}.json")).exists());
        Ok(())
    }
}
