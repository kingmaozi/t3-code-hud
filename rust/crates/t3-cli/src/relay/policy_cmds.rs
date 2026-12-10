//! CLI command handlers for policy, ledger, WIP, reconcile, and status (`t3-hub relay`).

use super::policy::{
    VALID_MODES, VALID_QUOTA_MODES, apply_expired_write_deadlines, check_repo_policy,
    compute_wip_metrics, get_effective_concurrency, is_write_lane, load_ledger, load_policy,
    lookup_repo_entry, save_ledger, sync_ledger_freeze_summary, validate_policy,
};
use super::transport::probe_dot_health;
use super::util::{
    format_iso_utc, is_valid_repo, now_millis, parse_iso_utc, resolve_dot_cli, resolve_ledger_path,
    resolve_lock_path, resolve_policy_path, with_state_lock, write_json_atomic,
};
use super::{EXIT_CHANNEL_UNAVAILABLE, EXIT_ERROR, EXIT_OK, ParsedFlags, RelayError};
use serde_json::{Map, Value, json};

pub fn cmd_mode(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let next_mode = parsed.positional.get(1).map(String::as_str);
    let next_quota = parsed.require_string("quota-mode", false)?;
    if let Some(m) = next_mode
        && !VALID_MODES.contains(&m)
    {
        return Err(RelayError::new(
            "INVALID_MODE",
            format!("Mode must be one of: {}", VALID_MODES.join(", ")),
            EXIT_ERROR,
        ));
    }
    if let Some(ref q) = next_quota
        && !VALID_QUOTA_MODES.contains(&q.as_str())
    {
        return Err(RelayError::new(
            "INVALID_QUOTA_MODE",
            format!("quotaMode must be one of: {}", VALID_QUOTA_MODES.join(", ")),
            EXIT_ERROR,
        ));
    }
    let policy_path = resolve_policy_path();
    let lock_path = resolve_lock_path();
    let result = with_state_lock(&lock_path, || {
        let mut policy = load_policy(&policy_path)?;
        let mut dirty = false;
        if let Some(m) = next_mode
            && let Some(obj) = policy.as_object_mut()
        {
            obj.insert("mode".to_owned(), json!(m));
            dirty = true;
        }
        if let Some(ref q) = next_quota
            && let Some(obj) = policy.as_object_mut()
        {
            obj.insert("quotaMode".to_owned(), json!(q));
            dirty = true;
        }
        if dirty {
            let label = policy_path.to_string_lossy();
            validate_policy(&policy, &label)?;
            write_json_atomic(&policy_path, &policy, 0o644)?;
        }
        Ok(json!({
            "ok": true,
            "mode": policy.get("mode").cloned().unwrap_or(Value::Null),
            "quotaMode": policy.get("quotaMode").cloned().unwrap_or(Value::Null),
            "effectiveConcurrency": get_effective_concurrency(&policy),
            "emergencyStop": policy.get("emergencyStop").and_then(Value::as_bool).unwrap_or(false),
            "policyPath": policy_path.to_string_lossy(),
        }))
    })?;
    Ok((result, EXIT_OK))
}

pub fn cmd_stop(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let policy_path = resolve_policy_path();
    let lock_path = resolve_lock_path();
    let reason = parsed
        .get_str("reason")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Manual emergency stop")
        .to_owned();
    let result = with_state_lock(&lock_path, || {
        let mut policy = load_policy(&policy_path)?;
        if let Some(obj) = policy.as_object_mut() {
            obj.insert("emergencyStop".to_owned(), json!(true));
            obj.insert("emergencyStopReason".to_owned(), json!(reason));
            obj.insert(
                "emergencyStoppedAt".to_owned(),
                json!(format_iso_utc(now_millis())),
            );
        }
        let label = policy_path.to_string_lossy();
        validate_policy(&policy, &label)?;
        write_json_atomic(&policy_path, &policy, 0o644)?;
        Ok(json!({
            "ok": true,
            "mode": policy.get("mode").cloned().unwrap_or(Value::Null),
            "quotaMode": policy.get("quotaMode").cloned().unwrap_or(Value::Null),
            "effectiveConcurrency": 0,
            "emergencyStop": true,
            "emergencyStopReason": policy.get("emergencyStopReason").cloned().unwrap_or(Value::Null),
            "policyPath": policy_path.to_string_lossy(),
        }))
    })?;
    Ok((result, EXIT_OK))
}

pub fn cmd_resume() -> Result<(Value, u8), RelayError> {
    let policy_path = resolve_policy_path();
    let lock_path = resolve_lock_path();
    let result = with_state_lock(&lock_path, || {
        let mut policy = load_policy(&policy_path)?;
        if let Some(obj) = policy.as_object_mut() {
            obj.insert("emergencyStop".to_owned(), json!(false));
            obj.insert("emergencyStopReason".to_owned(), Value::Null);
            obj.insert("emergencyStoppedAt".to_owned(), Value::Null);
        }
        let label = policy_path.to_string_lossy();
        validate_policy(&policy, &label)?;
        write_json_atomic(&policy_path, &policy, 0o644)?;
        Ok(json!({
            "ok": true,
            "mode": policy.get("mode").cloned().unwrap_or(Value::Null),
            "quotaMode": policy.get("quotaMode").cloned().unwrap_or(Value::Null),
            "effectiveConcurrency": get_effective_concurrency(&policy),
            "emergencyStop": false,
            "policyPath": policy_path.to_string_lossy(),
        }))
    })?;
    Ok((result, EXIT_OK))
}

pub fn cmd_status() -> Result<(Value, u8), RelayError> {
    let policy_path = resolve_policy_path();
    let ledger_path = resolve_ledger_path();
    let lock_path = resolve_lock_path();
    let dot_cli = resolve_dot_cli();

    let (policy, ledger) = with_state_lock(&lock_path, || {
        let p = load_policy(&policy_path)?;
        let mut l = load_ledger(&ledger_path)?;
        if apply_expired_write_deadlines(&mut l, now_millis()) {
            save_ledger(&ledger_path, &mut l)?;
        }
        Ok((p, l))
    })?;

    let wip = compute_wip_metrics(Some(&ledger), &policy, now_millis());
    let dot_channel = probe_dot_health(dot_cli.as_deref(), 5000);
    let ready = dot_channel
        .get("ready")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let effective_concurrency = get_effective_concurrency(&policy);
    let emergency_stop = policy
        .get("emergencyStop")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let recommended_mode =
        if policy.get("mode").and_then(Value::as_str) == Some("fusion") && !emergency_stop && ready
        {
            "fusion"
        } else {
            "normal"
        };
    let exit_code = if ready {
        EXIT_OK
    } else {
        EXIT_CHANNEL_UNAVAILABLE
    };
    let out = json!({
        "ok": ready,
        "mode": policy.get("mode").cloned().unwrap_or(Value::Null),
        "quotaMode": policy.get("quotaMode").cloned().unwrap_or(Value::Null),
        "effectiveConcurrency": effective_concurrency,
        "emergencyStop": emergency_stop,
        "emergencyStopReason": policy.get("emergencyStopReason").cloned().unwrap_or(Value::Null),
        "wip": wip,
        "writeFrozen": ledger.get("writeFrozen").and_then(Value::as_bool).unwrap_or(false),
        "frozenTaskId": ledger.get("frozenTaskId").cloned().unwrap_or(Value::Null),
        "frozenReason": ledger.get("frozenReason").cloned().unwrap_or(Value::Null),
        "frozenWriteTasks": ledger.get("frozenWriteTasks").cloned().unwrap_or_else(|| json!([])),
        "dotChannel": dot_channel,
        "fallback": if ready { Value::Null } else { json!("normal") },
        "recommendedMode": recommended_mode,
        "policyPath": policy_path.to_string_lossy(),
        "ledgerPath": ledger_path.to_string_lossy(),
    });
    Ok((out, exit_code))
}

pub fn cmd_check_repo(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let repo = parsed
        .positional
        .get(1)
        .map(String::as_str)
        .or_else(|| parsed.get_str("repo"));
    let lane = parsed.get_str("lane");
    let policy_path = resolve_policy_path();
    let ledger_path = resolve_ledger_path();
    let lock_path = resolve_lock_path();

    let (mut res, exit_code) = with_state_lock(&lock_path, || {
        let policy = load_policy(&policy_path)?;
        let mut ledger = load_ledger(&ledger_path)?;
        let now = now_millis();
        if apply_expired_write_deadlines(&mut ledger, now) {
            save_ledger(&ledger_path, &mut ledger)?;
        }
        Ok(check_repo_policy(repo, lane, &policy, Some(&ledger), now))
    })?;
    let allowed = res.get("allowed").and_then(Value::as_bool).unwrap_or(false);
    if let Some(obj) = res.as_object_mut() {
        obj.insert("ok".to_owned(), Value::Bool(allowed));
    }
    Ok((res, exit_code))
}

pub fn cmd_wip(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let sub = parsed.positional.get(1).map(String::as_str).unwrap_or("");
    let policy_path = resolve_policy_path();
    let ledger_path = resolve_ledger_path();
    let lock_path = resolve_lock_path();

    match sub {
        "list" => {
            let out = with_state_lock(&lock_path, || {
                let policy = load_policy(&policy_path)?;
                let mut ledger = load_ledger(&ledger_path)?;
                let now = now_millis();
                if apply_expired_write_deadlines(&mut ledger, now) {
                    save_ledger(&ledger_path, &mut ledger)?;
                }
                let wip = compute_wip_metrics(Some(&ledger), &policy, now);
                let mut map = wip.as_object().cloned().unwrap_or_else(Map::new);
                let total = ledger
                    .get("wip")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                map.insert("ok".to_owned(), json!(true));
                map.insert("totalCount".to_owned(), json!(total));
                map.insert(
                    "writeFrozen".to_owned(),
                    json!(
                        ledger
                            .get("writeFrozen")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    ),
                );
                map.insert(
                    "frozenTaskId".to_owned(),
                    ledger.get("frozenTaskId").cloned().unwrap_or(Value::Null),
                );
                map.insert(
                    "frozenWriteTasks".to_owned(),
                    ledger
                        .get("frozenWriteTasks")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                );
                map.insert(
                    "items".to_owned(),
                    ledger.get("wip").cloned().unwrap_or_else(|| json!([])),
                );
                Ok(Value::Object(map))
            })?;
            Ok((out, EXIT_OK))
        }
        "add" => {
            let id = parsed.get_str("id").map(str::trim).unwrap_or("");
            let repo = parsed.get_str("repo").map(str::trim).unwrap_or("");
            let branch = parsed.get_str("branch").map(str::trim).unwrap_or("");
            let lane = parsed.get_str("lane").map(str::trim).unwrap_or("coding");
            if id.is_empty() || repo.is_empty() || branch.is_empty() || !is_valid_repo(repo) {
                return Err(RelayError::new(
                    "INVALID_ARGUMENT",
                    "wip add requires --id, valid --repo (owner/repo), and --branch",
                    EXIT_ERROR,
                ));
            }
            if !is_write_lane(lane) {
                return Err(RelayError::new(
                    "INVALID_LANE",
                    "wip add --lane must be coding or pure-test",
                    EXIT_ERROR,
                ));
            }
            let created_at = match parsed.require_string("created-at", false)? {
                Some(ts) => {
                    if parse_iso_utc(&ts).is_none() {
                        return Err(RelayError::new(
                            "INVALID_ARGUMENT",
                            "Invalid --created-at ISO timestamp",
                            EXIT_ERROR,
                        ));
                    }
                    ts
                }
                None => format_iso_utc(now_millis()),
            };

            let out = with_state_lock(&lock_path, || {
                let policy = load_policy(&policy_path)?;
                let mut ledger = load_ledger(&ledger_path)?;
                let (canonical_repo, _) = lookup_repo_entry(&policy, repo);
                let record = json!({
                    "id": id,
                    "repo": canonical_repo,
                    "branch": branch,
                    "lane": lane,
                    "status": "pending",
                    "createdAt": created_at,
                    "doneAt": null,
                    "reconciledAt": null,
                });
                if let Some(wip_arr) = ledger.get_mut("wip").and_then(Value::as_array_mut) {
                    if let Some(existing) = wip_arr.iter_mut().find(|item| {
                        item.get("id").and_then(Value::as_str) == Some(id)
                            && item
                                .get("repo")
                                .and_then(Value::as_str)
                                .is_some_and(|r| r.eq_ignore_ascii_case(&canonical_repo))
                    }) {
                        if let (Some(dst), Some(src)) =
                            (existing.as_object_mut(), record.as_object())
                        {
                            for (k, v) in src {
                                dst.insert(k.clone(), v.clone());
                            }
                        }
                    } else {
                        wip_arr.push(record.clone());
                    }
                }
                save_ledger(&ledger_path, &mut ledger)?;
                Ok(json!({
                    "ok": true,
                    "action": "add",
                    "item": record,
                    "wip": compute_wip_metrics(Some(&ledger), &policy, now_millis()),
                }))
            })?;
            Ok((out, EXIT_OK))
        }
        "done" => {
            let id = parsed.get_str("id").map(str::trim).unwrap_or("");
            let repo_flag = parsed.require_string("repo", false)?;
            if id.is_empty() {
                return Err(RelayError::new(
                    "INVALID_ARGUMENT",
                    "wip done requires --id",
                    EXIT_ERROR,
                ));
            }
            let out = with_state_lock(&lock_path, || {
                let policy = load_policy(&policy_path)?;
                let mut ledger = load_ledger(&ledger_path)?;
                let mut match_indices = Vec::new();
                if let Some(wip_arr) = ledger.get("wip").and_then(Value::as_array) {
                    for (idx, item) in wip_arr.iter().enumerate() {
                        let id_ok = item.get("id").and_then(Value::as_str) == Some(id);
                        let repo_ok = repo_flag.as_deref().is_none_or(|rf| {
                            item.get("repo")
                                .and_then(Value::as_str)
                                .is_some_and(|r| r.eq_ignore_ascii_case(rf))
                        });
                        if id_ok && repo_ok {
                            match_indices.push(idx);
                        }
                    }
                }
                if match_indices.is_empty() {
                    return Err(RelayError::new(
                        "WIP_NOT_FOUND",
                        format!("WIP id not found: {id}"),
                        EXIT_ERROR,
                    ));
                }
                if match_indices.len() > 1 {
                    return Err(RelayError::new(
                        "AMBIGUOUS_WIP_ID",
                        format!(
                            "Multiple repos share WIP id \"{id}\"; specify --repo <owner/repo>"
                        ),
                        EXIT_ERROR,
                    ));
                }
                let idx = match_indices[0];
                let done_iso = format_iso_utc(now_millis());
                let updated_item = if let Some(item) = ledger
                    .get_mut("wip")
                    .and_then(Value::as_array_mut)
                    .and_then(|arr| arr.get_mut(idx))
                {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert("status".to_owned(), json!("done"));
                        obj.insert("doneAt".to_owned(), json!(done_iso));
                    }
                    item.clone()
                } else {
                    Value::Null
                };
                save_ledger(&ledger_path, &mut ledger)?;
                Ok(json!({
                    "ok": true,
                    "action": "done",
                    "item": updated_item,
                    "wip": compute_wip_metrics(Some(&ledger), &policy, now_millis()),
                }))
            })?;
            Ok((out, EXIT_OK))
        }
        _ => Err(RelayError::new(
            "INVALID_SUBCOMMAND",
            "wip supports: list | add | done",
            EXIT_ERROR,
        )),
    }
}

pub fn cmd_reconcile(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let task_id = parsed.get_str("task-id").map(str::trim).unwrap_or("");
    let repo_flag = parsed.require_string("repo", false)?;
    let clear_freeze = parsed.has_truthy("clear-freeze");
    let mark_done = parsed.has_truthy("mark-done");

    if task_id.is_empty() {
        return Err(RelayError::new(
            "TASK_ID_REQUIRED",
            "reconcile requires explicit --task-id <id> (global unfreeze without --task-id is forbidden)",
            EXIT_ERROR,
        ));
    }

    let ledger_path = resolve_ledger_path();
    let lock_path = resolve_lock_path();
    let out = with_state_lock(&lock_path, || {
        let mut ledger = load_ledger(&ledger_path)?;
        let now_iso = format_iso_utc(now_millis());

        let mut wip_indices = Vec::new();
        if let Some(wip_arr) = ledger.get("wip").and_then(Value::as_array) {
            for (idx, w) in wip_arr.iter().enumerate() {
                let id_ok = w.get("id").and_then(Value::as_str) == Some(task_id);
                let repo_ok = repo_flag.as_deref().is_none_or(|rf| {
                    w.get("repo")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r.eq_ignore_ascii_case(rf))
                });
                if id_ok && repo_ok {
                    wip_indices.push(idx);
                }
            }
        }
        if wip_indices.len() > 1 {
            return Err(RelayError::new(
                "AMBIGUOUS_TASK_ID",
                format!("Multiple repos match --task-id \"{task_id}\"; pass --repo"),
                EXIT_ERROR,
            ));
        }
        let mut reconciled_item = Value::Null;
        if let Some(&idx) = wip_indices.first()
            && let Some(item) = ledger
                .get_mut("wip")
                .and_then(Value::as_array_mut)
                .and_then(|arr| arr.get_mut(idx))
        {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("reconciledAt".to_owned(), json!(now_iso));
                obj.insert("finalVerified".to_owned(), json!(true));
                if mark_done {
                    obj.insert("status".to_owned(), json!("done"));
                    obj.insert("doneAt".to_owned(), json!(now_iso));
                }
            }
            reconciled_item = item.clone();
        }

        let matching_frozen: Vec<Value> = ledger
            .get("frozenWriteTasks")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|ft| {
                        let id_ok = ft.get("taskId").and_then(Value::as_str) == Some(task_id);
                        let repo_ok = repo_flag.as_deref().is_none_or(|rf| {
                            ft.get("repo")
                                .and_then(Value::as_str)
                                .is_some_and(|r| r.eq_ignore_ascii_case(rf))
                        });
                        id_ok && repo_ok
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        if matching_frozen.len() > 1 {
            return Err(RelayError::new(
                "AMBIGUOUS_TASK_ID",
                format!("Multiple frozen repos match --task-id \"{task_id}\"; pass --repo"),
                EXIT_ERROR,
            ));
        }
        if clear_freeze && matching_frozen.is_empty() {
            return Err(RelayError::new(
                "FROZEN_TASK_NOT_FOUND",
                format!("No frozen write task matches --task-id \"{task_id}\""),
                EXIT_ERROR,
            ));
        }

        let mut cleared_task = Value::Null;
        if let Some(target) = matching_frozen.into_iter().next() {
            let target_id = target
                .get("taskId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let target_repo = target
                .get("repo")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if let Some(arr) = ledger
                .get_mut("frozenWriteTasks")
                .and_then(Value::as_array_mut)
            {
                arr.retain(|ft| {
                    !(ft.get("taskId").and_then(Value::as_str) == Some(target_id.as_str())
                        && ft
                            .get("repo")
                            .and_then(Value::as_str)
                            .is_some_and(|r| r.to_ascii_lowercase() == target_repo))
                });
            }
            cleared_task = target;
        }

        sync_ledger_freeze_summary(&mut ledger);
        if let Some(obj) = ledger.as_object_mut() {
            obj.insert("lastReconciledAt".to_owned(), json!(now_iso));
        }
        save_ledger(&ledger_path, &mut ledger)?;

        let remaining_frozen = ledger
            .get("frozenWriteTasks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(json!({
            "ok": true,
            "writeFrozen": ledger.get("writeFrozen").and_then(Value::as_bool).unwrap_or(false),
            "remainingFrozenCount": remaining_frozen.len(),
            "frozenWriteTasks": remaining_frozen,
            "frozenTaskId": ledger.get("frozenTaskId").cloned().unwrap_or(Value::Null),
            "reconciledTaskId": task_id,
            "reconciledItem": reconciled_item,
            "clearedFreeze": !cleared_task.is_null(),
            "clearedTask": cleared_task,
            "lastReconciledAt": now_iso,
            "ledgerPath": ledger_path.to_string_lossy(),
        }))
    })?;
    Ok((out, EXIT_OK))
}
