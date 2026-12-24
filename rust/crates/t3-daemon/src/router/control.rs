//! Control-plane, plugin host, task board, artifact access, config, provider resources,
//! quota, guardian, and hot-updater RPC handlers for [`super::HubRouter`].

use super::{HubRouter, err_json, non_empty_str, to_json_or_err, with_ok_true};
use crate::context::{
    HubContextDeps, local_environment_id, resolve_hub_context, resolve_verified_context,
    verified_route,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use t3_control::{
    ArtifactAccessRequest, ArtifactOperation, BoardClearRequest, BoardQuery, BoardUpdateRequest,
    ExternalQuotaRequest, MAX_ASSET_BYTES, ProviderResourcesConfig, ProviderResourcesManager,
    format_hud_config_response, is_plan_conflict, load_journal, read_auto_hot_update_enabled,
    read_installed_version, read_plugin_config, update_hud_config_patch,
    write_auto_hot_update_enabled,
};
use t3_core::{SafePathGuard, normalize_project_root, sha256_hex};
use t3_plugin_host::InstallRequest;
use t3_telemetry::fallback_model_rate_rules;

impl HubRouter {
    pub(super) fn handle_daemon_status(&self) -> Value {
        let Ok(meta) = self.meta.read() else {
            return err_json("INTERNAL_ERROR", "daemon metadata lock poisoned");
        };
        let heavy_rpc_rejected = self.counters.heavy_rpc_rejected.load(Relaxed);
        let uptime_ms = u64::try_from(meta.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        json!({
            "ok": true,
            "running": true,
            "pid": meta.pid,
            "uptimeMs": uptime_ms,
            "version": meta.version,
            "socketPath": meta.socket_path.to_string_lossy(),
            "httpUrl": meta.http_url,
            "eventBusSeq": self.event_bus.latest_id(),
            "heavyRpcRejected": heavy_rpc_rejected,
            "heavy_rpc_rejected": heavy_rpc_rejected,
            "httpSpawnFailures": self.counters.http_spawn_failures.load(Relaxed),
            "autoUpdateRejections": self.counters.auto_update_rejections.load(Relaxed),
            "autoUpdateFailures": self.counters.auto_update_failures.load(Relaxed),
        })
    }

    pub(super) fn handle_get_drawer_script(&self) -> Value {
        let script = crate::assets::embedded_drawer_script();
        json!({
            "ok": true,
            "script": script,
            "code": script,
            "sha256": crate::assets::embedded_drawer_script_sha256(),
            "version": crate::assets::embedded_version(),
        })
    }

    pub(super) fn t3_userdata_dir(&self) -> PathBuf {
        self.task_board
            .config()
            .t3_db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.home_dir.join(".t3").join("userdata"))
    }

    pub(super) fn handle_get_context(&self, payload: &Value) -> Value {
        let userdata = self.t3_userdata_dir();
        let deps = HubContextDeps {
            t3_userdata_dir: &userdata,
            home_dir: &self.home_dir,
            memory_vault: &self.memory_vault,
            memory_enabled: self.plugin_host.is_memory_plugin_enabled(),
        };
        resolve_hub_context(payload, &deps)
    }

    /// Both transports share this guard. Leave unscoped CLI requests unchanged.
    pub(super) fn bind_local_request(
        &self,
        action: &str,
        payload: &mut Value,
    ) -> Result<(), Value> {
        let raw_draft = action == "board:get"
            && payload.get("threadId").and_then(Value::as_str) == Some("__NEW__");
        if raw_draft
            && payload.get("environmentId").and_then(Value::as_str) == Some("")
            && let Some(fields) = payload.as_object_mut()
        {
            fields.remove("environmentId");
        }
        let fallback = payload.get("fallbackCwd").filter(|v| v.is_object());
        let scoped = fallback.is_some()
            || [
                "environmentId",
                "routeHint",
                "route",
                "pathname",
                "threadHint",
            ]
            .iter()
            .any(|key| payload.get(key).is_some());
        if !scoped && payload.get("threadId").is_none() {
            return Ok(());
        }
        let userdata = self.t3_userdata_dir();
        let local = local_environment_id(&userdata);
        let route = verified_route(payload, local.as_deref())?;
        let Some(thread_id) = route.thread_id.as_deref() else {
            return Err(err_json("INVALID_ROUTE", "Missing thread identity"));
        };
        if let Some(fallback) = fallback
            && let Some(id) = verified_route(fallback, local.as_deref())?.thread_id
            && id != thread_id
        {
            return Err(err_json("INVALID_ROUTE", "Conflicting thread identity"));
        }
        if thread_id == "__NEW__" && action != "board:get" {
            return Err(err_json("INVALID_ROUTE", "A draft has no active thread"));
        }
        payload["threadId"] = json!(thread_id);
        if action == "board:get" {
            payload["strictThreadMatch"] = json!(true);
        }
        // A draft opened directly by the drawer has no project ID to look up.
        // Explicit routes still go through the projection and mismatch checks below.
        if raw_draft
            && [
                "routeHint",
                "route",
                "pathname",
                "threadHint",
                "fallbackCwd",
            ]
            .iter()
            .all(|key| payload.get(key).is_none())
        {
            let root = non_empty_str(payload, "projectRoot")
                .filter(|raw| !raw.chars().any(char::is_control))
                .and_then(|raw| SafePathGuard::open_existing_dir_no_follow(Path::new(raw)).ok())
                .filter(|guard| {
                    guard.anchor().parent().is_some()
                        && guard.anchor() != normalize_project_root(&self.home_dir)
                });
            let Some(root) = root else {
                return Err(err_json(
                    "INVALID_PARAMS",
                    "A draft requires a safe project directory",
                ));
            };
            payload["projectRoot"] = json!(root.anchor());
            return Ok(());
        }
        let memory = action.starts_with("memory:")
            || action == "embed:status"
            || action.starts_with("codegraph:");
        if memory || scoped && (action == "board:get" || action.starts_with("git:")) {
            let context = resolve_verified_context(
                payload,
                &HubContextDeps {
                    t3_userdata_dir: &userdata,
                    home_dir: &self.home_dir,
                    memory_vault: &self.memory_vault,
                    memory_enabled: false,
                },
                route,
                local,
            );
            let Some(root) = non_empty_str(&context, "projectRoot") else {
                return Err(context);
            };
            for key in ["projectRoot", "repoPath", "cwd"] {
                if let Some(requested) = non_empty_str(payload, key)
                    && normalize_project_root(Path::new(requested)) != Path::new(root)
                {
                    return Err(err_json(
                        "PROJECT_MISMATCH",
                        "Project does not match the active thread",
                    ));
                }
            }
            // The renderer sends only threadHint and baseRef for a branch comparison.
            if action.starts_with("git:") && non_empty_str(payload, "repoPath").is_none() {
                payload["repoPath"] = json!(root);
            }
        }
        Ok(())
    }

    fn provider_resources_manager(&self) -> ProviderResourcesManager {
        let mut config = ProviderResourcesConfig::new(
            &self.home_dir,
            Some(self.hub_dir.clone()),
            Some(self.t3_userdata_dir()),
        );
        config.xdg_config_home = crate::daemon::xdg_home("XDG_CONFIG_HOME");
        config.xdg_data_home = crate::daemon::xdg_home("XDG_DATA_HOME");
        ProviderResourcesManager::new(config)
    }

    pub(super) fn handle_provider_resources_list(&self) -> Value {
        self.provider_resources_manager().list_provider_resources()
    }

    pub(super) fn handle_provider_resources_toggle(&self, payload: &Value) -> Value {
        self.provider_resources_manager()
            .toggle_provider_resource(payload)
    }

    pub(super) fn handle_config_get(&self) -> Value {
        let map = match read_plugin_config(&self.plugin_dir) {
            Ok(m) => m,
            Err(err) => return err_json("CONFIG_ERROR", err.to_string()),
        };
        self.config_response(&map)
    }

    fn config_response(&self, config: &serde_json::Map<String, Value>) -> Value {
        let mut resp = format_hud_config_response(config);
        resp["t3EnvironmentId"] =
            json!(local_environment_id(&self.t3_userdata_dir()).unwrap_or_default());
        if let Some(obj) = resp.as_object_mut()
            && let Ok(rules) = serde_json::to_value(fallback_model_rate_rules())
        {
            obj.insert("fallbackModelRateRules".to_owned(), rules);
        }
        resp
    }

    pub(super) fn handle_config_set(&self, payload: &Value, trusted_local_admin: bool) -> Value {
        let Some(patch) = payload.as_object() else {
            return err_json("INVALID_PARAMS", "config:set payload must be a JSON object");
        };
        // Match t3-control's updater_r2::CONFIG_FIELDS before any config or profile write.
        const TRUST_FIELDS: [&str; 5] = [
            "allowUnsignedGithub",
            "updateFeedUrl",
            "updateChannel",
            "updatePublicKey",
            "updateAllowedHosts",
        ];
        if !trusted_local_admin
            && TRUST_FIELDS.iter().any(|&key| {
                patch.contains_key(key) || payload.get("patch").and_then(|p| p.get(key)).is_some()
            })
        {
            return err_json(
                "ADMIN_REQUIRED",
                "Only a trusted local administrator can change update sources or signing keys.",
            );
        }
        // Let the guard own both opt-out keys and its rollback-capable profile write.
        let mut fields = patch.clone();
        let disable = patch
            .get("disableOfficialTelemetry")
            .and_then(Value::as_bool);
        if disable.is_some() {
            fields.remove("disableOfficialTelemetry");
        }
        let updated = match update_hud_config_patch(&self.plugin_dir, &fields) {
            Ok(m) => m,
            Err(err) => return err_json("CONFIG_ERROR", err.to_string()),
        };
        if let Some(disable) = disable {
            if let Err(err) = self.telemetry_guard.update(disable, self.watch_pid) {
                return err_json("TELEMETRY_GUARD_ERROR", err.to_string());
            }
            return self.handle_config_get();
        }
        self.config_response(&updated)
    }

    pub(super) fn handle_plugins_list(&self) -> Value {
        match self.plugin_host.list() {
            Ok(list) => to_json_or_err(list),
            Err(err) => to_json_or_err(err),
        }
    }

    pub(super) fn handle_plugins_install(
        &self,
        payload: &Value,
        trusted_local_admin: bool,
    ) -> Value {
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

    pub(super) fn handle_plugins_set_enabled(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_plugins_uninstall(&self, payload: &Value) -> Value {
        let Some(id) = non_empty_str(payload, "id") else {
            return err_json("INVALID_PLUGIN_ID", "missing plugin id");
        };
        match self.plugin_host.uninstall(id) {
            Ok(res) => to_json_or_err(res),
            Err(err) => to_json_or_err(err),
        }
    }

    pub(super) fn handle_plugins_open_dir(&self) -> Value {
        match self.plugin_host.open_dir() {
            Ok(res) => to_json_or_err(res),
            Err(err) => to_json_or_err(err),
        }
    }

    pub(super) fn handle_plugins_get_ui_bundle(&self, payload: &Value) -> Value {
        let id = non_empty_str(payload, "id");
        match self.plugin_host.get_ui_bundle(id) {
            Ok(bundle) => to_json_or_err(bundle),
            Err(err) => to_json_or_err(err),
        }
    }

    pub(super) fn handle_board_get(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_board_update(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_board_clear(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_artifact_preview(&self, payload: &Value) -> Value {
        let mut req = Self::extract_artifact_request(payload, ArtifactOperation::Preview);
        req.operation = ArtifactOperation::Preview;
        match self.artifact_access.read_artifact(&req) {
            Ok(resp) => with_ok_true(resp),
            Err(err) => err_json("ARTIFACT_ACCESS_DENIED", err.to_string()),
        }
    }

    pub(super) fn handle_board_open_artifact(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_artifact_open_default(&self, payload: &Value) -> Value {
        let mut req = Self::extract_artifact_request(payload, ArtifactOperation::OpenDefault);
        req.operation = ArtifactOperation::OpenDefault;
        match self.artifact_access.open_default(&req) {
            Ok(resp) => with_ok_true(resp),
            Err(err) => err_json("ARTIFACT_ACCESS_DENIED", err.to_string()),
        }
    }

    pub(super) fn handle_artifact_list_apps(&self, payload: &Value) -> Value {
        let mut req = Self::extract_artifact_request(payload, ArtifactOperation::ListApps);
        req.operation = ArtifactOperation::ListApps;
        match self.artifact_access.list_apps(&req) {
            Ok(resp) => with_ok_true(resp),
            Err(err) => err_json("ARTIFACT_ACCESS_DENIED", err.to_string()),
        }
    }

    pub(super) fn handle_artifact_open_with(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_quota_external(
        &self,
        payload: &Value,
        deadline: Option<std::time::Instant>,
    ) -> Value {
        let mut req: ExternalQuotaRequest = match serde_json::from_value(payload.clone()) {
            Ok(r) => r,
            Err(err) => {
                return err_json(
                    "INVALID_PARAMS",
                    format!("invalid quota:external params: {err}"),
                );
            }
        };
        if let Some(end) = deadline {
            let ms = u64::try_from(
                end.saturating_duration_since(std::time::Instant::now())
                    .as_millis(),
            )
            .unwrap_or(u64::MAX);
            req.timeout_ms = Some(req.timeout_ms.unwrap_or(ms).min(ms));
        }
        if req.timeout_ms == Some(0) {
            return super::deadline_error();
        }
        let bus = std::sync::Arc::clone(&self.event_bus);
        let result = self.quota_aggregator.read_with_refresh(
            &req,
            std::sync::Arc::new(move || {
                bus.publish("quota:updated", json!({}));
            }),
        );
        if !result.ok {
            return super::deadline_error();
        }
        to_json_or_err(result)
    }

    pub(super) fn handle_official_telemetry_update(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_guardian_set(&self, payload: &Value) -> Value {
        let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) else {
            return err_json("INVALID_PARAMS", "enabled must be boolean");
        };
        match self.guardian.set_enabled(enabled) {
            Ok(status) => to_json_or_err(status),
            Err(err) => err_json("GUARDIAN_ERROR", err.to_string()),
        }
    }

    pub(super) fn handle_update_apply(&self, payload: &Value) -> Value {
        let Some(expected_version) = non_empty_str(payload, "expectedVersion") else {
            return err_json("INVALID_PARAMS", "expectedVersion is required");
        };
        let auto = payload
            .get("auto")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Signed feeds select hot vs offline staging under the updater lock.
        // Keep the legacy preflight for GitHub and interrupted manual recovery.
        let custom = t3_control::custom_feed_configured(&self.plugin_dir);
        let recovering = !auto
            && SafePathGuard::open_existing_dir_no_follow(&self.plugin_dir.join("run"))
                .is_ok_and(|guard| matches!(load_journal(&guard), Ok(Some(_))));
        if !recovering && matches!(custom, Ok(false)) && self.updater_runtime.ready().is_err() {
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

    pub(super) fn handle_update_config_get(&self) -> Value {
        let auto_hot_update = read_auto_hot_update_enabled(&self.plugin_dir);
        let current_version = read_installed_version(&self.plugin_dir);
        json!({
            "ok": true,
            "autoHotUpdate": auto_hot_update,
            "currentVersion": current_version,
        })
    }

    pub(super) fn handle_update_config_set(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_update_runtime(&self) -> Value {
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
