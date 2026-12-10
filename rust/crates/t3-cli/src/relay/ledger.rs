//! Ledger validation, persistence, freeze management, and WIP metrics for `t3-hub relay`.

use super::policy::{is_write_lane, json_as_int};
use super::util::{
    format_iso_utc, is_valid_repo, now_millis, parse_iso_utc, sanitize_short_reason,
    with_state_lock, write_json_atomic,
};
use super::{EXIT_ERROR, RelayError};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

pub fn create_empty_ledger() -> Value {
    json!({
        "schema": "t3-dots-ledger/1",
        "updatedAt": format_iso_utc(now_millis()),
        "writeFrozen": false,
        "frozenTaskId": null,
        "frozenReason": null,
        "frozenAt": null,
        "frozenWriteTasks": [],
        "lastReconciledAt": null,
        "wip": [],
    })
}

pub fn validate_ledger(parsed: &Value, source_label: &str) -> Result<(), RelayError> {
    let Some(obj) = parsed.as_object() else {
        return Err(RelayError::new(
            "INVALID_LEDGER",
            format!("{source_label}: ledger must be a JSON object"),
            EXIT_ERROR,
        ));
    };
    if obj.get("schema").and_then(Value::as_str) != Some("t3-dots-ledger/1") {
        return Err(RelayError::new(
            "INVALID_LEDGER",
            format!("{source_label}: schema must be \"t3-dots-ledger/1\""),
            EXIT_ERROR,
        ));
    }
    let Some(write_frozen) = obj.get("writeFrozen").and_then(Value::as_bool) else {
        return Err(RelayError::new(
            "INVALID_LEDGER",
            format!("{source_label}: writeFrozen must be a boolean"),
            EXIT_ERROR,
        ));
    };
    let Some(frozen_tasks) = obj.get("frozenWriteTasks").and_then(Value::as_array) else {
        return Err(RelayError::new(
            "INVALID_LEDGER",
            format!("{source_label}: frozenWriteTasks must be an array"),
            EXIT_ERROR,
        ));
    };
    for ft in frozen_tasks {
        let valid = ft.as_object().is_some_and(|m| {
            m.get("taskId")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
                && m.get("repo")
                    .and_then(Value::as_str)
                    .is_some_and(is_valid_repo)
                && m.get("frozenAt")
                    .and_then(Value::as_str)
                    .and_then(parse_iso_utc)
                    .is_some()
                && m.get("reason")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
        });
        if !valid {
            return Err(RelayError::new(
                "INVALID_LEDGER",
                format!("{source_label}: invalid entry in frozenWriteTasks"),
                EXIT_ERROR,
            ));
        }
    }
    if !frozen_tasks.is_empty() && !write_frozen {
        return Err(RelayError::new(
            "INVALID_LEDGER",
            format!(
                "{source_label}: inconsistent writeFrozen=false with non-empty frozenWriteTasks"
            ),
            EXIT_ERROR,
        ));
    }
    if write_frozen && frozen_tasks.is_empty() {
        return Err(RelayError::new(
            "INVALID_LEDGER",
            format!("{source_label}: inconsistent writeFrozen=true with empty frozenWriteTasks"),
            EXIT_ERROR,
        ));
    }
    let Some(wip) = obj.get("wip").and_then(Value::as_array) else {
        return Err(RelayError::new(
            "INVALID_LEDGER",
            format!("{source_label}: wip must be an array"),
            EXIT_ERROR,
        ));
    };
    for item in wip {
        let Some(m) = item.as_object() else {
            return Err(RelayError::new(
                "INVALID_LEDGER",
                format!("{source_label}: invalid entry in wip"),
                EXIT_ERROR,
            ));
        };
        let valid = m
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            && m.get("repo")
                .and_then(Value::as_str)
                .is_some_and(is_valid_repo)
            && m.get("branch")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            && m.get("lane")
                .and_then(Value::as_str)
                .is_some_and(is_write_lane)
            && m.get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| matches!(s, "pending" | "done"))
            && m.get("createdAt")
                .and_then(Value::as_str)
                .and_then(parse_iso_utc)
                .is_some();
        if !valid {
            return Err(RelayError::new(
                "INVALID_LEDGER",
                format!("{source_label}: invalid entry in wip"),
                EXIT_ERROR,
            ));
        }
        if let Some(wd) = m.get("writeDeadlineAt")
            && !wd.is_null()
            && wd.as_str().and_then(parse_iso_utc).is_none()
        {
            return Err(RelayError::new(
                "INVALID_LEDGER",
                format!("{source_label}: invalid writeDeadlineAt in wip entry"),
                EXIT_ERROR,
            ));
        }
    }
    Ok(())
}

pub fn load_ledger(ledger_path: &Path) -> Result<Value, RelayError> {
    let raw = match fs::read_to_string(ledger_path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(create_empty_ledger()),
        Err(err) => {
            return Err(RelayError::new(
                "LEDGER_READ_ERROR",
                format!("Unable to read ledger file: {err}"),
                EXIT_ERROR,
            ));
        }
    };
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
        RelayError::new(
            "INVALID_LEDGER",
            format!("Ledger file at {} is corrupt JSON", ledger_path.display()),
            EXIT_ERROR,
        )
    })?;
    let label = ledger_path.to_string_lossy();
    validate_ledger(&parsed, &label)?;
    Ok(parsed)
}

pub fn sync_ledger_freeze_summary(ledger: &mut Value) {
    let Some(obj) = ledger.as_object_mut() else {
        return;
    };
    let list = obj
        .get("frozenWriteTasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let write_frozen = !list.is_empty();
    let first = list.first();
    let frozen_task_id = first
        .and_then(|v| v.get("taskId"))
        .cloned()
        .unwrap_or(Value::Null);
    let frozen_reason = first
        .and_then(|v| v.get("reason"))
        .cloned()
        .unwrap_or(Value::Null);
    let frozen_at = first
        .and_then(|v| v.get("frozenAt"))
        .cloned()
        .unwrap_or(Value::Null);
    obj.insert("frozenWriteTasks".to_owned(), Value::Array(list));
    obj.insert("writeFrozen".to_owned(), Value::Bool(write_frozen));
    obj.insert("frozenTaskId".to_owned(), frozen_task_id);
    obj.insert("frozenReason".to_owned(), frozen_reason);
    obj.insert("frozenAt".to_owned(), frozen_at);
}

pub fn add_frozen_write_task(
    ledger: &mut Value,
    task_id: &str,
    repo: &str,
    conversation_id: Option<&str>,
    reason: &str,
    frozen_at: Option<&str>,
) {
    let norm_repo = repo.trim().to_ascii_lowercase();
    let clean_task = task_id.trim();
    let ts = frozen_at
        .map(str::to_owned)
        .unwrap_or_else(|| format_iso_utc(now_millis()));
    let reason_src = if reason.is_empty() {
        "WRITE_RECONCILE_TIMEOUT"
    } else {
        reason
    };
    let entry = json!({
        "taskId": clean_task,
        "repo": repo.trim(),
        "conversationId": conversation_id,
        "frozenAt": ts,
        "reason": sanitize_short_reason(reason_src, 160),
    });
    if let Some(obj) = ledger.as_object_mut() {
        let arr = obj
            .entry("frozenWriteTasks")
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(list) = arr.as_array_mut() {
            if let Some(existing) = list.iter_mut().find(|ft| {
                ft.get("taskId").and_then(Value::as_str) == Some(clean_task)
                    && ft
                        .get("repo")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r.to_ascii_lowercase() == norm_repo)
            }) {
                *existing = entry;
            } else {
                list.push(entry);
            }
        }
    }
    sync_ledger_freeze_summary(ledger);
}

pub fn apply_expired_write_deadlines(ledger: &mut Value, now_ms: i64) -> bool {
    let mut to_freeze: Vec<(String, String, Option<String>)> = Vec::new();
    let existing_frozen: Vec<(String, String)> = ledger
        .get("frozenWriteTasks")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|ft| {
                    let tid = ft.get("taskId")?.as_str()?.to_owned();
                    let repo = ft.get("repo")?.as_str()?.to_ascii_lowercase();
                    Some((tid, repo))
                })
                .collect()
        })
        .unwrap_or_default();

    if let Some(wip) = ledger.get("wip").and_then(Value::as_array) {
        for item in wip {
            if item.get("status").and_then(Value::as_str) != Some("pending") {
                continue;
            }
            if item.get("finalVerified").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(deadline_str) = item.get("writeDeadlineAt").and_then(Value::as_str) else {
                continue;
            };
            let Some(deadline_ms) = parse_iso_utc(deadline_str) else {
                continue;
            };
            if deadline_ms <= now_ms {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let Some(repo) = item.get("repo").and_then(Value::as_str) else {
                    continue;
                };
                let already = existing_frozen
                    .iter()
                    .any(|(tid, r)| tid == id && r == &repo.to_ascii_lowercase());
                if !already {
                    let conv = item
                        .get("conversationId")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    to_freeze.push((id.to_owned(), repo.to_owned(), conv));
                }
            }
        }
    }

    let changed = !to_freeze.is_empty();
    let frozen_iso = format_iso_utc(now_ms);
    for (id, repo, conv) in to_freeze {
        add_frozen_write_task(
            ledger,
            &id,
            &repo,
            conv.as_deref(),
            "WRITE_DEADLINE_EXPIRED",
            Some(&frozen_iso),
        );
    }
    changed
}

pub fn save_ledger(ledger_path: &Path, ledger: &mut Value) -> Result<(), RelayError> {
    sync_ledger_freeze_summary(ledger);
    if let Some(obj) = ledger.as_object_mut() {
        obj.insert("schema".to_owned(), json!("t3-dots-ledger/1"));
        obj.insert("updatedAt".to_owned(), json!(format_iso_utc(now_millis())));
    }
    let label = ledger_path.to_string_lossy();
    validate_ledger(ledger, &label)?;
    write_json_atomic(ledger_path, ledger, 0o600)
}

pub fn release_tentative_wip(
    lock_path: &Path,
    ledger_path: &Path,
    task_id: &str,
    canonical_repo: &str,
) -> Result<(), RelayError> {
    with_state_lock(lock_path, || {
        let mut ledger = load_ledger(ledger_path)?;
        if let Some(arr) = ledger.get_mut("wip").and_then(Value::as_array_mut) {
            arr.retain(|w| {
                !(w.get("id").and_then(Value::as_str) == Some(task_id)
                    && w.get("repo")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r.eq_ignore_ascii_case(canonical_repo))
                    && w.get("reservationState").and_then(Value::as_str) == Some("sending"))
            });
        }
        save_ledger(ledger_path, &mut ledger)
    })
}

pub fn freeze_write_task_locked(
    lock_path: &Path,
    ledger_path: &Path,
    task_id: &str,
    canonical_repo: &str,
    conversation_id: Option<&str>,
    reason: &str,
) -> Result<(), RelayError> {
    with_state_lock(lock_path, || {
        let mut ledger = load_ledger(ledger_path)?;
        add_frozen_write_task(
            &mut ledger,
            task_id,
            canonical_repo,
            conversation_id,
            reason,
            None,
        );
        save_ledger(ledger_path, &mut ledger)
    })
}

pub fn compute_wip_metrics(ledger: Option<&Value>, policy: &Value, now_ms: i64) -> Value {
    let wip_items = ledger
        .and_then(|l| l.get("wip"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let pending_writes: Vec<&Value> = wip_items
        .iter()
        .filter(|item| {
            item.get("status").and_then(Value::as_str) == Some("pending")
                && is_write_lane(item.get("lane").and_then(Value::as_str).unwrap_or("coding"))
        })
        .collect();

    let mut oldest_age: Option<f64> = None;
    for item in &pending_writes {
        let ts_str = item
            .get("createdAt")
            .and_then(Value::as_str)
            .or_else(|| item.get("sentAtIso").and_then(Value::as_str))
            .unwrap_or("");
        if let Some(ts) = parse_iso_utc(ts_str) {
            let age_hours = ((now_ms - ts) as f64 / 3_600_000.0).max(0.0);
            oldest_age = Some(oldest_age.map_or(age_hours, |prev| prev.max(age_hours)));
        }
    }

    let wb = policy.get("wipBackpressure");
    let max_branches = wb
        .and_then(|w| w.get("maxPendingWriteBranches"))
        .and_then(json_as_int)
        .unwrap_or(2);
    let max_age = wb
        .and_then(|w| w.get("maxPendingAgeHours"))
        .and_then(Value::as_f64)
        .unwrap_or(24.0);
    let overflow_lane = wb
        .and_then(|w| w.get("overflowLane"))
        .and_then(Value::as_str)
        .unwrap_or("pure-test");

    let count_exceeded = (pending_writes.len() as i64) >= max_branches;
    let age_exceeded = oldest_age.is_some_and(|a| a > max_age);

    let mut reasons = Vec::new();
    if count_exceeded {
        reasons.push(format!(
            "pendingCount({}) >= maxPendingWriteBranches({})",
            pending_writes.len(),
            max_branches
        ));
    }
    if let Some(age) = oldest_age
        && age_exceeded
    {
        reasons.push(format!(
            "oldestPendingAgeHours({age:.2}) > maxPendingAgeHours({max_age})"
        ));
    }

    let pending_ids: Vec<String> = pending_writes
        .iter()
        .map(|w| {
            let r = w.get("repo").and_then(Value::as_str).unwrap_or("");
            let id = w.get("id").and_then(Value::as_str).unwrap_or("");
            format!("{r}:{id}")
        })
        .collect();

    let rounded_age = oldest_age.map(|a| {
        let r = (a * 100.0).round() / 100.0;
        if r == 0.0 { 0.0 } else { r }
    });

    json!({
        "pendingCount": pending_writes.len(),
        "pendingIds": pending_ids,
        "maxPendingWriteBranches": max_branches,
        "oldestPendingAgeHours": rounded_age,
        "maxPendingAgeHours": max_age,
        "overflowLane": overflow_lane,
        "backpressureActive": count_exceeded || age_exceeded,
        "backpressureReasons": reasons,
    })
}
