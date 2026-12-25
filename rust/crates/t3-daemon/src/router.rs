//! Unified domain RPC router (`HubRouter`) dispatching all active T3 Hub domains
//! (`memory`, `embed`, `telemetry`, `git`, `hubPlugins`, `board`, `artifact`, `quota`,
//! `settings:officialTelemetry`, `guardian`, `hub:update`, `daemon`) and explicitly
//! rejecting retired legacy management modules.

mod codegraph;
mod companion;
mod control;
mod git_telemetry;
mod memory;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_phase2;
mod traits;

pub use traits::{
    DaemonRuntimeMeta, FolderOpener, GuardianDispatch, HubRouterServices, MockFolderOpener,
    QuotaDispatch, SystemFolderOpener, TelemetryGuardDispatch, UpdaterDispatch,
};

use crate::event_bus::EventBus;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use t3_control::{ArtifactAccessService, TaskBoard, UpdaterRuntime};
use t3_memory::{EmbedProvider, MemoryVault};
use t3_plugin_host::{PluginHost, StateStatus};
use t3_telemetry::{
    SharedTelemetryAggregator, build_remote_commit_detail, build_remote_git_graph,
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

pub const MAX_HEAVY_RPC_WORKERS: usize = 6;

struct HeavyPermit<'a>(&'a AtomicUsize);
impl Drop for HeavyPermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn is_heavy(action: &str) -> bool {
    matches!(
        action,
        "git:graph"
            | "git:commitDetail"
            | "git:branchDiffDetail"
            | "quota:external"
            | "hub:update:check"
            | "hub:update:apply"
            | "companion:advisor:run"
            | "companion:analyze"
            | "companion:rewrite"
            | "companion:probe"
            | "companion:tab:predict"
            | "companion:wiki:compile"
            | "companion:dream:passBPreview"
            | "memory:reindex"
    )
}

pub(crate) fn rpc_deadline(action: &str) -> Instant {
    Instant::now()
        + Duration::from_secs(match action {
            "companion:advisor:run" => 1920,
            "companion:dream:passBPreview" => 300,
            "companion:analyze" | "companion:rewrite" | "companion:probe" => 185,
            "companion:wiki:compile" => 65,
            "companion:tab:predict" => 45,
            "quota:external" => 10,
            _ if action.starts_with("git:") => 12,
            _ => 30,
        })
}

fn deadline_error() -> Value {
    err_json("DEADLINE_EXCEEDED", "RPC deadline exceeded")
}

#[derive(Default)]
pub(crate) struct DaemonCounters {
    heavy_rpc_rejected: AtomicU64,
    pub(crate) http_spawn_failures: AtomicU64,
    pub(crate) auto_update_rejections: AtomicU64,
    pub(crate) auto_update_failures: AtomicU64,
}

/// Thread-safe unified RPC router shared by the HTTP and Unix domain socket servers.
pub struct HubRouter {
    pub(crate) companion: Arc<crate::companion_supervisor::Supervisor>,
    pub(crate) counters: DaemonCounters,
    pub(crate) event_bus: Arc<EventBus>,
    heavy_active: AtomicUsize,
    memory_vault: Arc<MemoryVault>,
    embed_provider: Arc<dyn EmbedProvider>,
    embed_url: String,
    telemetry: Arc<SharedTelemetryAggregator>,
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
        let run = services.plugin_dir.join("run");
        Self::new_in_run_dir(services, run)
    }

    pub(crate) fn new_in_run_dir(services: HubRouterServices, run: PathBuf) -> Self {
        Self {
            companion: Arc::new(crate::companion_supervisor::Supervisor::new(
                run,
                services.hub_dir.clone(),
            )),
            counters: DaemonCounters::default(),
            event_bus: Arc::default(),
            heavy_active: AtomicUsize::new(0),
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
        self.dispatch_with_deadline(action, payload, trusted_local_admin, None)
    }

    fn try_heavy_permit(&self) -> Option<HeavyPermit<'_>> {
        self.heavy_active
            .try_update(Ordering::Acquire, Ordering::Relaxed, |n| {
                (n < MAX_HEAVY_RPC_WORKERS).then_some(n + 1)
            })
            .ok()
            .map(|_| HeavyPermit(&self.heavy_active))
    }

    /// Apply admission control before project binding or any provider I/O.
    #[must_use]
    pub fn dispatch_with_deadline(
        &self,
        action: &str,
        payload: Value,
        trusted_local_admin: bool,
        deadline: Option<Instant>,
    ) -> Value {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return deadline_error();
        }
        let _permit = if is_heavy(action) {
            let Some(permit) = self.try_heavy_permit() else {
                self.counters
                    .heavy_rpc_rejected
                    .fetch_add(1, Ordering::Relaxed);
                return err_json("BUSY", "heavy RPC pool busy");
            };
            Some(permit)
        } else {
            None
        };
        let response = self.route(action, payload, trusted_local_admin, deadline);
        if matches!(action, "config:set" | "hud:config:set" | "hub:config:set")
            && response["ok"] == true
        {
            self.event_bus
                .publish("config:updated", json!({"action": action}));
        }
        response
    }

    fn route(
        &self,
        action: &str,
        payload: Value,
        trusted_local_admin: bool,
        deadline: Option<Instant>,
    ) -> Value {
        let mut payload = sanitize_payload(payload);

        if action.starts_with("companion:") {
            return self.dispatch_companion(action, payload, deadline);
        }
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

        if (action.starts_with("memory:")
            || action.starts_with("board:")
            || action.starts_with("artifact:")
            || matches!(
                action,
                "embed:status"
                    | "embed:switch"
                    | "telemetry:thread"
                    | "telemetry:projects"
                    | "git:graph"
                    | "git:commitDetail"
                    | "git:branchDiffDetail"
            ))
            && let Err(mut err) = self.bind_local_request(
                // A switch may reindex project memory. Apply the same project and
                // remote-thread checks used by embed:status before any mutation.
                if action == "embed:switch" {
                    "embed:status"
                } else {
                    action
                },
                &mut payload,
            )
        {
            if err["isRemote"] == true
                && (action.starts_with("git:") || action == "telemetry:thread")
            {
                err["remoteOnly"] = json!(true);
            }
            // Bound-remote writes surface the canonical REMOTE_READONLY code
            // (drift scan always; defects only for the `mark` write —
            // remote `list` stays a plain read).
            let defects_mark = payload["action"]
                .as_str()
                .is_some_and(|a| a.trim().eq_ignore_ascii_case("mark"));
            let candidate_write = payload["action"].as_str().is_some_and(|a| {
                matches!(
                    a.trim().to_ascii_lowercase().as_str(),
                    "approve" | "reject" | "audit"
                )
            });
            if err["isRemote"] == true
                && (action == "memory:driftScan"
                    || (action == "memory:defects" && defects_mark)
                    || ((action == "memory:candidateReview"
                        || action == "memory:candidate_review")
                        && candidate_write)
                    || matches!(
                        action,
                        "memory:passA:toggle" | "memory:passA:run" | "memory:passA:resolve"
                    ))
            {
                err["code"] = json!("REMOTE_READONLY");
            }
            return err;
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
            "config:get" | "hud:config:get" | "hub:config:get" => self.handle_config_get(),
            "config:set" | "hud:config:set" | "hub:config:set" => {
                self.handle_config_set(&payload, trusted_local_admin)
            }

            // Telemetry & Git
            "hud:modelRates" => to_json_or_err(hud_model_rates_response()),
            "telemetry:projects" => self.handle_telemetry_projects(),
            "telemetry:thread" => self.handle_telemetry_thread(&payload),
            "git:graph" => self.handle_git_graph(&payload, deadline),
            "git:branchDiffDetail" => self.handle_git_branch_diff_detail(&payload),
            "git:commitDetail" => self.handle_git_commit_detail(&payload),
            "git:remoteGraph" => build_remote_git_graph(&payload),
            "git:remoteCommitDetail" => build_remote_commit_detail(&payload),

            // CodeGraph (health is zero-write read-only; refresh syncs locally)
            "codegraph:health" => self.handle_codegraph_health(&payload),
            "codegraph:refresh" => self.handle_codegraph_refresh(&payload),

            // Plugin Host
            "hubPlugins:list" => self.handle_plugins_list(),
            "hubPlugins:install" => self.handle_plugins_install(&payload, trusted_local_admin),
            "hubPlugins:setEnabled" | "hubPlugins:uninstall" => {
                let result = if action == "hubPlugins:setEnabled" {
                    self.handle_plugins_set_enabled(&payload)
                } else {
                    self.handle_plugins_uninstall(&payload)
                };
                if stops_companion(action, &payload, &result) {
                    self.companion.stop_active();
                }
                result
            }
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
            "quota:external" => self.handle_quota_external(&payload, deadline),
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
            "memory:readonly_search" => self.handle_memory_readonly_search(payload),
            "memory:list" | "memory:search" => self.handle_memory_search(payload),
            "memory:save" | "memory:write" => self.handle_memory_save(payload),
            "memory:delete" => self.handle_memory_delete(payload),
            "memory:rollback" => self.handle_memory_rollback(payload),
            "memory:overview" => self.handle_memory_overview(payload),
            "memory:vectorStats" => self.handle_memory_vector_stats(payload),
            "memory:reindex" => self.handle_memory_reindex(payload),
            "memory:consolidate" => self.handle_memory_consolidate(payload),
            "memory:exportSpec" | "memory:export_spec" => self.handle_memory_export_spec(payload),
            "memory:candidateReview" | "memory:candidate_review" => {
                self.handle_memory_candidate_review(payload)
            }
            "memory:defects" => self.handle_memory_defects(payload),
            "memory:driftScan" => self.handle_memory_drift_scan(payload),
            "memory:passA:status" => self.handle_memory_pass_a_status(payload),
            "memory:passA:toggle" => self.handle_memory_pass_a_toggle(payload),
            "memory:passA:run" => self.handle_memory_pass_a_run(payload),
            "memory:passA:conflicts" => self.handle_memory_pass_a_conflicts(payload),
            "memory:passA:resolve" => self.handle_memory_pass_a_resolve(payload),
            "memory:microIndex" => self.handle_memory_micro_index(payload),
            "memory:worktreeInfo" => self.handle_memory_worktree_info(payload),
            "memory:promote" => self.handle_memory_promote(payload),
            "memory:openFolder" | "memory:ensureLink" => {
                self.handle_memory_open_folder(payload, action == "memory:openFolder")
            }
            "memory:pinToAgentsMd" => self.handle_memory_pin_to_agents_md(payload),
            "embed:status" => self.handle_embed_status(payload),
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

fn stops_companion(action: &str, payload: &Value, result: &Value) -> bool {
    result["ok"] == true
        && (action == "hubPlugins:uninstall" || payload["enabled"] == false)
        && result["id"] == "t3-hub-companion"
}
#[test]
fn memory_changes_do_not_stop_companion() {
    for action in ["hubPlugins:setEnabled", "hubPlugins:uninstall"] {
        let p = json!({"enabled":false});
        assert!(!stops_companion(
            action,
            &p,
            &json!({"ok":true,"id":"t3-hub-memory"})
        ));
        assert!(stops_companion(
            action,
            &p,
            &json!({"ok":true,"id":"t3-hub-companion"})
        ));
        assert!(!stops_companion(
            action,
            &p,
            &json!({"ok":false,"id":"t3-hub-companion"})
        ));
    }
}
