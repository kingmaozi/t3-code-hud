//! Unified domain RPC router (`HubRouter`) dispatching all active T3 Hub domains
//! (`memory`, `embed`, `telemetry`, `git`, `hubPlugins`, `board`, `artifact`, `quota`,
//! `settings:officialTelemetry`, `guardian`, `hub:update`, `daemon`) and explicitly
//! rejecting retired legacy management modules.

use crate::context::{HubContextDeps, resolve_hub_context};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use t3_control::{
    AgyCommandRunner, ArtifactAccessRequest, ArtifactAccessService, ArtifactOperation,
    BoardClearRequest, BoardQuery, BoardUpdateRequest, ExternalQuotaAggregator,
    ExternalQuotaRequest, ExternalQuotaResponse, GuardianManager, GuardianStatus, HttpTransport,
    HudUpdater, LaunchdBackend, MAX_ASSET_BYTES, ProcessEnvInspector, ProviderResourcesConfig,
    ProviderResourcesManager, TaskBoard, TelemetryGuardService, TelemetryGuardStatus,
    UpdateApplyResult, UpdateCheckResult, UpdaterRuntime, format_hud_config_response,
    is_plan_conflict, read_auto_hot_update_enabled, read_installed_version, read_plugin_config,
    update_hud_config_patch, write_auto_hot_update_enabled,
};
use t3_core::{
    SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity, normalize_project_root, sha256_hex,
};
use t3_mcp::{
    MemoryAccessConfig, MemoryAccessManager, get_memory_connections, get_t3_runtime_hints,
    set_t3_runtime_hints,
};
use t3_memory::{
    ConsolidateRequest, EmbedProvider, HealthRequest, MemoryVault, MicroIndexRequest,
    PinToAgentsMdRequest, PromoteRequest, ReindexRequest, SaveOptions, build_embed_status,
    run_embed_switch, run_embed_test, run_embed_trim,
};
use t3_plugin_host::{InstallRequest, PluginHost, StateStatus};
use t3_protocol::memory::{DeleteRequest, RollbackRequest, SaveRequest, SearchRequest};
use t3_telemetry::{
    BranchDiffDetailRequest, TelemetryAggregator, build_remote_commit_detail,
    build_remote_git_graph, fallback_model_rate_rules, get_branch_diff_detail, get_commit_detail,
    get_git_graph, hud_model_rates_response,
};

/// Prefixes of retired legacy management domains that must always fail closed
/// with `MODULE_RETIRED`.
const RETIRED_DOMAIN_PREFIXES: [&str; 7] = [
    "skills:",
    "agentsMd:",
    "mcp:",
    "plugins:",
    "hooks:",
    "subagents:",
    "orchestration:",
];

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
}

/// Object-safe dispatch wrapper over [`ExternalQuotaAggregator`].
pub trait QuotaDispatch: Send + Sync {
    /// Evaluates external quota providers with manual-only AGY gating.
    fn read_external_quotas(&self, req: &ExternalQuotaRequest) -> ExternalQuotaResponse;
}

impl<R, TD, TO> QuotaDispatch for ExternalQuotaAggregator<R, TD, TO>
where
    R: AgyCommandRunner + 'static,
    TD: HttpTransport + 'static,
    TO: HttpTransport + 'static,
{
    fn read_external_quotas(&self, req: &ExternalQuotaRequest) -> ExternalQuotaResponse {
        ExternalQuotaAggregator::read_external_quotas(self, req)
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

/// All domain services wired into [`HubRouter`].
pub struct HubRouterServices {
    /// Project-scoped Memory Vault (SQLite WAL + SIMD vector index).
    pub memory_vault: Arc<MemoryVault>,
    /// Embedding provider for `embed:status` and `memory:status` health probes.
    pub embed_provider: Arc<dyn EmbedProvider>,
    /// Configured embedding endpoint URL label (e.g. `http://127.0.0.1:8001/v1/embeddings` or `"offline"`).
    pub embed_url: String,
    /// Read-only telemetry aggregator.
    pub telemetry: Arc<Mutex<TelemetryAggregator>>,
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

/// Thread-safe unified RPC router shared by the HTTP and Unix domain socket servers.
pub struct HubRouter {
    memory_vault: Arc<MemoryVault>,
    embed_provider: Arc<dyn EmbedProvider>,
    embed_url: String,
    telemetry: Arc<Mutex<TelemetryAggregator>>,
    plugin_host: Arc<PluginHost>,
    task_board: Arc<TaskBoard>,
    artifact_access: Arc<ArtifactAccessService>,
    quota_aggregator: Arc<dyn QuotaDispatch>,
    telemetry_guard: Arc<dyn TelemetryGuardDispatch>,
    guardian: Arc<dyn GuardianDispatch>,
    hud_updater: Arc<dyn UpdaterDispatch>,
    updater_runtime: Arc<dyn UpdaterRuntime>,
    folder_opener: Arc<dyn FolderOpener>,
    home_dir: PathBuf,
    hub_dir: PathBuf,
    plugin_dir: PathBuf,
    watch_pid: Option<i32>,
    meta: Arc<RwLock<DaemonRuntimeMeta>>,
}

impl HubRouter {
    /// Creates a new [`HubRouter`] from pre-built domain services.
    #[must_use]
    pub fn new(services: HubRouterServices) -> Self {
        Self {
            memory_vault: services.memory_vault,
            embed_provider: services.embed_provider,
            embed_url: services.embed_url,
            telemetry: services.telemetry,
            plugin_host: services.plugin_host,
            task_board: services.task_board,
            artifact_access: services.artifact_access,
            quota_aggregator: services.quota_aggregator,
            telemetry_guard: services.telemetry_guard,
            guardian: services.guardian,
            hud_updater: services.hud_updater,
            updater_runtime: services.updater_runtime,
            folder_opener: Arc::new(SystemFolderOpener),
            home_dir: services.home_dir,
            hub_dir: services.hub_dir,
            plugin_dir: services.plugin_dir,
            watch_pid: services.watch_pid,
            meta: services.meta,
        }
    }

    /// Replaces the OS folder opener (used in unit tests to inject [`MockFolderOpener`]).
    #[must_use]
    pub fn with_folder_opener(mut self, opener: Arc<dyn FolderOpener>) -> Self {
        self.folder_opener = opener;
        self
    }

    /// Returns the shared runtime metadata handle so the daemon can publish bound URLs.
    #[must_use]
    pub fn meta(&self) -> Arc<RwLock<DaemonRuntimeMeta>> {
        Arc::clone(&self.meta)
    }

    /// Dispatches an RPC `action` with `payload`.
    ///
    /// Security invariants:
    /// 1. Strips any caller-supplied `_trustedLocalAdmin` / `allowUntrustedLocalInstall` fields
    ///    before routing so untrusted RPC callers can never self-escalate.
    /// 2. Explicitly rejects retired legacy management modules with `MODULE_RETIRED`.
    /// 3. Unconditionally rejects `memory:dream:save|update|run` with `DREAM_DISABLED`.
    /// 4. Gates all active `memory:*` / `embed:*` actions behind `PluginHost::is_memory_plugin_enabled()`.
    #[must_use]
    pub fn dispatch(&self, action: &str, payload: Value, trusted_local_admin: bool) -> Value {
        let payload = sanitize_payload(payload);

        if is_retired_domain(action) {
            return json!({
                "ok": false,
                "retired": true,
                "code": "MODULE_RETIRED",
                "error": "retired legacy management module",
            });
        }

        if matches!(
            action,
            "memory:dream:save" | "memory:dream:update" | "memory:dream:run"
        ) {
            return json!({
                "ok": false,
                "code": "DREAM_DISABLED",
                "error": "dream_disabled_project_memory_only",
            });
        }

        if action.starts_with("memory:") || action.starts_with("embed:") {
            if let Some(gate_err) = self.check_memory_plugin_gate() {
                return gate_err;
            }
            return self.dispatch_memory_or_embed(action, &payload);
        }

        match action {
            // Health / Meta & Embedded UI Assets
            "daemon:health" | "daemon:status" => self.handle_daemon_status(),
            "hub:getDrawerScript" => self.handle_get_drawer_script(),
            "hub:getContext" => self.handle_get_context(&payload),

            // Unified HUD Config (single .config-write.lock writer)
            "config:get" | "hud:config:get" => self.handle_config_get(),
            "config:set" | "hud:config:set" => self.handle_config_set(&payload),

            // Telemetry & Git
            "hud:modelRates" => to_json_or_err(hud_model_rates_response()),
            "telemetry:projects" => self.handle_telemetry_projects(),
            "telemetry:thread" => self.handle_telemetry_thread(&payload),
            "git:graph" => self.handle_git_graph(&payload),
            "git:branchDiffDetail" => self.handle_git_branch_diff_detail(&payload),
            "git:commitDetail" => self.handle_git_commit_detail(&payload),
            "git:remoteGraph" => build_remote_git_graph(&payload),
            "git:remoteCommitDetail" => build_remote_commit_detail(&payload),

            // Plugin Host
            "hubPlugins:list" => self.handle_plugins_list(),
            "hubPlugins:install" => self.handle_plugins_install(&payload, trusted_local_admin),
            "hubPlugins:setEnabled" => self.handle_plugins_set_enabled(&payload),
            "hubPlugins:uninstall" => self.handle_plugins_uninstall(&payload),
            "hubPlugins:openDir" => self.handle_plugins_open_dir(),
            "hubPlugins:getUiBundle" => self.handle_plugins_get_ui_bundle(&payload),

            // Local Provider Resources (read-only/managed MCP, Skills, Plugins)
            "providerResources:list" => self.handle_provider_resources_list(),
            "providerResources:toggle" => self.handle_provider_resources_toggle(&payload),

            // Control Plane
            "board:get" => self.handle_board_get(&payload),
            "board:update" => self.handle_board_update(&payload),
            "board:clear" => self.handle_board_clear(&payload),
            "board:readArtifact" | "artifact:preview" => self.handle_artifact_preview(&payload),
            "board:openArtifact" => self.handle_board_open_artifact(&payload),
            "artifact:openDefault" => self.handle_artifact_open_default(&payload),
            "artifact:listApps" => self.handle_artifact_list_apps(&payload),
            "artifact:openWith" => self.handle_artifact_open_with(&payload),
            "quota:external" => self.handle_quota_external(&payload),
            "settings:officialTelemetry:get" => {
                to_json_or_err(self.telemetry_guard.status(self.watch_pid))
            }
            "settings:officialTelemetry:update" => self.handle_official_telemetry_update(&payload),
            "guardian:status" => match self.guardian.get_status() {
                Ok(status) => to_json_or_err(status),
                Err(err) => err_json("GUARDIAN_ERROR", err.to_string()),
            },
            "guardian:set" => self.handle_guardian_set(&payload),
            "hub:update:check" => {
                let background = payload
                    .get("background")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                to_json_or_err(self.hud_updater.check(background))
            }
            "hub:update:apply" => self.handle_update_apply(&payload),
            "hub:update:config:get" => self.handle_update_config_get(),
            "hub:update:config:set" => self.handle_update_config_set(&payload),
            "hub:update:runtime" => self.handle_update_runtime(),

            _ => json!({
                "ok": false,
                "code": "UNKNOWN_ACTION",
                "error": format!("unknown action: {action}"),
            }),
        }
    }

    fn check_memory_plugin_gate(&self) -> Option<Value> {
        if self.plugin_host.is_memory_plugin_enabled() {
            return None;
        }
        let corrupt = matches!(
            self.plugin_host.list(),
            Ok(list) if list.state_status == StateStatus::Corrupt
        );
        if corrupt {
            Some(json!({
                "ok": false,
                "code": "PLUGIN_STATE_CORRUPT",
                "error": "plugin_state_corrupt",
                "pluginId": "t3-hub-memory",
            }))
        } else {
            Some(json!({
                "ok": false,
                "code": "PLUGIN_DISABLED",
                "error": "plugin_disabled",
                "pluginId": "t3-hub-memory",
            }))
        }
    }

    fn dispatch_memory_or_embed(&self, action: &str, payload: &Value) -> Value {
        match action {
            "memory:health" => self.handle_memory_health(payload),
            "memory:status" => self.handle_memory_status(),
            "memory:agentAccess:get" => self.handle_memory_agent_access_get(),
            "memory:agentAccess:set" => self.handle_memory_agent_access_set(payload),
            "memory:runtimeHints:get" => self.handle_memory_runtime_hints_get(),
            "memory:runtimeHints:set" => self.handle_memory_runtime_hints_set(payload),
            "memory:setup" => self.handle_memory_setup(),
            "memory:connections" => self.handle_memory_connections(payload),
            "memory:list" | "memory:search" => self.handle_memory_search(payload),
            "memory:save" | "memory:write" => self.handle_memory_save(payload),
            "memory:delete" => self.handle_memory_delete(payload),
            "memory:rollback" => self.handle_memory_rollback(payload),
            "memory:overview" => self.handle_memory_overview(payload),
            "memory:vectorStats" => self.handle_memory_vector_stats(payload),
            "memory:reindex" => self.handle_memory_reindex(payload),
            "memory:consolidate" => self.handle_memory_consolidate(payload),
            "memory:microIndex" => self.handle_memory_micro_index(payload),
            "memory:worktreeInfo" => self.handle_memory_worktree_info(payload),
            "memory:promote" => self.handle_memory_promote(payload),
            "memory:openFolder" => self.handle_memory_open_folder(payload),
            "memory:pinToAgentsMd" => self.handle_memory_pin_to_agents_md(payload),
            "embed:status" => self.handle_embed_status(),
            "embed:test" => self.handle_embed_test(),
            "embed:trim" => self.handle_embed_trim(),
            "embed:switch" => self.handle_embed_switch(payload),
            _ => json!({
                "ok": false,
                "code": "UNKNOWN_ACTION",
                "error": format!("unknown action: {action}"),
            }),
        }
    }

    fn handle_daemon_status(&self) -> Value {
        let Ok(meta) = self.meta.read() else {
            return err_json("INTERNAL_ERROR", "daemon metadata lock poisoned");
        };
        let uptime_ms = u64::try_from(meta.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        json!({
            "ok": true,
            "running": true,
            "pid": meta.pid,
            "uptimeMs": uptime_ms,
            "version": meta.version,
            "socketPath": meta.socket_path.to_string_lossy(),
            "httpUrl": meta.http_url,
        })
    }

    fn handle_get_drawer_script(&self) -> Value {
        let script = crate::assets::embedded_drawer_script();
        json!({
            "ok": true,
            "script": script,
            "code": script,
            "sha256": crate::assets::embedded_drawer_script_sha256(),
            "version": crate::assets::embedded_version(),
        })
    }

    fn t3_userdata_dir(&self) -> PathBuf {
        self.task_board
            .config()
            .t3_db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.home_dir.join(".t3").join("userdata"))
    }

    fn memory_access_manager(&self) -> MemoryAccessManager {
        MemoryAccessManager::new(MemoryAccessConfig::new(
            &self.home_dir,
            Some(self.hub_dir.clone()),
            Some(self.t3_userdata_dir()),
        ))
    }

    fn handle_get_context(&self, payload: &Value) -> Value {
        let userdata = self.t3_userdata_dir();
        let deps = HubContextDeps {
            t3_userdata_dir: &userdata,
            home_dir: &self.home_dir,
            memory_vault: &self.memory_vault,
            memory_enabled: self.plugin_host.is_memory_plugin_enabled(),
        };
        resolve_hub_context(payload, &deps)
    }

    fn handle_memory_agent_access_get(&self) -> Value {
        self.memory_access_manager().get_agent_access()
    }

    fn handle_memory_agent_access_set(&self, payload: &Value) -> Value {
        let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) else {
            return err_json("INVALID_PARAMS", "enabled must be boolean");
        };
        self.memory_access_manager().set_agent_access(enabled)
    }

    fn handle_memory_setup(&self) -> Value {
        self.memory_access_manager().setup()
    }

    fn handle_memory_connections(&self, payload: &Value) -> Value {
        let project_root = non_empty_str(payload, "projectRoot").map(Path::new);
        get_memory_connections(&self.home_dir, project_root)
    }

    fn handle_memory_runtime_hints_get(&self) -> Value {
        get_t3_runtime_hints(&self.hub_dir)
    }

    fn handle_memory_runtime_hints_set(&self, payload: &Value) -> Value {
        set_t3_runtime_hints(&self.hub_dir, payload)
    }

    fn provider_resources_manager(&self) -> ProviderResourcesManager {
        ProviderResourcesManager::new(ProviderResourcesConfig::new(
            &self.home_dir,
            Some(self.hub_dir.clone()),
            Some(self.t3_userdata_dir()),
        ))
    }

    fn handle_provider_resources_list(&self) -> Value {
        self.provider_resources_manager().list_provider_resources()
    }

    fn handle_provider_resources_toggle(&self, payload: &Value) -> Value {
        self.provider_resources_manager()
            .toggle_provider_resource(payload)
    }

    fn handle_config_get(&self) -> Value {
        let map = match read_plugin_config(&self.plugin_dir) {
            Ok(m) => m,
            Err(err) => return err_json("CONFIG_ERROR", err.to_string()),
        };
        let mut resp = format_hud_config_response(&map);
        if let Some(obj) = resp.as_object_mut()
            && let Ok(rules) = serde_json::to_value(fallback_model_rate_rules())
        {
            obj.insert("fallbackModelRateRules".to_owned(), rules);
        }
        resp
    }

    fn handle_config_set(&self, payload: &Value) -> Value {
        let Some(patch) = payload.as_object() else {
            return err_json("INVALID_PARAMS", "config:set payload must be a JSON object");
        };
        let updated = match update_hud_config_patch(&self.plugin_dir, patch) {
            Ok(m) => m,
            Err(err) => return err_json("CONFIG_ERROR", err.to_string()),
        };
        let mut resp = format_hud_config_response(&updated);
        if let Some(obj) = resp.as_object_mut()
            && let Ok(rules) = serde_json::to_value(fallback_model_rate_rules())
        {
            obj.insert("fallbackModelRateRules".to_owned(), rules);
        }
        resp
    }

    fn handle_memory_status(&self) -> Value {
        let health = self.embed_provider.health();
        json!({
            "ok": true,
            "pluginEnabled": true,
            "vaultDir": self.memory_vault.vault_dir().to_string_lossy(),
            "readOnly": self.memory_vault.is_read_only(),
            "indexedVectors": self.memory_vault.indexed_vector_count(),
            "embed": {
                "url": self.embed_url,
                "ready": health.is_some(),
                "modelId": health.as_ref().and_then(|h| h.model_id.clone()),
                "dim": health.as_ref().and_then(|h| h.dim),
            }
        })
    }

    fn handle_embed_status(&self) -> Value {
        build_embed_status(self.embed_provider.as_ref(), &self.hub_dir, &self.embed_url)
    }

    fn handle_embed_test(&self) -> Value {
        run_embed_test(self.embed_provider.as_ref(), &self.hub_dir)
    }

    fn handle_embed_trim(&self) -> Value {
        run_embed_trim(self.embed_provider.as_ref())
    }

    fn handle_embed_switch(&self, payload: &Value) -> Value {
        let res = run_embed_switch(
            self.embed_provider.as_ref(),
            &self.hub_dir,
            &self.home_dir,
            &self.embed_url,
            payload,
        );
        if res.get("ok").and_then(Value::as_bool) == Some(true)
            && res.get("persisted").and_then(Value::as_bool) == Some(true)
        {
            self.memory_vault.invalidate_embed_health_cache();
        }
        res
    }

    fn handle_memory_worktree_info(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug");
        match self.memory_vault.worktree_info(project_root, project_slug) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_promote(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_or_unknown_scope(params, false) {
            return err;
        }
        let Some(id) = non_empty_str(params, "id") else {
            return domain_err("id required");
        };
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug").map(str::to_owned);
        let req = PromoteRequest {
            id: id.to_owned(),
            project_root: Some(project_root.to_owned()),
            project_slug,
        };
        match self.memory_vault.promote_worktree_memory(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_open_folder(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug");
        let open_in_finder = params
            .get("openInFinder")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let dir_resp = match self
            .memory_vault
            .resolve_project_memory_dir(project_root, project_slug)
        {
            Ok(r) => r,
            Err(err) => return domain_err(err.to_string()),
        };
        if open_in_finder && let Err(err) = self.folder_opener.open_folder(&dir_resp.vault_path) {
            return domain_err(err.to_string());
        }
        json!({
            "ok": true,
            "vaultPath": dir_resp.vault_path.to_string_lossy(),
            "projectSlug": dir_resp.project_slug,
            "opened": open_in_finder,
        })
    }

    fn handle_memory_pin_to_agents_md(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(id) = non_empty_str(params, "id") else {
            return domain_err("id required");
        };
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug").map(str::to_owned);
        let req = PinToAgentsMdRequest {
            id: id.to_owned(),
            project_root: Some(project_root.to_owned()),
            project_slug,
        };
        match self.memory_vault.pin_to_agents_md(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_health(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned = sanitize_optional_strings(params, &["projectRoot", "projectSlug"]);
        let req: HealthRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:health params: {err}")),
        };
        match self.memory_vault.health(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_search(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return json!({
                "ok": false,
                "items": [],
                "error": err.get("error").and_then(Value::as_str).unwrap_or("global memory is unavailable"),
            });
        }
        let cleaned = sanitize_optional_strings(
            params,
            &[
                "projectRoot",
                "projectSlug",
                "query",
                "module",
                "scope",
                "scopeFilter",
                "id",
            ],
        );
        let req: SearchRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => {
                return json!({
                    "ok": false,
                    "items": [],
                    "error": format!("invalid memory:search params: {err}"),
                });
            }
        };
        if let Err(err) = req.effective_scope_filter() {
            return json!({
                "ok": false,
                "items": [],
                "error": err,
            });
        }
        match self.memory_vault.search_detailed(&req) {
            Ok(detailed) => match serde_json::to_value(detailed) {
                Ok(Value::Object(mut map)) => {
                    map.entry("items".to_owned())
                        .or_insert_with(|| Value::Array(Vec::new()));
                    Value::Object(map)
                }
                Ok(other) => other,
                Err(err) => json!({
                    "ok": false,
                    "items": [],
                    "error": format!("failed to serialize search response: {err}"),
                }),
            },
            Err(err) => json!({
                "ok": false,
                "items": [],
                "error": err.to_string(),
            }),
        }
    }

    fn handle_memory_save(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_or_unknown_scope(params, false) {
            return err;
        }
        let auto_evolve = params
            .get("autoEvolve")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let cleaned = sanitize_optional_strings(
            params,
            &[
                "projectRoot",
                "projectSlug",
                "id",
                "supersedesId",
                "module",
                "kind",
                "agent",
                "scope",
                "scopeFilter",
                "memoryScope",
                "memory_scope",
                "worktreeId",
                "worktree_id",
                "branchName",
                "branch_name",
                "branch",
            ],
        );
        let req: SaveRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:save params: {err}")),
        };
        match self
            .memory_vault
            .save_detailed(&req, SaveOptions { auto_evolve })
        {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_delete(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned = sanitize_optional_strings(params, &["projectRoot", "projectSlug"]);
        let req: DeleteRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:delete params: {err}")),
        };
        match self.memory_vault.delete(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_rollback(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned =
            sanitize_optional_strings(params, &["projectRoot", "projectSlug", "revisionId"]);
        let req: RollbackRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:rollback params: {err}")),
        };
        match self.memory_vault.rollback(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_overview(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug");
        match self.memory_vault.overview(project_root, project_slug) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_vector_stats(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug");
        match self.memory_vault.vector_stats(project_root, project_slug) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_reindex(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned =
            sanitize_optional_strings(params, &["projectRoot", "projectSlug", "targetModelId"]);
        let req: ReindexRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:reindex params: {err}")),
        };
        match self.memory_vault.reindex_vectors(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_consolidate(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned = sanitize_optional_strings(
            params,
            &["projectRoot", "projectSlug", "scope", "scopeFilter"],
        );
        let req: ConsolidateRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:consolidate params: {err}")),
        };
        if let Err(err) = req.effective_scope_filter() {
            return domain_err(err);
        }
        match self.memory_vault.consolidate(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_memory_micro_index(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let mut normalized = sanitize_optional_strings(params, &["projectRoot", "projectSlug"]);
        if let Value::Object(ref mut map) = normalized
            && !map.contains_key("sharedOnly")
            && let Some(val) = map.get("_sharedOnly").cloned()
        {
            map.insert("sharedOnly".to_owned(), val);
        }
        let req: MicroIndexRequest = match serde_json::from_value(normalized) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:microIndex params: {err}")),
        };
        match self.memory_vault.build_micro_index(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    fn handle_telemetry_projects(&self) -> Value {
        let Ok(mut agg) = self.telemetry.lock() else {
            return err_json("INTERNAL_ERROR", "telemetry aggregator lock poisoned");
        };
        match agg.list_projects() {
            Ok(projects) => json!({ "ok": true, "projects": projects }),
            Err(err) => err_json("TELEMETRY_ERROR", err.to_string()),
        }
    }

    fn handle_telemetry_thread(&self, payload: &Value) -> Value {
        let thread_id = non_empty_str(payload, "threadId");
        let Ok(mut agg) = self.telemetry.lock() else {
            return err_json("INTERNAL_ERROR", "telemetry aggregator lock poisoned");
        };
        match agg.aggregate_thread(thread_id) {
            Ok(snapshot) => to_json_or_err(snapshot),
            Err(err) => err_json("TELEMETRY_ERROR", err.to_string()),
        }
    }

    fn handle_git_graph(&self, payload: &Value) -> Value {
        let Some(repo_path) = non_empty_str(payload, "repoPath")
            .or_else(|| non_empty_str(payload, "cwd"))
            .or_else(|| non_empty_str(payload, "projectRoot"))
        else {
            return err_json(
                "INVALID_PARAMS",
                "repoPath (or cwd/projectRoot) is required",
            );
        };
        let verified = match self.validate_git_repo_path(repo_path) {
            Ok(p) => p,
            Err(err_val) => return err_val,
        };
        let max_commits = payload
            .get("maxCommits")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .map_or(120, |v| v.clamp(1, 500));
        to_json_or_err(get_git_graph(&verified, max_commits))
    }

    fn handle_git_branch_diff_detail(&self, payload: &Value) -> Value {
        let Some(repo_path) = non_empty_str(payload, "repoPath")
            .or_else(|| non_empty_str(payload, "cwd"))
            .or_else(|| non_empty_str(payload, "projectRoot"))
        else {
            return err_json(
                "INVALID_PARAMS",
                "repoPath (or cwd/projectRoot) is required",
            );
        };
        let Some(base_ref) = non_empty_str(payload, "baseRef") else {
            return err_json("INVALID_PARAMS", "baseRef is required");
        };
        let verified = match self.validate_git_repo_path(repo_path) {
            Ok(p) => p,
            Err(err_val) => return err_val,
        };
        let req = BranchDiffDetailRequest {
            repo_path: verified,
            base_ref: base_ref.to_owned(),
        };
        to_json_or_err(get_branch_diff_detail(&req))
    }

    fn handle_git_commit_detail(&self, payload: &Value) -> Value {
        let Some(repo_path) = non_empty_str(payload, "repoPath")
            .or_else(|| non_empty_str(payload, "cwd"))
            .or_else(|| non_empty_str(payload, "projectRoot"))
        else {
            return err_json(
                "INVALID_PARAMS",
                "repoPath (or cwd/projectRoot) is required",
            );
        };
        let Some(commit_sha) = non_empty_str(payload, "commitSha")
            .or_else(|| non_empty_str(payload, "commitHash"))
            .or_else(|| non_empty_str(payload, "hash"))
            .or_else(|| non_empty_str(payload, "sha"))
        else {
            return err_json("INVALID_PARAMS", "commitSha (or hash/sha) is required");
        };
        let verified = match self.validate_git_repo_path(repo_path) {
            Ok(p) => p,
            Err(err_val) => return err_val,
        };
        to_json_or_err(get_commit_detail(&verified, commit_sha))
    }

    /// Enforces strict source constraints for `git:graph` and `git:branchDiffDetail`:
    /// 1. Must be an absolute, NUL-free, `..`-free, existing non-symlink directory (rejecting
    ///    both leaf and intermediate symlinks outside macOS `/tmp`/`/var` system aliases).
    /// 2. Must bind cleanly via [`VerifiedProjectIdentity::bind`] (preventing `.git` symlink
    ///    escape, forged linked worktree pointers, and inode drift).
    /// 3. Must NOT be `/` or any sensitive system/home/config directory.
    /// 4. Must either be a verified Git checkout (`git_dir != worktree_path` with regular `HEAD`)
    ///    OR reside inside a registered T3 project in `statev2.sqlite`.
    fn validate_git_repo_path(&self, raw_path: &str) -> Result<PathBuf, Value> {
        if raw_path.contains('\0') {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath must not contain NUL bytes",
            ));
        }
        let path = Path::new(raw_path);
        if !path.is_absolute() {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath must be an absolute directory path",
            ));
        }
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath must not contain parent traversal segments",
            ));
        }
        assert_no_untrusted_symlinks(path)?;

        let meta = fs::symlink_metadata(path).map_err(|_| {
            err_json(
                "INVALID_REPO_PATH",
                "repoPath does not exist or is inaccessible",
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath symlink escape rejected",
            ));
        }
        if !meta.file_type().is_dir() {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath must be an existing directory",
            ));
        }

        let identity = VerifiedProjectIdentity::bind(path).map_err(|err| {
            err_json(
                "INVALID_REPO_PATH",
                format!("repoPath failed project identity verification: {err}"),
            )
        })?;
        identity.verify_unchanged().map_err(|err| {
            err_json(
                "INVALID_REPO_PATH",
                format!("repoPath identity drifted: {err}"),
            )
        })?;

        let canonical = identity.canonical_root();
        if self.is_forbidden_git_root(canonical) {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath targets a forbidden system or host root",
            ));
        }

        let wt = identity.worktree();
        let is_verified_git_checkout = wt.git_dir != wt.worktree_path
            && fs::symlink_metadata(wt.git_dir.join("HEAD")).is_ok_and(|m| m.file_type().is_file());
        if !is_verified_git_checkout && !self.is_inside_registered_project(canonical) {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath is neither a verified Git checkout nor a registered T3 project",
            ));
        }

        Ok(canonical.to_path_buf())
    }

    fn is_forbidden_git_root(&self, canonical: &Path) -> bool {
        if canonical.parent().is_none() {
            return true;
        }
        let canon_home = normalize_project_root(&self.home_dir);
        if canonical == canon_home {
            return true;
        }
        let system_denied = [
            "/System",
            "/Library",
            "/Applications",
            "/etc",
            "/private/etc",
            "/usr",
            "/bin",
            "/sbin",
            "/dev",
            "/proc",
            "/sys",
            "/var/root",
            "/private/var/root",
        ];
        for raw in system_denied {
            let base = normalize_project_root(Path::new(raw));
            if canonical == base || canonical.starts_with(&base) {
                return true;
            }
        }
        let host_denied = [
            canon_home.join(".t3"),
            canon_home.join(".ssh"),
            canon_home.join(".gnupg"),
            canon_home.join(".aws"),
            canon_home.join(".config"),
            self.hub_dir.clone(),
            self.plugin_dir.clone(),
            self.memory_vault.vault_dir().to_path_buf(),
        ];
        host_denied.iter().any(|dir| {
            let base = normalize_project_root(dir);
            canonical == base || canonical.starts_with(&base)
        })
    }

    fn is_inside_registered_project(&self, canonical: &Path) -> bool {
        let Ok(mut agg) = self.telemetry.lock() else {
            return false;
        };
        let Ok(projects) = agg.list_projects() else {
            return false;
        };
        for proj in projects {
            let raw = proj.workspace_root.trim();
            if raw.is_empty() {
                continue;
            }
            let p = Path::new(raw);
            if !p.is_absolute() {
                continue;
            }
            if let Ok(reg_canon) = fs::canonicalize(p)
                && (canonical == reg_canon || canonical.starts_with(&reg_canon))
            {
                return true;
            }
        }
        false
    }

    fn handle_plugins_list(&self) -> Value {
        match self.plugin_host.list() {
            Ok(list) => to_json_or_err(list),
            Err(err) => to_json_or_err(err),
        }
    }

    fn handle_plugins_install(&self, payload: &Value, trusted_local_admin: bool) -> Value {
        let mut req: InstallRequest = match serde_json::from_value(payload.clone()) {
            Ok(r) => r,
            Err(err) => {
                return err_json("INVALID_PARAMS", format!("invalid install params: {err}"));
            }
        };
        // Security boundary: NEVER read trusted_local_admin from untrusted payload.
        req.trusted_local_admin = trusted_local_admin;
        match self.plugin_host.install(req) {
            Ok(res) => to_json_or_err(res),
            Err(err) => to_json_or_err(err),
        }
    }

    fn handle_plugins_set_enabled(&self, payload: &Value) -> Value {
        let Some(id) = non_empty_str(payload, "id") else {
            return err_json("INVALID_PLUGIN_ID", "missing plugin id");
        };
        let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) else {
            return err_json("INVALID_PARAMS", "enabled must be boolean");
        };
        match self.plugin_host.set_enabled(id, enabled) {
            Ok(res) => to_json_or_err(res),
            Err(err) => to_json_or_err(err),
        }
    }

    fn handle_plugins_uninstall(&self, payload: &Value) -> Value {
        let Some(id) = non_empty_str(payload, "id") else {
            return err_json("INVALID_PLUGIN_ID", "missing plugin id");
        };
        match self.plugin_host.uninstall(id) {
            Ok(res) => to_json_or_err(res),
            Err(err) => to_json_or_err(err),
        }
    }

    fn handle_plugins_open_dir(&self) -> Value {
        match self.plugin_host.open_dir() {
            Ok(res) => to_json_or_err(res),
            Err(err) => to_json_or_err(err),
        }
    }

    fn handle_plugins_get_ui_bundle(&self, payload: &Value) -> Value {
        let id = non_empty_str(payload, "id");
        match self.plugin_host.get_ui_bundle(id) {
            Ok(bundle) => to_json_or_err(bundle),
            Err(err) => to_json_or_err(err),
        }
    }

    fn handle_board_get(&self, payload: &Value) -> Value {
        let query: BoardQuery = match serde_json::from_value(payload.clone()) {
            Ok(q) => q,
            Err(err) => {
                return err_json("INVALID_PARAMS", format!("invalid board:get params: {err}"));
            }
        };
        match self.task_board.board_get(&query) {
            Ok(snap) => with_ok_true(snap),
            Err(err) => err_json("BOARD_ERROR", err.to_string()),
        }
    }

    fn handle_board_update(&self, payload: &Value) -> Value {
        let req: BoardUpdateRequest = match serde_json::from_value(payload.clone()) {
            Ok(r) => r,
            Err(err) => {
                return err_json(
                    "INVALID_PARAMS",
                    format!("invalid board:update params: {err}"),
                );
            }
        };
        match self.task_board.board_update(&req) {
            Ok(res) => with_ok_true(res),
            Err(err) if is_plan_conflict(&err) => err_json("PLAN_CONFLICT", err.to_string()),
            Err(err) => err_json("BOARD_ERROR", err.to_string()),
        }
    }

    fn handle_board_clear(&self, payload: &Value) -> Value {
        let req: BoardClearRequest = match serde_json::from_value(payload.clone()) {
            Ok(r) => r,
            Err(err) => {
                return err_json(
                    "INVALID_PARAMS",
                    format!("invalid board:clear params: {err}"),
                );
            }
        };
        match self.task_board.board_clear(&req) {
            Ok(res) => with_ok_true(res),
            Err(err) if is_plan_conflict(&err) => err_json("PLAN_CONFLICT", err.to_string()),
            Err(err) => err_json("BOARD_ERROR", err.to_string()),
        }
    }

    fn extract_artifact_request(
        payload: &Value,
        default_op: ArtifactOperation,
    ) -> ArtifactAccessRequest {
        let path = non_empty_str(payload, "path")
            .or_else(|| non_empty_str(payload, "file"))
            .or_else(|| non_empty_str(payload, "artifactPath"))
            .or_else(|| non_empty_str(payload, "filePath"))
            .unwrap_or("")
            .to_owned();
        let project_root = non_empty_str(payload, "projectRoot")
            .unwrap_or("")
            .to_owned();
        let thread_id = non_empty_str(payload, "threadId").unwrap_or("").to_owned();
        let operation = match non_empty_str(payload, "operation") {
            Some("preview") => ArtifactOperation::Preview,
            Some("reveal") => ArtifactOperation::Reveal,
            Some("folder") => ArtifactOperation::Folder,
            Some("open-default") => ArtifactOperation::OpenDefault,
            Some("list-apps") => ArtifactOperation::ListApps,
            Some("open-with") => ArtifactOperation::OpenWith,
            Some("open") => ArtifactOperation::Open,
            _ => default_op,
        };
        ArtifactAccessRequest {
            path,
            project_root,
            thread_id,
            operation,
        }
    }

    fn handle_artifact_preview(&self, payload: &Value) -> Value {
        let mut req = Self::extract_artifact_request(payload, ArtifactOperation::Preview);
        req.operation = ArtifactOperation::Preview;
        match self.artifact_access.read_artifact(&req) {
            Ok(resp) => with_ok_true(resp),
            Err(err) => err_json("ARTIFACT_ACCESS_DENIED", err.to_string()),
        }
    }

    fn handle_board_open_artifact(&self, payload: &Value) -> Value {
        let req = Self::extract_artifact_request(payload, ArtifactOperation::Open);
        let app_path = non_empty_str(payload, "appPath");
        let choose_app = payload
            .get("chooseApp")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match self
            .artifact_access
            .open_artifact(&req, app_path, choose_app)
        {
            Ok(resp) => resp,
            Err(err) => err_json("ARTIFACT_ACCESS_DENIED", err.to_string()),
        }
    }

    fn handle_artifact_open_default(&self, payload: &Value) -> Value {
        let mut req = Self::extract_artifact_request(payload, ArtifactOperation::OpenDefault);
        req.operation = ArtifactOperation::OpenDefault;
        match self.artifact_access.open_default(&req) {
            Ok(resp) => with_ok_true(resp),
            Err(err) => err_json("ARTIFACT_ACCESS_DENIED", err.to_string()),
        }
    }

    fn handle_artifact_list_apps(&self, payload: &Value) -> Value {
        let mut req = Self::extract_artifact_request(payload, ArtifactOperation::ListApps);
        req.operation = ArtifactOperation::ListApps;
        match self.artifact_access.list_apps(&req) {
            Ok(resp) => with_ok_true(resp),
            Err(err) => err_json("ARTIFACT_ACCESS_DENIED", err.to_string()),
        }
    }

    fn handle_artifact_open_with(&self, payload: &Value) -> Value {
        let mut req = Self::extract_artifact_request(payload, ArtifactOperation::OpenWith);
        req.operation = ArtifactOperation::OpenWith;
        let app_path = non_empty_str(payload, "appPath");
        let choose_app = payload
            .get("chooseApp")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match self.artifact_access.open_with(&req, app_path, choose_app) {
            Ok(resp) => with_ok_true(resp),
            Err(err) => err_json("ARTIFACT_ACCESS_DENIED", err.to_string()),
        }
    }

    fn handle_quota_external(&self, payload: &Value) -> Value {
        let req: ExternalQuotaRequest = match serde_json::from_value(payload.clone()) {
            Ok(r) => r,
            Err(err) => {
                return err_json(
                    "INVALID_PARAMS",
                    format!("invalid quota:external params: {err}"),
                );
            }
        };
        to_json_or_err(self.quota_aggregator.read_external_quotas(&req))
    }

    fn handle_official_telemetry_update(&self, payload: &Value) -> Value {
        let Some(disable) = payload
            .get("disableOfficialTelemetry")
            .and_then(Value::as_bool)
        else {
            return err_json("INVALID_PARAMS", "disableOfficialTelemetry must be boolean");
        };
        match self.telemetry_guard.update(disable, self.watch_pid) {
            Ok(status) => to_json_or_err(status),
            Err(err) => err_json("TELEMETRY_GUARD_ERROR", err.to_string()),
        }
    }

    fn handle_guardian_set(&self, payload: &Value) -> Value {
        let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) else {
            return err_json("INVALID_PARAMS", "enabled must be boolean");
        };
        match self.guardian.set_enabled(enabled) {
            Ok(status) => to_json_or_err(status),
            Err(err) => err_json("GUARDIAN_ERROR", err.to_string()),
        }
    }

    fn handle_update_apply(&self, payload: &Value) -> Value {
        let Some(expected_version) = non_empty_str(payload, "expectedVersion") else {
            return err_json("INVALID_PARAMS", "expectedVersion is required");
        };
        let auto = payload
            .get("auto")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Fail closed BEFORE any download, lock mutation, or journal recovery when no real
        // host hot-reload controller is bound (e.g. `UnavailableUpdaterRuntime`).
        if self.updater_runtime.ready().is_err() {
            return err_json(
                "HUD_UNAVAILABLE",
                "The running HUD is unavailable for a hot update.",
            );
        }
        to_json_or_err(self.hud_updater.apply(
            expected_version,
            auto,
            self.updater_runtime.as_ref(),
        ))
    }

    fn handle_update_config_get(&self) -> Value {
        let auto_hot_update = read_auto_hot_update_enabled(&self.plugin_dir);
        let current_version = read_installed_version(&self.plugin_dir);
        json!({
            "ok": true,
            "autoHotUpdate": auto_hot_update,
            "currentVersion": current_version,
        })
    }

    fn handle_update_config_set(&self, payload: &Value) -> Value {
        let Some(enabled) = payload.get("autoHotUpdate").and_then(Value::as_bool) else {
            return err_json("INVALID_PARAMS", "autoHotUpdate must be boolean");
        };
        match write_auto_hot_update_enabled(&self.plugin_dir, enabled) {
            Ok(()) => json!({
                "ok": true,
                "autoHotUpdate": enabled,
            }),
            Err(err) => err_json("UPDATE_CONFIG_ERROR", err.to_string()),
        }
    }

    fn handle_update_runtime(&self) -> Value {
        let version = self
            .meta
            .read()
            .map(|m| m.version.clone())
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_owned());
        let bridge_hash = SafePathGuard::open_existing_dir_no_follow(&self.plugin_dir)
            .ok()
            .and_then(|guard| {
                guard
                    .read_regular_limited(Path::new("hub-bridge.cjs"), MAX_ASSET_BYTES as u64)
                    .ok()
            })
            .map(|bytes| sha256_hex(&bytes));
        json!({
            "ok": true,
            "runtime": "rust-daemon",
            "version": version,
            "backendHash": format!("rust-daemon-{version}"),
            "bridgeHash": bridge_hash,
        })
    }
}

/// Strips any caller-spoofed privilege escalation keys from an incoming payload.
#[must_use]
pub fn sanitize_payload(payload: Value) -> Value {
    match payload {
        Value::Object(mut map) => {
            map.remove("_trustedLocalAdmin");
            map.remove("allowUntrustedLocalInstall");
            Value::Object(map)
        }
        Value::Null => Value::Object(Map::new()),
        other => other,
    }
}

/// Returns `true` if `action` belongs to a retired legacy management domain.
#[must_use]
pub fn is_retired_domain(action: &str) -> bool {
    RETIRED_DOMAIN_PREFIXES
        .iter()
        .any(|prefix| action.starts_with(prefix))
}

/// Rejects any symlink segment along `path`, permitting only standard macOS system
/// root directory aliases (`/tmp` -> `/private/tmp`, `/var` -> `/private/var`).
fn assert_no_untrusted_symlinks(path: &Path) -> Result<(), Value> {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::Normal(seg) => {
                cur.push(seg);
                let meta = fs::symlink_metadata(&cur).map_err(|_| {
                    err_json(
                        "INVALID_REPO_PATH",
                        "repoPath does not exist or is inaccessible",
                    )
                })?;
                if meta.file_type().is_symlink() {
                    let allowed_macos_alias =
                        cfg!(target_os = "macos") && matches!(cur.to_str(), Some("/tmp" | "/var"));
                    if !allowed_macos_alias {
                        return Err(err_json(
                            "INVALID_REPO_PATH",
                            "repoPath symlink escape rejected",
                        ));
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(err_json(
                    "INVALID_REPO_PATH",
                    "repoPath contains unsupported path segment",
                ));
            }
        }
    }
    Ok(())
}

fn non_empty_str<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn domain_err(msg: impl Into<String>) -> Value {
    json!({ "ok": false, "error": msg.into() })
}

fn err_json(code: &str, msg: impl Into<String>) -> Value {
    json!({ "ok": false, "code": code, "error": msg.into() })
}

fn to_json_or_err<T: serde::Serialize>(val: T) -> Value {
    serde_json::to_value(val)
        .unwrap_or_else(|err| err_json("SERIALIZE_ERROR", format!("serialization failed: {err}")))
}

fn with_ok_true<T: serde::Serialize>(val: T) -> Value {
    match serde_json::to_value(val) {
        Ok(Value::Object(mut map)) => {
            map.entry("ok".to_owned()).or_insert(Value::Bool(true));
            Value::Object(map)
        }
        Ok(other) => other,
        Err(err) => err_json("SERIALIZE_ERROR", format!("serialization failed: {err}")),
    }
}

fn sanitize_optional_strings(params: &Value, keys: &[&str]) -> Value {
    let Some(obj) = params.as_object() else {
        return params.clone();
    };
    let mut map = obj.clone();
    for key in keys {
        if let Some(Value::String(s)) = map.get(*key)
            && s.trim().is_empty()
        {
            map.remove(*key);
        }
    }
    Value::Object(map)
}

fn reject_global_or_unknown_scope(params: &Value, allow_filter_in_scope: bool) -> Option<Value> {
    let obj = params.as_object()?;

    if let Some(slug_val) = obj.get("projectSlug")
        && !slug_val.is_null()
    {
        let Some(slug) = slug_val.as_str() else {
            return Some(domain_err("projectSlug must be a string"));
        };
        let low = slug.trim().to_ascii_lowercase();
        if low == "_global" || low == "global" {
            return Some(domain_err("global memory is unavailable"));
        }
    }

    if let Some(sf_val) = obj.get("scopeFilter")
        && !sf_val.is_null()
    {
        let Some(s) = sf_val.as_str() else {
            return Some(domain_err("scopeFilter must be a string"));
        };
        let low = s.trim().to_ascii_lowercase();
        if !low.is_empty() {
            if low == "global" || low == "_global" {
                return Some(domain_err("global memory is unavailable"));
            }
            if !matches!(
                low.as_str(),
                "auto" | "default" | "shared" | "project" | "worktree" | "all"
            ) {
                return Some(domain_err(format!("invalid scopeFilter: {s}")));
            }
        }
    }

    for key in ["scope", "memory_scope", "memoryScope"] {
        if let Some(val) = obj.get(key)
            && !val.is_null()
        {
            let Some(s) = val.as_str() else {
                return Some(domain_err(format!("{key} must be a string")));
            };
            let low = s.trim().to_ascii_lowercase();
            if low.is_empty() {
                continue;
            }
            if low == "global" || low == "_global" {
                return Some(domain_err("global memory is unavailable"));
            }
            let valid = if allow_filter_in_scope {
                matches!(
                    low.as_str(),
                    "auto" | "default" | "shared" | "project" | "worktree" | "all"
                )
            } else {
                matches!(low.as_str(), "shared" | "project" | "worktree")
            };
            if !valid {
                return Some(domain_err(format!("invalid {key}: {s}")));
            }
        }
    }

    None
}

fn reject_global_in_params(params: &Value) -> Option<Value> {
    reject_global_or_unknown_scope(params, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_control::{
        AgyQuotaConfig, AgyQuotaReader, DevinQuotaConfig, DevinQuotaReader, GuardianConfig,
        HudUpdaterConfig, MockAgyCommandRunner, MockHttpTransport, MockLaunchd,
        MockProcessEnvInspector, OpencodeGoQuotaConfig, OpencodeGoQuotaReader, TaskBoardConfig,
        TelemetryGuardConfig, UnavailableUpdaterRuntime,
    };
    use t3_memory::NoopEmbedProvider;
    use t3_telemetry::TelemetryPaths;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3d-rtr-{label}-{}-{n}", std::process::id()));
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

    struct SharedMockAgyRunner(Arc<MockAgyCommandRunner>);

    impl AgyCommandRunner for SharedMockAgyRunner {
        fn run(
            &self,
            invocation: &t3_control::AgyCliInvocation,
        ) -> T3Result<t3_control::AgyCliOutput> {
            self.0.run(invocation)
        }
    }

    fn make_test_router(
        root: &Path,
        builtin_plugins: &Path,
    ) -> T3Result<(HubRouter, Arc<MockAgyCommandRunner>)> {
        let hub_dir = root.join("hub");
        let plugin_dir = root.join("hud-plugin");
        let vault_dir = hub_dir.join("memory");
        fs::create_dir_all(&hub_dir)?;
        fs::create_dir_all(&plugin_dir)?;
        fs::create_dir_all(&vault_dir)?;

        let memory_vault = Arc::new(MemoryVault::open_offline(&vault_dir)?);
        let embed_provider: Arc<dyn EmbedProvider> = Arc::new(NoopEmbedProvider);
        let telemetry = Arc::new(Mutex::new(TelemetryAggregator::new(TelemetryPaths {
            statev2_db: root.join("statev2.sqlite"),
            model_rates_path: root.join("usage-model-rates.json"),
            muse_sessions_root: root.join("muse-sessions"),
            muse_index_db: root.join("muse-index.db"),
            codex_sessions_root: root.join("codex-sessions"),
            agy_providers_root: root.join("agy-providers"),
            devin_sessions_db: root.join("devin-sessions.db"),
        })));
        let plugin_host = Arc::new(PluginHost::new(&hub_dir, builtin_plugins));
        let mut board_cfg = TaskBoardConfig::with_home_dir(root);
        board_cfg.hub_plans_dir = hub_dir.join("task-plans");
        board_cfg.t3_db_path = root.join("statev2.sqlite");
        let task_board = Arc::new(TaskBoard::new(board_cfg));
        let artifact_access = Arc::new(
            ArtifactAccessService::new(root, Vec::new()).with_board((*task_board).clone()),
        );
        let agy_runner = Arc::new(MockAgyCommandRunner::new());
        let agy_reader = AgyQuotaReader::new(
            AgyQuotaConfig::with_base_dir(root.join(".t3")),
            SharedMockAgyRunner(Arc::clone(&agy_runner)),
        );
        let devin_reader = DevinQuotaReader::new(
            DevinQuotaConfig::with_home_dir(root),
            MockHttpTransport::new(),
        );
        let oc_reader = OpencodeGoQuotaReader::new(
            OpencodeGoQuotaConfig::with_home_dir(root),
            MockHttpTransport::new(),
        );
        let quota_aggregator: Arc<dyn QuotaDispatch> = Arc::new(ExternalQuotaAggregator::new(
            "env-local-1",
            agy_reader,
            devin_reader,
            oc_reader,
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
            token: "test-token".to_owned(),
        }));

        let router = HubRouter::new(HubRouterServices {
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
        });
        Ok((router, agy_runner))
    }

    fn write_official_memory_plugin(builtin_dir: &Path) -> T3Result<()> {
        let mem_dir = builtin_dir.join("t3-hub-memory");
        fs::create_dir_all(&mem_dir)?;
        fs::write(
            mem_dir.join("plugin.json"),
            r#"{"id":"t3-hub-memory","name":"Memory","version":"1.0.0","official":true,"description":"Official memory","ui":"./ui.js"}"#,
        )?;
        fs::write(mem_dir.join("ui.js"), "window.__T3_MEM_TEST__ = true;\n")?;
        Ok(())
    }

    #[test]
    fn router_enforces_retired_stubs_dream_disabled_memory_gate_and_privilege_stripping()
    -> T3Result<()> {
        let dir = TestDir::new("sec")?;
        let builtin = dir.0.join("builtin");
        write_official_memory_plugin(&builtin)?;
        let (router, _agy) = make_test_router(&dir.0, &builtin)?;

        // 1. Retired management modules return explicit MODULE_RETIRED
        for action in [
            "skills:list",
            "agentsMd:get",
            "mcp:list",
            "plugins:list",
            "hooks:list",
            "subagents:list",
            "orchestration:get",
        ] {
            let res = router.dispatch(action, json!({}), false);
            assert_eq!(res["ok"], false, "expected failure for {action}");
            assert_eq!(res["retired"], true);
            assert_eq!(res["code"], "MODULE_RETIRED");
        }

        // 2. Dream actions unconditionally return DREAM_DISABLED
        for action in [
            "memory:dream:save",
            "memory:dream:update",
            "memory:dream:run",
        ] {
            let res = router.dispatch(action, json!({}), false);
            assert_eq!(res["ok"], false);
            assert_eq!(res["code"], "DREAM_DISABLED");
            assert_eq!(res["error"], "dream_disabled_project_memory_only");
        }

        // 3. Install official t3-hub-memory, verify memory & embed open, then disable -> gated!
        let installed = router.dispatch(
            "hubPlugins:install",
            json!({ "id": "t3-hub-memory" }),
            false,
        );
        assert_eq!(installed["ok"], true);
        let status = router.dispatch("memory:status", json!({}), false);
        assert_eq!(status["ok"], true);
        let embed = router.dispatch("embed:status", json!({}), false);
        assert_eq!(embed["ok"], true);
        assert_eq!(embed["ready"], false);

        let disabled = router.dispatch(
            "hubPlugins:setEnabled",
            json!({ "id": "t3-hub-memory", "enabled": false }),
            false,
        );
        assert_eq!(disabled["ok"], true);
        assert_eq!(disabled["enabled"], false);
        let gated = router.dispatch("memory:status", json!({}), false);
        assert_eq!(gated["ok"], false);
        assert_eq!(gated["code"], "PLUGIN_DISABLED");
        let embed_gated = router.dispatch("embed:status", json!({}), false);
        assert_eq!(embed_gated["ok"], false);
        assert_eq!(embed_gated["code"], "PLUGIN_DISABLED");

        // 4. Spoofed `_trustedLocalAdmin: true` is stripped; local plugin install rejected
        let local_src = dir.0.join("local-plugin");
        fs::create_dir_all(&local_src)?;
        fs::write(
            local_src.join("plugin.json"),
            r#"{"id":"acme-tool","name":"Acme","version":"1.0.0","description":"Local","ui":"./ui.js"}"#,
        )?;
        fs::write(local_src.join("ui.js"), "console.log('hi');\n")?;
        let spoofed = router.dispatch(
            "hubPlugins:install",
            json!({
                "sourcePath": local_src.to_string_lossy(),
                "_trustedLocalAdmin": true
            }),
            false,
        );
        assert_eq!(spoofed["ok"], false);
        assert_eq!(spoofed["code"], "LOCAL_INSTALL_REQUIRES_ADMIN");

        // 5. Re-enable t3-hub-memory -> memory & embed open back up
        let reenabled = router.dispatch(
            "hubPlugins:setEnabled",
            json!({ "id": "t3-hub-memory", "enabled": true }),
            false,
        );
        assert_eq!(reenabled["ok"], true);
        let status_after = router.dispatch("memory:status", json!({}), false);
        assert_eq!(status_after["ok"], true);

        // 6. Unknown action returns UNKNOWN_ACTION
        let unknown = router.dispatch("nonexistent:op", json!({}), false);
        assert_eq!(unknown["ok"], false);
        assert_eq!(unknown["code"], "UNKNOWN_ACTION");

        Ok(())
    }

    #[test]
    fn router_dispatches_control_plane_and_quota_zero_agy_spawn() -> T3Result<()> {
        let dir = TestDir::new("ctrl")?;
        let builtin = dir.0.join("builtin");
        fs::create_dir_all(&builtin)?;
        let (router, agy) = make_test_router(&dir.0, &builtin)?;

        let rates = router.dispatch("hud:modelRates", json!({}), false);
        assert_eq!(rates["ok"], true);

        let quota = router.dispatch("quota:external", json!({}), false);
        assert_eq!(quota["ok"], true);
        assert_eq!(quota["agyManualOnly"], true);
        assert_eq!(agy.spawn_count(), 0);

        let proj = dir.0.join("proj");
        fs::create_dir_all(&proj)?;
        let upd = router.dispatch(
            "board:update",
            json!({
                "threadId": "thr-1",
                "projectRoot": proj.to_string_lossy(),
                "title": "Plan A",
                "steps": [{ "text": "Step 1", "status": "in_progress" }]
            }),
            false,
        );
        assert_eq!(upd["ok"], true);
        let rev = upd["planRevision"].as_str().unwrap_or("").to_owned();
        assert!(!rev.is_empty());

        let conflict = router.dispatch(
            "board:update",
            json!({
                "threadId": "thr-1",
                "projectRoot": proj.to_string_lossy(),
                "expectedRevision": "stale-rev",
                "steps": [{ "text": "Step 2", "status": "pending" }]
            }),
            false,
        );
        assert_eq!(conflict["ok"], false);
        assert_eq!(conflict["code"], "PLAN_CONFLICT");

        let cleared = router.dispatch(
            "board:clear",
            json!({
                "threadId": "thr-1",
                "projectRoot": proj.to_string_lossy(),
                "expectedRevision": rev
            }),
            false,
        );
        assert_eq!(cleared["ok"], true);
        assert_eq!(cleared["deleted"], 1);

        let meta = router.dispatch("daemon:status", json!({}), false);
        assert_eq!(meta["ok"], true);
        assert_eq!(meta["running"], true);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn router_enforces_git_repo_source_constraints_and_rejects_symlinks_and_root() -> T3Result<()> {
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let dir = TestDir::new("git-src")?;
        let builtin = dir.0.join("builtin");
        fs::create_dir_all(&builtin)?;
        let (router, _agy) = make_test_router(&dir.0, &builtin)?;

        // 1. Root `/` is strictly rejected.
        let root_res = router.dispatch("git:graph", json!({ "repoPath": "/" }), false);
        assert_eq!(root_res["ok"], false);
        assert_eq!(root_res["code"], "INVALID_REPO_PATH");

        // 2. Arbitrary non-git directory outside registered T3 projects is rejected.
        let non_git = dir.0.join("not-a-repo");
        fs::create_dir_all(&non_git)?;
        let non_git_res = router.dispatch(
            "git:branchDiffDetail",
            json!({ "repoPath": non_git.to_string_lossy(), "baseRef": "HEAD" }),
            false,
        );
        assert_eq!(non_git_res["ok"], false);
        assert_eq!(non_git_res["code"], "INVALID_REPO_PATH");

        // 3. Create a real git repo and a symlink pointing to it.
        let repo = dir.0.join("real-repo");
        fs::create_dir_all(&repo)?;
        let run = |args: &[&str]| -> T3Result<()> {
            let status = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "T3 Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "T3 Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()?;
            assert!(status.success(), "git {args:?} failed");
            Ok(())
        };
        run(&["init", "-b", "main"])?;
        fs::write(repo.join("hello.txt"), "hello\n")?;
        run(&["add", "hello.txt"])?;
        run(&["commit", "-m", "init"])?;

        let link_repo = dir.0.join("symlink-repo");
        symlink(&repo, &link_repo)?;

        // Symlink to valid git repo MUST be rejected.
        let sym_graph = router.dispatch(
            "git:graph",
            json!({ "repoPath": link_repo.to_string_lossy() }),
            false,
        );
        assert_eq!(sym_graph["ok"], false);
        assert_eq!(sym_graph["code"], "INVALID_REPO_PATH");

        let sym_diff = router.dispatch(
            "git:branchDiffDetail",
            json!({ "repoPath": link_repo.to_string_lossy(), "baseRef": "HEAD" }),
            false,
        );
        assert_eq!(sym_diff["ok"], false);
        assert_eq!(sym_diff["code"], "INVALID_REPO_PATH");

        // Real non-symlink git repo succeeds.
        let ok_graph = router.dispatch(
            "git:graph",
            json!({ "repoPath": repo.to_string_lossy() }),
            false,
        );
        assert_eq!(ok_graph["ok"], true);
        assert_eq!(ok_graph["commits"].as_array().map_or(0, Vec::len), 1);

        let ok_diff = router.dispatch(
            "git:branchDiffDetail",
            json!({ "repoPath": repo.to_string_lossy(), "baseRef": "HEAD" }),
            false,
        );
        assert_eq!(ok_diff["ok"], true);

        Ok(())
    }

    #[test]
    fn router_update_apply_fails_closed_with_hud_unavailable_and_zero_writes() -> T3Result<()> {
        let dir = TestDir::new("upd-fail")?;
        let builtin = dir.0.join("builtin");
        fs::create_dir_all(&builtin)?;
        let (router, _agy) = make_test_router(&dir.0, &builtin)?;

        let plugin_dir = dir.0.join("hud-plugin");
        let run_dir = plugin_dir.join("run");
        fs::create_dir_all(&run_dir)?;
        let release_path = plugin_dir.join("hud-release.json");
        let journal_path = run_dir.join("hud-update-pending.json");
        let release_before = r#"{"version":"1.0.0"}"#;
        let journal_before = r#"{"version":"1.0.1","backup":"b1","files":{}}"#;
        fs::write(&release_path, release_before)?;
        fs::write(&journal_path, journal_before)?;

        let res = router.dispatch(
            "hub:update:apply",
            json!({ "expectedVersion": "1.0.1", "auto": false }),
            false,
        );
        assert_eq!(res["ok"], false);
        assert_eq!(res["code"], "HUD_UNAVAILABLE");

        // Zero files modified or created; existing release & pending journal 100% preserved.
        assert_eq!(fs::read_to_string(&release_path)?, release_before);
        assert_eq!(fs::read_to_string(&journal_path)?, journal_before);
        assert!(!run_dir.join("hud-update.lock").exists());
        Ok(())
    }

    #[test]
    fn router_serves_embedded_drawer_script_with_sha256_and_version() -> T3Result<()> {
        let dir = TestDir::new("drawer")?;
        let builtin = dir.0.join("builtin");
        fs::create_dir_all(&builtin)?;
        let (router, _agy) = make_test_router(&dir.0, &builtin)?;

        let res = router.dispatch("hub:getDrawerScript", json!({}), false);
        assert_eq!(res["ok"], true);
        assert_eq!(res["script"], crate::assets::embedded_drawer_script());
        assert_eq!(res["code"], crate::assets::embedded_drawer_script());
        assert_eq!(
            res["sha256"],
            crate::assets::embedded_drawer_script_sha256()
        );
        assert_eq!(res["version"], crate::assets::embedded_version());
        assert!(res["script"].as_str().is_some_and(|s| !s.trim().is_empty()));
        Ok(())
    }

    #[test]
    fn router_dispatches_phase2_context_memory_setup_config_git_and_artifact_rpcs() -> T3Result<()>
    {
        use std::process::Command;
        use t3_control::{ArtifactAppInfo, MockArtifactOpener};

        let dir = TestDir::new("phase2")?;
        let builtin = dir.0.join("builtin");
        write_official_memory_plugin(&builtin)?;

        let hub_dir = dir.0.join("hub");
        let plugin_dir = dir.0.join("hud-plugin");
        let vault_dir = hub_dir.join("memory");
        let proj = dir.0.join("proj-repo");
        fs::create_dir_all(&hub_dir)?;
        fs::create_dir_all(&plugin_dir)?;
        fs::create_dir_all(&vault_dir)?;
        fs::create_dir_all(&proj)?;
        fs::create_dir_all(dir.0.join(".codex"))?;
        let local_env = "11111111-2222-4333-8444-555555555555";
        fs::write(dir.0.join("environment-id"), format!("{local_env}\n"))?;
        fs::write(
            dir.0.join("settings.json"),
            r#"{"providerInstances":{"codex":{"enabled":true,"driver":"codex","displayName":"Codex"}}}"#,
        )?;

        // Seed statev2.sqlite for hub:getContext and artifact ownership checks.
        let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))
            .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
        db.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT, title TEXT, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, default_provider TEXT, updated_at TEXT, payload_json TEXT);",
        )
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p1', ?1, 'Proj Repo', NULL)",
            [proj.to_string_lossy().as_ref()],
        )
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES ('t1', 'p1', 'Chat', 'codex', '2026-12-10T00:00:00Z', '{}')",
            [],
        )
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
        drop(db);

        // Seed a real git commit for git:commitDetail.
        let run_git_test = |args: &[&str]| {
            let _ = Command::new("git")
                .args(args)
                .current_dir(&proj)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output();
        };
        run_git_test(&["init"]);
        fs::write(proj.join("hello.rs"), "fn hi() {}\n")?;
        run_git_test(&["add", "."]);
        run_git_test(&["commit", "-m", "feat: add hi"]);
        let sha_out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&proj)
            .output()?;
        let sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_owned();

        // Seed an AGY brain artifact for thread `t1` + mock opener (zero OS popups).
        let brain_dir = dir
            .0
            .join(".gemini")
            .join("antigravity")
            .join("brain")
            .join("t1");
        fs::create_dir_all(&brain_dir)?;
        let md_art = brain_dir.join("implementation_plan.md");
        fs::write(&md_art, "# Hello Artifact\n")?;
        let app_dir = dir.0.join("Applications").join("FakeEditor.app");
        fs::create_dir_all(&app_dir)?;
        let mock_opener = Arc::new(MockArtifactOpener::new());
        mock_opener.set_apps(vec![ArtifactAppInfo {
            name: "FakeEditor".to_owned(),
            path: app_dir.to_string_lossy().into_owned(),
            is_default: true,
        }]);

        let memory_vault = Arc::new(MemoryVault::open_offline(&vault_dir)?);
        let plugin_host = Arc::new(PluginHost::new(&hub_dir, &builtin));
        let mut board_cfg = TaskBoardConfig::with_home_dir(&dir.0);
        board_cfg.hub_plans_dir = hub_dir.join("task-plans");
        board_cfg.t3_db_path = dir.0.join("statev2.sqlite");
        let task_board = Arc::new(TaskBoard::new(board_cfg));
        let artifact_access = Arc::new(
            ArtifactAccessService::new(&dir.0, Vec::new())
                .with_board((*task_board).clone())
                .with_opener(mock_opener.clone()),
        );
        let router = HubRouter::new(HubRouterServices {
            memory_vault,
            embed_provider: Arc::new(NoopEmbedProvider),
            embed_url: "offline".to_owned(),
            telemetry: Arc::new(Mutex::new(TelemetryAggregator::new(TelemetryPaths {
                statev2_db: dir.0.join("statev2.sqlite"),
                model_rates_path: dir.0.join("usage-model-rates.json"),
                muse_sessions_root: dir.0.join("muse-sessions"),
                muse_index_db: dir.0.join("muse-index.db"),
                codex_sessions_root: dir.0.join("codex-sessions"),
                agy_providers_root: dir.0.join("agy-providers"),
                devin_sessions_db: dir.0.join("devin-sessions.db"),
            }))),
            plugin_host,
            task_board,
            artifact_access,
            quota_aggregator: Arc::new(ExternalQuotaAggregator::new(
                "env-p2-local",
                AgyQuotaReader::new(
                    AgyQuotaConfig::with_base_dir(dir.0.join(".t3")),
                    MockAgyCommandRunner::new(),
                ),
                DevinQuotaReader::new(
                    DevinQuotaConfig::with_home_dir(&dir.0),
                    MockHttpTransport::new(),
                ),
                OpencodeGoQuotaReader::new(
                    OpencodeGoQuotaConfig::with_home_dir(&dir.0),
                    MockHttpTransport::new(),
                ),
            )),
            telemetry_guard: Arc::new(TelemetryGuardService::new(
                TelemetryGuardConfig {
                    plugin_dir: plugin_dir.clone(),
                    profile_file: dir.0.join(".zshrc"),
                    policy_path: dir.0.join("policy.json"),
                },
                MockProcessEnvInspector::new(),
            )),
            guardian: Arc::new(GuardianManager::new(
                GuardianConfig::with_home_dir(&dir.0, 501),
                MockLaunchd::new(),
            )),
            hud_updater: Arc::new(HudUpdater::new(
                HudUpdaterConfig::with_plugin_dir(&plugin_dir),
                MockHttpTransport::new(),
            )),
            updater_runtime: Arc::new(UnavailableUpdaterRuntime),
            home_dir: dir.0.clone(),
            hub_dir,
            plugin_dir,
            watch_pid: None,
            meta: Arc::new(RwLock::new(DaemonRuntimeMeta {
                pid: std::process::id(),
                started_at: Instant::now(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                socket_path: dir.0.join("hubd.sock"),
                http_url: "http://127.0.0.1:0".to_owned(),
                token: "test-token".to_owned(),
            })),
        });

        // Install official memory plugin to open memory:* gate.
        assert_eq!(
            router.dispatch(
                "hubPlugins:install",
                json!({ "id": "t3-hub-memory" }),
                false
            )["ok"],
            true
        );

        // 1. hub:getContext
        let ctx = router.dispatch(
            "hub:getContext",
            json!({ "threadHint": format!("t3code://app/#/{local_env}/t1") }),
            false,
        );
        assert_eq!(ctx["ok"], true);
        assert_eq!(ctx["projectRoot"], proj.to_string_lossy().as_ref());
        assert_eq!(ctx["isRemote"], false);

        // 2. memory:setup + memory:agentAccess:get/set + memory:connections
        let setup = router.dispatch("memory:setup", json!({}), false);
        assert_eq!(setup["ok"], true);
        assert_eq!(setup["setupSummary"]["configured"], 1);
        let access_off =
            router.dispatch("memory:agentAccess:set", json!({ "enabled": false }), false);
        assert_eq!(access_off["ok"], true);
        assert_eq!(access_off["enabled"], false);
        let access_get = router.dispatch("memory:agentAccess:get", json!({}), false);
        assert_eq!(access_get["enabled"], false);
        let conns = router.dispatch("memory:connections", json!({}), false);
        assert_eq!(conns["ok"], true);
        assert_eq!(conns["agents"].as_array().map(Vec::len), Some(6));

        // 3. config:get / config:set
        let cfg_set = router.dispatch(
            "config:set",
            json!({ "userLang": "en", "autoHotUpdate": false }),
            false,
        );
        assert_eq!(cfg_set["ok"], true);
        assert_eq!(cfg_set["userLang"], "en");
        assert_eq!(cfg_set["autoHotUpdate"], false);
        let cfg_get = router.dispatch("hud:config:get", json!({}), false);
        assert_eq!(cfg_get["userLang"], "en");

        // 4. git:commitDetail + git:remoteGraph + git:remoteCommitDetail
        let detail = router.dispatch(
            "git:commitDetail",
            json!({ "repoPath": proj.to_string_lossy(), "commitSha": sha }),
            false,
        );
        assert_eq!(detail["ok"], true);
        assert_eq!(detail["subject"], "feat: add hi");

        let rgraph = router.dispatch(
            "git:remoteGraph",
            json!({
                "cwd": "/srv/app",
                "nativeCommits": [{ "hash": sha, "parents": [], "subject": "remote tip" }]
            }),
            false,
        );
        assert_eq!(rgraph["ok"], true);
        let rdetail = router.dispatch(
            "git:remoteCommitDetail",
            json!({ "hash": sha, "commitMeta": { "subject": "remote tip" } }),
            false,
        );
        assert_eq!(rdetail["ok"], true);

        // 5. Artifact dock actions (board:openArtifact, artifact:listApps, openDefault, openWith)
        let base_art = json!({
            "path": md_art.to_string_lossy(),
            "projectRoot": proj.to_string_lossy(),
            "threadId": "t1"
        });
        let preview = router.dispatch(
            "board:openArtifact",
            json!({
                "path": md_art.to_string_lossy(),
                "projectRoot": proj.to_string_lossy(),
                "threadId": "t1",
                "operation": "preview"
            }),
            false,
        );
        assert_eq!(preview["ok"], true);
        assert_eq!(preview["kind"], "markdown");

        let apps = router.dispatch("artifact:listApps", base_art.clone(), false);
        assert_eq!(apps["ok"], true);
        assert_eq!(apps["apps"].as_array().map(Vec::len), Some(1));

        let opened = router.dispatch("artifact:openDefault", base_art, false);
        assert_eq!(opened["ok"], true);
        assert_eq!(opened["kind"], "opened");

        let open_with = router.dispatch(
            "artifact:openWith",
            json!({
                "path": md_art.to_string_lossy(),
                "projectRoot": proj.to_string_lossy(),
                "threadId": "t1",
                "appPath": app_dir.to_string_lossy()
            }),
            false,
        );
        assert_eq!(open_with["ok"], true);
        assert_eq!(open_with["kind"], "opened-with");
        assert_eq!(open_with["appName"], "FakeEditor");
        assert_eq!(mock_opener.calls().len(), 3);
        Ok(())
    }

    #[test]
    fn router_dispatches_all_11_active_frontend_rpcs_with_strict_guards() -> T3Result<()> {
        use std::process::Command;

        let dir = TestDir::new("active11")?;
        let builtin = dir.0.join("builtin");
        write_official_memory_plugin(&builtin)?;
        let mock_folder = Arc::new(MockFolderOpener::new());
        let (router, _agy) = make_test_router(&dir.0, &builtin)?;
        let router = router.with_folder_opener(Arc::clone(&mock_folder) as Arc<dyn FolderOpener>);

        // Enable t3-hub-memory plugin so memory:* / embed:* gate is open.
        assert_eq!(
            router.dispatch(
                "hubPlugins:install",
                json!({ "id": "t3-hub-memory" }),
                false
            )["ok"],
            true
        );

        // 1. providerResources:list & providerResources:toggle
        let codex_dir = dir.0.join(".codex");
        fs::create_dir_all(&codex_dir)?;
        let codex_toml = codex_dir.join("config.toml");
        fs::write(
            &codex_toml,
            "model = \"gpt-6.2-sol\"\n[mcp_servers.sample]\ncommand = \"node\"\nenabled = true\n",
        )?;
        let listed = router.dispatch("providerResources:list", json!({}), false);
        assert_eq!(listed["ok"], true);
        assert_eq!(listed["providers"].as_array().map(Vec::len), Some(6));
        let toggled = router.dispatch(
            "providerResources:toggle",
            json!({
                "provider": "codex",
                "kind": "mcp",
                "id": "sample",
                "enabled": false
            }),
            false,
        );
        assert_eq!(toggled["ok"], true);
        assert_eq!(toggled["enabled"], false);
        let toml_after = fs::read_to_string(&codex_toml)?;
        assert!(toml_after.contains("model = \"gpt-6.2-sol\""));
        assert!(toml_after.contains("enabled = false"));

        // 2. memory:runtimeHints:get & memory:runtimeHints:set
        let hints_get = router.dispatch("memory:runtimeHints:get", json!({}), false);
        assert_eq!(hints_get["ok"], true);
        assert_eq!(hints_get["trusted"], true);
        assert_eq!(hints_get["isDefault"], true);
        let hints_set = router.dispatch(
            "memory:runtimeHints:set",
            json!({ "planUpdateHint": "Custom router hint", "enabled": false }),
            false,
        );
        assert_eq!(hints_set["ok"], true);
        assert_eq!(hints_set["enabled"], false);
        assert_eq!(hints_set["planUpdateHint"], "Custom router hint");

        // 3. embed:test, embed:trim, embed:switch
        let test_res = router.dispatch("embed:test", json!({}), false);
        assert_eq!(test_res["ok"], false);
        assert_eq!(test_res["error"], "fts_unavailable");
        let trim_res = router.dispatch("embed:trim", json!({}), false);
        assert_eq!(trim_res["ok"], false);
        let bad_switch = router.dispatch(
            "embed:switch",
            json!({
                "mode": "mlx",
                "modelId": "mlx-community/Octen-Embedding-4B-MLX-4bit",
                "embedUrl": "http://example.com/v1/embeddings"
            }),
            false,
        );
        assert_eq!(bad_switch["ok"], false);
        assert_eq!(bad_switch["code"], "INVALID_EMBED_URL");
        let ok_switch = router.dispatch(
            "embed:switch",
            json!({
                "mode": "mlx",
                "modelId": "mlx-community/Octen-Embedding-4B-MLX-4bit"
            }),
            false,
        );
        assert_eq!(ok_switch["ok"], true);
        assert_eq!(ok_switch["persisted"], true);
        assert_eq!(ok_switch["serviceStatus"], "unavailable");

        // 4. memory:worktreeInfo, memory:promote, memory:openFolder, memory:pinToAgentsMd
        // Fail-closed without projectRoot or with global scope:
        for action in [
            "memory:worktreeInfo",
            "memory:promote",
            "memory:openFolder",
            "memory:pinToAgentsMd",
        ] {
            let missing = router.dispatch(action, json!({}), false);
            assert_eq!(
                missing["ok"], false,
                "{action} must fail without projectRoot"
            );
            let global = router.dispatch(
                action,
                json!({ "projectRoot": "/tmp", "projectSlug": "_global", "id": "m1" }),
                false,
            );
            assert_eq!(global["ok"], false, "{action} must reject _global");
        }

        // Seed real git repo + linked worktree
        let main_repo = dir.0.join("git-main");
        let wt_repo = dir.0.join("git-wt");
        fs::create_dir_all(&main_repo)?;
        let run_git = |cwd: &Path, args: &[&str]| -> T3Result<()> {
            let status = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .status()?;
            assert!(status.success(), "git {args:?} failed");
            Ok(())
        };
        run_git(&main_repo, &["init", "-b", "main"])?;
        fs::write(main_repo.join("AGENTS.md"), "# Existing User Rules\n")?;
        run_git(&main_repo, &["add", "."])?;
        run_git(&main_repo, &["commit", "-m", "init"])?;
        run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "wt-branch",
                &wt_repo.to_string_lossy(),
            ],
        )?;

        let wt_info = router.dispatch(
            "memory:worktreeInfo",
            json!({ "projectRoot": wt_repo.to_string_lossy() }),
            false,
        );
        assert_eq!(wt_info["ok"], true);
        assert_eq!(wt_info["isLinkedWorktree"], true);
        assert_eq!(wt_info["branchName"], "wt-branch");

        let saved = router.dispatch(
            "memory:save",
            json!({
                "projectRoot": wt_repo.to_string_lossy(),
                "title": "Router WT Note",
                "content": "Verify promote and pin via HubRouter",
                "module": "constraints",
                "scope": "worktree"
            }),
            false,
        );
        assert_eq!(saved["ok"], true);
        let mem_id = saved["item"]["id"].as_str().unwrap_or("").to_owned();
        assert!(!mem_id.is_empty());

        let promoted = router.dispatch(
            "memory:promote",
            json!({
                "projectRoot": wt_repo.to_string_lossy(),
                "id": mem_id,
                "scope": "project"
            }),
            false,
        );
        assert_eq!(promoted["ok"], true);
        assert_eq!(promoted["promoted"], true);
        assert_eq!(promoted["item"]["scope"], "shared");

        let opened = router.dispatch(
            "memory:openFolder",
            json!({ "projectRoot": main_repo.to_string_lossy() }),
            false,
        );
        assert_eq!(opened["ok"], true);
        assert_eq!(opened["opened"], true);
        assert_eq!(mock_folder.calls().len(), 1);

        let pinned = router.dispatch(
            "memory:pinToAgentsMd",
            json!({
                "projectRoot": main_repo.to_string_lossy(),
                "id": mem_id
            }),
            false,
        );
        assert_eq!(pinned["ok"], true);
        let agents_after = fs::read_to_string(main_repo.join("AGENTS.md"))?;
        assert!(agents_after.contains("# Existing User Rules"));
        assert!(agents_after.contains(&format!("<!-- pinned:{mem_id} -->")));

        // Verify memory plugin gate blocks all new memory/embed actions when disabled.
        assert_eq!(
            router.dispatch(
                "hubPlugins:setEnabled",
                json!({ "id": "t3-hub-memory", "enabled": false }),
                false
            )["ok"],
            true
        );
        for action in [
            "memory:runtimeHints:get",
            "memory:runtimeHints:set",
            "embed:test",
            "embed:trim",
            "embed:switch",
            "memory:worktreeInfo",
            "memory:promote",
            "memory:openFolder",
            "memory:pinToAgentsMd",
        ] {
            let blocked = router.dispatch(action, json!({}), false);
            assert_eq!(blocked["ok"], false);
            assert_eq!(blocked["code"], "PLUGIN_DISABLED");
        }
        Ok(())
    }
}
