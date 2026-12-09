//! Unified domain RPC router (`HubRouter`) dispatching all active T3 Hub domains
//! (`memory`, `embed`, `telemetry`, `git`, `hubPlugins`, `board`, `artifact`, `quota`,
//! `settings:officialTelemetry`, `guardian`, `hub:update`, `daemon`) and explicitly
//! rejecting retired legacy management modules.

use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use t3_control::{
    AgyCommandRunner, ArtifactAccessRequest, ArtifactAccessService, ArtifactOperation,
    BoardClearRequest, BoardQuery, BoardUpdateRequest, ExternalQuotaAggregator,
    ExternalQuotaRequest, ExternalQuotaResponse, GuardianManager, GuardianStatus, HttpTransport,
    HudUpdater, LaunchdBackend, ProcessEnvInspector, TaskBoard, TelemetryGuardService,
    TelemetryGuardStatus, UpdateApplyResult, UpdateCheckResult, UpdaterRuntime, is_plan_conflict,
    read_auto_hot_update_enabled, read_installed_version, write_auto_hot_update_enabled,
};
use t3_core::{T3Result, VerifiedProjectIdentity, normalize_project_root};
use t3_memory::{
    ConsolidateRequest, EmbedProvider, HealthRequest, MemoryVault, MicroIndexRequest,
    ReindexRequest, SaveOptions,
};
use t3_plugin_host::{InstallRequest, PluginHost, StateStatus};
use t3_protocol::memory::{DeleteRequest, RollbackRequest, SaveRequest, SearchRequest};
use t3_telemetry::{
    BranchDiffDetailRequest, TelemetryAggregator, get_branch_diff_detail, get_git_graph,
    hud_model_rates_response,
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
            home_dir: services.home_dir,
            hub_dir: services.hub_dir,
            plugin_dir: services.plugin_dir,
            watch_pid: services.watch_pid,
            meta: services.meta,
        }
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

            // Telemetry & Git
            "hud:modelRates" => to_json_or_err(hud_model_rates_response()),
            "telemetry:projects" => self.handle_telemetry_projects(),
            "telemetry:thread" => self.handle_telemetry_thread(&payload),
            "git:graph" => self.handle_git_graph(&payload),
            "git:branchDiffDetail" => self.handle_git_branch_diff_detail(&payload),

            // Plugin Host
            "hubPlugins:list" => self.handle_plugins_list(),
            "hubPlugins:install" => self.handle_plugins_install(&payload, trusted_local_admin),
            "hubPlugins:setEnabled" => self.handle_plugins_set_enabled(&payload),
            "hubPlugins:uninstall" => self.handle_plugins_uninstall(&payload),
            "hubPlugins:openDir" => self.handle_plugins_open_dir(),
            "hubPlugins:getUiBundle" => self.handle_plugins_get_ui_bundle(&payload),

            // Control Plane
            "board:get" => self.handle_board_get(&payload),
            "board:update" => self.handle_board_update(&payload),
            "board:clear" => self.handle_board_clear(&payload),
            "board:readArtifact" | "artifact:preview" => self.handle_artifact_preview(&payload),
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
            "memory:list" | "memory:search" => self.handle_memory_search(payload),
            "memory:save" | "memory:write" => self.handle_memory_save(payload),
            "memory:delete" => self.handle_memory_delete(payload),
            "memory:rollback" => self.handle_memory_rollback(payload),
            "memory:overview" => self.handle_memory_overview(payload),
            "memory:vectorStats" => self.handle_memory_vector_stats(payload),
            "memory:reindex" => self.handle_memory_reindex(payload),
            "memory:consolidate" => self.handle_memory_consolidate(payload),
            "memory:microIndex" => self.handle_memory_micro_index(payload),
            "embed:status" => self.handle_embed_status(),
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
        let health = self.embed_provider.health();
        json!({
            "ok": true,
            "ready": health.is_some(),
            "url": self.embed_url,
            "modelId": health.as_ref().and_then(|h| h.model_id.clone()),
            "dim": health.as_ref().and_then(|h| h.dim),
        })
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

    fn handle_artifact_preview(&self, payload: &Value) -> Value {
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
        let req = ArtifactAccessRequest {
            path,
            project_root,
            thread_id,
            operation: ArtifactOperation::Preview,
        };
        match self.artifact_access.read_artifact(&req) {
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
        json!({
            "ok": true,
            "runtime": "rust-daemon",
            "version": version,
            "backendHash": format!("rust-daemon-{version}"),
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
}
