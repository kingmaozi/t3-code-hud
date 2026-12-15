//! Shared parameter validation and memory RPC operations for CLI and daemon.
use crate::{
    ConsolidateRequest, HealthRequest, MemoryVault, MicroIndexRequest, ReindexRequest, SaveOptions,
};
use serde_json::{Value, json};
use t3_protocol::memory::{DeleteRequest, RollbackRequest, SaveRequest, SearchRequest};

fn domain_err(msg: impl Into<String>) -> Value {
    json!({ "ok": false, "error": msg.into() })
}

pub fn reject_global_or_unknown_scope(
    params: &Value,
    allow_filter_in_scope: bool,
) -> Option<Value> {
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

pub fn reject_global_in_params(params: &Value) -> Option<Value> {
    reject_global_or_unknown_scope(params, true)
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

pub fn rpc_list_memories(
    vault: &MemoryVault,
    params: &Value,
    method: &str,
    strictly_readonly: bool,
) -> Value {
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
                "error": format!("invalid {method} params: {err}"),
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
    let result = if strictly_readonly {
        vault
            .bind_identity(req.project_root.as_deref().unwrap_or_default())
            .and_then(|identity| vault.search_detailed_readonly_with_identity(&identity, &req))
    } else {
        vault.search_detailed(&req)
    };
    match result {
        Ok(detailed) => match serde_json::to_value(detailed) {
            Ok(Value::Object(mut map)) => {
                // Ensure `items` is always an array (matching JS `listMemories` contract).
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

pub fn rpc_save_memory(vault: &MemoryVault, params: &Value, method: &str) -> Value {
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
        Err(err) => return domain_err(format!("invalid {method} params: {err}")),
    };
    match vault.save_detailed(&req, SaveOptions { auto_evolve }) {
        Ok(resp) => serde_json::to_value(resp)
            .unwrap_or_else(|e| domain_err(format!("failed to serialize save response: {e}"))),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_rollback_memory(vault: &MemoryVault, params: &Value, method: &str) -> Value {
    if let Some(err) = reject_global_in_params(params) {
        return err;
    }
    let cleaned = sanitize_optional_strings(params, &["projectRoot", "projectSlug", "revisionId"]);
    let req: RollbackRequest = match serde_json::from_value(cleaned) {
        Ok(r) => r,
        Err(err) => return domain_err(format!("invalid {method} params: {err}")),
    };
    match vault.rollback(&req) {
        Ok(resp) => serde_json::to_value(resp)
            .unwrap_or_else(|e| domain_err(format!("failed to serialize rollback response: {e}"))),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_delete_memory(vault: &MemoryVault, params: &Value, method: &str) -> Value {
    if let Some(err) = reject_global_in_params(params) {
        return err;
    }
    let cleaned = sanitize_optional_strings(params, &["projectRoot", "projectSlug"]);
    let req: DeleteRequest = match serde_json::from_value(cleaned) {
        Ok(r) => r,
        Err(err) => return domain_err(format!("invalid {method} params: {err}")),
    };
    match vault.delete(&req) {
        Ok(resp) => serde_json::to_value(resp)
            .unwrap_or_else(|e| domain_err(format!("failed to serialize delete response: {e}"))),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_consolidate_memories(vault: &MemoryVault, params: &Value, method: &str) -> Value {
    if let Some(err) = reject_global_in_params(params) {
        return err;
    }
    let cleaned = sanitize_optional_strings(
        params,
        &["projectRoot", "projectSlug", "scope", "scopeFilter"],
    );
    let req: ConsolidateRequest = match serde_json::from_value(cleaned) {
        Ok(r) => r,
        Err(err) => return domain_err(format!("invalid {method} params: {err}")),
    };
    if let Err(err) = req.effective_scope_filter() {
        return domain_err(err);
    }
    match vault
        .bind_identity(req.project_root.as_deref().unwrap_or_default())
        .and_then(|identity| vault.consolidate_with_identity(&identity, &req))
    {
        Ok(resp) => serde_json::to_value(resp).unwrap_or_else(|e| {
            domain_err(format!("failed to serialize consolidate response: {e}"))
        }),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_get_overview(vault: &MemoryVault, params: &Value) -> Value {
    if let Some(err) = reject_global_in_params(params) {
        return err;
    }
    let Some(project_root) = params
        .get("projectRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return domain_err("valid absolute projectRoot required");
    };
    let project_slug = params
        .get("projectSlug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match vault.overview(project_root, project_slug) {
        Ok(resp) => serde_json::to_value(resp)
            .unwrap_or_else(|e| domain_err(format!("failed to serialize overview response: {e}"))),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_get_memory_health(vault: &MemoryVault, params: &Value, method: &str) -> Value {
    if let Some(err) = reject_global_in_params(params) {
        return err;
    }
    let cleaned = sanitize_optional_strings(params, &["projectRoot", "projectSlug"]);
    let req: HealthRequest = match serde_json::from_value(cleaned) {
        Ok(r) => r,
        Err(err) => return domain_err(format!("invalid {method} params: {err}")),
    };
    match vault.health(&req) {
        Ok(resp) => serde_json::to_value(resp)
            .unwrap_or_else(|e| domain_err(format!("failed to serialize health response: {e}"))),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_get_vector_stats(vault: &MemoryVault, params: &Value) -> Value {
    if let Some(err) = reject_global_in_params(params) {
        return err;
    }
    let Some(project_root) = params
        .get("projectRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return domain_err("valid absolute projectRoot required");
    };
    let project_slug = params
        .get("projectSlug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match vault.vector_stats(project_root, project_slug) {
        Ok(resp) => serde_json::to_value(resp).unwrap_or_else(|e| {
            domain_err(format!("failed to serialize vector stats response: {e}"))
        }),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_reindex_vectors(vault: &MemoryVault, params: &Value, method: &str) -> Value {
    if let Some(err) = reject_global_in_params(params) {
        return err;
    }
    let cleaned =
        sanitize_optional_strings(params, &["projectRoot", "projectSlug", "targetModelId"]);
    let req: ReindexRequest = match serde_json::from_value(cleaned) {
        Ok(r) => r,
        Err(err) => return domain_err(format!("invalid {method} params: {err}")),
    };
    match vault.reindex_vectors(&req) {
        Ok(resp) => serde_json::to_value(resp)
            .unwrap_or_else(|e| domain_err(format!("failed to serialize reindex response: {e}"))),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_sync_from_markdown(vault: &MemoryVault, params: &Value) -> Value {
    if let Some(err) = reject_global_in_params(params) {
        return err;
    }
    let Some(project_root) = params
        .get("projectRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return domain_err("valid absolute projectRoot required");
    };
    let project_slug = params
        .get("projectSlug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match vault.sync_from_markdown_if_changed(project_root, project_slug) {
        Ok(resp) => serde_json::to_value(resp)
            .unwrap_or_else(|e| domain_err(format!("failed to serialize sync response: {e}"))),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_build_micro_index(vault: &MemoryVault, params: &Value, method: &str) -> Value {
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
        Err(err) => return domain_err(format!("invalid {method} params: {err}")),
    };
    match vault.build_micro_index(&req) {
        Ok(resp) => serde_json::to_value(resp).unwrap_or_else(|e| {
            domain_err(format!("failed to serialize micro-index response: {e}"))
        }),
        Err(err) => domain_err(err.to_string()),
    }
}

pub fn rpc_export_spec(vault: &MemoryVault, params: &Value) -> Value {
    match serde_json::from_value(params.clone()) {
        Ok(req) => vault
            .export_spec(&req)
            .unwrap_or_else(|e| domain_err(e.to_string())),
        Err(e) => domain_err(e.to_string()),
    }
}
pub fn rpc_candidate_review(vault: &MemoryVault, params: &Value) -> Value {
    match serde_json::from_value(params.clone()) {
        Ok(req) => vault
            .candidate_review(&req)
            .unwrap_or_else(|e| domain_err(e.to_string())),
        Err(e) => domain_err(e.to_string()),
    }
}
