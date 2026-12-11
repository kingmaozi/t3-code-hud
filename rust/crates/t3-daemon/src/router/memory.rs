//! Memory Vault and Embedding RPC handlers for [`super::HubRouter`].

use super::{HubRouter, domain_err, err_json, non_empty_str, to_json_or_err};
use serde_json::{Value, json};
use std::path::Path;
use t3_mcp::{
    MemoryAccessConfig, MemoryAccessManager, get_memory_connections, get_t3_runtime_hints,
    set_t3_runtime_hints,
};
use t3_memory::{
    ConsolidateRequest, HealthRequest, MicroIndexRequest, PinToAgentsMdRequest, PromoteRequest,
    ReindexRequest, SaveOptions, build_embed_status, run_embed_switch, run_embed_test,
    run_embed_trim,
};
use t3_protocol::memory::{DeleteRequest, RollbackRequest, SaveRequest, SearchRequest};

impl HubRouter {
    fn memory_access_manager(&self) -> MemoryAccessManager {
        MemoryAccessManager::new(MemoryAccessConfig::new(
            &self.home_dir,
            Some(self.hub_dir.clone()),
            Some(self.t3_userdata_dir()),
        ))
    }

    pub(super) fn handle_memory_agent_access_get(&self) -> Value {
        self.memory_access_manager().get_agent_access()
    }

    pub(super) fn handle_memory_agent_access_set(&self, payload: &Value) -> Value {
        let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) else {
            return err_json("INVALID_PARAMS", "enabled must be boolean");
        };
        self.memory_access_manager().set_agent_access(enabled)
    }

    pub(super) fn handle_memory_setup(&self) -> Value {
        self.memory_access_manager().setup()
    }

    pub(super) fn handle_memory_connections(&self, payload: &Value) -> Value {
        let project_root = non_empty_str(payload, "projectRoot").map(Path::new);
        get_memory_connections(&self.home_dir, project_root)
    }

    pub(super) fn handle_memory_runtime_hints_get(&self) -> Value {
        get_t3_runtime_hints(&self.hub_dir)
    }

    pub(super) fn handle_memory_runtime_hints_set(&self, payload: &Value) -> Value {
        set_t3_runtime_hints(&self.hub_dir, payload)
    }

    pub(super) fn handle_memory_status(&self) -> Value {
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

    pub(super) fn handle_embed_status(&self) -> Value {
        build_embed_status(self.embed_provider.as_ref(), &self.hub_dir, &self.embed_url)
    }

    pub(super) fn handle_embed_test(&self) -> Value {
        run_embed_test(self.embed_provider.as_ref(), &self.hub_dir)
    }

    pub(super) fn handle_embed_trim(&self) -> Value {
        run_embed_trim(self.embed_provider.as_ref())
    }

    pub(super) fn handle_embed_switch(&self, payload: &Value) -> Value {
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

    pub(super) fn handle_memory_worktree_info(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_promote(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_open_folder(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_pin_to_agents_md(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_health(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_search(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_save(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_delete(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_rollback(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_overview(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_vector_stats(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_reindex(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_consolidate(&self, params: &Value) -> Value {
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

    pub(super) fn handle_memory_micro_index(&self, params: &Value) -> Value {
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
