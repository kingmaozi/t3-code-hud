//! Policy validation, admission decisions, and time parameter guards for `t3-hub relay`.

pub use super::ledger::{
    add_frozen_write_task, apply_expired_write_deadlines, compute_wip_metrics, load_ledger,
    save_ledger, sync_ledger_freeze_summary,
};
pub use super::policy_cmds::{
    cmd_check_repo, cmd_mode, cmd_reconcile, cmd_resume, cmd_status, cmd_stop, cmd_wip,
};

use super::util::{is_valid_repo, normalize_relative_path};
use super::{
    EXIT_EMERGENCY_STOP, EXIT_ERROR, EXIT_NORMAL_MODE, EXIT_OK, EXIT_REPO_FORBIDDEN,
    EXIT_SHARED_QUOTA, EXIT_WIP_BACKPRESSURE, EXIT_WRITE_FROZEN, RelayError,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub const VALID_MODES: &[&str] = &["normal", "fusion"];
pub const VALID_QUOTA_MODES: &[&str] = &["independent", "shared"];
pub const VALID_LANES: &[&str] = &["advisor", "coding", "pure-test", "review"];
pub const MIN_POLL_MS: f64 = 50.0;
pub const MAX_POLL_MS: f64 = 60_000.0;
pub const MIN_DEADLINE_MIN: f64 = 0.01;
pub const MAX_DEADLINE_MIN: f64 = 120.0;
pub const DEFAULT_READ_ONLY_TIMEOUT_MIN: f64 = 30.0;
pub const MIN_DEADLINE_MS: f64 = 100.0;
pub const MAX_DEADLINE_MS: f64 = MAX_DEADLINE_MIN * 60.0 * 1000.0;

pub fn is_write_lane(lane: &str) -> bool {
    matches!(lane, "coding" | "pure-test")
}

pub fn json_as_int(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).ok();
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && f >= (i64::MIN as f64)
        && f <= (i64::MAX as f64)
    {
        return Some(f as i64);
    }
    None
}

fn validate_relative_pattern_array(
    val: &Value,
    field_name: &str,
    repo_key: &str,
    source_label: &str,
) -> Result<(), RelayError> {
    let Some(arr) = val.as_array() else {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: repo \"{repo_key}\" {field_name} must be an array"),
            EXIT_ERROR,
        ));
    };
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!(
                    "{source_label}: repo \"{repo_key}\" {field_name} contains invalid relative pattern"
                ),
                EXIT_ERROR,
            ));
        };
        if s.trim().is_empty() || s != s.trim() || normalize_relative_path(s).is_none() {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!(
                    "{source_label}: repo \"{repo_key}\" {field_name} contains invalid relative pattern"
                ),
                EXIT_ERROR,
            ));
        }
    }
    Ok(())
}

pub fn validate_policy(parsed: &Value, source_label: &str) -> Result<(), RelayError> {
    let Some(obj) = parsed.as_object() else {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: policy must be a JSON object"),
            EXIT_ERROR,
        ));
    };
    if obj.get("schema").and_then(Value::as_str) != Some("t3-dots-policy/1") {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: schema must be \"t3-dots-policy/1\""),
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("mode")
        .and_then(Value::as_str)
        .is_some_and(|m| VALID_MODES.contains(&m))
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: mode must be \"normal\" or \"fusion\""),
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("quotaMode")
        .and_then(Value::as_str)
        .is_some_and(|q| VALID_QUOTA_MODES.contains(&q))
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: quotaMode must be \"independent\" or \"shared\""),
            EXIT_ERROR,
        ));
    }
    if obj.get("emergencyStop").and_then(Value::as_bool).is_none() {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: emergencyStop must be a boolean"),
            EXIT_ERROR,
        ));
    }
    if let Some(reason) = obj.get("emergencyStopReason")
        && !reason.is_null()
        && !reason.is_string()
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: emergencyStopReason must be string or null"),
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("maxConcurrency")
        .and_then(json_as_int)
        .is_some_and(|n| (1..=32).contains(&n))
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: maxConcurrency must be an integer between 1 and 32"),
            EXIT_ERROR,
        ));
    }
    if !obj
        .get("writeReconcileTimeoutMin")
        .and_then(Value::as_f64)
        .is_some_and(|n| n.is_finite() && (MIN_DEADLINE_MIN..=240.0).contains(&n))
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!(
                "{source_label}: writeReconcileTimeoutMin must be a finite number in [{MIN_DEADLINE_MIN}, 240]"
            ),
            EXIT_ERROR,
        ));
    }
    if let Some(ro) = obj.get("readOnlyTimeoutMin")
        && !ro
            .as_f64()
            .is_some_and(|n| n.is_finite() && (MIN_DEADLINE_MIN..=240.0).contains(&n))
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!(
                "{source_label}: readOnlyTimeoutMin must be a finite number in [{MIN_DEADLINE_MIN}, 240]"
            ),
            EXIT_ERROR,
        ));
    }
    if obj.get("defaultRepoClass").and_then(Value::as_str) != Some("C") {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: defaultRepoClass must strictly be \"C\" (fail-closed)"),
            EXIT_ERROR,
        ));
    }

    let Some(wb) = obj.get("wipBackpressure").and_then(Value::as_object) else {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: wipBackpressure must be an object"),
            EXIT_ERROR,
        ));
    };
    if !wb
        .get("maxPendingWriteBranches")
        .and_then(json_as_int)
        .is_some_and(|n| (1..=100).contains(&n))
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!(
                "{source_label}: wipBackpressure.maxPendingWriteBranches must be integer 1..100"
            ),
            EXIT_ERROR,
        ));
    }
    if !wb
        .get("maxPendingAgeHours")
        .and_then(Value::as_f64)
        .is_some_and(|n| n.is_finite() && n > 0.0 && n <= 720.0)
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!(
                "{source_label}: wipBackpressure.maxPendingAgeHours must be a finite number in (0, 720]"
            ),
            EXIT_ERROR,
        ));
    }
    if !wb
        .get("overflowLane")
        .and_then(Value::as_str)
        .is_some_and(|l| VALID_LANES.contains(&l))
    {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: wipBackpressure.overflowLane must be a valid lane"),
            EXIT_ERROR,
        ));
    }

    let Some(repos) = obj.get("repos").and_then(Value::as_object) else {
        return Err(RelayError::new(
            "INVALID_POLICY",
            format!("{source_label}: repos must be an object"),
            EXIT_ERROR,
        ));
    };
    let mut seen_norm = HashSet::new();
    for (repo_key, entry_val) in repos {
        if !is_valid_repo(repo_key) {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!("{source_label}: invalid repository key format"),
                EXIT_ERROR,
            ));
        }
        let norm = repo_key.to_ascii_lowercase();
        if !seen_norm.insert(norm.clone()) {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!("{source_label}: duplicate normalized repository key \"{norm}\""),
                EXIT_ERROR,
            ));
        }
        let Some(entry) = entry_val.as_object() else {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!("{source_label}: repo entry for \"{repo_key}\" must be an object"),
                EXIT_ERROR,
            ));
        };
        let Some(class) = entry
            .get("class")
            .and_then(Value::as_str)
            .filter(|c| matches!(*c, "A" | "B" | "C"))
        else {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!("{source_label}: repo \"{repo_key}\" class must be A, B, or C"),
                EXIT_ERROR,
            ));
        };
        let Some(lanes) = entry.get("allowedLanes").and_then(Value::as_array) else {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!("{source_label}: repo \"{repo_key}\" allowedLanes must be an array"),
                EXIT_ERROR,
            ));
        };
        let mut parsed_lanes = Vec::with_capacity(lanes.len());
        for l in lanes {
            let Some(ls) = l.as_str().filter(|s| VALID_LANES.contains(s)) else {
                return Err(RelayError::new(
                    "INVALID_POLICY",
                    format!("{source_label}: repo \"{repo_key}\" contains invalid lane"),
                    EXIT_ERROR,
                ));
            };
            parsed_lanes.push(ls);
        }
        if class == "C" && !parsed_lanes.is_empty() {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!("{source_label}: Class C repo \"{repo_key}\" must have empty allowedLanes"),
                EXIT_ERROR,
            ));
        }
        if class == "A" && parsed_lanes.iter().any(|l| is_write_lane(l)) {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!("{source_label}: Class A repo \"{repo_key}\" must not allow write lanes"),
                EXIT_ERROR,
            ));
        }
        for bool_field in [
            "ciSecretIsolated",
            "transientJumpbox",
            "requireActionsDisabled",
            "forbidExistingTestAssertionEdits",
        ] {
            if let Some(v) = entry.get(bool_field)
                && !v.is_boolean()
            {
                return Err(RelayError::new(
                    "INVALID_POLICY",
                    format!("{source_label}: repo \"{repo_key}\" {bool_field} must be boolean"),
                    EXIT_ERROR,
                ));
            }
        }
        for arr_field in [
            "writePathAllow",
            "writePathDeny",
            "forbidContractExportChanges",
        ] {
            if let Some(v) = entry.get(arr_field) {
                validate_relative_pattern_array(v, arr_field, repo_key, source_label)?;
            }
        }
        if let Some(sr) = entry.get("sourceRepo")
            && !sr.as_str().is_some_and(is_valid_repo)
        {
            return Err(RelayError::new(
                "INVALID_POLICY",
                format!("{source_label}: repo \"{repo_key}\" sourceRepo must be valid owner/repo"),
                EXIT_ERROR,
            ));
        }
    }
    Ok(())
}

pub fn load_policy(policy_path: &Path) -> Result<Value, RelayError> {
    let raw = match fs::read_to_string(policy_path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(RelayError::new(
                "POLICY_NOT_FOUND",
                format!("Policy file not found at {}", policy_path.display()),
                EXIT_ERROR,
            ));
        }
        Err(err) => {
            return Err(RelayError::new(
                "POLICY_READ_ERROR",
                format!("Unable to read policy file: {err}"),
                EXIT_ERROR,
            ));
        }
    };
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
        RelayError::new(
            "INVALID_POLICY",
            format!("Policy file at {} is corrupt JSON", policy_path.display()),
            EXIT_ERROR,
        )
    })?;
    let label = policy_path.to_string_lossy();
    validate_policy(&parsed, &label)?;
    Ok(parsed)
}

pub fn validate_poll_ms(raw: Option<&str>, default_value: u64) -> Result<u64, RelayError> {
    let Some(s) = raw.filter(|v| !v.is_empty()) else {
        return Ok(default_value);
    };
    let n: f64 = s.parse().map_err(|_| {
        RelayError::new(
            "INVALID_TIME_PARAM",
            format!("--poll-ms must be a finite number in [{MIN_POLL_MS}, {MAX_POLL_MS}]"),
            EXIT_ERROR,
        )
    })?;
    if !n.is_finite() || !(MIN_POLL_MS..=MAX_POLL_MS).contains(&n) {
        return Err(RelayError::new(
            "INVALID_TIME_PARAM",
            format!("--poll-ms must be a finite number in [{MIN_POLL_MS}, {MAX_POLL_MS}]"),
            EXIT_ERROR,
        ));
    }
    Ok(n.floor() as u64)
}

pub fn validate_deadline_ms(
    deadline_min_raw: Option<&str>,
    deadline_ms_raw: Option<&str>,
    default_min: f64,
) -> Result<i64, RelayError> {
    let has_ms = deadline_ms_raw.is_some_and(|s| !s.is_empty());
    let has_min = deadline_min_raw.is_some_and(|s| !s.is_empty());
    if has_ms && has_min {
        return Err(RelayError::new(
            "CONFLICTING_DEADLINE_FLAGS",
            "Cannot specify both --deadline-min and --deadline-ms",
            EXIT_ERROR,
        ));
    }
    if let Some(ms_str) = deadline_ms_raw.filter(|s| !s.is_empty()) {
        let ms: f64 = ms_str.parse().map_err(|_| {
            RelayError::new(
                "INVALID_TIME_PARAM",
                format!("--deadline-ms must be a finite number in [{MIN_DEADLINE_MS}, {MAX_DEADLINE_MS}]"),
                EXIT_ERROR,
            )
        })?;
        if !ms.is_finite() || !(MIN_DEADLINE_MS..=MAX_DEADLINE_MS).contains(&ms) {
            return Err(RelayError::new(
                "INVALID_TIME_PARAM",
                format!(
                    "--deadline-ms must be a finite number in [{MIN_DEADLINE_MS}, {MAX_DEADLINE_MS}]"
                ),
                EXIT_ERROR,
            ));
        }
        return Ok(ms.floor() as i64);
    }
    if let Some(min_str) = deadline_min_raw.filter(|s| !s.is_empty()) {
        let min: f64 = min_str.parse().map_err(|_| {
            RelayError::new(
                "INVALID_TIME_PARAM",
                format!("--deadline-min must be a finite number in [{MIN_DEADLINE_MIN}, {MAX_DEADLINE_MIN}]"),
                EXIT_ERROR,
            )
        })?;
        if !min.is_finite() || !(MIN_DEADLINE_MIN..=MAX_DEADLINE_MIN).contains(&min) {
            return Err(RelayError::new(
                "INVALID_TIME_PARAM",
                format!(
                    "--deadline-min must be a finite number in [{MIN_DEADLINE_MIN}, {MAX_DEADLINE_MIN}]"
                ),
                EXIT_ERROR,
            ));
        }
        return Ok((min * 60.0 * 1000.0).floor() as i64);
    }
    if !default_min.is_finite() || !(MIN_DEADLINE_MIN..=240.0).contains(&default_min) {
        return Err(RelayError::new(
            "INVALID_TIME_PARAM",
            "Configured writeReconcileTimeoutMin is invalid",
            EXIT_ERROR,
        ));
    }
    Ok((default_min * 60.0 * 1000.0).floor() as i64)
}

pub fn get_effective_concurrency(policy: &Value) -> i64 {
    if policy.get("emergencyStop").and_then(Value::as_bool) == Some(true) {
        return 0;
    }
    if policy.get("mode").and_then(Value::as_str) != Some("fusion") {
        return 0;
    }
    if policy.get("quotaMode").and_then(Value::as_str) == Some("shared") {
        return 1;
    }
    policy
        .get("maxConcurrency")
        .and_then(json_as_int)
        .filter(|&n| n >= 1)
        .unwrap_or(6)
}

pub fn lookup_repo_entry<'a>(policy: &'a Value, repo: &str) -> (String, Option<&'a Value>) {
    let target = repo.trim().to_ascii_lowercase();
    if let Some(repos) = policy.get("repos").and_then(Value::as_object) {
        for (key, val) in repos {
            if key.trim().to_ascii_lowercase() == target {
                return (key.clone(), Some(val));
            }
        }
    }
    (repo.trim().to_owned(), None)
}

pub fn check_repo_policy(
    repo: Option<&str>,
    lane: Option<&str>,
    policy: &Value,
    ledger: Option<&Value>,
    now_ms: i64,
) -> (Value, u8) {
    let clean_repo = repo.map(str::trim).unwrap_or("");
    if clean_repo.is_empty() || !is_valid_repo(clean_repo) {
        return (
            json!({
                "allowed": false, "code": "INVALID_REPO", "exitCode": EXIT_ERROR,
                "reason": "Repository must be in owner/repo format",
            }),
            EXIT_ERROR,
        );
    }
    let clean_lane = lane.unwrap_or("");
    if !VALID_LANES.contains(&clean_lane) {
        return (
            json!({
                "allowed": false, "code": "INVALID_LANE", "exitCode": EXIT_ERROR,
                "reason": format!("Lane must be one of: {}", VALID_LANES.join(", ")),
            }),
            EXIT_ERROR,
        );
    }
    if policy.get("emergencyStop").and_then(Value::as_bool) == Some(true) {
        let reason = policy
            .get("emergencyStopReason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Emergency stop is active");
        return (
            json!({
                "allowed": false, "code": "EMERGENCY_STOP_ACTIVE",
                "exitCode": EXIT_EMERGENCY_STOP, "reason": reason, "fallback": "normal",
            }),
            EXIT_EMERGENCY_STOP,
        );
    }
    if policy.get("mode").and_then(Value::as_str) != Some("fusion") {
        let mode = policy
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("normal");
        return (
            json!({
                "allowed": false, "code": "NORMAL_MODE_ACTIVE",
                "exitCode": EXIT_NORMAL_MODE, "mode": mode,
                "reason": "Current mode is normal; switch to fusion mode (`mode fusion`) before dispatching to Dots",
                "fallback": "normal",
            }),
            EXIT_NORMAL_MODE,
        );
    }

    let (canonical_repo, entry_opt) = lookup_repo_entry(policy, clean_repo);
    let repo_class = entry_opt
        .and_then(|e| e.get("class"))
        .and_then(Value::as_str)
        .or_else(|| policy.get("defaultRepoClass").and_then(Value::as_str))
        .unwrap_or("C")
        .to_ascii_uppercase();

    if repo_class == "C" || (repo_class != "A" && repo_class != "B") {
        let reason = if entry_opt.is_some() {
            "Repository is in Class C physical blacklist (zero cloud dispatch)"
        } else {
            "Unknown repository defaults to Class C (fail-closed, zero cloud dispatch)"
        };
        return (
            json!({
                "allowed": false, "code": "REPO_FORBIDDEN", "exitCode": EXIT_REPO_FORBIDDEN,
                "repo": canonical_repo, "repoClass": "C", "lane": clean_lane, "reason": reason,
            }),
            EXIT_REPO_FORBIDDEN,
        );
    }
    if repo_class == "A" && is_write_lane(clean_lane) {
        return (
            json!({
                "allowed": false, "code": "WRITE_FORBIDDEN_FOR_CLASS_A",
                "exitCode": EXIT_REPO_FORBIDDEN, "repo": canonical_repo,
                "repoClass": "A", "lane": clean_lane,
                "reason": "Class A repository allows sanitized read-only advisor/review lanes only; write lanes are forbidden",
            }),
            EXIT_REPO_FORBIDDEN,
        );
    }
    if let Some(lanes) = entry_opt
        .and_then(|e| e.get("allowedLanes"))
        .and_then(Value::as_array)
        && !lanes.iter().any(|v| v.as_str() == Some(clean_lane))
    {
        let code = if repo_class == "A" {
            "WRITE_FORBIDDEN_FOR_CLASS_A"
        } else {
            "LANE_FORBIDDEN_FOR_REPO"
        };
        return (
            json!({
                "allowed": false, "code": code, "exitCode": EXIT_REPO_FORBIDDEN,
                "repo": canonical_repo, "repoClass": repo_class, "lane": clean_lane,
                "reason": format!("Lane \"{clean_lane}\" is not permitted for {canonical_repo} (class {repo_class})"),
            }),
            EXIT_REPO_FORBIDDEN,
        );
    }
    if policy.get("quotaMode").and_then(Value::as_str) == Some("shared") && clean_lane != "advisor"
    {
        return (
            json!({
                "allowed": false, "code": "SHARED_QUOTA_ADVISOR_ONLY",
                "exitCode": EXIT_SHARED_QUOTA, "repo": canonical_repo,
                "repoClass": repo_class, "lane": clean_lane,
                "quotaMode": "shared", "effectiveConcurrency": 1,
                "reason": "Shared quota mode locks effectiveConcurrency=1 and permits read-only advisor lane only",
            }),
            EXIT_SHARED_QUOTA,
        );
    }

    let frozen_list = ledger
        .and_then(|l| l.get("frozenWriteTasks"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let is_frozen = ledger
        .and_then(|l| l.get("writeFrozen"))
        .and_then(Value::as_bool)
        == Some(true)
        || !frozen_list.is_empty();
    if is_frozen && is_write_lane(clean_lane) {
        let frozen_task_id = frozen_list
            .first()
            .and_then(|v| v.get("taskId"))
            .cloned()
            .or_else(|| ledger.and_then(|l| l.get("frozenTaskId")).cloned())
            .unwrap_or(Value::Null);
        return (
            json!({
                "allowed": false, "code": "WRITE_FROZEN_NEEDS_RECONCILE",
                "exitCode": EXIT_WRITE_FROZEN, "repo": canonical_repo,
                "repoClass": repo_class, "lane": clean_lane, "writeFrozen": true,
                "frozenTaskId": frozen_task_id, "frozenWriteTasks": frozen_list,
                "reason": "Write lane is frozen due to unverified write task(s); run `reconcile --task-id <id> --clear-freeze` after verifying remote branch",
            }),
            EXIT_WRITE_FROZEN,
        );
    }

    let wip = compute_wip_metrics(ledger, policy, now_ms);
    if clean_lane == "coding"
        && wip.get("backpressureActive").and_then(Value::as_bool) == Some(true)
    {
        let overflow = wip
            .get("overflowLane")
            .and_then(Value::as_str)
            .unwrap_or("pure-test")
            .to_owned();
        let reasons_joined = wip
            .get("backpressureReasons")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        return (
            json!({
                "allowed": false, "code": "WIP_BACKPRESSURE",
                "exitCode": EXIT_WIP_BACKPRESSURE, "repo": canonical_repo,
                "repoClass": repo_class, "lane": clean_lane,
                "suggestedLane": overflow, "wip": wip,
                "reason": format!("WIP backpressure active ({reasons_joined}); overflow to \"{overflow}\" or close pending write branches"),
            }),
            EXIT_WIP_BACKPRESSURE,
        );
    }

    let ci_isolated = entry_opt
        .and_then(|e| e.get("ciSecretIsolated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    (
        json!({
            "allowed": true, "code": "ALLOWED", "exitCode": EXIT_OK,
            "repo": canonical_repo, "repoClass": repo_class, "lane": clean_lane,
            "mode": policy.get("mode").cloned().unwrap_or(Value::Null),
            "quotaMode": policy.get("quotaMode").cloned().unwrap_or(Value::Null),
            "effectiveConcurrency": get_effective_concurrency(policy),
            "ciSecretIsolated": ci_isolated, "wip": wip,
        }),
        EXIT_OK,
    )
}
