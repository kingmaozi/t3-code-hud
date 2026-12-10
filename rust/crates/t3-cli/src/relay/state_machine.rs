//! `dispatch` state machine (`t3-dots-task-state/1`) and CLI entrypoints for `dispatch`/`watch`.

pub use super::state_merge::RelayPaths;
pub use super::watch_cmd::watch_with_transport;

use super::dispatch_reserve::{ReservationInput, ReserveOutcome, reserve_dispatch_slot};
use super::ledger::{freeze_write_task_locked, release_tentative_wip};
use super::policy::{
    DEFAULT_READ_ONLY_TIMEOUT_MIN, is_write_lane, load_ledger, load_policy, save_ledger,
    validate_deadline_ms,
};
use super::secrets::scan_secrets;
use super::state_merge::persist_task_state_merged;
use super::transport::{
    CliDotTransport, DotTransport, classify_upstream_error, normalize_slack_ts,
    probe_dot_health_with_transport,
};
use super::util::{
    format_iso_utc, now_millis, parse_iso_utc, resolve_abs_path, sanitize_short_reason, sha256_hex,
    with_state_lock,
};
use super::watch_loop::{WatchContext, watch_loop};
use super::{
    EXIT_CHANNEL_UNAVAILABLE, EXIT_EMERGENCY_STOP, EXIT_ERROR, EXIT_OK, EXIT_SECRET_DETECTED,
    EXIT_TIMEOUT, ParsedFlags, RelayError,
};
use serde_json::{Value, json};
use std::fs;

fn sanitize_task_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

pub fn dispatch_with_transport(
    parsed: &ParsedFlags,
    paths: &RelayPaths,
    transport: &mut dyn DotTransport,
) -> Result<(Value, u8), RelayError> {
    let repo = parsed.get_str("repo").unwrap_or("");
    let lane = parsed.get_str("lane").unwrap_or("");
    let message_file = parsed.get_str("message-file").unwrap_or("");
    let key = parsed.get_str("key").unwrap_or("");
    if repo.is_empty() || lane.is_empty() || message_file.is_empty() || key.is_empty() {
        return Err(RelayError::new(
            "INVALID_ARGUMENT",
            "dispatch requires --repo, --lane, --message-file, and --key",
            EXIT_ERROR,
        ));
    }
    if parsed.has_flag("extend-deadline-min") {
        return Err(RelayError::new(
            "INVALID_FLAG_FOR_COMMAND",
            "Option --extend-deadline-min is only allowed with the watch command (read-only lanes)",
            EXIT_ERROR,
        ));
    }
    if parsed.has_flag("deadline-min") && parsed.has_flag("deadline-ms") {
        return Err(RelayError::new(
            "CONFLICTING_DEADLINE_FLAGS",
            "Cannot specify both --deadline-min and --deadline-ms",
            EXIT_ERROR,
        ));
    }
    let deadline_min_raw = parsed.require_string("deadline-min", false)?;
    let deadline_ms_raw = parsed.require_string("deadline-ms", false)?;
    let poll_ms = parsed.parse_poll_ms(15_000)?;
    let explicit_issue = parsed.parse_optional_pos_u64("issue", "INVALID_ISSUE_NUMBER")?;
    let keep_open = parsed.parse_strict_bool("keep-open", false)?;
    let fetch_receipt = parsed.parse_strict_bool("fetch-receipt", false)?;
    let send_only = parsed.parse_strict_bool("send-only", false)?;

    let preview_policy = load_policy(&paths.policy_path)?;
    let is_write = is_write_lane(lane);
    let wrt_min = preview_policy
        .get("writeReconcileTimeoutMin")
        .and_then(Value::as_f64)
        .unwrap_or(15.0);
    let ro_min = preview_policy
        .get("readOnlyTimeoutMin")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_READ_ONLY_TIMEOUT_MIN);
    let default_deadline_min = if is_write { wrt_min } else { ro_min };
    let deadline_ms = validate_deadline_ms(
        deadline_min_raw.as_deref(),
        deadline_ms_raw.as_deref(),
        default_deadline_min,
    )?;
    if is_write {
        let max_write_ms = (wrt_min * 60.0 * 1000.0).floor() as i64;
        if deadline_ms > max_write_ms {
            return Ok((
                json!({
                    "ok": false,
                    "code": "WRITE_DEADLINE_EXCEEDS_POLICY",
                    "error": format!("Requested write deadline ({deadline_ms}ms) exceeds policy writeReconcileTimeoutMin ({wrt_min}m / {max_write_ms}ms)"),
                    "lane": lane,
                    "maxWriteDeadlineMs": max_write_ms,
                }),
                EXIT_ERROR,
            ));
        }
    }

    let abs_msg_file = resolve_abs_path(message_file);
    let raw_bytes = fs::read(&abs_msg_file)
        .map_err(|_| RelayError::new("FILE_NOT_FOUND", "Message file not found", EXIT_ERROR))?;
    let message_text = String::from_utf8_lossy(&raw_bytes).into_owned();
    let payload_sha256 = sha256_hex(&raw_bytes);
    let secret_res = scan_secrets(&message_text)?;
    if !secret_res.ok {
        return Ok((
            json!({
                "ok": false,
                "code": secret_res.code,
                "findings": secret_res.findings_json(),
            }),
            EXIT_SECRET_DETECTED,
        ));
    }

    let task_id = parsed
        .require_string("task-id", false)?
        .unwrap_or_else(|| key.to_owned());
    let safe_task_id = sanitize_task_id(&task_id);
    let conv_flag = parsed.require_string("conversation", false)?;
    let state_file_flag = parsed.require_string("state-file", false)?;
    let branch_flag = parsed.require_string("branch", false)?;
    let receipt_key_flag = parsed.require_string("receipt-key", false)?;

    let mut reservation = match reserve_dispatch_slot(&ReservationInput {
        paths,
        repo,
        lane,
        key,
        task_id: &task_id,
        safe_task_id: &safe_task_id,
        is_write,
        deadline_ms,
        raw_bytes: &raw_bytes,
        message_text: &message_text,
        payload_sha256: &payload_sha256,
        explicit_issue,
        keep_open,
        fetch_receipt,
        conv_flag: conv_flag.as_deref(),
        state_file_flag: state_file_flag.as_deref(),
        branch_flag: branch_flag.as_deref(),
        receipt_key_flag: receipt_key_flag.as_deref(),
    })? {
        ReserveOutcome::Reserved(r) => *r,
        ReserveOutcome::Rejected(rejected) => return Ok(rejected),
    };

    let release_tentative = |reserved: bool, canonical_repo: &str| -> Result<(), RelayError> {
        if !is_write || !reserved {
            return Ok(());
        }
        release_tentative_wip(
            &paths.lock_path,
            &paths.ledger_path,
            &task_id,
            canonical_repo,
        )
    };

    let health = probe_dot_health_with_transport(transport, paths.dot_cli.as_deref(), 5000);
    if health.get("ready").and_then(Value::as_bool) != Some(true) {
        if let Err(rerr) =
            release_tentative(reservation.reserved_new_wip, &reservation.canonical_repo)
        {
            return Ok((
                json!({
                    "ok": false,
                    "code": rerr.code,
                    "error": sanitize_short_reason(&rerr.message, 300),
                    "upstreamCode": "DOT_CHANNEL_UNAVAILABLE",
                    "fallback": "normal",
                    "health": health,
                }),
                rerr.exit_code,
            ));
        }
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

    let stop_reason = with_state_lock(&paths.lock_path, || {
        let latest = load_policy(&paths.policy_path)?;
        if latest.get("emergencyStop").and_then(Value::as_bool) == Some(true) {
            let reason = latest
                .get("emergencyStopReason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Emergency stop is active")
                .to_owned();
            return Ok(Some(reason));
        }
        Ok(None)
    })?;
    if let Some(reason) = stop_reason {
        if let Err(rerr) =
            release_tentative(reservation.reserved_new_wip, &reservation.canonical_repo)
        {
            return Ok((
                json!({
                    "ok": false,
                    "code": rerr.code,
                    "error": sanitize_short_reason(&rerr.message, 300),
                    "upstreamCode": "EMERGENCY_STOP_ACTIVE",
                    "reason": reason,
                    "fallback": "normal",
                }),
                rerr.exit_code,
            ));
        }
        return Ok((
            json!({
                "ok": false,
                "code": "EMERGENCY_STOP_ACTIVE",
                "reason": reason,
                "fallback": "normal",
            }),
            EXIT_EMERGENCY_STOP,
        ));
    }

    let sent_before = now_millis();
    let send_timeout = deadline_ms.clamp(2_000, 30_000) as u64;
    let send_resp = match transport.chat_send(
        &reservation.snapshot_path,
        &message_text,
        key,
        reservation.requested_conv.as_deref(),
        send_timeout,
    ) {
        Ok(v) => v,
        Err(err) => {
            let info =
                classify_upstream_error(Some(&err.code), Some(&err.message), err.upstream.as_ref());
            if err.is_channel_blocked || info.is_channel_blocked {
                if let Err(rerr) =
                    release_tentative(reservation.reserved_new_wip, &reservation.canonical_repo)
                {
                    return Ok((
                        json!({
                            "ok": false,
                            "code": rerr.code,
                            "error": sanitize_short_reason(&rerr.message, 300),
                            "upstreamCode": info.upstream_code,
                            "upstreamReason": info.upstream_reason,
                            "fallback": "normal",
                        }),
                        rerr.exit_code,
                    ));
                }
                return Ok((
                    json!({
                        "ok": false,
                        "code": "DOT_CHANNEL_BLOCKED",
                        "upstreamCode": info.upstream_code,
                        "upstreamReason": info.upstream_reason,
                        "fallback": "normal",
                    }),
                    EXIT_CHANNEL_UNAVAILABLE,
                ));
            }
            if is_write
                && let Err(ferr) = freeze_write_task_locked(
                    &paths.lock_path,
                    &paths.ledger_path,
                    &task_id,
                    &reservation.canonical_repo,
                    reservation.requested_conv.as_deref(),
                    &format!("DELIVERY_UNKNOWN:{}", info.upstream_code),
                )
            {
                return Ok((
                    json!({
                        "ok": false,
                        "code": ferr.code,
                        "error": sanitize_short_reason(&ferr.message, 300),
                        "deliveryCode": "DELIVERY_UNKNOWN",
                        "upstreamCode": info.upstream_code,
                        "upstreamReason": info.upstream_reason,
                        "writeFrozen": false,
                        "taskId": task_id,
                        "repo": reservation.canonical_repo,
                    }),
                    ferr.exit_code,
                ));
            }
            return Ok((
                json!({
                    "ok": false,
                    "code": "DELIVERY_UNKNOWN",
                    "upstreamCode": info.upstream_code,
                    "upstreamReason": info.upstream_reason,
                    "writeFrozen": is_write,
                    "taskId": task_id,
                    "repo": reservation.canonical_repo,
                }),
                EXIT_TIMEOUT,
            ));
        }
    };

    if send_resp.get("state").and_then(Value::as_str) == Some("blocked") {
        let info = classify_upstream_error(None, None, Some(&send_resp));
        if let Err(rerr) =
            release_tentative(reservation.reserved_new_wip, &reservation.canonical_repo)
        {
            return Ok((
                json!({
                    "ok": false,
                    "code": rerr.code,
                    "error": sanitize_short_reason(&rerr.message, 300),
                    "upstreamState": "blocked",
                    "upstreamCode": info.upstream_code,
                    "upstreamReason": info.upstream_reason,
                    "fallback": "normal",
                }),
                rerr.exit_code,
            ));
        }
        return Ok((
            json!({
                "ok": false,
                "code": "DOT_CHANNEL_BLOCKED",
                "upstreamState": "blocked",
                "upstreamCode": info.upstream_code,
                "upstreamReason": info.upstream_reason,
                "fallback": "normal",
            }),
            EXIT_CHANNEL_UNAVAILABLE,
        ));
    }

    let confirmed_conv = send_resp
        .get("conversationId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if send_resp.get("state").and_then(Value::as_str) != Some("confirmed")
        || confirmed_conv.is_none()
    {
        let info = classify_upstream_error(None, None, Some(&send_resp));
        let raw_state = send_resp
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("UNCONFIRMED");
        let upstream_state = send_resp
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if is_write
            && let Err(ferr) = freeze_write_task_locked(
                &paths.lock_path,
                &paths.ledger_path,
                &task_id,
                &reservation.canonical_repo,
                confirmed_conv.or(reservation.requested_conv.as_deref()),
                &format!("DELIVERY_UNKNOWN:{raw_state}"),
            )
        {
            return Ok((
                json!({
                    "ok": false,
                    "code": ferr.code,
                    "error": sanitize_short_reason(&ferr.message, 300),
                    "deliveryCode": "DELIVERY_UNKNOWN",
                    "upstreamState": upstream_state,
                    "upstreamCode": info.upstream_code,
                    "upstreamReason": info.upstream_reason,
                    "writeFrozen": false,
                    "taskId": task_id,
                    "repo": reservation.canonical_repo,
                }),
                ferr.exit_code,
            ));
        }
        return Ok((
            json!({
                "ok": false,
                "code": "DELIVERY_UNKNOWN",
                "upstreamState": upstream_state,
                "upstreamCode": info.upstream_code,
                "upstreamReason": info.upstream_reason,
                "writeFrozen": is_write,
                "taskId": task_id,
                "repo": reservation.canonical_repo,
            }),
            EXIT_TIMEOUT,
        ));
    }

    let conversation_id = confirmed_conv.unwrap_or("").to_owned();
    let sent_at_unix = sent_before / 1000;
    let sent_at_iso = format_iso_utc(sent_before);
    let after_ts = send_resp
        .get("messageTs")
        .and_then(normalize_slack_ts)
        .or_else(|| send_resp.get("ts").and_then(normalize_slack_ts))
        .or_else(|| send_resp.get("afterTs").and_then(normalize_slack_ts))
        .unwrap_or_else(|| format!("{sent_at_unix}.000000"));

    let mut deadline_at = sent_before + deadline_ms;
    let mut write_deadline_at = if is_write {
        Some(format_iso_utc(deadline_at))
    } else {
        None
    };

    with_state_lock(&paths.lock_path, || {
        if is_write {
            let mut ledger = load_ledger(&paths.ledger_path)?;
            if let Some(item) = ledger
                .get_mut("wip")
                .and_then(Value::as_array_mut)
                .and_then(|arr| {
                    arr.iter_mut().find(|w| {
                        w.get("id").and_then(Value::as_str) == Some(task_id.as_str())
                            && w.get("repo").and_then(Value::as_str).is_some_and(|r| {
                                r.eq_ignore_ascii_case(&reservation.canonical_repo)
                            })
                    })
                })
                && let Some(obj) = item.as_object_mut()
            {
                obj.insert("conversationId".to_owned(), json!(conversation_id));
                let already_confirmed =
                    obj.get("reservationState").and_then(Value::as_str) == Some("confirmed");
                if reservation.locked_existing_write_deadline.is_some() || already_confirmed {
                    let locked_iso = obj
                        .get("writeDeadlineAt")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| reservation.locked_existing_write_deadline.clone())
                        .or_else(|| write_deadline_at.clone());
                    if let Some(ref iso) = locked_iso
                        && let Some(ms) = parse_iso_utc(iso)
                    {
                        deadline_at = ms;
                        write_deadline_at = Some(iso.clone());
                    }
                } else {
                    obj.insert("reservationState".to_owned(), json!("confirmed"));
                    obj.insert("writeDeadlineAt".to_owned(), json!(write_deadline_at));
                }
                save_ledger(&paths.ledger_path, &mut ledger)?;
            }
        }
        if let Some(obj) = reservation.state.as_object_mut() {
            obj.insert("conversationId".to_owned(), json!(conversation_id));
            if let Some(b) = obj.get_mut("binding").and_then(Value::as_object_mut) {
                b.insert("conversationId".to_owned(), json!(conversation_id));
            }
            obj.insert(
                "sendResponse".to_owned(),
                json!({
                    "state": "confirmed",
                    "conversationId": conversation_id,
                    "replayed": send_resp.get("replayed").and_then(Value::as_bool).unwrap_or(false),
                    "ts": after_ts,
                }),
            );
            obj.insert("sentAtUnix".to_owned(), json!(sent_at_unix));
            obj.insert("sentAtIso".to_owned(), json!(sent_at_iso));
            obj.insert("afterTs".to_owned(), json!(after_ts));
            obj.insert("deadlineAt".to_owned(), json!(deadline_at));
            obj.insert(
                "deadlineAtIso".to_owned(),
                json!(format_iso_utc(deadline_at)),
            );
            obj.insert("writeDeadlineAt".to_owned(), json!(write_deadline_at));
        }
        let _ =
            persist_task_state_merged(&reservation.state_path, &mut reservation.state, is_write)?;
        Ok(())
    })?;

    if send_only {
        return Ok((
            json!({
                "ok": true,
                "status": "SENT",
                "code": "SENT",
                "conversationId": conversation_id,
                "taskId": task_id,
                "repo": reservation.canonical_repo,
                "lane": lane,
                "branch": if is_write { json!(reservation.target_branch) } else { Value::Null },
                "afterTs": after_ts,
                "deadlineAtIso": format_iso_utc(deadline_at),
                "writeDeadlineAt": write_deadline_at,
                "payloadSha256": payload_sha256,
                "stateFile": reservation.state_path.to_string_lossy(),
            }),
            EXIT_OK,
        ));
    }

    let expected_issue = reservation
        .state
        .get("expectedIssueNumber")
        .and_then(Value::as_u64);
    let expected_receipt_key = reservation
        .state
        .get("expectedReceiptKey")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut watch_ctx = WatchContext {
        conversation_id: &conversation_id,
        state_path: &reservation.state_path,
        lane,
        task_id: &task_id,
        repo: &reservation.canonical_repo,
        poll_ms,
        deadline_at,
        ledger_path: &paths.ledger_path,
        lock_path: &paths.lock_path,
        expected_issue_number: expected_issue,
        expected_receipt_key: expected_receipt_key.as_deref(),
        keep_open: reservation.effective_keep_open,
        fetch_receipt: reservation.effective_fetch_receipt,
    };
    watch_loop(transport, &mut watch_ctx, &mut reservation.state)
}

pub fn cmd_dispatch(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let paths = RelayPaths::from_env();
    let mut transport = CliDotTransport::from_env(paths.dot_cli.as_deref());
    dispatch_with_transport(parsed, &paths, &mut transport)
}

pub fn cmd_watch(parsed: &ParsedFlags) -> Result<(Value, u8), RelayError> {
    let paths = RelayPaths::from_env();
    let mut transport = CliDotTransport::from_env(paths.dot_cli.as_deref());
    watch_with_transport(parsed, &paths, &mut transport)
}
