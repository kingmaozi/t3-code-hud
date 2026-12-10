//! Finalization pipeline for `watch_loop`: receipt verification, locked issue auto-close claim,
//! and terminal `FINAL` state persistence.

use super::receipt::{
    close_completed_fusion_issue, is_valid_receipt_key, parse_receipt_comment_url, run_gh,
    unlink_if_exists_safe, verify_receipt_comment_payload,
};
use super::state_merge::{merge_task_state, persist_task_state_merged, task_state_lock_path};
use super::transport::parse_json_loose;
use super::util::{
    format_iso_utc, is_valid_repo, now_millis, sanitize_short_reason, slugify_segment,
    with_state_lock, write_file_atomic, write_json_atomic,
};
use super::watch_loop::WatchContext;
use super::{EXIT_ERROR, EXIT_OK, RelayError};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

static CLAIM_SEQ: AtomicU64 = AtomicU64::new(0);

fn target_receipt_path(state_path: &Path) -> PathBuf {
    let raw = state_path.to_string_lossy();
    let base = raw
        .strip_suffix(".state.json")
        .or_else(|| raw.strip_suffix(".json"))
        .unwrap_or(&raw);
    PathBuf::from(format!("{base}.receipt.md"))
}

struct ReceiptCheckOutcome {
    receipt_comment_url: Option<String>,
    receipt_path: Option<String>,
    receipt_status: &'static str,
    receipt_verified: bool,
    receipt_error_code: Option<&'static str>,
    receipt_fetch_error: Option<String>,
}

fn verify_receipt_if_requested(
    ctx: &WatchContext<'_>,
    buf_text: &str,
    effective_expected_issue: Option<u64>,
    effective_expected_receipt_key: Option<&str>,
    effective_fetch_receipt: bool,
) -> ReceiptCheckOutcome {
    let receipt_info = parse_receipt_comment_url(buf_text, ctx.repo, effective_expected_issue);
    let receipt_comment_url = receipt_info.as_ref().map(|r| r.url.clone());

    if !effective_fetch_receipt {
        return ReceiptCheckOutcome {
            receipt_comment_url,
            receipt_path: None,
            receipt_status: "NOT_REQUESTED",
            receipt_verified: false,
            receipt_error_code: None,
            receipt_fetch_error: None,
        };
    }

    let receipt_file = target_receipt_path(ctx.state_path);
    unlink_if_exists_safe(&receipt_file);

    let (Some(exp_issue), Some(exp_key)) =
        (effective_expected_issue, effective_expected_receipt_key)
    else {
        let mut missing = Vec::new();
        if effective_expected_issue.is_none() {
            missing.push("expectedIssueNumber");
        }
        if effective_expected_receipt_key.is_none() {
            missing.push("expectedReceiptKey");
        }
        return ReceiptCheckOutcome {
            receipt_comment_url,
            receipt_path: None,
            receipt_status: "UNVERIFIED",
            receipt_verified: false,
            receipt_error_code: Some("MISSING_EXPECTED_RECEIPT_METADATA"),
            receipt_fetch_error: Some(format!(
                "MISSING_EXPECTED_RECEIPT_METADATA: Missing or invalid {} in state/CLI; refusing to verify receipt",
                missing.join(" and ")
            )),
        };
    };

    let Some(info) = receipt_info else {
        return ReceiptCheckOutcome {
            receipt_comment_url: None,
            receipt_path: None,
            receipt_status: "UNVERIFIED",
            receipt_verified: false,
            receipt_error_code: Some("RECEIPT_URL_NOT_FOUND"),
            receipt_fetch_error: Some(format!(
                "No valid receipt comment URL matching {}#{exp_issue} found in FINAL message",
                ctx.repo
            )),
        };
    };

    let gh_args = vec![
        "api".to_owned(),
        format!("repos/{}/issues/comments/{}", ctx.repo, info.comment_id),
    ];
    match run_gh(&gh_args) {
        Ok(stdout) => {
            let comment_json = parse_json_loose(&stdout);
            let verified = verify_receipt_comment_payload(
                comment_json.as_ref(),
                ctx.repo,
                Some(exp_issue),
                Some(ctx.task_id),
                Some(exp_key),
            );
            if verified.ok
                && let Some(body) = verified.body
            {
                if let Err(err) = write_file_atomic(&receipt_file, body.as_bytes(), 0o600) {
                    unlink_if_exists_safe(&receipt_file);
                    return ReceiptCheckOutcome {
                        receipt_comment_url: Some(info.url),
                        receipt_path: None,
                        receipt_status: "UNVERIFIED",
                        receipt_verified: false,
                        receipt_error_code: Some("RECEIPT_WRITE_ERROR"),
                        receipt_fetch_error: Some(sanitize_short_reason(&err.message, 240)),
                    };
                }
                return ReceiptCheckOutcome {
                    receipt_comment_url: Some(info.url),
                    receipt_path: Some(receipt_file.to_string_lossy().into_owned()),
                    receipt_status: "VERIFIED",
                    receipt_verified: true,
                    receipt_error_code: None,
                    receipt_fetch_error: None,
                };
            }
            unlink_if_exists_safe(&receipt_file);
            ReceiptCheckOutcome {
                receipt_comment_url: Some(info.url),
                receipt_path: None,
                receipt_status: "UNVERIFIED",
                receipt_verified: false,
                receipt_error_code: Some(verified.code),
                receipt_fetch_error: Some(format!("{}: {}", verified.code, verified.reason)),
            }
        }
        Err(err) => {
            unlink_if_exists_safe(&receipt_file);
            ReceiptCheckOutcome {
                receipt_comment_url: Some(info.url),
                receipt_path: None,
                receipt_status: "UNVERIFIED",
                receipt_verified: false,
                receipt_error_code: Some("RECEIPT_FETCH_ERROR"),
                receipt_fetch_error: Some(sanitize_short_reason(&err, 240)),
            }
        }
    }
}

enum CloseClaim {
    Skip {
        issue_auto_close: Value,
        blocked_by_unverified_receipt: bool,
    },
    Claimed {
        claim_id: String,
        claimed_at_iso: String,
        repo: String,
        issue_number: u64,
        locked_fetch_receipt: bool,
    },
}

fn claim_issue_auto_close(
    ctx: &WatchContext<'_>,
    state: &mut Value,
    is_write: bool,
    effective_expected_issue: Option<u64>,
    effective_keep_open: bool,
    effective_fetch_receipt: bool,
    receipt_verified: bool,
) -> Result<CloseClaim, RelayError> {
    let lock_path = task_state_lock_path(ctx.state_path);
    with_state_lock(&lock_path, || {
        let disk = fs::read_to_string(ctx.state_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        *state = merge_task_state(disk.as_ref(), state, is_write);

        let locked_keep_open =
            effective_keep_open || state.get("keepOpen").and_then(Value::as_bool) == Some(true);
        let locked_fetch_receipt = effective_fetch_receipt
            || state.get("fetchReceipt").and_then(Value::as_bool) == Some(true);
        if let Some(obj) = state.as_object_mut() {
            if locked_keep_open {
                obj.insert("keepOpen".to_owned(), json!(true));
            }
            if locked_fetch_receipt {
                obj.insert("fetchReceipt".to_owned(), json!(true));
            }
        }

        let clean_repo = ctx.repo.trim();
        let valid_repo =
            (!clean_repo.is_empty() && is_valid_repo(clean_repo)).then_some(clean_repo);
        let repo_json = valid_repo.map_or(Value::Null, |r| json!(r));

        let prev_final_close = state
            .get("final")
            .and_then(|f| f.get("issueAutoClose"))
            .filter(|v| v.is_object());
        let state_close = state.get("issueAutoClose").filter(|v| v.is_object());
        let already_closed = prev_final_close
            .and_then(|c| c.get("closed"))
            .and_then(Value::as_bool)
            == Some(true)
            || state_close
                .and_then(|c| c.get("closed"))
                .and_then(Value::as_bool)
                == Some(true);
        if already_closed {
            let prev = if prev_final_close
                .and_then(|c| c.get("closed"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                prev_final_close
            } else {
                state_close
            };
            return Ok(CloseClaim::Skip {
                issue_auto_close: json!({
                    "attempted": false,
                    "closed": true,
                    "skippedReason": "ALREADY_CLOSED",
                    "error": null,
                    "repo": prev.and_then(|c| c.get("repo")).cloned().unwrap_or(repo_json),
                    "issueNumber": prev
                        .and_then(|c| c.get("issueNumber"))
                        .cloned()
                        .unwrap_or_else(|| json!(effective_expected_issue)),
                }),
                blocked_by_unverified_receipt: false,
            });
        }
        if state_close
            .and_then(|c| c.get("status"))
            .and_then(Value::as_str)
            == Some("closing")
        {
            return Ok(CloseClaim::Skip {
                issue_auto_close: json!({
                    "attempted": false,
                    "closed": false,
                    "skippedReason": "ALREADY_CLAIMED",
                    "error": null,
                    "repo": state_close.and_then(|c| c.get("repo")).cloned().unwrap_or(repo_json),
                    "issueNumber": state_close
                        .and_then(|c| c.get("issueNumber"))
                        .cloned()
                        .unwrap_or_else(|| json!(effective_expected_issue)),
                }),
                blocked_by_unverified_receipt: false,
            });
        }
        if locked_fetch_receipt && !receipt_verified {
            return Ok(CloseClaim::Skip {
                issue_auto_close: json!({
                    "attempted": false,
                    "closed": false,
                    "skippedReason": "RECEIPT_UNVERIFIED",
                    "error": null,
                    "repo": repo_json,
                    "issueNumber": effective_expected_issue,
                }),
                blocked_by_unverified_receipt: true,
            });
        }
        if locked_keep_open {
            return Ok(CloseClaim::Skip {
                issue_auto_close: json!({
                    "attempted": false,
                    "closed": false,
                    "skippedReason": "KEEP_OPEN",
                    "error": null,
                    "repo": repo_json,
                    "issueNumber": effective_expected_issue,
                }),
                blocked_by_unverified_receipt: false,
            });
        }
        let Some(issue_num) = effective_expected_issue else {
            return Ok(CloseClaim::Skip {
                issue_auto_close: json!({
                    "attempted": false,
                    "closed": false,
                    "skippedReason": "NO_BOUND_ISSUE",
                    "error": null,
                    "repo": repo_json,
                    "issueNumber": null,
                }),
                blocked_by_unverified_receipt: false,
            });
        };
        let Some(valid_repo_str) = valid_repo else {
            return Ok(CloseClaim::Skip {
                issue_auto_close: json!({
                    "attempted": false,
                    "closed": false,
                    "skippedReason": "INVALID_REPO",
                    "error": null,
                    "repo": if clean_repo.is_empty() { Value::Null } else { json!(clean_repo) },
                    "issueNumber": issue_num,
                }),
                blocked_by_unverified_receipt: false,
            });
        };

        let claimed_at_iso = format_iso_utc(now_millis());
        let seq = CLAIM_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let claim_id = format!("{}-{}-{seq}", std::process::id(), now_millis());
        if let Some(obj) = state.as_object_mut() {
            obj.insert(
                "issueAutoClose".to_owned(),
                json!({
                    "status": "closing",
                    "claimId": claim_id,
                    "claimedAtIso": claimed_at_iso,
                    "attempted": false,
                    "closed": false,
                    "skippedReason": null,
                    "error": null,
                    "repo": valid_repo_str,
                    "issueNumber": issue_num,
                }),
            );
        }
        write_json_atomic(ctx.state_path, state, 0o600)?;
        Ok(CloseClaim::Claimed {
            claim_id,
            claimed_at_iso,
            repo: valid_repo_str.to_owned(),
            issue_number: issue_num,
            locked_fetch_receipt,
        })
    })
}

pub fn finalize_with_receipt_and_close(
    ctx: &WatchContext<'_>,
    state: &mut Value,
    is_write: bool,
    buf_text: &str,
    entry: Value,
    final_iso: String,
    elapsed_s: Option<i64>,
) -> Result<(Value, u8), RelayError> {
    let effective_expected_issue = ctx.expected_issue_number.filter(|&n| n > 0).or_else(|| {
        state
            .get("expectedIssueNumber")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
            .or_else(|| {
                state
                    .get("issue")
                    .and_then(Value::as_u64)
                    .filter(|&n| n > 0)
            })
    });
    let effective_expected_key: Option<String> = ctx
        .expected_receipt_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            state
                .get("expectedReceiptKey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .filter(|k| is_valid_receipt_key(k))
        .map(str::to_owned);
    let effective_fetch_receipt =
        ctx.fetch_receipt || state.get("fetchReceipt").and_then(Value::as_bool) == Some(true);
    let effective_keep_open =
        ctx.keep_open || state.get("keepOpen").and_then(Value::as_bool) == Some(true);
    if let Some(obj) = state.as_object_mut() {
        if effective_fetch_receipt {
            obj.insert("fetchReceipt".to_owned(), json!(true));
        }
        if effective_keep_open {
            obj.insert("keepOpen".to_owned(), json!(true));
        }
    }
    let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;

    let receipt = verify_receipt_if_requested(
        ctx,
        buf_text,
        effective_expected_issue,
        effective_expected_key.as_deref(),
        effective_fetch_receipt,
    );

    if effective_fetch_receipt && !receipt.receipt_verified {
        let err_code = receipt.receipt_error_code.unwrap_or("RECEIPT_UNVERIFIED");
        let err_msg = receipt
            .receipt_fetch_error
            .clone()
            .unwrap_or_else(|| "Receipt verification failed".to_owned());
        let out = json!({
            "ok": false,
            "status": "RECEIPT_UNVERIFIED",
            "code": err_code,
            "error": err_msg,
            "conversationId": ctx.conversation_id,
            "taskId": ctx.task_id,
            "repo": ctx.repo,
            "lane": ctx.lane,
            "sentAtIso": state.get("sentAtIso").cloned().unwrap_or(Value::Null),
            "finalIso": final_iso,
            "elapsedS": elapsed_s,
            "message": entry,
            "expectedIssueNumber": effective_expected_issue,
            "receiptCommentUrl": receipt.receipt_comment_url,
            "receiptStatus": receipt.receipt_status,
            "receiptVerified": false,
            "receiptPath": Value::Null,
            "receiptFetchError": receipt.receipt_fetch_error,
            "issueAutoClose": {
                "attempted": false,
                "closed": false,
                "skippedReason": "RECEIPT_UNVERIFIED",
                "error": null,
                "repo": if is_valid_repo(ctx.repo) { json!(ctx.repo) } else { Value::Null },
                "issueNumber": effective_expected_issue,
            },
            "stateFile": ctx.state_path.to_string_lossy(),
        });
        if let Some(obj) = state.as_object_mut() {
            obj.insert("lastError".to_owned(), out.clone());
        }
        let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
        return Ok((out, EXIT_ERROR));
    }

    let claim = claim_issue_auto_close(
        ctx,
        state,
        is_write,
        effective_expected_issue,
        effective_keep_open,
        effective_fetch_receipt,
        receipt.receipt_verified,
    )?;

    let issue_auto_close = match claim {
        CloseClaim::Skip {
            issue_auto_close,
            blocked_by_unverified_receipt,
        } => {
            if blocked_by_unverified_receipt {
                let out = json!({
                    "ok": false,
                    "status": "RECEIPT_UNVERIFIED",
                    "code": "RECEIPT_UNVERIFIED",
                    "error": "Receipt verification is required by persisted state before finalizing",
                    "conversationId": ctx.conversation_id,
                    "taskId": ctx.task_id,
                    "repo": ctx.repo,
                    "lane": ctx.lane,
                    "expectedIssueNumber": effective_expected_issue,
                    "receiptCommentUrl": receipt.receipt_comment_url,
                    "receiptStatus": "UNVERIFIED",
                    "receiptVerified": false,
                    "issueAutoClose": issue_auto_close,
                    "stateFile": ctx.state_path.to_string_lossy(),
                });
                if let Some(obj) = state.as_object_mut() {
                    obj.insert("lastError".to_owned(), out.clone());
                }
                let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
                return Ok((out, EXIT_ERROR));
            }
            issue_auto_close
        }
        CloseClaim::Claimed {
            claim_id,
            claimed_at_iso,
            repo,
            issue_number,
            locked_fetch_receipt,
        } => {
            let receipt_url_for_close = if receipt.receipt_verified || !locked_fetch_receipt {
                receipt.receipt_comment_url.as_deref()
            } else {
                None
            };
            let close_res = close_completed_fusion_issue(
                &repo,
                Some(issue_number),
                ctx.task_id,
                ctx.lane,
                receipt_url_for_close,
            );
            let closed_ok = close_res.get("closed").and_then(Value::as_bool) == Some(true);
            let mut state_close_obj = close_res.as_object().cloned().unwrap_or_default();
            state_close_obj.insert(
                "status".to_owned(),
                json!(if closed_ok { "closed" } else { "failed" }),
            );
            state_close_obj.insert("claimId".to_owned(), json!(claim_id));
            state_close_obj.insert("claimedAtIso".to_owned(), json!(claimed_at_iso));
            state_close_obj.insert(
                "completedAtIso".to_owned(),
                json!(format_iso_utc(now_millis())),
            );
            if let Some(obj) = state.as_object_mut() {
                obj.insert("issueAutoClose".to_owned(), Value::Object(state_close_obj));
            }
            close_res
        }
    };

    let mut out = json!({
        "ok": true,
        "status": "FINAL",
        "code": "FINAL",
        "conversationId": ctx.conversation_id,
        "taskId": ctx.task_id,
        "repo": ctx.repo,
        "lane": ctx.lane,
        "sentAtIso": state.get("sentAtIso").cloned().unwrap_or(Value::Null),
        "finalIso": final_iso,
        "elapsedS": elapsed_s,
        "message": entry,
        "expectedIssueNumber": effective_expected_issue,
        "receiptCommentUrl": receipt.receipt_comment_url,
        "receiptStatus": receipt.receipt_status,
        "receiptVerified": receipt.receipt_verified,
        "issueAutoClose": issue_auto_close,
        "issueComments": null,
        "stateFile": ctx.state_path.to_string_lossy(),
    });
    if effective_fetch_receipt && let Some(obj) = out.as_object_mut() {
        obj.insert(
            "receiptPath".to_owned(),
            receipt.receipt_path.map_or(Value::Null, Value::String),
        );
    }
    if let Some(ref ferr) = receipt.receipt_fetch_error
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert("receiptFetchError".to_owned(), json!(ferr));
    }

    if let Some(obj) = state.as_object_mut() {
        obj.insert("final".to_owned(), out.clone());
    }
    let _ = persist_task_state_merged(ctx.state_path, state, is_write)?;
    if let Some(parent) = ctx.state_path.parent() {
        let final_txt = parent.join(format!(
            "{}__{}.final.txt",
            slugify_segment(ctx.repo),
            slugify_segment(ctx.task_id)
        ));
        let _ = write_file_atomic(&final_txt, buf_text.as_bytes(), 0o600);
    }
    Ok((out, EXIT_OK))
}
