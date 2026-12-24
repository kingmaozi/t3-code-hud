//! Dispatch traits, service container, runtime metadata, and folder-opener abstractions
//! wired into [`super::HubRouter`].

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use t3_control::{
    AgyCommandRunner, ArtifactAccessService, ExternalQuotaAggregator, ExternalQuotaRequest,
    ExternalQuotaResponse, GuardianManager, GuardianStatus, HttpTransport, HudUpdater,
    LaunchdBackend, MuseCommandRunner, ProcessEnvInspector, TaskBoard, TelemetryGuardService,
    TelemetryGuardStatus, UpdateApplyResult, UpdateCheckResult, UpdaterRuntime,
};
use t3_core::{T3Error, T3Result};
use t3_memory::{EmbedProvider, MemoryVault};
use t3_plugin_host::PluginHost;
use t3_telemetry::SharedTelemetryAggregator;

/// Runtime daemon metadata exposed via `daemon:health`, `daemon:status`, and `hub:update:runtime`.
#[derive(Debug, Clone)]
pub struct DaemonRuntimeMeta {
    /// OS process ID of the daemon.
    pub pid: u32,
    /// Monotonic instant when the daemon started.
    pub started_at: Instant,
    /// Package version string.
    pub version: String,
    /// Bound Unix domain socket path.
    pub socket_path: PathBuf,
    /// Bound loopback HTTP base URL (`http://127.0.0.1:<port>`).
    pub http_url: String,
    /// Active loopback HTTP bearer token (used internally by updater runtime).
    pub token: String,
    /// Bound HTTP Unix domain socket path in pure UDS mode (`None` in loopback TCP mode).
    pub http_socket_path: Option<PathBuf>,
}

/// Object-safe dispatch wrapper over [`ExternalQuotaAggregator`].
pub trait QuotaDispatch: Send + Sync {
    /// Evaluates external quota providers with manual-only AGY gating.
    fn read_external_quotas(&self, req: &ExternalQuotaRequest) -> ExternalQuotaResponse;
    /// Called once per successful fresh fetch, never for a cache hit.
    fn read_with_refresh(
        &self,
        req: &ExternalQuotaRequest,
        _on_refresh: Arc<dyn Fn() + Send + Sync>,
    ) -> ExternalQuotaResponse {
        self.read_external_quotas(req)
    }
}

impl<R, TD, TO, TM> QuotaDispatch for ExternalQuotaAggregator<R, TD, TO, TM>
where
    R: AgyCommandRunner + 'static,
    TD: HttpTransport + 'static,
    TO: HttpTransport + 'static,
    TM: MuseCommandRunner + 'static,
{
    fn read_external_quotas(&self, req: &ExternalQuotaRequest) -> ExternalQuotaResponse {
        ExternalQuotaAggregator::read_external_quotas(self, req)
    }
    fn read_with_refresh(
        &self,
        req: &ExternalQuotaRequest,
        on_refresh: Arc<dyn Fn() + Send + Sync>,
    ) -> ExternalQuotaResponse {
        self.read_external_quotas_with_refresh(req, on_refresh)
    }
}

/// Object-safe dispatch wrapper over [`TelemetryGuardService`].
pub trait TelemetryGuardDispatch: Send + Sync {
    /// Reads official telemetry opt-out status for an optional watched PID.
    fn status(&self, pid: Option<i32>) -> TelemetryGuardStatus;
    /// Updates `disableOfficialTelemetry` and returns refreshed status.
    fn update(
        &self,
        disable_official_telemetry: bool,
        pid: Option<i32>,
    ) -> T3Result<TelemetryGuardStatus>;
}

impl<I> TelemetryGuardDispatch for TelemetryGuardService<I>
where
    I: ProcessEnvInspector + 'static,
{
    fn status(&self, pid: Option<i32>) -> TelemetryGuardStatus {
        TelemetryGuardService::status(self, pid)
    }

    fn update(
        &self,
        disable_official_telemetry: bool,
        pid: Option<i32>,
    ) -> T3Result<TelemetryGuardStatus> {
        TelemetryGuardService::update(self, disable_official_telemetry, pid)
    }
}

/// Object-safe dispatch wrapper over [`GuardianManager`].
pub trait GuardianDispatch: Send + Sync {
    /// Reads current LaunchAgent guardian status.
    fn get_status(&self) -> T3Result<GuardianStatus>;
    /// Enables or disables the LaunchAgent guardian.
    fn set_enabled(&self, enabled: bool) -> T3Result<GuardianStatus>;
}

impl<B> GuardianDispatch for GuardianManager<B>
where
    B: LaunchdBackend + 'static,
{
    fn get_status(&self) -> T3Result<GuardianStatus> {
        GuardianManager::get_status(self)
    }

    fn set_enabled(&self, enabled: bool) -> T3Result<GuardianStatus> {
        GuardianManager::set_enabled(self, enabled)
    }
}

/// Object-safe dispatch wrapper over [`HudUpdater`].
pub trait UpdaterDispatch: Send + Sync {
    /// Checks for available or recoverable HUD updates.
    fn check(&self, background: bool) -> UpdateCheckResult;
    /// Applies a verified HUD update bundle using the given runtime controller.
    fn apply(
        &self,
        expected_version: &str,
        auto: bool,
        runtime: &dyn UpdaterRuntime,
    ) -> UpdateApplyResult;
}

impl<T> UpdaterDispatch for HudUpdater<T>
where
    T: HttpTransport + 'static,
{
    fn check(&self, background: bool) -> UpdateCheckResult {
        HudUpdater::check(self, background)
    }

    fn apply(
        &self,
        expected_version: &str,
        auto: bool,
        runtime: &dyn UpdaterRuntime,
    ) -> UpdateApplyResult {
        HudUpdater::apply(self, expected_version, auto, runtime)
    }
}

/// All domain services wired into [`super::HubRouter`].
pub struct HubRouterServices {
    /// Project-scoped Memory Vault (SQLite WAL + SIMD vector index).
    pub memory_vault: Arc<MemoryVault>,
    /// Embedding provider for `embed:status` and `memory:status` health probes.
    pub embed_provider: Arc<dyn EmbedProvider>,
    /// Configured embedding endpoint URL label (e.g. `http://127.0.0.1:8001/v1/embeddings` or `"offline"`).
    pub embed_url: String,
    /// Read-only telemetry aggregator.
    pub telemetry: Arc<SharedTelemetryAggregator>,
    /// Plugin host managing official & local plugins.
    pub plugin_host: Arc<PluginHost>,
    /// Task board service (`board:*`).
    pub task_board: Arc<TaskBoard>,
    /// Artifact preview & safe read service (`board:readArtifact`, `artifact:preview`).
    pub artifact_access: Arc<ArtifactAccessService>,
    /// External quota aggregator (`quota:external`, manual-only AGY).
    pub quota_aggregator: Arc<dyn QuotaDispatch>,
    /// Official telemetry opt-out guard (`settings:officialTelemetry:*`).
    pub telemetry_guard: Arc<dyn TelemetryGuardDispatch>,
    /// Upgrade anti-drop guardian (`guardian:*`).
    pub guardian: Arc<dyn GuardianDispatch>,
    /// Hot-update state machine (`hub:update:*`).
    pub hud_updater: Arc<dyn UpdaterDispatch>,
    /// Hot-reload runtime controller (`UnavailableUpdaterRuntime` until wired to a real host controller).
    pub updater_runtime: Arc<dyn UpdaterRuntime>,
    /// User home directory used to block sensitive host roots in `git:*`.
    pub home_dir: PathBuf,
    /// Hub data directory (`~/.t3/hub`).
    pub hub_dir: PathBuf,
    /// Installed HUD plugin directory (`config.json` / `hud-release.json`).
    pub plugin_dir: PathBuf,
    /// Watched T3 host PID, if launched in companion mode.
    pub watch_pid: Option<i32>,
    /// Shared daemon metadata updated once listeners bind.
    pub meta: Arc<RwLock<DaemonRuntimeMeta>>,
}

/// Object-safe launcher for `memory:openFolder` so unit tests never pop up Finder.
pub trait FolderOpener: Send + Sync {
    /// Opens an already-verified, non-symlink directory in the OS file manager.
    fn open_folder(&self, dir: &Path) -> T3Result<()>;
}

/// Production [`FolderOpener`] invoking macOS `/usr/bin/open` directly (never a shell).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemFolderOpener;

impl FolderOpener for SystemFolderOpener {
    fn open_folder(&self, dir: &Path) -> T3Result<()> {
        let meta = fs::symlink_metadata(dir)?;
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape {
                path: dir.to_path_buf(),
            });
        }
        if !meta.file_type().is_dir() {
            return Err(T3Error::InvalidProjectScope(
                "target memory folder is not a directory".to_owned(),
            ));
        }
        #[cfg(target_os = "macos")]
        let status = Command::new("/usr/bin/open").arg(dir).status()?;
        #[cfg(not(target_os = "macos"))]
        let status = Command::new("xdg-open").arg(dir).status()?;
        if !status.success() {
            return Err(T3Error::Other(format!(
                "folder opener exited with status {status}"
            )));
        }
        Ok(())
    }
}

/// In-memory mock [`FolderOpener`] recording calls for zero-popup unit testing.
#[derive(Debug, Default)]
pub struct MockFolderOpener {
    calls: Mutex<Vec<PathBuf>>,
}

impl MockFolderOpener {
    /// Creates a new empty [`MockFolderOpener`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns all folder paths passed to [`FolderOpener::open_folder`].
    #[must_use]
    pub fn calls(&self) -> Vec<PathBuf> {
        self.calls.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FolderOpener for MockFolderOpener {
    fn open_folder(&self, dir: &Path) -> T3Result<()> {
        if let Ok(mut guard) = self.calls.lock() {
            guard.push(dir.to_path_buf());
        }
        Ok(())
    }
}
