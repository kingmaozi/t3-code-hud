//! Watch loop state machine for `t3-hub relay`.

use super::policy::{add_frozen_write_task, is_write_lane, json_as_int, load_ledger, save_ledger};
use super::state_merge::persist_task_state_merged;
use super::transport::{
    DotTransport, classify_message, classify_upstream_error, compare_slack_ts,
    ingest_message_fragment, inspect_upstream_payload_error, normalize_slack_ts,
};
use super::util::{
    format_iso_utc, is_slack_ts, is_valid_repo, now_millis, parse_iso_utc, with_state_lock,
};
use super::watch_finalize::finalize_with_receipt_and_close;
use super::{
    EXIT_CHANNEL_UNAVAILABLE, EXIT_ERROR, EXIT_NEEDS_INTERACTION, EXIT_OK, EXIT_TIMEOUT, RelayError,
};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::path::Path;

pub struct WatchContext<'a> {
    pub conversation_id: &'a str,
    pub state_path: &'a Path,
    pub lane: &'a str,
    pub task_id: &'a str,
    pub repo: &'a str,
    pub poll_ms: u64,
    pub deadline_at: i64,
    pub ledger_path: &'a Path,
    pub lock_path: &'a Path,
    pub expected_issue_number: Option<u64>,
    pub expected_receipt_key: Option<&'a str>,
    pub keep_open: bool,
    pub fetch_receipt: bool,
}

fn idempotent_final_return(ctx: &WatchContext<'_>, state: &Value, fin: &Value) -> (Value, u8) {
    let mut payload = fin.clone();
    let prev_close = fin.get("issueAutoClose");
    let already_closed = prev_close
        .and_then(|c| c.get("closed"))
        .and_then(Value::as_bool)
        == Some(true)
        || state
            .get("issueAutoClose")
            .and_then(|c| c.get("closed"))
            .and_then(Value::as_bool)
            == Some(true);
    let skipped = if already_closed {
        "ALREADY_CLOSED"
    } else if state
        .get("issueAutoClose")
        .and_then(|c| c.get("status"))
        .and_then(Value::as_str)
        == Some("closing")
    {
        "ALREADY_CLAIMED"
    } else {
        prev_close
            .and_then(|c| c.get("skippedReason"))
            .and_then(Value::as_str)
            .unwrap_or("ALREADY_FINALIZED")
    };
    if let Some(obj) = payload.as_object_mut() {
        obj.insert(
            "issueAutoClose".to_owned(),
            json!({
                "attempted": false,
                "closed": already_closed,
                "skippedReason": skipped,
                "error": prev_close.and_then(|c| c.get("error")).cloned().unwrap_or(Value::Null),
                "repo": if is_valid_repo(ctx.repo) { json!(ctx.repo) } else { Value::Null },
                "issueNumber": ctx.expected_issue_number,
            }),
        );
    }
    (payload, EXIT_OK)
}

fn handle_timeout(
    ctx: &WatchContext<'_>,
    state: &mut Value,
    is_write: bool,
) -> Result<(Value, u8), RelayError> {
    let seen_count = state
        .get("messages")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if is_write {
        let frozen_snap = with_state_lock(ctx.lock_path, || {
            let mut ledger = load_ledger(ctx.ledger_path)?;
            add_frozen_write_task(
                &mut ledger,
                ctx.task_id,
                ctx.repo,
                Some(ctx.conversation_id),
                "WRITE_RECONCILE_TIMEOUT",
                None,
            );
            save_ledger(ctx.ledger_path, &mut ledger)?;
            Ok(ledger
                .get("frozenWriteTasks")
                .cloned()
                .unwrap_or_else(|| json!([])))
        })?;
        let out = json!({
            "ok": false,
            "status": "WRITE_TIMEOUT_FROZEN",
            "code": "WRITE_TIMEOUT_FROZEN",
            "writeFrozen": true,
            "frozenTaskId": ctx.task_id,
            "frozenWriteTasks": frozen_snap,
            "conversationId": ctx.conversation_id,
            "taskId": ctx.task_id,
            "repo": ctx.repo,
            "lane": ctx.lane,
            "deadlineAtIso": format_iso_utc(ctx.deadline_at),
            "messagesSeen": seen_count,
            "stateFile": ctx.state_path.to_string_lossy(),
            "hint": "写单超时未收到可核实最终回执，已自动加入冻结对账队列；核实远端分支后请执行 reconcile --task-id <id> --clear-freeze",
        });
        if let Some(obj) = state.as_object_mut() {
            obj.insert("timeout".to_owned(), out.clone());
        }
        let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
        return Ok((out, EXIT_TIMEOUT));
    }

    let out = json!({
        "ok": false,
        "status": "TIMEOUT",
        "code": "TIMEOUT",
        "writeFrozen": false,
        "conversationId": ctx.conversation_id,
        "taskId": ctx.task_id,
        "repo": ctx.repo,
        "lane": ctx.lane,
        "deadlineAtIso": format_iso_utc(ctx.deadline_at),
        "messagesSeen": seen_count,
        "stateFile": ctx.state_path.to_string_lossy(),
    });
    if let Some(obj) = state.as_object_mut() {
        obj.insert("timeout".to_owned(), out.clone());
    }
    let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
    Ok((out, EXIT_TIMEOUT))
}

struct UpstreamErrReport<'a> {
    blocked: bool,
    status_non_blocked: &'a str,
    upstream_state: Option<&'a str>,
    upstream_code: &'a str,
    upstream_reason: &'a str,
}

fn record_upstream_error(
    ctx: &WatchContext<'_>,
    state: &mut Value,
    is_write: bool,
    rep: UpstreamErrReport<'_>,
) -> Result<(Value, u8), RelayError> {
    let exit_code = if rep.blocked {
        EXIT_CHANNEL_UNAVAILABLE
    } else {
        EXIT_ERROR
    };
    let mut out = json!({
        "ok": false,
        "status": if rep.blocked { "DOT_CHANNEL_BLOCKED" } else { rep.status_non_blocked },
        "code": if rep.blocked { "DOT_CHANNEL_BLOCKED" } else { rep.upstream_code },
        "upstreamCode": rep.upstream_code,
        "upstreamReason": rep.upstream_reason,
        "fallback": if rep.blocked { json!("normal") } else { Value::Null },
        "conversationId": ctx.conversation_id,
        "taskId": ctx.task_id,
        "repo": ctx.repo,
        "lane": ctx.lane,
        "stateFile": ctx.state_path.to_string_lossy(),
    });
    if let (Some(us), Some(obj)) = (rep.upstream_state, out.as_object_mut()) {
        obj.insert("upstreamState".to_owned(), json!(us));
    }
    if let Some(obj) = state.as_object_mut() {
        obj.insert("lastError".to_owned(), out.clone());
    }
    let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
    Ok((out, exit_code))
}

fn finalize_write_lane_check(
    ctx: &WatchContext<'_>,
    state: &Value,
    final_iso: &str,
) -> Result<Option<(i64, Value)>, RelayError> {
    with_state_lock(ctx.lock_path, || {
        let mut ledger = load_ledger(ctx.ledger_path)?;
        let now_ms = now_millis();
        let already_frozen = ledger
            .get("frozenWriteTasks")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|ft| {
                    ft.get("taskId").and_then(Value::as_str) == Some(ctx.task_id)
                        && ft
                            .get("repo")
                            .and_then(Value::as_str)
                            .is_some_and(|r| r.eq_ignore_ascii_case(ctx.repo))
                })
            });
        let item_idx = ledger.get("wip").and_then(Value::as_array).and_then(|arr| {
            arr.iter().position(|w| {
                w.get("id").and_then(Value::as_str) == Some(ctx.task_id)
                    && w.get("repo")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r.eq_ignore_ascii_case(ctx.repo))
            })
        });
        let locked_deadline_ms = item_idx
            .and_then(|i| {
                ledger
                    .get("wip")?
                    .get(i)?
                    .get("writeDeadlineAt")?
                    .as_str()
                    .and_then(parse_iso_utc)
            })
            .or_else(|| {
                state
                    .get("writeDeadlineAt")
                    .and_then(Value::as_str)
                    .and_then(parse_iso_utc)
            })
            .unwrap_or(ctx.deadline_at);

        if already_frozen || now_ms > locked_deadline_ms {
            let now_iso = format_iso_utc(now_ms);
            add_frozen_write_task(
                &mut ledger,
                ctx.task_id,
                ctx.repo,
                Some(ctx.conversation_id),
                "WRITE_RECONCILE_TIMEOUT",
                Some(&now_iso),
            );
            save_ledger(ctx.ledger_path, &mut ledger)?;
            return Ok(Some((
                locked_deadline_ms,
                ledger
                    .get("frozenWriteTasks")
                    .cloned()
                    .unwrap_or_else(|| json!([])),
            )));
        }
        if let Some(i) = item_idx
            && let Some(item) = ledger
                .get_mut("wip")
                .and_then(Value::as_array_mut)
                .and_then(|a| a.get_mut(i))
            && let Some(obj) = item.as_object_mut()
        {
            obj.insert("finalVerified".to_owned(), json!(true));
            obj.insert("finalVerifiedAt".to_owned(), json!(final_iso));
            save_ledger(ctx.ledger_path, &mut ledger)?;
        }
        Ok(None)
    })
}

pub fn watch_loop(
    transport: &mut dyn DotTransport,
    ctx: &mut WatchContext<'_>,
    state: &mut Value,
) -> Result<(Value, u8), RelayError> {
    let is_write = is_write_lane(ctx.lane);

    if let Some(fin) = state
        .get("final")
        .filter(|v| {
            v.get("ok").and_then(Value::as_bool) == Some(true)
                && v.get("status").and_then(Value::as_str) == Some("FINAL")
        })
        .cloned()
    {
        let wants_receipt =
            ctx.fetch_receipt || state.get("fetchReceipt").and_then(Value::as_bool) == Some(true);
        let already_verified = fin.get("receiptVerified").and_then(Value::as_bool) == Some(true);
        if wants_receipt && !already_verified {
            let msg_entry = fin.get("message").cloned().unwrap_or(Value::Null);
            let msg_text = msg_entry
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let final_iso = fin
                .get("finalIso")
                .and_then(Value::as_str)
                .map_or_else(|| format_iso_utc(now_millis()), str::to_owned);
            let elapsed_s = fin.get("elapsedS").and_then(json_as_int);
            return finalize_with_receipt_and_close(
                ctx, state, is_write, &msg_text, msg_entry, final_iso, elapsed_s,
            );
        }
        return Ok(idempotent_final_return(ctx, state, &fin));
    }

    if state
        .get("messageBuffers")
        .and_then(Value::as_object)
        .is_none()
        && let Some(obj) = state.as_object_mut()
    {
        obj.insert("messageBuffers".to_owned(), Value::Object(Map::new()));
    }
    let mut cursor: Option<String> = state
        .get("cursor")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let after_ts: Option<String> = state.get("afterTs").and_then(normalize_slack_ts);

    loop {
        let mut remaining = ctx.deadline_at - now_millis();
        if remaining <= 0 {
            if !is_write {
                let merged = persist_task_state_merged(ctx.state_path, state, false)?;
                if let Some(d) = merged.get("deadlineAt").and_then(json_as_int)
                    && d > ctx.deadline_at
                {
                    ctx.deadline_at = d;
                }
            }
            remaining = ctx.deadline_at - now_millis();
            if remaining <= 0 {
                return handle_timeout(ctx, state, is_write);
            }
        }

        let fetch_timeout = remaining.clamp(100, 10_000) as u64;
        let data = match transport.chat_messages(
            ctx.conversation_id,
            cursor.as_deref(),
            10,
            fetch_timeout,
        ) {
            Ok(v) => v,
            Err(err) => {
                let info = classify_upstream_error(
                    Some(&err.code),
                    Some(&err.message),
                    err.upstream.as_ref(),
                );
                return record_upstream_error(
                    ctx,
                    state,
                    is_write,
                    UpstreamErrReport {
                        blocked: err.is_channel_blocked || info.is_channel_blocked,
                        status_non_blocked: "MESSAGES_FETCH_ERROR",
                        upstream_state: info.upstream_state.as_deref(),
                        upstream_code: &info.upstream_code,
                        upstream_reason: &info.upstream_reason,
                    },
                );
            }
        };

        let check = inspect_upstream_payload_error(&data, "chatMessages");
        if check.is_error {
            return record_upstream_error(
                ctx,
                state,
                is_write,
                UpstreamErrReport {
                    blocked: check.is_channel_blocked,
                    status_non_blocked: "MESSAGES_FETCH_ERROR",
                    upstream_state: check.upstream_state.as_deref(),
                    upstream_code: &check.upstream_code,
                    upstream_reason: &check.upstream_reason,
                },
            );
        }

        if let Some(cur) = data
            .get("cursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            cursor = Some(cur.to_owned());
            if let Some(obj) = state.as_object_mut() {
                obj.insert("cursor".to_owned(), json!(cur));
            }
        }

        let msgs = data
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for m in &msgs {
            if let (Some(ats), Some(mts)) = (
                after_ts.as_deref(),
                m.get("ts").and_then(normalize_slack_ts),
            ) && compare_slack_ts(&mts, ats) != Ordering::Greater
            {
                continue;
            }

            let (buf_ts, ready) = {
                let Some(bmap) = state
                    .as_object_mut()
                    .and_then(|o| o.get_mut("messageBuffers"))
                    .and_then(Value::as_object_mut)
                else {
                    continue;
                };
                ingest_message_fragment(bmap, m)
            };
            let should_update_last = state
                .get("lastTs")
                .and_then(normalize_slack_ts)
                .is_none_or(|prev| compare_slack_ts(&buf_ts, &prev) == Ordering::Greater);
            if should_update_last && let Some(obj) = state.as_object_mut() {
                obj.insert("lastTs".to_owned(), json!(buf_ts));
            }
            let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
            if !ready {
                continue;
            }

            let (buf_text, buf_author) = {
                let Some(bobj) = state
                    .get_mut("messageBuffers")
                    .and_then(Value::as_object_mut)
                    .and_then(|map| map.get_mut(&buf_ts))
                    .and_then(Value::as_object_mut)
                else {
                    continue;
                };
                let t = bobj
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let a = bobj.get("author").cloned().unwrap_or(Value::Null);
                bobj.insert("lastClassifiedText".to_owned(), json!(t));
                (t, a)
            };

            let fetched_at = format_iso_utc(now_millis());
            let kind = classify_message(&buf_text, ctx.lane);
            let entry = json!({
                "ts": buf_ts,
                "author": buf_author,
                "text": buf_text,
                "kind": kind,
                "fetchedAt": fetched_at,
            });
            let preview: String = buf_text.chars().take(200).collect();
            if let Some(arr) = state.get_mut("messages").and_then(Value::as_array_mut) {
                arr.push(entry.clone());
            }
            if let Some(arr) = state
                .get_mut("classifications")
                .and_then(Value::as_array_mut)
            {
                arr.push(json!({
                    "ts": buf_ts,
                    "kind": kind,
                    "fetchedAt": fetched_at,
                    "preview": preview,
                }));
            }
            let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;

            if kind == "FINAL" {
                let final_at = now_millis();
                let final_iso = format_iso_utc(final_at);
                let elapsed_s = state
                    .get("sentAtUnix")
                    .and_then(json_as_int)
                    .map(|sent| ((final_at / 1000) - sent).max(0));

                if is_write
                    && let Some((dead_ms, frozen_tasks)) =
                        finalize_write_lane_check(ctx, state, &final_iso)?
                {
                    let seen_count = state
                        .get("messages")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    let out = json!({
                        "ok": false,
                        "status": "WRITE_TIMEOUT_FROZEN",
                        "code": "WRITE_TIMEOUT_FROZEN",
                        "writeFrozen": true,
                        "frozenTaskId": ctx.task_id,
                        "frozenWriteTasks": frozen_tasks,
                        "conversationId": ctx.conversation_id,
                        "taskId": ctx.task_id,
                        "repo": ctx.repo,
                        "lane": ctx.lane,
                        "deadlineAtIso": format_iso_utc(dead_ms),
                        "messagesSeen": seen_count,
                        "stateFile": ctx.state_path.to_string_lossy(),
                        "hint": "写单收到迟到回执时已超过写单死线，已自动冻结对账；核实远端分支后请执行 reconcile --task-id <id> --clear-freeze",
                    });
                    if let Some(obj) = state.as_object_mut() {
                        obj.insert("timeout".to_owned(), out.clone());
                    }
                    let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
                    return Ok((out, EXIT_TIMEOUT));
                }

                return finalize_with_receipt_and_close(
                    ctx, state, is_write, &buf_text, entry, final_iso, elapsed_s,
                );
            }

            if kind == "NEEDS_INTERACTION" || kind == "HUMAN_GATE_REQUIRED" {
                let hint = if kind == "HUMAN_GATE_REQUIRED" {
                    "检测到真实云端人工审批/人工介入，协调器严禁自动回复，请用户亲自处理或切回 normal 模式"
                } else {
                    "检测到澄清问题，请沿同一 conversation 用新幂等键回复后使用 watch 继续盯盘"
                };
                let out = json!({
                    "ok": false,
                    "status": kind,
                    "code": kind,
                    "conversationId": ctx.conversation_id,
                    "taskId": ctx.task_id,
                    "repo": ctx.repo,
                    "lane": ctx.lane,
                    "sentAtIso": state.get("sentAtIso").cloned().unwrap_or(Value::Null),
                    "message": entry,
                    "stateFile": ctx.state_path.to_string_lossy(),
                    "hint": hint,
                });
                if let Some(obj) = state.as_object_mut() {
                    obj.insert("pendingInteraction".to_owned(), out.clone());
                }
                let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
                return Ok((out, EXIT_NEEDS_INTERACTION));
            }
        }

        let mut remaining_wait = ctx.deadline_at - now_millis();
        if remaining_wait <= 0 {
            if !is_write {
                let merged = persist_task_state_merged(ctx.state_path, state, false)?;
                if let Some(d) = merged.get("deadlineAt").and_then(json_as_int)
                    && d > ctx.deadline_at
                {
                    ctx.deadline_at = d;
                }
            }
            remaining_wait = ctx.deadline_at - now_millis();
            if remaining_wait <= 0 {
                return handle_timeout(ctx, state, is_write);
            }
        }

        let wait_ms = (remaining_wait as u64).min(ctx.poll_ms).clamp(1, 60_000);
        let wait_after = after_ts.as_deref().filter(|s| is_slack_ts(s));
        let wait_resp = match transport.chat_wait(ctx.conversation_id, wait_after, wait_ms) {
            Ok(v) => v,
            Err(err) => {
                let info = classify_upstream_error(
                    Some(&err.code),
                    Some(&err.message),
                    err.upstream.as_ref(),
                );
                return record_upstream_error(
                    ctx,
                    state,
                    is_write,
                    UpstreamErrReport {
                        blocked: err.is_channel_blocked || info.is_channel_blocked,
                        status_non_blocked: "WAIT_ERROR",
                        upstream_state: info.upstream_state.as_deref(),
                        upstream_code: &info.upstream_code,
                        upstream_reason: &info.upstream_reason,
                    },
                );
            }
        };

        let wait_check = inspect_upstream_payload_error(&wait_resp, "chatWait");
        if wait_check.is_error {
            return record_upstream_error(
                ctx,
                state,
                is_write,
                UpstreamErrReport {
                    blocked: wait_check.is_channel_blocked,
                    status_non_blocked: "WAIT_ERROR",
                    upstream_state: wait_check.upstream_state.as_deref(),
                    upstream_code: &wait_check.upstream_code,
                    upstream_reason: &wait_check.upstream_reason,
                },
            );
        }
    }
}
