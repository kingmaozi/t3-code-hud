//! Locked dispatch slot reservation, policy deadline re-verification, and state binding.

use super::policy::{
    apply_expired_write_deadlines, check_repo_policy, load_ledger, load_policy, save_ledger,
};
use super::state_merge::RelayPaths;
use super::transport::extract_target_issue_number;
use super::util::{
    format_iso_utc, now_millis, resolve_abs_path, resolve_publish_journal_path,
    resolve_task_state_path, slugify_segment, with_state_lock, write_file_atomic,
    write_json_atomic,
};
use super::{EXIT_ERROR, RelayError};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

pub struct ReservationInput<'a> {
    pub paths: &'a RelayPaths,
    pub repo: &'a str,
    pub lane: &'a str,
    pub key: &'a str,
    pub task_id: &'a str,
    pub safe_task_id: &'a str,
    pub is_write: bool,
    pub deadline_ms: i64,
    pub raw_bytes: &'a [u8],
    pub message_text: &'a str,
    pub payload_sha256: &'a str,
    pub explicit_issue: Option<u64>,
    pub keep_open: bool,
    pub fetch_receipt: bool,
    pub conv_flag: Option<&'a str>,
    pub state_file_flag: Option<&'a str>,
    pub branch_flag: Option<&'a str>,
    pub receipt_key_flag: Option<&'a str>,
}

pub struct Reservation {
    pub canonical_repo: String,
    pub state_path: PathBuf,
    pub state: Value,
    pub target_branch: String,
    pub requested_conv: Option<String>,
    pub snapshot_path: PathBuf,
    pub reserved_new_wip: bool,
    pub locked_existing_write_deadline: Option<String>,
    pub effective_keep_open: bool,
    pub effective_fetch_receipt: bool,
}

pub enum ReserveOutcome {
    Reserved(Box<Reservation>),
    Rejected((Value, u8)),
}

pub fn reserve_dispatch_slot(inp: &ReservationInput<'_>) -> Result<ReserveOutcome, RelayError> {
    with_state_lock(&inp.paths.lock_path, || {
        let policy = load_policy(&inp.paths.policy_path)?;
        let mut ledger = load_ledger(&inp.paths.ledger_path)?;
        let now_ms = now_millis();
        if apply_expired_write_deadlines(&mut ledger, now_ms) {
            save_ledger(&inp.paths.ledger_path, &mut ledger)?;
        }

        let (mut repo_check, rc_exit) = check_repo_policy(
            Some(inp.repo),
            Some(inp.lane),
            &policy,
            Some(&ledger),
            now_ms,
        );
        if repo_check.get("allowed").and_then(Value::as_bool) != Some(true) {
            if let Some(obj) = repo_check.as_object_mut() {
                obj.insert("ok".to_owned(), json!(false));
            }
            return Ok(ReserveOutcome::Rejected((repo_check, rc_exit)));
        }

        let canonical_repo = repo_check
            .get("repo")
            .and_then(Value::as_str)
            .unwrap_or(inp.repo)
            .to_owned();
        let state_path = inp
            .state_file_flag
            .map(resolve_abs_path)
            .unwrap_or_else(|| {
                resolve_task_state_path(&canonical_repo, inp.safe_task_id, &inp.paths.state_dir)
            });
        let target_branch = inp
            .branch_flag
            .map(str::to_owned)
            .unwrap_or_else(|| format!("dots/{}", inp.safe_task_id));

        let mut state = json!({
            "schema": "t3-dots-task-state/1",
            "createdAt": format_iso_utc(now_ms),
            "taskId": inp.task_id,
            "repo": canonical_repo,
            "lane": inp.lane,
            "key": inp.key,
            "messages": [],
            "classifications": [],
            "messageBuffers": {},
        });

        if state_path.exists() {
            let raw_state = fs::read_to_string(&state_path).map_err(|_| {
                RelayError::new(
                    "INVALID_STATE_FILE",
                    "Existing task state file is corrupt JSON",
                    EXIT_ERROR,
                )
            })?;
            let existing: Value = serde_json::from_str(&raw_state).map_err(|_| {
                RelayError::new(
                    "INVALID_STATE_FILE",
                    "Existing task state file is corrupt JSON",
                    EXIT_ERROR,
                )
            })?;
            if let Some(b) = existing.get("binding").and_then(Value::as_object) {
                let b_repo = b.get("repo").and_then(Value::as_str).unwrap_or("");
                let b_lane = b.get("lane").and_then(Value::as_str).unwrap_or("");
                let b_task = b.get("taskId").and_then(Value::as_str).unwrap_or("");
                if !b_repo.eq_ignore_ascii_case(&canonical_repo)
                    || b_lane != inp.lane
                    || b_task != inp.task_id
                {
                    return Err(RelayError::new(
                        "STATE_BINDING_MISMATCH",
                        "Existing state file is bound to a different repo/lane/taskId",
                        EXIT_ERROR,
                    ));
                }
                if let (Some(cf), Some(bc)) = (
                    inp.conv_flag,
                    b.get("conversationId").and_then(Value::as_str),
                ) && cf != bc
                {
                    return Err(RelayError::new(
                        "STATE_BINDING_MISMATCH",
                        "Requested --conversation conflicts with bound conversationId in state file",
                        EXIT_ERROR,
                    ));
                }
                if b.get("idempotencyKey").and_then(Value::as_str) == Some(inp.key)
                    && let Some(b_sha) = b.get("payloadSha256").and_then(Value::as_str)
                    && b_sha != inp.payload_sha256
                {
                    return Err(RelayError::new(
                        "PAYLOAD_BINDING_MISMATCH",
                        "Same idempotency key cannot be reused with different payload digest",
                        EXIT_ERROR,
                    ));
                }
            }
            if let (Some(dst), Some(src)) = (state.as_object_mut(), existing.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }

        let requested_conv = inp
            .conv_flag
            .map(str::to_owned)
            .or_else(|| {
                state
                    .get("binding")
                    .and_then(|b| b.get("conversationId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .or_else(|| {
                state
                    .get("conversationId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });

        if let Some(ref rc) = requested_conv
            && let Some(wip_arr) = ledger.get("wip").and_then(Value::as_array)
        {
            let conflict = wip_arr.iter().any(|w| {
                w.get("conversationId").and_then(Value::as_str) == Some(rc.as_str())
                    && (!w
                        .get("repo")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r.eq_ignore_ascii_case(&canonical_repo))
                        || w.get("id").and_then(Value::as_str) != Some(inp.task_id)
                        || w.get("lane").and_then(Value::as_str) != Some(inp.lane))
            });
            if conflict {
                return Err(RelayError::new(
                    "CONVERSATION_BINDING_MISMATCH",
                    "Conversation is already bound to a different repo/taskId/lane in ledger",
                    EXIT_ERROR,
                ));
            }
        }

        // Re-check latest policy write deadline cap inside the lock BEFORE writing snapshot or WIP.
        if inp.is_write {
            let locked_wrt_min = policy
                .get("writeReconcileTimeoutMin")
                .and_then(Value::as_f64)
                .unwrap_or(15.0);
            let max_policy_write_ms = (locked_wrt_min * 60.0 * 1000.0).floor() as i64;
            if inp.deadline_ms > max_policy_write_ms {
                return Ok(ReserveOutcome::Rejected((
                    json!({
                        "ok": false,
                        "code": "WRITE_DEADLINE_EXCEEDS_POLICY",
                        "error": format!(
                            "Requested write deadline ({}ms) exceeds policy writeReconcileTimeoutMin ({locked_wrt_min}m / {max_policy_write_ms}ms)",
                            inp.deadline_ms
                        ),
                        "lane": inp.lane,
                        "maxWriteDeadlineMs": max_policy_write_ms,
                    }),
                    EXIT_ERROR,
                )));
            }
        }

        let snapshot_path = inp.paths.state_dir.join("snapshots").join(format!(
            "{}__{}__{}.msg",
            slugify_segment(&canonical_repo),
            slugify_segment(inp.safe_task_id),
            &inp.payload_sha256[..12]
        ));
        write_file_atomic(&snapshot_path, inp.raw_bytes, 0o600)?;

        let now_iso = format_iso_utc(now_ms);
        let write_deadline_at = if inp.is_write {
            Some(format_iso_utc(now_ms + inp.deadline_ms))
        } else {
            None
        };
        let mut reserved_new_wip = false;
        let mut locked_existing_wd: Option<String> = None;

        if inp.is_write {
            let existing_wd = ledger
                .get("wip")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter().find(|w| {
                        w.get("id").and_then(Value::as_str) == Some(inp.task_id)
                            && w.get("repo")
                                .and_then(Value::as_str)
                                .is_some_and(|r| r.eq_ignore_ascii_case(&canonical_repo))
                    })
                })
                .map(|w| {
                    w.get("writeDeadlineAt")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                });
            match existing_wd {
                None => {
                    if let Some(arr) = ledger.get_mut("wip").and_then(Value::as_array_mut) {
                        arr.push(json!({
                            "id": inp.task_id,
                            "repo": canonical_repo,
                            "branch": target_branch,
                            "lane": inp.lane,
                            "conversationId": requested_conv,
                            "status": "pending",
                            "reservationState": "sending",
                            "finalVerified": false,
                            "writeDeadlineAt": write_deadline_at,
                            "createdAt": now_iso,
                            "doneAt": null,
                            "reconciledAt": null,
                        }));
                    }
                    reserved_new_wip = true;
                    save_ledger(&inp.paths.ledger_path, &mut ledger)?;
                }
                Some(wd_opt) => {
                    locked_existing_wd = wd_opt;
                }
            }
        }

        let existing_bound_issue = state
            .get("expectedIssueNumber")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
            .or_else(|| {
                state
                    .get("issue")
                    .and_then(Value::as_u64)
                    .filter(|&n| n > 0)
            });
        if let (Some(exp), Some(bound)) = (inp.explicit_issue, existing_bound_issue)
            && exp != bound
        {
            return Err(RelayError::new(
                "ISSUE_BINDING_MISMATCH",
                format!("Cannot override bound issue #{bound} with --issue {exp}"),
                EXIT_ERROR,
            ));
        }
        let mut derived_issue = inp
            .explicit_issue
            .or(existing_bound_issue)
            .or_else(|| extract_target_issue_number(inp.message_text, &canonical_repo));
        let mut derived_receipt_key = inp.receipt_key_flag.map(str::to_owned);
        let node_j_path = inp.paths.state_dir.join("publish").join(format!(
            "{}__{}.journal.json",
            slugify_segment(&canonical_repo),
            slugify_segment(inp.safe_task_id)
        ));
        let legacy_j_path =
            resolve_publish_journal_path(&canonical_repo, inp.safe_task_id, &inp.paths.state_dir);
        let j_raw_opt = fs::read_to_string(&node_j_path)
            .ok()
            .or_else(|| fs::read_to_string(&legacy_j_path).ok());
        if let Some(j_raw) = j_raw_opt
            && let Ok(j_data) = serde_json::from_str::<Value>(&j_raw)
        {
            if derived_issue.is_none() {
                derived_issue = j_data
                    .get("issueNumber")
                    .and_then(Value::as_u64)
                    .filter(|&n| n > 0);
            }
            if derived_receipt_key.is_none()
                && let Some(rk) = j_data
                    .get("expectedReceiptKey")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let j_num = j_data.get("issueNumber").and_then(Value::as_u64);
                if derived_issue.is_none() || j_num == derived_issue {
                    derived_receipt_key = Some(rk.to_owned());
                }
            }
        }

        let effective_keep_open =
            inp.keep_open || state.get("keepOpen").and_then(Value::as_bool) == Some(true);
        let effective_fetch_receipt =
            inp.fetch_receipt || state.get("fetchReceipt").and_then(Value::as_bool) == Some(true);

        if let Some(obj) = state.as_object_mut() {
            obj.insert(
                "binding".to_owned(),
                json!({
                    "repo": canonical_repo,
                    "lane": inp.lane,
                    "taskId": inp.task_id,
                    "idempotencyKey": inp.key,
                    "conversationId": requested_conv,
                    "payloadSha256": inp.payload_sha256,
                    "snapshotPath": snapshot_path.to_string_lossy(),
                }),
            );
            if let Some(inum) = derived_issue {
                obj.insert("issue".to_owned(), json!(inum));
                obj.insert("expectedIssueNumber".to_owned(), json!(inum));
            }
            if let Some(rk) = derived_receipt_key {
                obj.insert("expectedReceiptKey".to_owned(), json!(rk));
            }
            obj.insert("keepOpen".to_owned(), json!(effective_keep_open));
            obj.insert("fetchReceipt".to_owned(), json!(effective_fetch_receipt));
            if let Some(ref locked) = locked_existing_wd {
                obj.insert("writeDeadlineAt".to_owned(), json!(locked));
            }
        }
        write_json_atomic(&state_path, &state, 0o600)?;

        Ok(ReserveOutcome::Reserved(Box::new(Reservation {
            canonical_repo,
            state_path,
            state,
            target_branch,
            requested_conv,
            snapshot_path,
            reserved_new_wip,
            locked_existing_write_deadline: locked_existing_wd,
            effective_keep_open,
            effective_fetch_receipt,
        })))
    })
}
