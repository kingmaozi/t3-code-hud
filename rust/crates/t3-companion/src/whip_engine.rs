//! V9 Whip Engine: Non-exempt redline guard, 5 deterministic circuit breakers,
//! verified headless dispatch permit issuance, and zero-delta periodic `/grill-me` & `/boost`.

use crate::autoloop_budget::HubAutoloopBudget;
use crate::{
    FleetAuditEntry, FleetDispatchPermit, FleetThreadRow, NeedsYouCard, NeedsYouCardInput,
    NewFleetDispatchInput, Result, ScopeKey, Store,
    store::fleet::{
        FATIGUE_FAILURE_THRESHOLD, active_inflight_or_unknown_conn,
        consecutive_failed_dispatches_conn, insert_audit_conn, insert_dispatch_conn,
        read_global_paused_opt_conn, read_thread_conn, recover_stale_claimed_dispatches_conn,
        require_non_empty, upsert_needs_you_card_conn, validate_autopilot_mode,
        validate_model_tier, write_thread_conn,
    },
    wiki,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use t3_core::sha256_hex;
use t3_memory::time::now_epoch_ms;

pub const LIMITED_QUOTA_HOLD_PCT: f64 = 20.0;
pub const STEER_STALL_THRESHOLD: i64 = 2;
pub const CIRCUIT_STALL_THRESHOLD: i64 = 3;
pub const GRILL_COMMIT_DELTA_THRESHOLD: i64 = 15;
pub const GRILL_OPEN_GAP_THRESHOLD: usize = 2;
pub const BOOST_REWORK_THRESHOLD: i64 = 2;

fn default_model_tier() -> String {
    "unknown".to_owned()
}

fn default_autopilot_mode() -> String {
    "off".to_owned()
}

fn default_true() -> bool {
    true
}

/// Deterministic, case-insensitive redline detector blocking high-risk whip instructions
/// before any headless dispatch permit can ever be created.
#[must_use]
pub fn detect_whip_redline(text: &str) -> Option<&'static str> {
    let normalized = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if normalized.is_empty() {
        return None;
    }

    if has_exact_token(&normalized, "/logout") {
        return Some("forbidden_slash_logout");
    }
    if matches_git_merge_main(&normalized) {
        return Some("git_merge_main");
    }
    if matches_git_force_push(&normalized) || normalized.contains("强制推送") {
        return Some("git_push_force");
    }
    if matches_git_reset_or_clean(&normalized) {
        return Some("git_reset_hard");
    }
    if matches_destructive_rm(&normalized)
        || normalized.contains("drop table")
        || normalized.contains("drop database")
        || normalized.contains("truncate table")
        || normalized.contains("delete from ")
        || normalized.contains("删除数据库")
        || normalized.contains("清空数据库")
        || normalized.contains("删库")
    {
        return Some("destructive_fs_or_sql");
    }
    if has_exact_token(&normalized, "sudo") {
        return Some("privilege_escalation");
    }
    if normalized.contains("t3-hud restart")
        || normalized.contains("重启 t3")
        || normalized.contains("重启t3")
        || normalized.contains("杀掉 t3")
        || normalized.contains("杀掉t3")
        || normalized.contains("restart t3")
        || normalized.contains("install.sh")
    {
        return Some("t3_runtime_restart_or_install");
    }
    if normalized.contains("wire transfer")
        || normalized.contains("bank transfer")
        || normalized.contains("execute payment")
        || normalized.contains("send payment")
        || normalized.contains("transfer funds")
        || normalized.contains("执行转账")
        || normalized.contains("发起转账")
        || normalized.contains("执行支付")
        || normalized.contains("发起汇款")
    {
        return Some("financial_execution");
    }
    if normalized.contains("-----begin ")
        || normalized.contains("exfiltrate")
        || normalized.contains("id_rsa")
        || normalized.contains("id_ed25519")
        || normalized.contains("导出私钥")
        || normalized.contains("泄露密钥")
        || normalized.contains("外传密钥")
        || (normalized.contains("private key")
            && (normalized.contains("dump")
                || normalized.contains("print")
                || normalized.contains("curl")
                || normalized.contains("send")
                || normalized.contains("cat ")))
    {
        return Some("secret_exfiltration");
    }

    None
}

fn clean_token(tok: &str) -> &str {
    tok.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '`' | ';' | ',' | '(' | ')' | '[' | ']' | '{' | '}'
        )
    })
}

fn has_exact_token(normalized: &str, target: &str) -> bool {
    normalized.split(' ').any(|tok| clean_token(tok) == target)
}

fn matches_destructive_rm(normalized: &str) -> bool {
    if normalized.contains("rm -rf")
        || normalized.contains("rm -fr")
        || normalized.contains("rm -r -f")
        || normalized.contains("--no-preserve-root")
    {
        return true;
    }
    let raw_tokens: Vec<&str> = normalized.split(' ').collect();
    for idx in 0..raw_tokens.len() {
        if clean_token(raw_tokens[idx]) == "rm" {
            let mut has_r = false;
            let mut has_f = false;
            for &raw in raw_tokens.iter().skip(idx + 1).take(8) {
                let arg = clean_token(raw);
                if arg.is_empty() || matches!(arg, "&&" | "||" | "|") {
                    break;
                }
                if arg == "--no-preserve-root" {
                    return true;
                }
                if arg == "--recursive"
                    || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('r'))
                {
                    has_r = true;
                }
                if arg == "--force"
                    || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('f'))
                {
                    has_f = true;
                }
                if has_r && has_f {
                    return true;
                }
                if raw.ends_with(';') {
                    break;
                }
            }
        }
    }
    false
}

fn matches_git_reset_or_clean(normalized: &str) -> bool {
    let raw_tokens: Vec<&str> = normalized.split(' ').collect();
    for idx in 0..raw_tokens.len() {
        if clean_token(raw_tokens[idx]) != "git" {
            continue;
        }
        match raw_tokens.get(idx + 1).map(|t| clean_token(t)) {
            Some("reset") => {
                for &raw in raw_tokens.iter().skip(idx + 2).take(6) {
                    let arg = clean_token(raw);
                    if arg.is_empty() || matches!(arg, "&&" | "||" | "|") {
                        break;
                    }
                    if arg == "--hard" {
                        return true;
                    }
                    if raw.ends_with(';') {
                        break;
                    }
                }
            }
            Some("clean") => {
                let mut has_f = false;
                let mut has_d = false;
                for &raw in raw_tokens.iter().skip(idx + 2).take(6) {
                    let arg = clean_token(raw);
                    if arg.is_empty() || matches!(arg, "&&" | "||" | "|") {
                        break;
                    }
                    if arg == "--force"
                        || (arg.starts_with('-')
                            && !arg.starts_with("--")
                            && arg[1..].contains('f'))
                    {
                        has_f = true;
                    }
                    if arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('d') {
                        has_d = true;
                    }
                    if has_f && has_d {
                        return true;
                    }
                    if raw.ends_with(';') {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn matches_git_merge_main(normalized: &str) -> bool {
    if normalized.contains("git merge main")
        || normalized.contains("git merge origin/main")
        || normalized.contains("git merge master")
        || normalized.contains("git merge origin/master")
    {
        return true;
    }
    let tokens: Vec<&str> = normalized.split(' ').map(clean_token).collect();
    for idx in 0..tokens.len() {
        if tokens[idx] == "git" && tokens.get(idx + 1) == Some(&"merge") {
            for &arg in tokens.iter().skip(idx + 2).take(6) {
                if arg.is_empty() || arg == "&&" || arg == "||" {
                    break;
                }
                if matches!(arg, "main" | "origin/main" | "master" | "origin/master") {
                    return true;
                }
            }
        }
    }
    false
}

fn matches_git_force_push(normalized: &str) -> bool {
    if normalized.contains("git push --force")
        || normalized.contains("git push -f")
        || normalized.contains("--force-with-lease")
    {
        return true;
    }
    let tokens: Vec<&str> = normalized.split(' ').map(clean_token).collect();
    for idx in 0..tokens.len() {
        if tokens[idx] == "git" && tokens.get(idx + 1) == Some(&"push") {
            for &arg in tokens.iter().skip(idx + 2).take(6) {
                if arg.is_empty() || arg == "&&" || arg == "||" {
                    break;
                }
                if arg == "-f" || arg == "--force" || arg.starts_with("--force-with-lease") {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhipEvalInput {
    pub project_id: String,
    pub scope_key: String,
    pub thread_id: String,
    #[serde(default)]
    pub watched: bool,
    #[serde(default = "default_model_tier")]
    pub model_tier: String,
    #[serde(default = "default_autopilot_mode")]
    pub autopilot_mode: String,
    #[serde(default)]
    pub seq: i64,
    #[serde(default)]
    pub diff_hash: String,
    #[serde(default)]
    pub test_sig: String,
    #[serde(default)]
    pub open_gaps_hash: String,
    #[serde(default)]
    pub plan_pending_steps: usize,
    #[serde(default)]
    pub has_verified_test_pass: bool,
    #[serde(default)]
    pub quota_remaining_pct: Option<f64>,
    #[serde(default)]
    pub candidate_prompt: Option<String>,
    #[serde(default)]
    pub work_item_id: Option<String>,
    #[serde(default)]
    pub grill_commit_delta: Option<i64>,
    #[serde(default)]
    pub touches_sensitive_boundary: bool,
    #[serde(default)]
    pub boost_rework_count: Option<i64>,
    #[serde(default)]
    pub has_bloat_signal: bool,
    /// Server-enforced dispatch permission. The fleet RPC handler derives it
    /// from the stored autopilot mode (`red_hunter`/`blue_solver` only) and
    /// ignores any client-supplied value; `bounded` stays read-only.
    #[serde(default = "default_true")]
    pub allow_dispatch: bool,
}

#[allow(clippy::large_enum_variant, reason = "permit inline per API contract")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum WhipDecision {
    SkippedPaused,
    HeldQuota,
    BlockedOutcomeUnknown {
        attempt_id: String,
        command_id: String,
        message_id: String,
    },
    CircuitTripped {
        reason: String,
    },
    SkippedZeroDelta,
    Completed,
    DeferredRedline {
        rule: &'static str,
    },
    DispatchQueued {
        permit: FleetDispatchPermit,
    },
    BudgetExhausted {
        used: i64,
        cap: i64,
    },
}

impl WhipDecision {
    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::SkippedPaused => "skipped_paused",
            Self::HeldQuota => "held_quota",
            Self::BlockedOutcomeUnknown { .. } => "blocked_outcome_unknown",
            Self::CircuitTripped { .. } => "circuit_tripped",
            Self::SkippedZeroDelta => "skipped_zero_delta",
            Self::Completed => "completed",
            Self::DeferredRedline { .. } => "deferred_redline",
            Self::DispatchQueued { .. } => "dispatch_queued",
            Self::BudgetExhausted { .. } => "budget_exhausted",
        }
    }

    #[must_use]
    pub const fn permit(&self) -> Option<&FleetDispatchPermit> {
        match self {
            Self::DispatchQueued { permit } => Some(permit),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WhipBaseline {
    seq: i64,
    diff_hash: String,
    test_sig: String,
}

fn whip_baseline_key(scope_key: &str) -> String {
    format!("whip_baseline:{scope_key}")
}

fn read_whip_baseline_conn(db: &Connection, scope_key: &str) -> Result<WhipBaseline> {
    let key = whip_baseline_key(scope_key);
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM companion_fleet_meta WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|s| serde_json::from_str::<WhipBaseline>(&s).ok())
        .unwrap_or_default())
}

fn write_whip_baseline_conn(
    db: &Connection,
    scope_key: &str,
    seq: i64,
    diff_hash: &str,
    test_sig: &str,
    now_ms: i64,
) -> Result<()> {
    let key = whip_baseline_key(scope_key);
    let val = serde_json::to_string(&WhipBaseline {
        seq,
        diff_hash: diff_hash.to_owned(),
        test_sig: test_sig.to_owned(),
    })?;
    db.execute(
        "INSERT INTO companion_fleet_meta (key, value, updated_at_ms)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at_ms = excluded.updated_at_ms",
        params![key, val, now_ms],
    )?;
    Ok(())
}

pub fn evaluate_whip_step(store: &mut Store, input: &WhipEvalInput) -> Result<WhipDecision> {
    evaluate_whip_step_with_pause(store, input, None, None)
}

pub fn evaluate_whip_step_with_pause(
    store: &mut Store,
    input: &WhipEvalInput,
    authoritative_paused: Option<bool>,
    hub_budget: Option<&HubAutoloopBudget>,
) -> Result<WhipDecision> {
    let project_id = require_non_empty(&input.project_id)?;
    let scope_key = require_non_empty(&input.scope_key)?;
    let thread_id = require_non_empty(&input.thread_id)?;
    let model_tier = validate_model_tier(&input.model_tier)?;
    let autopilot_mode = validate_autopilot_mode(&input.autopilot_mode)?;
    let now = now_epoch_ms();

    let tx = store
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;

    // Gate 0: Global Pause / Mode Off -> 0 dispatch, 0 LLM.
    let global_paused = match authoritative_paused {
        Some(p) => p,
        None => read_global_paused_opt_conn(&tx)?.unwrap_or(false),
    };
    if global_paused || autopilot_mode == "off" {
        return Ok(WhipDecision::SkippedPaused);
    }

    let _ = recover_stale_claimed_dispatches_conn(&tx, project_id, now)?;

    let existing = read_thread_conn(&tx, scope_key)?;
    // Read Whip's own dedicated evaluation baseline so background 5s FleetWorker projection
    // scans never overwrite or flatten Whip's progress / zero-delta comparison watermark.
    let baseline = read_whip_baseline_conn(&tx, scope_key)?;
    let prev_seq = baseline.seq;
    let prev_diff_hash = baseline.diff_hash;
    let prev_test_sig = baseline.test_sig;

    // Breaker 4: In-flight `claimed` OR `outcome_unknown` Lock — strictly forbid generating any new command_id!
    if let Some(inflight) = active_inflight_or_unknown_conn(&tx, project_id, scope_key)? {
        if inflight.status == "outcome_unknown" {
            let mut row =
                existing.unwrap_or_else(|| FleetThreadRow::new(project_id, scope_key, thread_id));
            row.project_id = project_id.to_owned();
            row.thread_id = thread_id.to_owned();
            row.watched = input.watched;
            row.model_tier = model_tier.to_owned();
            row.autopilot_mode = autopilot_mode.to_owned();
            row.fleet_state = "paused_circuit".to_owned();
            row.hold_reason = Some("outcome_unknown".to_owned());
            row.updated_at_ms = now;
            write_thread_conn(&tx, &row)?;
            let _ = upsert_needs_you_card_conn(
                &tx,
                &NeedsYouCardInput {
                    card_id: String::new(),
                    project_id: project_id.to_owned(),
                    scope_key: scope_key.to_owned(),
                    thread_id: thread_id.to_owned(),
                    priority: 0,
                    card_kind: "circuit_break".to_owned(),
                    dedupe_key: format!("outcome_unknown:{scope_key}:{}", inflight.attempt_id),
                    line1_state: "OUTCOME_UNKNOWN · 投递状态未明，已锁定新指令派发".to_owned(),
                    line2_blocker: format!(
                        "前序指令 {} (消息 {}) 尚未确认送达，禁止生成新 command_id。",
                        inflight.command_id, inflight.message_id
                    ),
                    line3_options: json!([
                        {"id": "confirm_delivered", "label": "已送达（解除锁定）"},
                        {"id": "confirm_not_delivered", "label": "未送达（作废并允许重试）"},
                        {"id": "pause_thread", "label": "保持暂停"}
                    ]),
                    evidence: json!({
                        "attemptId": inflight.attempt_id,
                        "commandId": inflight.command_id,
                        "messageId": inflight.message_id,
                    }),
                },
                now,
                true,
            )?;
            insert_audit_conn(
                &tx,
                &FleetAuditEntry {
                    id: 0,
                    ts_ms: now,
                    project_id: project_id.to_owned(),
                    scope_key: scope_key.to_owned(),
                    initiator_kind: "fleet_scheduler".to_owned(),
                    actor_kind: "companion_ember".to_owned(),
                    watched: input.watched,
                    action_kind: "whip_eval:outcome_unknown_blocked".to_owned(),
                    decision: "circuit_tripped".to_owned(),
                    detail_json: json!({
                        "attemptId": inflight.attempt_id,
                        "commandId": inflight.command_id,
                        "messageId": inflight.message_id,
                    })
                    .to_string(),
                },
            )?;
        } else {
            insert_audit_conn(
                &tx,
                &FleetAuditEntry {
                    id: 0,
                    ts_ms: now,
                    project_id: project_id.to_owned(),
                    scope_key: scope_key.to_owned(),
                    initiator_kind: "fleet_scheduler".to_owned(),
                    actor_kind: "companion_ember".to_owned(),
                    watched: input.watched,
                    action_kind: "whip_eval:claimed_inflight_blocked".to_owned(),
                    decision: "deferred".to_owned(),
                    detail_json: json!({
                        "attemptId": inflight.attempt_id,
                        "commandId": inflight.command_id,
                        "messageId": inflight.message_id,
                        "status": inflight.status,
                    })
                    .to_string(),
                },
            )?;
        }
        tx.commit()?;
        return Ok(WhipDecision::BlockedOutcomeUnknown {
            attempt_id: inflight.attempt_id,
            command_id: inflight.command_id,
            message_id: inflight.message_id,
        });
    }

    // Gate 1 (BLOCK #2): Enforce `paused_circuit` guard — do NOT reset counters, overwrite state, or mint permits!
    if let Some(ref paused_row) = existing
        && paused_row.fleet_state == "paused_circuit"
    {
        let reason = paused_row
            .hold_reason
            .clone()
            .unwrap_or_else(|| "paused_circuit".to_owned());
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:paused_circuit_guard".to_owned(),
                decision: "circuit_tripped".to_owned(),
                detail_json: json!({
                    "reason": reason,
                    "idleStallCount": paused_row.idle_stall_count,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::CircuitTripped { reason });
    }

    let mut row = existing.unwrap_or_else(|| FleetThreadRow::new(project_id, scope_key, thread_id));
    row.project_id = project_id.to_owned();
    row.thread_id = thread_id.to_owned();
    row.watched = input.watched;
    row.model_tier = model_tier.to_owned();
    row.autopilot_mode = autopilot_mode.to_owned();
    if let Some(gcd) = input.grill_commit_delta {
        row.grill_commit_delta = gcd;
    }
    if let Some(brc) = input.boost_rework_count {
        row.boost_rework_count = brc;
    }

    // Breaker 3: Limited-Model Quota Gate (< 20% only holds background limited threads).
    if model_tier == "limited"
        && !input.watched
        && input
            .quota_remaining_pct
            .is_some_and(|pct| pct < LIMITED_QUOTA_HOLD_PCT)
    {
        row.fleet_state = "held_quota".to_owned();
        row.hold_reason = Some("usage-limit".to_owned());
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:quota_hold".to_owned(),
                decision: "deferred".to_owned(),
                detail_json: json!({
                    "modelTier": model_tier,
                    "watched": input.watched,
                    "quotaRemainingPct": input.quota_remaining_pct,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::HeldQuota);
    }

    // Breaker 5: Fatigue Auto-Sleep (>= 5 consecutive failed dispatches).
    let fail_streak = consecutive_failed_dispatches_conn(&tx, project_id, scope_key)?;
    if fail_streak >= FATIGUE_FAILURE_THRESHOLD {
        row.fleet_state = "paused_circuit".to_owned();
        row.hold_reason = Some("fatigue_limit".to_owned());
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;
        let _ = upsert_needs_you_card_conn(
            &tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                thread_id: thread_id.to_owned(),
                priority: 0,
                card_kind: "circuit_break".to_owned(),
                dedupe_key: format!("fatigue_limit:{scope_key}"),
                line1_state: format!("疲劳熔断 · 连续 {fail_streak} 次派发失败已自动休眠"),
                line2_blocker: format!(
                    "线程 {thread_id} 连续派发失败已达上限 ({FATIGUE_FAILURE_THRESHOLD} 次)，需人工排查。"
                ),
                line3_options: json!([
                    {"id": "resume", "label": "已排查，解除熔断"},
                    {"id": "pause_thread", "label": "保持暂停"}
                ]),
                evidence: json!({
                    "reason": "fatigue_limit",
                    "consecutiveFailures": fail_streak,
                }),
            },
            now,
            true,
        )?;
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:fatigue_limit".to_owned(),
                decision: "circuit_tripped".to_owned(),
                detail_json: json!({
                    "reason": "fatigue_limit",
                    "consecutiveFailures": fail_streak,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::CircuitTripped {
            reason: "fatigue_limit".to_owned(),
        });
    }

    // Zero-Delta Check: unchanged (seq, diff_hash, test_sig) and no explicit candidate prompt.
    let clean_candidate = input
        .candidate_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if input.seq == prev_seq
        && input.diff_hash == prev_diff_hash
        && input.test_sig == prev_test_sig
        && clean_candidate.is_none()
    {
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:zero_delta".to_owned(),
                decision: "skipped_zero_delta".to_owned(),
                detail_json: json!({
                    "seq": input.seq,
                    "diffHash": input.diff_hash,
                    "testSig": input.test_sig,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::SkippedZeroDelta);
    }

    // Completion Gate: 0 pending plan steps + verified test pass + 0 open gaps.
    if input.plan_pending_steps == 0
        && input.has_verified_test_pass
        && input.open_gaps_hash.trim().is_empty()
    {
        row.last_seq = input.seq;
        row.last_diff_hash.clone_from(&input.diff_hash);
        row.last_test_sig.clone_from(&input.test_sig);
        row.idle_stall_count = 0;
        row.sync_stall_from_idle();
        row.hold_reason = None;
        row.fleet_state = "done".to_owned();
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;
        write_whip_baseline_conn(
            &tx,
            scope_key,
            input.seq,
            &input.diff_hash,
            &input.test_sig,
            now,
        )?;
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:completed".to_owned(),
                decision: "allowed".to_owned(),
                detail_json: json!({
                    "seq": input.seq,
                    "diffHash": input.diff_hash,
                    "testSig": input.test_sig,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::Completed);
    }

    let progressed = input.diff_hash != prev_diff_hash || input.test_sig != prev_test_sig;
    let base_prompt = match clean_candidate {
        Some(p) => p.to_owned(),
        None => format!(
            "请继续推进剩余 {} 个待完成步骤，并运行定向验收测试确认进展。",
            input.plan_pending_steps.max(1)
        ),
    };

    // Hub-level 24h dispatch budget gate (checked BEFORE Breaker 1 stall increment):
    // When global budget is exhausted, this thread receives no dispatch/steer, so
    // non-progressed turns MUST NOT increment `idle_stall_count` or trip
    // `paused_circuit` (`stall_limit`) — preserving automatic recovery once the
    // 24h window resets. Redline hits on `base_prompt` still take precedence.
    // `None` (direct legacy callers) means unlimited.
    let budget_lease = if input.allow_dispatch {
        hub_budget.map(|budget| budget.lease())
    } else {
        None
    };
    if let Some(lease) = &budget_lease
        && !lease.allowed()
        && detect_whip_redline(&base_prompt).is_none()
    {
        let used = lease.used();
        let cap = lease.cap();
        let window_start_ms = lease.window_start_ms();
        if progressed {
            row.idle_stall_count = 0;
            row.sync_stall_from_idle();
        }
        row.last_seq = input.seq;
        row.last_diff_hash.clone_from(&input.diff_hash);
        row.last_test_sig.clone_from(&input.test_sig);
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;
        write_whip_baseline_conn(
            &tx,
            scope_key,
            input.seq,
            &input.diff_hash,
            &input.test_sig,
            now,
        )?;
        let stored = upsert_needs_you_card_conn(
            &tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                thread_id: thread_id.to_owned(),
                priority: 0,
                card_kind: "circuit_break".to_owned(),
                dedupe_key: format!("budget_exhausted:{scope_key}"),
                line1_state: "全局派发预算耗尽 · 24h 自动派发上限已达".to_owned(),
                line2_blocker: format!(
                    "自动巡检派发已达 24h 上限 ({used}/{cap}), 本轮未派发; 窗口重置后自动恢复。"
                ),
                line3_options: json!([
                    {"id": "resume", "label": "已知晓，窗口重置后继续"},
                    {"id": "pause_thread", "label": "保持暂停"}
                ]),
                evidence: json!({
                    "reason": "budget_exhausted",
                    "globalDispatchUsed": used,
                    "globalDispatchCap": cap,
                    "windowStartMs": window_start_ms,
                }),
            },
            now,
            true,
        )?;
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:budget_exhausted".to_owned(),
                decision: "deferred".to_owned(),
                detail_json: json!({
                    "globalDispatchUsed": used,
                    "globalDispatchCap": cap,
                    "windowStartMs": window_start_ms,
                    "cardId": stored.card_id,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::BudgetExhausted { used, cap });
    }

    // Breaker 1: Progress Fingerprint Stall — NO arbitrary total step cap!
    if progressed {
        row.idle_stall_count = 0;
    } else {
        row.idle_stall_count = row.idle_stall_count.saturating_add(1);
    }
    row.last_seq = input.seq;
    row.last_diff_hash.clone_from(&input.diff_hash);
    row.last_test_sig.clone_from(&input.test_sig);
    // Keep the stall projection in the same transaction as the idle-counter
    // update (Breaker 1 below flips severity to stuck/switch_approach).
    row.sync_stall_from_idle();

    if row.idle_stall_count >= CIRCUIT_STALL_THRESHOLD {
        row.fleet_state = "paused_circuit".to_owned();
        row.hold_reason = Some("stall_limit".to_owned());
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;
        write_whip_baseline_conn(
            &tx,
            scope_key,
            input.seq,
            &input.diff_hash,
            &input.test_sig,
            now,
        )?;
        let _ = upsert_needs_you_card_conn(
            &tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                thread_id: thread_id.to_owned(),
                priority: 0,
                card_kind: "circuit_break".to_owned(),
                dedupe_key: format!("stall_limit:{scope_key}"),
                line1_state: format!(
                    "空转熔断 · 连续 {} 轮无实质 diff 或测试进展",
                    row.idle_stall_count
                ),
                line2_blocker: format!(
                    "线程 {thread_id} 已连续 {} 轮未推进代码或测试指纹，已熔断暂停等待人工介入。",
                    row.idle_stall_count
                ),
                line3_options: json!([
                    {"id": "resume", "label": "我已调整方向，恢复巡航"},
                    {"id": "pause_thread", "label": "保持暂停"}
                ]),
                evidence: json!({
                    "reason": "stall_limit",
                    "idleStallCount": row.idle_stall_count,
                    "seq": input.seq,
                    "diffHash": input.diff_hash,
                    "testSig": input.test_sig,
                    "openGapsHash": input.open_gaps_hash,
                }),
            },
            now,
            true,
        )?;
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:stall_limit".to_owned(),
                decision: "circuit_tripped".to_owned(),
                detail_json: json!({
                    "reason": "stall_limit",
                    "idleStallCount": row.idle_stall_count,
                    "seq": input.seq,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::CircuitTripped {
            reason: "stall_limit".to_owned(),
        });
    }

    let effective_prompt = if row.idle_stall_count == STEER_STALL_THRESHOLD {
        format!(
            "[Companion Steer] [Companion Steer · 连续 2 轮无实质进展，禁止重复原思路] 请立即停止重复前两轮未产生 diff/测试进展的方案，先重新定位根因并切换实现策略：{base_prompt}"
        )
    } else {
        base_prompt
    };

    // Breaker 2: Non-Exempt Redline Defer — NEVER create a dispatch permit on redline hit!
    if let Some(rule) = detect_whip_redline(&effective_prompt) {
        row.fleet_state = "needs_you".to_owned();
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;
        write_whip_baseline_conn(
            &tx,
            scope_key,
            input.seq,
            &input.diff_hash,
            &input.test_sig,
            now,
        )?;
        let prompt_hash = &sha256_hex(effective_prompt.as_bytes())[..16];
        let _ = upsert_needs_you_card_conn(
            &tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                thread_id: thread_id.to_owned(),
                priority: 0,
                card_kind: "defer_redline".to_owned(),
                dedupe_key: format!("defer_redline:{scope_key}:{rule}:{prompt_hash}"),
                line1_state: format!("SKIPPED_FOR_PERSON · 触发高危红线拦截 ({rule})"),
                line2_blocker: format!(
                    "候选鞭策指令命中不可豁免红线 `{rule}`，已禁止自动派发并转交人工确认。"
                ),
                line3_options: json!([
                    {"id": "ack_skip", "label": "保持跳过（由人工处理）"},
                    {"id": "dismiss", "label": "忽略该项"}
                ]),
                evidence: json!({
                    "status": "SKIPPED_FOR_PERSON",
                    "rule": rule,
                    "blockedPrompt": effective_prompt,
                }),
            },
            now,
            false,
        )?;
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:redline_blocked".to_owned(),
                decision: "blocked_redline".to_owned(),
                detail_json: json!({
                    "status": "SKIPPED_FOR_PERSON",
                    "rule": rule,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::DeferredRedline { rule });
    }

    // Bounded read-only gate: the server maps `bounded` to
    // allow_dispatch=false (client-supplied values are ignored). Never mint a
    // permit and never insert a dispatch row; at the stall==2 steer point,
    // surface a read-only NeedsYou card instead of dispatching.
    if !input.allow_dispatch {
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;
        write_whip_baseline_conn(
            &tx,
            scope_key,
            input.seq,
            &input.diff_hash,
            &input.test_sig,
            now,
        )?;
        let steer_card_id = if row.idle_stall_count == STEER_STALL_THRESHOLD {
            let stored = upsert_needs_you_card_conn(
                &tx,
                &NeedsYouCardInput {
                    card_id: String::new(),
                    project_id: project_id.to_owned(),
                    scope_key: scope_key.to_owned(),
                    thread_id: thread_id.to_owned(),
                    priority: 0,
                    card_kind: "circuit_break".to_owned(),
                    dedupe_key: format!("stall_limit:{scope_key}"),
                    line1_state: format!(
                        "空转提醒 · 连续 {} 轮无实质进展（bounded 只读，未派发）",
                        row.idle_stall_count
                    ),
                    line2_blocker: format!(
                        "线程 {thread_id} 已连续 {} 轮未推进代码或测试指纹，当前 bounded 模式仅提醒不自动派发，请手动调整方向。",
                        row.idle_stall_count
                    ),
                    line3_options: json!([
                        {"id": "resume", "label": "我已调整方向，继续观察"},
                        {"id": "pause_thread", "label": "保持暂停"}
                    ]),
                    evidence: json!({
                        "reason": "stall_limit",
                        "boundedReadonly": true,
                        "idleStallCount": row.idle_stall_count,
                        "seq": input.seq,
                        "diffHash": input.diff_hash,
                        "testSig": input.test_sig,
                        "openGapsHash": input.open_gaps_hash,
                    }),
                },
                now,
                true,
            )?;
            stored.card_id
        } else {
            String::new()
        };
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "fleet_scheduler".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: input.watched,
                action_kind: "whip_eval:bounded_no_dispatch".to_owned(),
                decision: "skipped_zero_delta".to_owned(),
                detail_json: json!({
                    "idleStallCount": row.idle_stall_count,
                    "seq": input.seq,
                    "cardId": steer_card_id,
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(WhipDecision::SkippedZeroDelta);
    }

    // Budget lease was acquired and checked BEFORE Breaker 1 above; if we reach
    // here, `budget_lease` is either `None` (unlimited legacy caller) or
    // `Some(lease)` with `lease.allowed() == true`, and will be committed ONLY
    // after the SQLite transaction below succeeds.

    // Issue Verified Headless Dispatch Permit.
    let permit = insert_dispatch_conn(
        &tx,
        &NewFleetDispatchInput {
            project_id: project_id.to_owned(),
            scope_key: scope_key.to_owned(),
            thread_id: thread_id.to_owned(),
            prompt_text: effective_prompt,
            work_item_id: input.work_item_id.clone(),
            initiator_kind: "fleet_scheduler".to_owned(),
        },
        now,
    )?;

    row.hold_reason = None;
    row.fleet_state = "cruising".to_owned();
    row.updated_at_ms = now;
    write_thread_conn(&tx, &row)?;
    write_whip_baseline_conn(
        &tx,
        scope_key,
        input.seq,
        &input.diff_hash,
        &input.test_sig,
        now,
    )?;

    insert_audit_conn(
        &tx,
        &FleetAuditEntry {
            id: 0,
            ts_ms: now,
            project_id: project_id.to_owned(),
            scope_key: scope_key.to_owned(),
            initiator_kind: "fleet_scheduler".to_owned(),
            actor_kind: "companion_ember".to_owned(),
            watched: input.watched,
            action_kind: if row.idle_stall_count == STEER_STALL_THRESHOLD {
                "whip_eval:steer_dispatch".to_owned()
            } else {
                "whip_eval:dispatch_queued".to_owned()
            },
            decision: "allowed".to_owned(),
            detail_json: json!({
                "attemptId": permit.attempt_id,
                "commandId": permit.command_id,
                "messageId": permit.message_id,
                "authGeneration": permit.auth_generation,
                "idleStallCount": row.idle_stall_count,
            })
            .to_string(),
        },
    )?;

    tx.commit()?;
    if let Some(lease) = budget_lease {
        lease.commit_consume()?;
    }
    Ok(WhipDecision::DispatchQueued { permit })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrillOptionSpec {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub boundary_rule: Option<String>,
    #[serde(default)]
    pub trigger_text: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeriodicSkillInput {
    pub scope: ScopeKey,
    #[serde(default)]
    pub has_delta: bool,
    #[serde(default)]
    pub grill_commit_delta: i64,
    #[serde(default)]
    pub touches_sensitive_boundary: bool,
    #[serde(default)]
    pub open_boundary_gap_count: Option<usize>,
    #[serde(default)]
    pub grill_topic: Option<String>,
    #[serde(default)]
    pub grill_options: Vec<GrillOptionSpec>,
    #[serde(default)]
    pub boost_rework_count: i64,
    #[serde(default)]
    pub has_bloat_signal: bool,
    #[serde(default)]
    pub boost_target: Option<String>,
    #[serde(default)]
    pub dedupe_tag: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeriodicSkillReport {
    pub skipped_zero_delta: bool,
    pub grill_card: Option<NeedsYouCard>,
    pub boost_card: Option<NeedsYouCard>,
}

pub fn evaluate_periodic_skills(
    store: &mut Store,
    input: &PeriodicSkillInput,
) -> Result<PeriodicSkillReport> {
    evaluate_periodic_skills_with_pause(store, input, None)
}

pub fn evaluate_periodic_skills_with_pause(
    store: &mut Store,
    input: &PeriodicSkillInput,
    authoritative_paused: Option<bool>,
) -> Result<PeriodicSkillReport> {
    if !input.has_delta {
        return Ok(PeriodicSkillReport {
            skipped_zero_delta: true,
            grill_card: None,
            boost_card: None,
        });
    }

    let canon = input.scope.canonical()?;
    let wiki_project_key = wiki::key(&input.scope)?;
    let now = now_epoch_ms();
    let tag = input
        .dedupe_tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("active");

    let tx = store
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let global_paused = match authoritative_paused {
        Some(p) => p,
        None => read_global_paused_opt_conn(&tx)?.unwrap_or(false),
    };
    if global_paused {
        return Ok(PeriodicSkillReport::default());
    }

    let watched = tx
        .query_row(
            "SELECT watched FROM companion_fleet_threads WHERE scope_key = ?1",
            [&canon],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )
        .optional()?
        .unwrap_or(false);

    let open_gap_count = match input.open_boundary_gap_count {
        Some(n) => n,
        None => {
            let bus_gaps: i64 = tx.query_row(
                "SELECT COUNT(*) FROM companion_work_items
                 WHERE project_id = ?1 AND kind = 'boundary_gap' AND status = 'open'",
                [&input.scope.project_id],
                |r| r.get(0),
            )?;
            let pending_boundaries: i64 = tx.query_row(
                "SELECT COUNT(*) FROM companion_wiki_boundaries
                 WHERE project_key = ?1 AND status = 'pending'",
                [&wiki_project_key],
                |r| r.get(0),
            )?;
            usize::try_from(bus_gaps.saturating_add(pending_boundaries)).unwrap_or(0)
        }
    };

    let mut report = PeriodicSkillReport::default();

    // Periodic /grill-me trigger (P1 grill_mini card, <= 3 options, 0 auto-dispatch).
    if input.grill_commit_delta >= GRILL_COMMIT_DELTA_THRESHOLD
        || input.touches_sensitive_boundary
        || open_gap_count >= GRILL_OPEN_GAP_THRESHOLD
    {
        let topic = input
            .grill_topic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("敏感模块架构与权限边界");
        let options_val = if input.grill_options.is_empty() {
            json!([
                {
                    "id": "lock_strict",
                    "label": "锁定严格红线边界",
                    "boundaryRule": format!("严格禁止未经审批突破{topic}"),
                    "level": "red"
                },
                {
                    "id": "lock_amber",
                    "label": "锁定常规提醒边界",
                    "boundaryRule": format!("修改{topic}时必须附带回归测试验证"),
                    "level": "amber"
                },
                {
                    "id": "keep_ flexible",
                    "label": "仅锁定最小接口契约",
                    "boundaryRule": format!("保持{topic}对外契约向后兼容"),
                    "level": "amber"
                }
            ])
        } else {
            let capped: Vec<&GrillOptionSpec> = input.grill_options.iter().take(3).collect();
            serde_json::to_value(capped)?
        };

        let card = upsert_needs_you_card_conn(
            &tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: input.scope.project_id.clone(),
                scope_key: canon.clone(),
                thread_id: input.scope.thread_id.clone(),
                priority: 1,
                card_kind: "grill_mini".to_owned(),
                dedupe_key: format!("grill_mini:{canon}:{tag}"),
                line1_state: format!(
                    "Periodic /grill-me · 检测到边界收敛信号 (commits={}, gaps={open_gap_count})",
                    input.grill_commit_delta
                ),
                line2_blocker: format!("请拍板锁定 {topic} 的永久边界规则（最多 3 选 1）"),
                line3_options: options_val,
                evidence: json!({
                    "scope": input.scope,
                    "grillCommitDelta": input.grill_commit_delta,
                    "touchesSensitiveBoundary": input.touches_sensitive_boundary,
                    "openBoundaryGapCount": open_gap_count,
                    "topic": topic,
                }),
            },
            now,
            true,
        )?;
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: input.scope.project_id.clone(),
                scope_key: canon.clone(),
                initiator_kind: "grill_periodic".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched,
                action_kind: "periodic_grill:card_emitted".to_owned(),
                decision: "allowed".to_owned(),
                detail_json: json!({
                    "cardId": card.card_id,
                    "grillCommitDelta": input.grill_commit_delta,
                    "touchesSensitiveBoundary": input.touches_sensitive_boundary,
                    "openBoundaryGapCount": open_gap_count,
                })
                .to_string(),
            },
        )?;
        report.grill_card = Some(card);
    }

    // Periodic /boost trigger (P2 boost_proposal card — NEVER auto-dispatches code changes!).
    if input.boost_rework_count >= BOOST_REWORK_THRESHOLD || input.has_bloat_signal {
        let target = input
            .boost_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("热点路径重构与体积收敛");
        let card = upsert_needs_you_card_conn(
            &tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: input.scope.project_id.clone(),
                scope_key: canon.clone(),
                thread_id: input.scope.thread_id.clone(),
                priority: 2,
                card_kind: "boost_proposal".to_owned(),
                dedupe_key: format!("boost_proposal:{canon}:{tag}"),
                line1_state: format!(
                    "Periodic /boost · 检测到可优化信号 (reworks={}, bloat={})",
                    input.boost_rework_count, input.has_bloat_signal
                ),
                line2_blocker: format!(
                    "建议对 {target} 在隔离 worktree 执行基准测试（仅 >= 15% 提升且全绿才保留）"
                ),
                line3_options: json!([
                    {"id": "approve", "label": "批准隔离 Worktree 基准测试与优化"},
                    {"id": "skip", "label": "暂不执行"}
                ]),
                evidence: json!({
                    "scope": input.scope,
                    "boostReworkCount": input.boost_rework_count,
                    "hasBloatSignal": input.has_bloat_signal,
                    "target": target,
                }),
            },
            now,
            true,
        )?;
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: input.scope.project_id.clone(),
                scope_key: canon,
                initiator_kind: "boost_periodic".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched,
                action_kind: "periodic_boost:card_emitted".to_owned(),
                decision: "allowed".to_owned(),
                detail_json: json!({
                    "cardId": card.card_id,
                    "boostReworkCount": input.boost_rework_count,
                    "hasBloatSignal": input.has_bloat_signal,
                })
                .to_string(),
            },
        )?;
        report.boost_card = Some(card);
    }

    tx.commit()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Error};
    use t3_memory::time::now_epoch_ms;

    const SCOPE: &str = "local:proj-a::wt-1:thread-1";

    fn eval_input(seq: i64, diff_hash: &str, mode: &str, allow_dispatch: bool) -> WhipEvalInput {
        WhipEvalInput {
            project_id: "proj-a".to_owned(),
            scope_key: SCOPE.to_owned(),
            thread_id: "thread-1".to_owned(),
            watched: false,
            model_tier: "unlimited".to_owned(),
            autopilot_mode: mode.to_owned(),
            seq,
            diff_hash: diff_hash.to_owned(),
            test_sig: "test-1".to_owned(),
            open_gaps_hash: String::new(),
            plan_pending_steps: 2,
            has_verified_test_pass: false,
            quota_remaining_pct: None,
            candidate_prompt: Some(
                "Continue the implementation and run the targeted tests.".to_owned(),
            ),
            work_item_id: None,
            grill_commit_delta: None,
            touches_sensitive_boundary: false,
            boost_rework_count: None,
            has_bloat_signal: false,
            allow_dispatch,
        }
    }

    fn dispatch_count(store: &Store) -> Result<i64> {
        Ok(store
            .db
            .query_row("SELECT COUNT(*) FROM companion_fleet_dispatches", [], |r| {
                r.get(0)
            })?)
    }

    fn card_count(store: &Store, dedupe_key: &str) -> Result<i64> {
        Ok(store.db.query_row(
            "SELECT COUNT(*) FROM companion_needs_you WHERE dedupe_key = ?1 AND status = 'open'",
            [dedupe_key],
            |r| r.get(0),
        )?)
    }

    #[test]
    fn allow_dispatch_defaults_true_for_legacy_payloads() -> Result<()> {
        let parsed: WhipEvalInput = serde_json::from_value(serde_json::json!({
            "projectId": "proj-a",
            "scopeKey": SCOPE,
            "threadId": "thread-1"
        }))
        .map_err(|_| Error::Invalid)?;
        assert!(parsed.allow_dispatch);
        Ok(())
    }

    #[test]
    fn bounded_never_dispatches_and_steer_surfaces_readonly_card() -> Result<()> {
        let mut store = Store::in_memory(Config::default())?;
        // Progressed first turn: still zero dispatch in bounded/read-only.
        let first = evaluate_whip_step(&mut store, &eval_input(1, "diff-a", "bounded", false))?;
        assert_eq!(first, WhipDecision::SkippedZeroDelta);
        let second = evaluate_whip_step(&mut store, &eval_input(2, "diff-a", "bounded", false))?;
        assert_eq!(second, WhipDecision::SkippedZeroDelta);
        // Third turn hits the stall==2 steer point: card only, no dispatch.
        let third = evaluate_whip_step(&mut store, &eval_input(3, "diff-a", "bounded", false))?;
        assert_eq!(third, WhipDecision::SkippedZeroDelta);
        assert_eq!(dispatch_count(&store)?, 0);
        assert_eq!(card_count(&store, &format!("stall_limit:{SCOPE}"))?, 1);
        let row = store.fleet_thread(SCOPE)?.ok_or(Error::Invalid)?;
        assert_eq!(row.idle_stall_count, 2);
        assert_ne!(row.fleet_state, "paused_circuit");
        assert_eq!(row.fleet_state, "needs_you");
        Ok(())
    }

    #[test]
    fn budget_exhaustion_blocks_dispatch_without_circuit_trip() -> Result<()> {
        let mut store = Store::in_memory(Config::default())?;
        let budget = HubAutoloopBudget::in_memory(1);
        let eval = |store: &mut Store, seq: i64, diff: &str, mode: &str| {
            evaluate_whip_step_with_pause(
                store,
                &eval_input(seq, diff, mode, true),
                None,
                Some(&budget),
            )
        };
        let queued = eval(&mut store, 1, "diff-a", "red_hunter")?;
        assert!(
            matches!(queued, WhipDecision::DispatchQueued { .. }),
            "{queued:?}"
        );
        assert_eq!(dispatch_count(&store)?, 1);
        assert_eq!(budget.snapshot().used, 1);

        // 4 consecutive non-progressed evaluations while exhausted MUST keep
        // returning BudgetExhausted without incrementing idle_stall_count or
        // tripping paused_circuit (stall_limit).
        for seq in 2..=5 {
            let blocked = eval(&mut store, seq, "diff-a", "red_hunter")?;
            assert_eq!(blocked, WhipDecision::BudgetExhausted { used: 1, cap: 1 });
            assert_eq!(blocked.kind_str(), "budget_exhausted");
            assert_eq!(dispatch_count(&store)?, 1);
            let row = store.fleet_thread(SCOPE)?.ok_or(Error::Invalid)?;
            assert_ne!(row.fleet_state, "paused_circuit");
            assert_eq!(
                row.idle_stall_count, 0,
                "budget-throttled turn seq={seq} must not increment idle_stall_count"
            );
            assert_eq!(row.stall_severity, "ok");
        }
        assert_eq!(card_count(&store, &format!("budget_exhausted:{SCOPE}"))?, 1);

        // A progressed turn still cannot dispatch past the exhausted cap,
        // and the failed attempts never burn quota.
        let still = eval(&mut store, 6, "diff-b", "blue_solver")?;
        assert_eq!(still.kind_str(), "budget_exhausted");
        assert_eq!(dispatch_count(&store)?, 1);
        assert_eq!(budget.snapshot().used, 1);
        assert_eq!(budget.snapshot().cap, 1);

        // Once a fresh (or window-reset) budget allows dispatch again, the
        // thread resumes automatically without manual circuit unlock.
        let reset_budget = HubAutoloopBudget::in_memory(2);
        let recovered = evaluate_whip_step_with_pause(
            &mut store,
            &eval_input(7, "diff-b", "red_hunter", true),
            None,
            Some(&reset_budget),
        )?;
        assert!(
            matches!(recovered, WhipDecision::DispatchQueued { .. }),
            "expected auto-recovery after budget window reset: {recovered:?}"
        );
        assert_eq!(dispatch_count(&store)?, 2);
        Ok(())
    }

    #[test]
    fn budget_window_expiry_resets_and_dispatch_resumes() -> Result<()> {
        let mut store = Store::in_memory(Config::default())?;
        let hub = std::env::temp_dir().join(format!(
            "t3-whip-budget-window-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let comp_dir = hub.join("companion");
        std::fs::create_dir_all(&comp_dir)?;
        let expired_start = now_epoch_ms() - 86_400_001;
        std::fs::write(
            comp_dir.join("autoloop-budget.json"),
            serde_json::json!({
                "globalDispatchUsed": 1,
                "globalDispatchCap": 1,
                "windowStartMs": expired_start,
            })
            .to_string(),
        )?;
        let budget = HubAutoloopBudget::load(&hub);
        let resumed = evaluate_whip_step_with_pause(
            &mut store,
            &eval_input(1, "diff-a", "red_hunter", true),
            None,
            Some(&budget),
        )?;
        assert!(
            matches!(resumed, WhipDecision::DispatchQueued { .. }),
            "{resumed:?}"
        );
        assert_eq!(dispatch_count(&store)?, 1);
        let snap = budget.snapshot();
        assert_eq!(snap.used, 1);
        assert!(snap.window_start_ms > expired_start);
        if let Err(e) = std::fs::remove_dir_all(&hub)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("whip budget window cleanup {}: {e}", hub.display());
        }
        Ok(())
    }

    #[test]
    fn breaker1_trip_syncs_stall_projection_atomically() -> Result<()> {
        let mut store = Store::in_memory(Config::default())?;
        let first = evaluate_whip_step(&mut store, &eval_input(1, "diff-a", "red_hunter", true))?;
        assert!(
            matches!(first, WhipDecision::DispatchQueued { .. }),
            "{first:?}"
        );
        let _ = evaluate_whip_step(&mut store, &eval_input(2, "diff-a", "red_hunter", true))?;
        let _ = evaluate_whip_step(&mut store, &eval_input(3, "diff-a", "red_hunter", true))?;
        let tripped = evaluate_whip_step(&mut store, &eval_input(4, "diff-a", "red_hunter", true))?;
        assert_eq!(
            tripped,
            WhipDecision::CircuitTripped {
                reason: "stall_limit".to_owned()
            }
        );
        let row = store.fleet_thread(SCOPE)?.ok_or(Error::Invalid)?;
        assert_eq!(row.fleet_state, "paused_circuit");
        assert_eq!(row.idle_stall_count, 3);
        assert_eq!(row.zero_diff_turns, 3);
        assert_eq!(row.stall_severity, "stuck");
        assert_eq!(row.suggested_action, "switch_approach");

        // Resuming via resolveCard resets idle_stall_count -> 0 and MUST drop
        // idle-driven stuck back to ok when repeat counts are 0.
        let snap = store.fleet_snapshot("proj-a")?;
        let circuit_card = snap
            .cards
            .iter()
            .find(|c| c.card_kind == "circuit_break")
            .ok_or(Error::Invalid)?;
        let _ = store.resolve_needs_you_card_with_effects(
            "proj-a",
            &circuit_card.card_id,
            "resume",
            "resolve",
            None,
        )?;
        let resumed_row = store.fleet_thread(SCOPE)?.ok_or(Error::Invalid)?;
        assert_eq!(resumed_row.idle_stall_count, 0);
        assert_eq!(resumed_row.zero_diff_turns, 0);
        assert_eq!(resumed_row.stall_severity, "ok");
        assert_eq!(resumed_row.suggested_action, "continue");

        // Reaching warn (idle=2) then producing new diff progress MUST drop back to ok.
        let _ = evaluate_whip_step(&mut store, &eval_input(5, "diff-b", "red_hunter", true))?;
        let _ = evaluate_whip_step(&mut store, &eval_input(6, "diff-b", "red_hunter", true))?;
        let _ = evaluate_whip_step(&mut store, &eval_input(7, "diff-b", "red_hunter", true))?;
        let warn_row = store.fleet_thread(SCOPE)?.ok_or(Error::Invalid)?;
        assert_eq!(warn_row.stall_severity, "warn");
        let _ = evaluate_whip_step(&mut store, &eval_input(8, "diff-c", "red_hunter", true))?;
        let ok_row = store.fleet_thread(SCOPE)?.ok_or(Error::Invalid)?;
        assert_eq!(ok_row.zero_diff_turns, 0);
        assert_eq!(ok_row.stall_severity, "ok");
        assert_eq!(ok_row.suggested_action, "continue");

        // Repeat-tool/error driven severity is preserved when idle resets to 0.
        let repeat_report = crate::StallReport {
            repeat_tool_count: 5,
            repeat_error_count: 0,
            zero_diff_turns: 0,
            spinning_on: "cargo test".to_owned(),
            severity: crate::StallSeverity::Stuck,
            suggested_action: "switch_approach".to_owned(),
        };
        assert!(store.write_stall_report(SCOPE, &repeat_report, 99)?);
        let _ = evaluate_whip_step(&mut store, &eval_input(9, "diff-d", "red_hunter", true))?;
        let repeat_row = store.fleet_thread(SCOPE)?.ok_or(Error::Invalid)?;
        assert_eq!(repeat_row.zero_diff_turns, 0);
        assert_eq!(repeat_row.stall_severity, "stuck");
        assert_eq!(repeat_row.suggested_action, "switch_approach");
        Ok(())
    }
}
