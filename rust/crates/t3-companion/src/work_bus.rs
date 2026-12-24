//! V10 Red-Blue Shared SQLite Work Bus + `BootRecovery`.

use crate::autoloop_budget::HubAutoloopBudget;
use crate::{
    Error, FleetAuditEntry, FleetDispatchPermit, NeedsYouCardInput, NewFleetDispatchInput, Result,
    ScopeKey, Store,
    store::fleet::{
        active_inflight_or_unknown_conn, generate_prefixed_hex_id, insert_audit_conn,
        insert_dispatch_conn, read_global_paused_opt_conn, read_thread_conn,
        recover_stale_claimed_dispatches_conn, require_non_empty, upsert_needs_you_card_conn,
        write_thread_conn,
    },
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use t3_memory::time::now_epoch_ms;

pub const DEFAULT_LEASE_MS: i64 = 30 * 60 * 1000;
pub const MAX_HOP_DEPTH: i64 = 3;
pub const MAX_WORK_ITEM_FAILURES: i64 = 5;

fn default_priority() -> i64 {
    50
}

fn default_empty_object() -> Value {
    json!({})
}

fn validate_work_item_kind(kind: &str) -> Result<&str> {
    match kind {
        "bug_issue" | "boundary_gap" | "perf_proposal" => Ok(kind),
        _ => Err(Error::Invalid),
    }
}

fn validate_complete_outcome(outcome: &str) -> Result<&str> {
    match outcome {
        "pr_ready" | "deferred_human" | "closed" | "rejected" => Ok(outcome),
        _ => Err(Error::Invalid),
    }
}

fn cancel_pending_dispatches_for_work_item_conn(
    db: &Connection,
    project_id: &str,
    work_item_id: &str,
    reason: &str,
    now_ms: i64,
) -> Result<usize> {
    Ok(db.execute(
        "UPDATE companion_fleet_dispatches
         SET status = 'cancelled',
             error_text = ?1,
             updated_at_ms = ?2
         WHERE project_id = ?3
           AND work_item_id = ?4
           AND status = 'pending'",
        params![reason, now_ms, project_id, work_item_id],
    )?)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemRow {
    pub id: String,
    pub project_id: String,
    pub kind: String,
    pub dedupe_key: String,
    pub priority: i64,
    pub status: String,
    pub source_thread_id: String,
    pub assignee_thread_id: Option<String>,
    pub lease_owner: Option<String>,
    pub lease_expires_at_ms: Option<i64>,
    pub hop_depth: i64,
    pub payload: Value,
    pub result: Option<Value>,
    pub fail_count: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueWorkItemInput {
    pub kind: String,
    pub dedupe_key: String,
    #[serde(default = "default_priority")]
    pub priority: i64,
    #[serde(default)]
    pub hop_depth: i64,
    #[serde(default = "default_empty_object")]
    pub payload: Value,
}

#[derive(Debug, Clone)]
pub struct ClaimWorkItemOptions<'a> {
    pub lease_ms: Option<i64>,
    pub kinds: Option<&'a [String]>,
    pub allow_self: bool,
    pub queue_dispatch: bool,
    pub external_paused: bool,
    pub authoritative_paused: Option<bool>,
    pub autoloop_budget: Option<Arc<HubAutoloopBudget>>,
}

impl Default for ClaimWorkItemOptions<'_> {
    fn default() -> Self {
        Self {
            lease_ms: None,
            kinds: None,
            allow_self: false,
            queue_dispatch: true,
            external_paused: false,
            authoritative_paused: None,
            autoloop_budget: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteWorkItemInput {
    #[serde(alias = "id")]
    pub work_item_id: String,
    pub outcome: String,
    #[serde(default = "default_empty_object")]
    pub result: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootRecoveryReport {
    pub scanned_expired: usize,
    pub reopened_ids: Vec<String>,
    pub deferred_human_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkBusStats {
    pub open: usize,
    pub leased: usize,
    pub pr_ready: usize,
    pub deferred_human: usize,
    pub closed: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkBusSnapshot {
    pub items: Vec<WorkItemRow>,
    pub stats: WorkBusStats,
}

const WORK_ITEM_COLS: &str = "id, project_id, kind, dedupe_key, priority, status, \
    source_thread_id, assignee_thread_id, lease_owner, lease_expires_at_ms, hop_depth, \
    payload_json, result_json, fail_count, created_at_ms, updated_at_ms";

fn decode_work_item_row(row: &Row<'_>) -> Result<WorkItemRow> {
    let payload_raw: String = row.get(11)?;
    let result_raw: Option<String> = row.get(12)?;
    Ok(WorkItemRow {
        id: row.get(0)?,
        project_id: row.get(1)?,
        kind: row.get(2)?,
        dedupe_key: row.get(3)?,
        priority: row.get(4)?,
        status: row.get(5)?,
        source_thread_id: row.get(6)?,
        assignee_thread_id: row.get(7)?,
        lease_owner: row.get(8)?,
        lease_expires_at_ms: row.get(9)?,
        hop_depth: row.get(10)?,
        payload: serde_json::from_str(&payload_raw)?,
        result: result_raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?,
        fail_count: row.get(13)?,
        created_at_ms: row.get(14)?,
        updated_at_ms: row.get(15)?,
    })
}

pub fn enqueue_work_item(
    store: &mut Store,
    scope: &ScopeKey,
    input: EnqueueWorkItemInput,
) -> Result<WorkItemRow> {
    let canon = scope.canonical()?;
    let project_id = require_non_empty(&scope.project_id)?;
    let source_thread_id = require_non_empty(&scope.thread_id)?;
    let kind = validate_work_item_kind(&input.kind)?;
    let dedupe_key = require_non_empty(&input.dedupe_key)?;
    if !(0..=MAX_HOP_DEPTH).contains(&input.hop_depth) {
        return Err(Error::Invalid);
    }
    if !input.payload.is_object() {
        return Err(Error::Invalid);
    }

    // Hard Anti-Noise Gate for `bug_issue`: requires non-empty redReproCmd + non-zero integer redExitCode.
    if kind == "bug_issue" {
        let repro_ok = input
            .payload
            .get("redReproCmd")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let exit_ok = input
            .payload
            .get("redExitCode")
            .and_then(Value::as_i64)
            .is_some_and(|code| code != 0);
        if !repro_ok || !exit_ok {
            return Err(Error::Invalid);
        }
    }

    let payload_json = serde_json::to_string(&input.payload)?;
    let candidate_id = generate_prefixed_hex_id("wi");
    let now = now_epoch_ms();

    let tx = store
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO companion_work_items (
            id, project_id, kind, dedupe_key, priority, status,
            source_thread_id, assignee_thread_id, lease_owner, lease_expires_at_ms,
            hop_depth, payload_json, result_json, fail_count, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, NULL, NULL, NULL, ?7, ?8, NULL, 0, ?9, ?10)
         ON CONFLICT(dedupe_key) DO UPDATE SET
            updated_at_ms = CASE
                WHEN companion_work_items.status = 'open' THEN excluded.updated_at_ms
                ELSE companion_work_items.updated_at_ms
            END
         WHERE companion_work_items.project_id = excluded.project_id",
        params![
            candidate_id,
            project_id,
            kind,
            dedupe_key,
            input.priority,
            source_thread_id,
            input.hop_depth,
            payload_json,
            now,
            now,
        ],
    )?;

    let stored = tx
        .query_row(
            &format!("SELECT {WORK_ITEM_COLS} FROM companion_work_items WHERE dedupe_key = ?1"),
            [dedupe_key],
            |r| Ok(decode_work_item_row(r)),
        )
        .optional()?
        .transpose()?
        .ok_or(Error::Invalid)?;
    if stored.project_id != project_id {
        return Err(Error::Invalid);
    }

    let watched = read_thread_conn(&tx, &canon)?.is_some_and(|r| r.watched);
    insert_audit_conn(
        &tx,
        &FleetAuditEntry {
            id: 0,
            ts_ms: now,
            project_id: project_id.to_owned(),
            scope_key: canon,
            initiator_kind: "work_bus".to_owned(),
            actor_kind: "companion_ember".to_owned(),
            watched,
            action_kind: "work_bus:enqueue".to_owned(),
            decision: "allowed".to_owned(),
            detail_json: json!({
                "workItemId": stored.id,
                "kind": stored.kind,
                "dedupeKey": stored.dedupe_key,
                "sourceThreadId": stored.source_thread_id,
                "hopDepth": stored.hop_depth,
                "deduped": stored.id != candidate_id,
            })
            .to_string(),
        },
    )?;

    tx.commit()?;
    Ok(stored)
}

pub fn claim_next_work_item(
    store: &mut Store,
    scope: &ScopeKey,
    lease_ms: Option<i64>,
    kinds: Option<&[String]>,
) -> Result<Option<(WorkItemRow, Option<FleetDispatchPermit>)>> {
    claim_next_work_item_with_options(
        store,
        scope,
        ClaimWorkItemOptions {
            lease_ms,
            kinds,
            ..ClaimWorkItemOptions::default()
        },
    )
}

pub fn claim_next_work_item_with_options(
    store: &mut Store,
    scope: &ScopeKey,
    opts: ClaimWorkItemOptions<'_>,
) -> Result<Option<(WorkItemRow, Option<FleetDispatchPermit>)>> {
    let canon = scope.canonical()?;
    let project_id = require_non_empty(&scope.project_id)?;
    let claimer_thread_id = require_non_empty(&scope.thread_id)?;
    let lease_ms = opts.lease_ms.unwrap_or(DEFAULT_LEASE_MS);
    if lease_ms <= 0 {
        return Err(Error::Invalid);
    }
    if let Some(ks) = opts.kinds {
        if ks.is_empty() {
            return Ok(None);
        }
        for k in ks {
            validate_work_item_kind(k)?;
        }
    }

    let now = now_epoch_ms();
    let expires_at_ms = now.saturating_add(lease_ms);

    let tx = store
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let _ = recover_stale_claimed_dispatches_conn(&tx, project_id, now)?;
    let paused = match opts.authoritative_paused {
        Some(p) => p,
        None => opts.external_paused || read_global_paused_opt_conn(&tx)?.unwrap_or(false),
    };
    if paused && opts.queue_dispatch {
        tx.commit()?;
        return Ok(None);
    }

    let mut stmt = tx.prepare(&format!(
        "SELECT {WORK_ITEM_COLS}
         FROM companion_work_items
         WHERE project_id = ?1
           AND status = 'open'
           AND hop_depth < ?2
           AND (?3 != 0 OR source_thread_id != ?4)
         ORDER BY priority ASC, created_at_ms ASC, id ASC
         LIMIT 64"
    ))?;
    let mut rows = stmt.query(params![
        project_id,
        MAX_HOP_DEPTH,
        i64::from(opts.allow_self),
        claimer_thread_id,
    ])?;

    let mut selected: Option<WorkItemRow> = None;
    while let Some(row) = rows.next()? {
        let decoded = decode_work_item_row(row)?;
        if opts
            .kinds
            .is_none_or(|allowed| allowed.iter().any(|k| k == &decoded.kind))
        {
            selected = Some(decoded);
            break;
        }
    }
    drop(rows);
    drop(stmt);

    let Some(mut item) = selected else {
        tx.commit()?;
        return Ok(None);
    };

    let next_hop = item.hop_depth.saturating_add(1);
    if next_hop > MAX_HOP_DEPTH {
        return Err(Error::Invalid);
    }

    let changed = tx.execute(
        "UPDATE companion_work_items
         SET status = 'leased',
             assignee_thread_id = ?1,
             lease_owner = ?2,
             lease_expires_at_ms = ?3,
             hop_depth = ?4,
             updated_at_ms = ?5
         WHERE id = ?6 AND status = 'open'",
        params![
            claimer_thread_id,
            canon,
            expires_at_ms,
            next_hop,
            now,
            item.id,
        ],
    )?;
    if changed != 1 {
        return Err(Error::CasConflict);
    }

    item.status = "leased".to_owned();
    item.assignee_thread_id = Some(claimer_thread_id.to_owned());
    item.lease_owner = Some(canon.clone());
    item.lease_expires_at_ms = Some(expires_at_ms);
    item.hop_depth = next_hop;
    item.updated_at_ms = now;

    let summary = item
        .payload
        .get("title")
        .or_else(|| item.payload.get("summary"))
        .and_then(Value::as_str)
        .unwrap_or(item.dedupe_key.as_str());
    let repro_hint = item
        .payload
        .get("redReproCmd")
        .and_then(Value::as_str)
        .map(|cmd| format!(" 先运行红灯复现命令 `{cmd}` 确认复现，"))
        .unwrap_or_default();
    let prompt_text = format!(
        "[Companion Work Bus · Ticket {} ({})] 已认领工单 `{summary}` (hop={next_hop}/{MAX_HOP_DEPTH})。请在隔离 worktree 中处理：{repro_hint}修复根因使测试由红转绿，通过完整验证门禁与盲审后创建 Draft PR（严禁直接合入主干分支）。",
        item.id, item.kind
    );

    if let Some(rule) = crate::whip_engine::detect_whip_redline(&prompt_text) {
        tx.execute(
            "UPDATE companion_work_items
             SET status = 'deferred_human',
                 assignee_thread_id = NULL,
                 lease_owner = NULL,
                 lease_expires_at_ms = NULL,
                 updated_at_ms = ?1
             WHERE id = ?2",
            params![now, item.id],
        )?;
        item.status = "deferred_human".to_owned();
        item.assignee_thread_id = None;
        item.lease_owner = None;
        item.lease_expires_at_ms = None;
        item.updated_at_ms = now;

        let mut watched = false;
        if let Some(mut row) = read_thread_conn(&tx, &canon)? {
            watched = row.watched;
            if !matches!(row.fleet_state.as_str(), "paused_circuit" | "held_quota") {
                row.fleet_state = "needs_you".to_owned();
                row.updated_at_ms = now;
                write_thread_conn(&tx, &row)?;
            }
        }
        let _ = upsert_needs_you_card_conn(
            &tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: project_id.to_owned(),
                scope_key: canon.clone(),
                thread_id: claimer_thread_id.to_owned(),
                priority: 0,
                card_kind: "defer_redline".to_owned(),
                dedupe_key: format!("work_bus_redline:{}:{}", item.id, rule),
                line1_state: format!(
                    "SKIPPED_FOR_PERSON · 工单 {} 命中高危红线 ({rule})",
                    item.id
                ),
                line2_blocker: format!(
                    "工单 `{summary}` 含不可豁免红线 `{rule}`，已取消租约并转入人工处理，禁止无头自动投递。"
                ),
                line3_options: json!([
                    {"id": "ack_skip", "label": "保持跳过（由人工处理）"},
                    {"id": "dismiss", "label": "忽略该项"}
                ]),
                evidence: json!({
                    "status": "SKIPPED_FOR_PERSON",
                    "rule": rule,
                    "workItemId": item.id,
                    "kind": item.kind,
                    "blockedPrompt": prompt_text,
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
                scope_key: canon,
                initiator_kind: "work_bus".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched,
                action_kind: "work_bus:claim:redline_blocked".to_owned(),
                decision: "blocked_redline".to_owned(),
                detail_json: json!({
                    "workItemId": item.id,
                    "kind": item.kind,
                    "rule": rule,
                    "status": "SKIPPED_FOR_PERSON",
                })
                .to_string(),
            },
        )?;
        tx.commit()?;
        return Ok(Some((item, None)));
    }

    // Same dispatch policy as whip evaluate: only red_hunter/blue_solver
    // claimer threads may mint a dispatch, and we check all suppression gates
    // (paused, inflight_locked, circuit_paused) BEFORE leasing or consuming
    // the hub-level 24h budget so suppressed claims never burn quota or emit
    // false budget_exhausted cards.
    let claimer_row = read_thread_conn(&tx, &canon)?;
    let claimer_watched = claimer_row.as_ref().is_some_and(|r| r.watched);
    let mode_allows_dispatch = claimer_row
        .as_ref()
        .is_some_and(|r| matches!(r.autopilot_mode.as_str(), "red_hunter" | "blue_solver"));
    let inflight_locked = active_inflight_or_unknown_conn(&tx, project_id, &canon)?.is_some();
    let circuit_paused = claimer_row
        .as_ref()
        .is_some_and(|r| r.fleet_state == "paused_circuit");
    let can_mint_dispatch = opts.queue_dispatch
        && mode_allows_dispatch
        && !paused
        && !inflight_locked
        && !circuit_paused;
    let mut budget_lease = None;
    let mut budget_exhausted: Option<(i64, i64, i64)> = None;
    if can_mint_dispatch && let Some(budget) = opts.autoloop_budget.as_ref() {
        let lease = budget.lease();
        if lease.allowed() {
            budget_lease = Some(lease);
        } else {
            budget_exhausted = Some((lease.used(), lease.cap(), lease.window_start_ms()));
        }
    }
    if let Some((used, cap, window_start_ms)) = budget_exhausted {
        let stored = upsert_needs_you_card_conn(
            &tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: project_id.to_owned(),
                scope_key: canon.clone(),
                thread_id: claimer_thread_id.to_owned(),
                priority: 0,
                card_kind: "circuit_break".to_owned(),
                dedupe_key: format!("budget_exhausted:{canon}"),
                line1_state: "全局派发预算耗尽 · 24h 自动派发上限已达".to_owned(),
                line2_blocker: format!(
                    "自动巡检派发已达 24h 上限 ({used}/{cap}), 本轮工单已认领但未派发; 窗口重置后自动恢复。"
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
                    "workItemId": item.id,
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
                scope_key: canon.clone(),
                initiator_kind: "work_bus".to_owned(),
                actor_kind: "companion_ember".to_owned(),
                watched: claimer_watched,
                action_kind: "work_bus:claim:budget_exhausted".to_owned(),
                decision: "deferred".to_owned(),
                detail_json: json!({
                    "reason": "budget_exhausted",
                    "globalDispatchUsed": used,
                    "globalDispatchCap": cap,
                    "windowStartMs": window_start_ms,
                    "workItemId": item.id,
                    "cardId": stored.card_id,
                })
                .to_string(),
            },
        )?;
    }

    let permit = if can_mint_dispatch && budget_exhausted.is_none() {
        Some(insert_dispatch_conn(
            &tx,
            &NewFleetDispatchInput {
                project_id: project_id.to_owned(),
                scope_key: canon.clone(),
                thread_id: claimer_thread_id.to_owned(),
                prompt_text,
                work_item_id: Some(item.id.clone()),
                initiator_kind: "work_bus".to_owned(),
            },
            now,
        )?)
    } else {
        None
    };

    let watched = claimer_watched;
    insert_audit_conn(
        &tx,
        &FleetAuditEntry {
            id: 0,
            ts_ms: now,
            project_id: project_id.to_owned(),
            scope_key: canon,
            initiator_kind: "work_bus".to_owned(),
            actor_kind: "companion_ember".to_owned(),
            watched,
            action_kind: "work_bus:claim".to_owned(),
            decision: "allowed".to_owned(),
            detail_json: json!({
                "workItemId": item.id,
                "kind": item.kind,
                "assigneeThreadId": item.assignee_thread_id,
                "leaseExpiresAtMs": item.lease_expires_at_ms,
                "hopDepth": item.hop_depth,
                "attemptId": permit.as_ref().map(|p| p.attempt_id.as_str()),
            })
            .to_string(),
        },
    )?;

    tx.commit()?;
    if permit.is_some()
        && let Some(lease) = budget_lease
    {
        lease.commit_consume()?;
    }
    Ok(Some((item, permit)))
}

pub fn complete_work_item(
    store: &mut Store,
    scope: &ScopeKey,
    input: CompleteWorkItemInput,
) -> Result<WorkItemRow> {
    let canon = scope.canonical()?;
    let project_id = require_non_empty(&scope.project_id)?;
    let work_item_id = require_non_empty(&input.work_item_id)?;
    let outcome = validate_complete_outcome(&input.outcome)?;
    if !input.result.is_object() {
        return Err(Error::Invalid);
    }

    // Hard verification gate for `pr_ready`: rejects fake green without testExitCode == 0!
    if outcome == "pr_ready" && input.result.get("testExitCode").and_then(Value::as_i64) != Some(0)
    {
        return Err(Error::Invalid);
    }

    let result_json = serde_json::to_string(&input.result)?;
    let now = now_epoch_ms();

    let tx = store
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(mut item) = tx
        .query_row(
            &format!("SELECT {WORK_ITEM_COLS} FROM companion_work_items WHERE id = ?1"),
            [work_item_id],
            |r| Ok(decode_work_item_row(r)),
        )
        .optional()?
        .transpose()?
    else {
        return Err(Error::NotFound);
    };

    if item.project_id != project_id {
        return Err(Error::NotFound);
    }
    if matches!(item.status.as_str(), "closed" | "rejected") {
        return Err(Error::Invalid);
    }
    let owns_lease = item.lease_owner.as_deref() == Some(canon.as_str());
    let lease_active = item.status == "leased"
        && owns_lease
        && item.lease_expires_at_ms.is_some_and(|exp| exp > now);

    match outcome {
        "pr_ready" | "deferred_human" => {
            if !lease_active {
                return Err(Error::Invalid);
            }
        }
        "closed" | "rejected" => {
            let post_review_allowed = matches!(item.status.as_str(), "pr_ready" | "deferred_human")
                && item
                    .assignee_thread_id
                    .as_deref()
                    .is_none_or(|owner| owner == scope.thread_id);
            if !lease_active && !post_review_allowed {
                return Err(Error::Invalid);
            }
        }
        _ => return Err(Error::Invalid),
    }

    let next_assignee = if matches!(outcome, "pr_ready" | "deferred_human") {
        Some(scope.thread_id.clone())
    } else {
        None
    };

    tx.execute(
        "UPDATE companion_work_items
         SET status = ?1,
             assignee_thread_id = ?2,
             lease_owner = NULL,
             lease_expires_at_ms = NULL,
             result_json = ?3,
             updated_at_ms = ?4
         WHERE id = ?5",
        params![outcome, next_assignee, result_json, now, item.id],
    )?;
    let _ = cancel_pending_dispatches_for_work_item_conn(
        &tx,
        project_id,
        &item.id,
        &format!("work_item_{outcome}"),
        now,
    )?;

    item.status = outcome.to_owned();
    item.assignee_thread_id = next_assignee;
    item.lease_owner = None;
    item.lease_expires_at_ms = None;
    item.result = Some(input.result.clone());
    item.updated_at_ms = now;

    match outcome {
        "pr_ready" => {
            let _ = upsert_needs_you_card_conn(
                &tx,
                &NeedsYouCardInput {
                    card_id: String::new(),
                    project_id: project_id.to_owned(),
                    scope_key: canon.clone(),
                    thread_id: scope.thread_id.clone(),
                    priority: 2,
                    card_kind: "pr_ready".to_owned(),
                    dedupe_key: format!("work_item:pr_ready:{}", item.id),
                    line1_state: format!(
                        "Draft PR Ready · 工单 {} ({}) 验证全绿",
                        item.id, item.kind
                    ),
                    line2_blocker: "红转绿测试已验证通过 (exit 0)，请人工审阅并点击最终合入主干。"
                        .to_owned(),
                    line3_options: json!([
                        {"id": "ship_pr", "label": "已审阅合入"},
                        {"id": "request_changes", "label": "退回补充修改"}
                    ]),
                    evidence: json!({
                        "workItemId": item.id,
                        "kind": item.kind,
                        "dedupeKey": item.dedupe_key,
                        "result": input.result,
                    }),
                },
                now,
                true,
            )?;
        }
        "deferred_human" => {
            let _ = upsert_needs_you_card_conn(
                &tx,
                &NeedsYouCardInput {
                    card_id: String::new(),
                    project_id: project_id.to_owned(),
                    scope_key: canon.clone(),
                    thread_id: scope.thread_id.clone(),
                    priority: 1,
                    card_kind: "defer_redline".to_owned(),
                    dedupe_key: format!("work_item:deferred_human:{}", item.id),
                    line1_state: format!(
                        "SKIPPED_FOR_PERSON · 工单 {} 已释放租约转交人工",
                        item.id
                    ),
                    line2_blocker:
                        "求解器遇到需人工拍板的边界/红线，已释放当前租约继续处理其他工单。"
                            .to_owned(),
                    line3_options: json!([
                        {"id": "take_over", "label": "由人工接手"},
                        {"id": "dismiss", "label": "关闭通知"}
                    ]),
                    evidence: json!({
                        "workItemId": item.id,
                        "kind": item.kind,
                        "dedupeKey": item.dedupe_key,
                        "result": input.result,
                    }),
                },
                now,
                true,
            )?;
        }
        _ => {}
    }

    let watched = read_thread_conn(&tx, &canon)?.is_some_and(|r| r.watched);
    insert_audit_conn(
        &tx,
        &FleetAuditEntry {
            id: 0,
            ts_ms: now,
            project_id: project_id.to_owned(),
            scope_key: canon,
            initiator_kind: "work_bus".to_owned(),
            actor_kind: "companion_ember".to_owned(),
            watched,
            action_kind: format!("work_bus:complete:{outcome}"),
            decision: if outcome == "deferred_human" {
                "deferred".to_owned()
            } else {
                "allowed".to_owned()
            },
            detail_json: json!({
                "workItemId": item.id,
                "outcome": outcome,
            })
            .to_string(),
        },
    )?;

    tx.commit()?;
    Ok(item)
}

pub fn recover_expired_leases(
    store: &mut Store,
    project_id: &str,
    now_ms: i64,
) -> Result<BootRecoveryReport> {
    let project_id = require_non_empty(project_id)?;
    let tx = store
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;

    let expired: Vec<WorkItemRow> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT {WORK_ITEM_COLS}
             FROM companion_work_items
             WHERE project_id = ?1
               AND status = 'leased'
               AND lease_expires_at_ms IS NOT NULL
               AND lease_expires_at_ms <= ?2
             ORDER BY priority ASC, created_at_ms ASC, id ASC"
        ))?;
        let mut rows = stmt.query(params![project_id, now_ms])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(decode_work_item_row(r)?);
        }
        out
    };

    let mut report = BootRecoveryReport {
        scanned_expired: expired.len(),
        ..BootRecoveryReport::default()
    };

    for item in expired {
        let next_fail = item.fail_count.saturating_add(1);
        let fallback_scope = item.lease_owner.clone().unwrap_or_else(|| {
            format!(
                "[\"local\",\"{project_id}\",\"default\",\"{}\"]",
                item.source_thread_id
            )
        });
        let fallback_thread = item
            .assignee_thread_id
            .clone()
            .unwrap_or_else(|| item.source_thread_id.clone());

        if next_fail >= MAX_WORK_ITEM_FAILURES {
            tx.execute(
                "UPDATE companion_work_items
                 SET status = 'deferred_human',
                     fail_count = ?1,
                     assignee_thread_id = NULL,
                     lease_owner = NULL,
                     lease_expires_at_ms = NULL,
                     updated_at_ms = ?2
                 WHERE id = ?3",
                params![next_fail, now_ms, item.id],
            )?;
            let _ = cancel_pending_dispatches_for_work_item_conn(
                &tx,
                project_id,
                &item.id,
                "work_item_obituary_deferred",
                now_ms,
            )?;
            let _ = upsert_needs_you_card_conn(
                &tx,
                &NeedsYouCardInput {
                    card_id: String::new(),
                    project_id: project_id.to_owned(),
                    scope_key: fallback_scope.clone(),
                    thread_id: fallback_thread,
                    priority: 1,
                    card_kind: "circuit_break".to_owned(),
                    dedupe_key: format!("work_item:obituary:{}", item.id),
                    line1_state: format!(
                        "Work Bus 熔断讣告 · 工单 {} 连续 {next_fail} 次租约超时失败",
                        item.id
                    ),
                    line2_blocker: format!(
                        "工单 `{}` ({}) 已达最大重试上限 ({MAX_WORK_ITEM_FAILURES} 次)，已停止自动派发并转交人工。",
                        item.dedupe_key, item.kind
                    ),
                    line3_options: json!([
                        {"id": "inspect_obituary", "label": "查看失败详情并人工接手"},
                        {"id": "dismiss", "label": "已知悉"}
                    ]),
                    evidence: json!({
                        "workItemId": item.id,
                        "kind": item.kind,
                        "dedupeKey": item.dedupe_key,
                        "failCount": next_fail,
                        "lastLeaseOwner": item.lease_owner,
                        "lastAssigneeThreadId": item.assignee_thread_id,
                    }),
                },
                now_ms,
                true,
            )?;
            insert_audit_conn(
                &tx,
                &FleetAuditEntry {
                    id: 0,
                    ts_ms: now_ms,
                    project_id: project_id.to_owned(),
                    scope_key: fallback_scope,
                    initiator_kind: "work_bus".to_owned(),
                    actor_kind: "companion_ember".to_owned(),
                    watched: false,
                    action_kind: "work_bus:boot_recovery_obituary".to_owned(),
                    decision: "circuit_tripped".to_owned(),
                    detail_json: json!({
                        "workItemId": item.id,
                        "failCount": next_fail,
                    })
                    .to_string(),
                },
            )?;
            report.deferred_human_ids.push(item.id);
        } else {
            tx.execute(
                "UPDATE companion_work_items
                 SET status = 'open',
                     fail_count = ?1,
                     assignee_thread_id = NULL,
                     lease_owner = NULL,
                     lease_expires_at_ms = NULL,
                     updated_at_ms = ?2
                 WHERE id = ?3",
                params![next_fail, now_ms, item.id],
            )?;
            let _ = cancel_pending_dispatches_for_work_item_conn(
                &tx,
                project_id,
                &item.id,
                "work_item_lease_expired",
                now_ms,
            )?;
            insert_audit_conn(
                &tx,
                &FleetAuditEntry {
                    id: 0,
                    ts_ms: now_ms,
                    project_id: project_id.to_owned(),
                    scope_key: fallback_scope,
                    initiator_kind: "work_bus".to_owned(),
                    actor_kind: "companion_ember".to_owned(),
                    watched: false,
                    action_kind: "work_bus:boot_recovery_reopen".to_owned(),
                    decision: "deferred".to_owned(),
                    detail_json: json!({
                        "workItemId": item.id,
                        "failCount": next_fail,
                    })
                    .to_string(),
                },
            )?;
            report.reopened_ids.push(item.id);
        }
    }

    tx.commit()?;
    Ok(report)
}

pub fn list_work_items(store: &Store, project_id: &str, limit: usize) -> Result<WorkBusSnapshot> {
    let project_id = require_non_empty(project_id)?;
    let snapshot_tx = store.db.unchecked_transaction()?;

    let items = if limit == 0 {
        Vec::new()
    } else {
        let capped = i64::try_from(limit.min(500)).map_err(|_| Error::Invalid)?;
        let mut stmt = snapshot_tx.prepare(&format!(
            "SELECT {WORK_ITEM_COLS}
             FROM companion_work_items
             WHERE project_id = ?1
             ORDER BY priority ASC, updated_at_ms DESC, id ASC
             LIMIT ?2"
        ))?;
        let mut rows = stmt.query(params![project_id, capped])?;
        let mut list = Vec::new();
        while let Some(r) = rows.next()? {
            list.push(decode_work_item_row(r)?);
        }
        list
    };

    let mut stats = WorkBusStats::default();
    let mut stat_stmt = snapshot_tx.prepare(
        "SELECT status, COUNT(*)
         FROM companion_work_items
         WHERE project_id = ?1
         GROUP BY status",
    )?;
    let mut stat_rows = stat_stmt.query([project_id])?;
    while let Some(r) = stat_rows.next()? {
        let status: String = r.get(0)?;
        let count = usize::try_from(r.get::<_, i64>(1)?).map_err(|_| Error::Invalid)?;
        match status.as_str() {
            "open" => stats.open = stats.open.saturating_add(count),
            "leased" | "verifying" => stats.leased = stats.leased.saturating_add(count),
            "pr_ready" => stats.pr_ready = stats.pr_ready.saturating_add(count),
            "deferred_human" => stats.deferred_human = stats.deferred_human.saturating_add(count),
            "closed" | "rejected" => stats.closed = stats.closed.saturating_add(count),
            _ => {}
        }
    }
    drop(stat_rows);
    drop(stat_stmt);
    snapshot_tx.commit()?;

    Ok(WorkBusSnapshot { items, stats })
}
