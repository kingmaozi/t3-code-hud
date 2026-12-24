//! Shared parameter validation and memory RPC operations for CLI and daemon.
use crate::{
    ConsolidateRequest, HealthRequest, MemoryVault, MicroIndexRequest, ReindexRequest, SaveOptions,
};
use serde_json::{Value, json};
use t3_protocol::memory::{
    DefectSeverity, DefectState, DeleteRequest, RollbackRequest, SaveRequest, SearchRequest,
};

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

fn parse_defect_state(raw: &str) -> Option<DefectState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "open" => Some(DefectState::Open),
        "deferred" => Some(DefectState::Deferred),
        "fixed" => Some(DefectState::Fixed),
        "wontfix" => Some(DefectState::Wontfix),
        _ => None,
    }
}

fn parse_defect_severity(raw: &str) -> Option<DefectSeverity> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" => Some(DefectSeverity::Critical),
        "high" => Some(DefectSeverity::High),
        "medium" => Some(DefectSeverity::Medium),
        "low" => Some(DefectSeverity::Low),
        _ => None,
    }
}

/// Lists or updates Vault A defect records for the bound project.
///
/// `action: "list"` (default) returns `{ ok, defects, openCount, blockerCount }`;
/// `includeResolved` defaults to `false`. `action: "mark"` requires `id` and a
/// `defectState` in `open|deferred|fixed|wontfix`, with optional `severity`,
/// `releaseBlocker`, and `evidenceRef`, and returns the updated record.
pub fn rpc_defects(vault: &MemoryVault, params: &Value) -> Value {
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
    let identity = match vault.bind_identity(project_root) {
        Ok(identity) => identity,
        Err(err) => return domain_err(err.to_string()),
    };
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("list");
    match action {
        "list" => {
            let include_resolved = params
                .get("includeResolved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match vault.list_defects_with_identity(&identity, include_resolved) {
                Ok(defects) => {
                    let open_count = defects
                        .iter()
                        .filter(|d| {
                            matches!(d.defect_state, DefectState::Open | DefectState::Deferred)
                        })
                        .count();
                    let blocker_count = defects
                        .iter()
                        .filter(|d| {
                            d.release_blocker
                                && matches!(
                                    d.defect_state,
                                    DefectState::Open | DefectState::Deferred
                                )
                        })
                        .count();
                    match serde_json::to_value(&defects) {
                        Ok(defects_value) => json!({
                            "ok": true,
                            "defects": defects_value,
                            "openCount": open_count,
                            "blockerCount": blocker_count,
                        }),
                        Err(err) => {
                            domain_err(format!("failed to serialize defects response: {err}"))
                        }
                    }
                }
                Err(err) => domain_err(err.to_string()),
            }
        }
        "mark" => {
            let Some(id) = params
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return domain_err("id required for mark action");
            };
            let Some(state_raw) = params
                .get("defectState")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return domain_err("defectState required for mark action");
            };
            let Some(defect_state) = parse_defect_state(state_raw) else {
                return domain_err(format!("invalid defectState: {state_raw}"));
            };
            let severity = match params.get("severity") {
                None | Some(Value::Null) => None,
                Some(Value::String(raw)) if raw.trim().is_empty() => None,
                Some(Value::String(raw)) => match parse_defect_severity(raw) {
                    Some(parsed) => Some(parsed),
                    None => return domain_err(format!("invalid severity: {raw}")),
                },
                Some(_) => return domain_err("severity must be a string"),
            };
            let release_blocker = match params.get("releaseBlocker") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(flag)) => Some(*flag),
                Some(_) => return domain_err("releaseBlocker must be boolean"),
            };
            let evidence_ref = params
                .get("evidenceRef")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match vault.update_defect_state_with_identity(
                &identity,
                id,
                defect_state,
                severity,
                release_blocker,
                evidence_ref,
            ) {
                Ok(record) => match serde_json::to_value(&record) {
                    Ok(record_value) => json!({
                        "ok": true,
                        "defect": record_value,
                        "record": record_value,
                        "item": record_value,
                    }),
                    Err(err) => domain_err(format!("failed to serialize defect response: {err}")),
                },
                Err(err) => domain_err(err.to_string()),
            }
        }
        other => domain_err(format!("unknown defects action: {other}")),
    }
}

/// Scans the bound project's active records for stale code anchors (read-only).
/// Returns `{ ok, totalChecked, driftedCount, items }` with no record bodies.
/// `maxRecords` (or its `limit` alias) defaults to the 200-record scan cap.
pub fn rpc_drift_scan(vault: &MemoryVault, params: &Value) -> Value {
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
    let identity = match vault.bind_identity(project_root) {
        Ok(identity) => identity,
        Err(err) => return domain_err(err.to_string()),
    };
    let max_records = params
        .get("maxRecords")
        .or_else(|| params.get("limit"))
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(200);
    match vault.scan_code_anchor_drifts_with_identity(&identity, max_records) {
        Ok(report) => match serde_json::to_value(&report) {
            Ok(Value::Object(mut map)) => {
                map.entry("ok".to_owned())
                    .or_insert_with(|| Value::Bool(true));
                map.entry("totalChecked".to_owned())
                    .or_insert_with(|| json!(report.total_checked));
                map.entry("driftedCount".to_owned())
                    .or_insert_with(|| json!(report.drifted_count));
                map.entry("items".to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                Value::Object(map)
            }
            Ok(other) => other,
            Err(err) => domain_err(format!("failed to serialize drift scan response: {err}")),
        },
        Err(err) => domain_err(err.to_string()),
    }
}

/// Shared `projectRoot` binding for the thin Pass A governance RPCs below.
/// These exist so the Memory panel can drive deterministic Pass A directly
/// through the daemon (no companion plugin, no thread routing required).
fn bind_pass_a_identity(
    vault: &MemoryVault,
    params: &Value,
) -> Result<t3_core::VerifiedProjectIdentity, Value> {
    if let Some(err) = reject_global_in_params(params) {
        return Err(err);
    }
    let Some(project_root) = params
        .get("projectRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(domain_err("valid absolute projectRoot required"));
    };
    vault
        .bind_identity(project_root)
        .map_err(|err| domain_err(err.to_string()))
}

/// `memory:passA:status` — Dreaming configuration + last war report.
pub fn rpc_pass_a_status(vault: &MemoryVault, params: &Value) -> Value {
    let identity = match bind_pass_a_identity(vault, params) {
        Ok(identity) => identity,
        Err(err) => return err,
    };
    if !vault.vault_dir().join("index.sqlite").is_file() {
        return json!({"ok": true, "available": false});
    }
    match vault.dream_status_with_identity(&identity) {
        Ok(state) => match serde_json::to_value(&state) {
            Ok(state_value) => json!({"ok": true, "available": true, "state": state_value}),
            Err(err) => domain_err(format!("failed to serialize dream state: {err}")),
        },
        Err(err) => domain_err(err.to_string()),
    }
}

/// `memory:passA:toggle` — update auto-dream toggle and/or cooldown.
pub fn rpc_pass_a_toggle(vault: &MemoryVault, params: &Value) -> Value {
    let identity = match bind_pass_a_identity(vault, params) {
        Ok(identity) => identity,
        Err(err) => return err,
    };
    let auto_enabled = match params.get("autoEnabled") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => return domain_err("autoEnabled must be boolean"),
    };
    let cooldown_secs = match params.get("cooldownSecs") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => match n.as_u64() {
            Some(secs) => Some(secs),
            None => return domain_err("cooldownSecs must be a non-negative integer"),
        },
        Some(_) => return domain_err("cooldownSecs must be a non-negative integer"),
    };
    match vault.set_dream_config_with_identity(&identity, auto_enabled, cooldown_secs) {
        Ok(state) => match serde_json::to_value(&state) {
            Ok(state_value) => json!({"ok": true, "state": state_value}),
            Err(err) => domain_err(format!("failed to serialize dream state: {err}")),
        },
        Err(err) => domain_err(err.to_string()),
    }
}

/// `memory:passA:run` — execute one deterministic Pass A run.
pub fn rpc_pass_a_run(vault: &MemoryVault, params: &Value) -> Value {
    let identity = match bind_pass_a_identity(vault, params) {
        Ok(identity) => identity,
        Err(err) => return err,
    };
    let force = match params.get("force") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return domain_err("force must be boolean"),
    };
    let opts = crate::DreamRunOptions {
        force,
        now_ms: None,
        extra_source_hash: None,
    };
    match vault.run_dream_pass_a_with_identity(&identity, opts) {
        Ok(result) => serde_json::to_value(&result).unwrap_or_else(|err| {
            domain_err(format!("failed to serialize dream pass result: {err}"))
        }),
        Err(err) => domain_err(err.to_string()),
    }
}

/// `memory:passA:conflicts` — list queued boss conflicts.
pub fn rpc_pass_a_conflicts(vault: &MemoryVault, params: &Value) -> Value {
    let identity = match bind_pass_a_identity(vault, params) {
        Ok(identity) => identity,
        Err(err) => return err,
    };
    let open_only = params
        .get("openOnly")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    match vault.list_conflicts_with_identity(&identity, open_only) {
        Ok(conflicts) => match serde_json::to_value(&conflicts) {
            Ok(conflicts_value) => json!({"ok": true, "conflicts": conflicts_value}),
            Err(err) => domain_err(format!("failed to serialize conflicts response: {err}")),
        },
        Err(err) => domain_err(err.to_string()),
    }
}

/// `memory:passA:resolve` — boss decision on one queued conflict.
pub fn rpc_pass_a_resolve(vault: &MemoryVault, params: &Value) -> Value {
    let identity = match bind_pass_a_identity(vault, params) {
        Ok(identity) => identity,
        Err(err) => return err,
    };
    let Some(conflict_id) = params
        .get("conflictId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return domain_err("conflictId required");
    };
    let Some(resolution_raw) = params
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return domain_err("resolution required");
    };
    let resolution = match resolution_raw {
        "keep_old" | "resolved_keep_old" => t3_protocol::memory::ConflictStatus::ResolvedKeepOld,
        "accept_new" | "resolved_accept_new" => {
            t3_protocol::memory::ConflictStatus::ResolvedAcceptNew
        }
        "merge" | "resolved_merged" => t3_protocol::memory::ConflictStatus::ResolvedMerged,
        "dismiss" | "dismissed" => t3_protocol::memory::ConflictStatus::Dismissed,
        other => return domain_err(format!("invalid resolution: {other}")),
    };
    let merged_content = params.get("mergedContent").and_then(Value::as_str);
    match vault.resolve_conflict_with_identity(&identity, conflict_id, resolution, merged_content) {
        Ok(conflict) => match serde_json::to_value(&conflict) {
            Ok(conflict_value) => json!({"ok": true, "conflict": conflict_value}),
            Err(err) => domain_err(format!("failed to serialize conflict response: {err}")),
        },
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
