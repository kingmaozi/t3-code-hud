//! `watch` subcommand binding verification and deadline setup for `t3-hub relay`.

use super::policy::{
    DEFAULT_READ_ONLY_TIMEOUT_MIN, VALID_LANES, is_write_lane, json_as_int, load_ledger,
    load_policy, validate_deadline_ms,
};
use super::state_merge::{RelayPaths, merge_task_state, task_state_lock_path};
use super::transport::{DotTransport, probe_dot_health_with_transport};
use super::util::{
    format_iso_utc, is_valid_repo, now_millis, parse_iso_utc, resolve_abs_path, with_state_lock,
    write_json_atomic,
};
use super::watch_loop::{WatchContext, watch_loop};
use super::{EXIT_CHANNEL_UNAVAILABLE, EXIT_ERROR, ParsedFlags, RelayError};
use serde_json::{Value, json};
use std::fs;

pub fn watch_with_transport(
    parsed: &ParsedFlags,
    paths: &RelayPaths,
    transport: &mut dyn DotTransport,
) -> Result<(Value, u8), RelayError> {
    let state_file = if parsed.has_flag("state-file") {
        parsed
            .require_string("state-file", true)?
            .unwrap_or_default()
    } else {
        return Err(RelayError::new(
            "INVALID_ARGUMENT",
            "watch requires --state-file",
            EXIT_ERROR,
        ));
    };
    let state_path = resolve_abs_path(&state_file);
    let raw_state = fs::read_to_string(&state_path)
        .map_err(|_| RelayError::new("STATE_NOT_FOUND", "State file not found", EXIT_ERROR))?;
    let mut state: Value = serde_json::from_str(&raw_state).map_err(|_| {
        RelayError::new(
            "INVALID_STATE_FILE",
            "State file is corrupt JSON",
            EXIT_ERROR,
        )
    })?;
    let Some(bound) = state.get("binding").and_then(Value::as_object) else {
        return Err(RelayError::new(
            "INVALID_STATE_BINDING",
            "State file is missing immutable binding metadata",
            EXIT_ERROR,
        ));
    };
    let bound_lane = bound
        .get("lane")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if !VALID_LANES.contains(&bound_lane.as_str()) {
        return Err(RelayError::new(
            "INVALID_LANE",
            "Bound lane in state file is invalid",
            EXIT_ERROR,
        ));
    }
    let bound_repo = bound
        .get("repo")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let bound_task_id = bound
        .get("taskId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let bound_conv = bound
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if !is_valid_repo(&bound_repo) || bound_task_id.is_empty() || bound_conv.is_empty() {
        return Err(RelayError::new(
            "INVALID_STATE_BINDING",
            "Incomplete immutable binding in state file",
            EXIT_ERROR,
        ));
    }

    if let Some(f_lane) = parsed.require_string("lane", false)?
        && f_lane != bound_lane
    {
        return Err(RelayError::new(
            "WATCH_IDENTITY_MISMATCH",
            "Cannot override bound lane during watch",
            EXIT_ERROR,
        ));
    }
    if let Some(f_repo) = parsed.require_string("repo", false)?
        && !f_repo.eq_ignore_ascii_case(&bound_repo)
    {
        return Err(RelayError::new(
            "WATCH_IDENTITY_MISMATCH",
            "Cannot override bound repo during watch",
            EXIT_ERROR,
        ));
    }
    if let Some(f_tid) = parsed.require_string("task-id", false)?
        && f_tid != bound_task_id
    {
        return Err(RelayError::new(
            "WATCH_IDENTITY_MISMATCH",
            "Cannot override bound taskId during watch",
            EXIT_ERROR,
        ));
    }
    if let Some(f_conv) = parsed.require_string("conversation", false)?
        && f_conv != bound_conv
    {
        return Err(RelayError::new(
            "WATCH_IDENTITY_MISMATCH",
            "Cannot override bound conversationId during watch",
            EXIT_ERROR,
        ));
    }
    let cli_receipt_key = parsed.require_string("receipt-key", false)?;

    let is_write = is_write_lane(&bound_lane);
    let has_dmin = parsed.has_flag("deadline-min");
    let has_dms = parsed.has_flag("deadline-ms");
    let has_ext = parsed.has_flag("extend-deadline-min");
    if (has_dmin && has_dms) || (has_ext && (has_dmin || has_dms)) {
        return Err(RelayError::new(
            "CONFLICTING_DEADLINE_FLAGS",
            "Conflicting deadline options: --deadline-min, --deadline-ms, and --extend-deadline-min are mutually exclusive",
            EXIT_ERROR,
        ));
    }
    let ext_raw = parsed.require_string("extend-deadline-min", false)?;
    if ext_raw.is_some() && is_write {
        return Ok((
            json!({
                "ok": false,
                "code": "WRITE_LANE_EXTEND_FORBIDDEN",
                "error": format!("Option --extend-deadline-min is forbidden for write lane \"{bound_lane}\""),
                "lane": bound_lane,
                "taskId": bound_task_id,
                "repo": bound_repo,
            }),
            EXIT_ERROR,
        ));
    }
    let dmin_raw = parsed.require_string("deadline-min", false)?;
    let dms_raw = parsed.require_string("deadline-ms", false)?;
    let poll_ms = parsed.parse_poll_ms(15_000)?;
    let explicit_issue = parsed.parse_optional_pos_u64("issue", "INVALID_ISSUE_NUMBER")?;
    let cli_keep_open = parsed.parse_strict_bool("keep-open", false)?;
    let cli_fetch_receipt = parsed.parse_strict_bool("fetch-receipt", false)?;

    let initial_bound_issue = state
        .get("expectedIssueNumber")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .or_else(|| {
            state
                .get("issue")
                .and_then(Value::as_u64)
                .filter(|&n| n > 0)
        });
    if let (Some(exp), Some(bound_i)) = (explicit_issue, initial_bound_issue)
        && exp != bound_i
    {
        return Err(RelayError::new(
            "WATCH_IDENTITY_MISMATCH",
            format!("Cannot override bound issue #{bound_i} with --issue {exp}"),
            EXIT_ERROR,
        ));
    }

    let policy = load_policy(&paths.policy_path)?;
    let wrt_min = policy
        .get("writeReconcileTimeoutMin")
        .and_then(Value::as_f64)
        .unwrap_or(15.0);
    let ro_min = policy
        .get("readOnlyTimeoutMin")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_READ_ONLY_TIMEOUT_MIN);
    let default_min = if is_write { wrt_min } else { ro_min };
    let extend_ms = match ext_raw.as_deref() {
        Some(raw) => Some(validate_deadline_ms(Some(raw), None, default_min)?),
        None => None,
    };
    let deadline_ms = validate_deadline_ms(dmin_raw.as_deref(), dms_raw.as_deref(), default_min)?;

    let mut locked_write_deadline = state
        .get("writeDeadlineAt")
        .and_then(Value::as_str)
        .and_then(parse_iso_utc);
    if is_write {
        let max_write_ms = (wrt_min * 60.0 * 1000.0).floor() as i64;
        if (has_dmin || has_dms) && deadline_ms > max_write_ms {
            return Ok((
                json!({
                    "ok": false,
                    "code": "WRITE_DEADLINE_EXCEEDS_POLICY",
                    "error": format!("Requested watch deadline ({deadline_ms}ms) exceeds policy writeReconcileTimeoutMin ({wrt_min}m)"),
                    "lane": bound_lane,
                    "taskId": bound_task_id,
                    "repo": bound_repo,
                }),
                EXIT_ERROR,
            ));
        }
        if let Ok(ledger_snap) = load_ledger(&paths.ledger_path)
            && let Some(wd) = ledger_snap
                .get("wip")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter().find(|w| {
                        w.get("id").and_then(Value::as_str) == Some(bound_task_id.as_str())
                            && w.get("repo")
                                .and_then(Value::as_str)
                                .is_some_and(|r| r.eq_ignore_ascii_case(&bound_repo))
                    })
                })
                .and_then(|w| w.get("writeDeadlineAt"))
                .and_then(Value::as_str)
                .and_then(parse_iso_utc)
        {
            locked_write_deadline = Some(locked_write_deadline.map_or(wd, |cur| cur.min(wd)));
        }
        if (has_dmin || has_dms)
            && let Some(lwd) = locked_write_deadline
        {
            let base_time = state
                .get("sentAtUnix")
                .and_then(json_as_int)
                .map_or_else(now_millis, |s| s * 1000);
            if base_time + deadline_ms > lwd {
                return Ok((
                    json!({
                        "ok": false,
                        "code": "WRITE_DEADLINE_EXCEEDS_POLICY",
                        "error": "Cannot extend persisted writeDeadlineAt on write lane via --deadline-min/--deadline-ms",
                        "lane": bound_lane,
                        "taskId": bound_task_id,
                        "repo": bound_repo,
                        "writeDeadlineAt": format_iso_utc(lwd),
                    }),
                    EXIT_ERROR,
                ));
            }
        }
    }

    let health = probe_dot_health_with_transport(transport, paths.dot_cli.as_deref(), 5000);
    if health.get("ready").and_then(Value::as_bool) != Some(true) {
        return Ok((
            json!({
                "ok": false,
                "code": "DOT_CHANNEL_UNAVAILABLE",
                "fallback": "normal",
                "health": health,
            }),
            EXIT_CHANNEL_UNAVAILABLE,
        ));
    }

    let mut deadline_at = 0i64;
    let state_lock = task_state_lock_path(&state_path);
    with_state_lock(&state_lock, || {
        let disk = fs::read_to_string(&state_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        state = merge_task_state(disk.as_ref(), &state, is_write);

        let mut dirty_flags = false;
        if (cli_keep_open || state.get("keepOpen").and_then(Value::as_bool) == Some(true))
            && state.get("keepOpen").and_then(Value::as_bool) != Some(true)
            && let Some(obj) = state.as_object_mut()
        {
            obj.insert("keepOpen".to_owned(), json!(true));
            dirty_flags = true;
        }
        if (cli_fetch_receipt || state.get("fetchReceipt").and_then(Value::as_bool) == Some(true))
            && state.get("fetchReceipt").and_then(Value::as_bool) != Some(true)
            && let Some(obj) = state.as_object_mut()
        {
            obj.insert("fetchReceipt".to_owned(), json!(true));
            dirty_flags = true;
        }

        let persisted_write = locked_write_deadline.or_else(|| {
            state
                .get("writeDeadlineAt")
                .and_then(Value::as_str)
                .and_then(parse_iso_utc)
        });
        let persisted_read = state.get("deadlineAt").and_then(json_as_int).or_else(|| {
            state
                .get("deadlineAtIso")
                .and_then(Value::as_str)
                .and_then(parse_iso_utc)
        });
        let persisted = if is_write {
            persisted_write
        } else {
            persisted_read.or(persisted_write)
        };
        let base_time = state
            .get("sentAtUnix")
            .and_then(json_as_int)
            .map_or_else(now_millis, |s| s * 1000);

        deadline_at = if !has_dmin && !has_dms {
            persisted.unwrap_or(base_time + deadline_ms)
        } else {
            base_time + deadline_ms
        };
        if is_write && let Some(pw) = persisted_write {
            deadline_at = deadline_at.min(pw);
        }

        if let Some(ext) = extend_ms {
            let existing = persisted.unwrap_or(deadline_at);
            let next_dead = existing.max(now_millis() + ext);
            deadline_at = next_dead;
            if let Some(obj) = state.as_object_mut() {
                obj.insert("deadlineAt".to_owned(), json!(next_dead));
                obj.insert("deadlineAtIso".to_owned(), json!(format_iso_utc(next_dead)));
                obj.insert("updatedAt".to_owned(), json!(format_iso_utc(now_millis())));
            }
            write_json_atomic(&state_path, &state, 0o600)?;
        } else if dirty_flags {
            if let Some(obj) = state.as_object_mut() {
                obj.insert("updatedAt".to_owned(), json!(format_iso_utc(now_millis())));
            }
            write_json_atomic(&state_path, &state, 0o600)?;
        }
        Ok(())
    })?;

    let expected_issue = explicit_issue.or_else(|| {
        state
            .get("expectedIssueNumber")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
    });
    let expected_receipt_key = cli_receipt_key.or_else(|| {
        state
            .get("expectedReceiptKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });
    let watch_keep_open =
        cli_keep_open || state.get("keepOpen").and_then(Value::as_bool) == Some(true);
    let watch_fetch_receipt =
        cli_fetch_receipt || state.get("fetchReceipt").and_then(Value::as_bool) == Some(true);

    let mut watch_ctx = WatchContext {
        conversation_id: &bound_conv,
        state_path: &state_path,
        lane: &bound_lane,
        task_id: &bound_task_id,
        repo: &bound_repo,
        poll_ms,
        deadline_at,
        ledger_path: &paths.ledger_path,
        lock_path: &paths.lock_path,
        expected_issue_number: expected_issue,
        expected_receipt_key: expected_receipt_key.as_deref(),
        keep_open: watch_keep_open,
        fetch_receipt: watch_fetch_receipt,
    };
    watch_loop(transport, &mut watch_ctx, &mut state)
}
