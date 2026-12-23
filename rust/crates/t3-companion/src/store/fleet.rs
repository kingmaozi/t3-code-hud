use crate::{Error, Result, Store};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use t3_core::sha256_hex;
use t3_memory::time::now_epoch_ms;

pub const FLEET_GLOBAL_PAUSED_KEY: &str = "global_paused";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetThreadRow {
    pub scope_key: String,
    pub project_id: String,
    pub thread_id: String,
    pub watched: bool,
    pub autopilot_mode: String,
    pub model_tier: String,
    pub fleet_state: String,
    pub hold_reason: Option<String>,
    pub last_seq: i64,
    pub last_diff_hash: String,
    pub last_test_sig: String,
    pub idle_stall_count: i64,
    pub grill_commit_delta: i64,
    pub boost_rework_count: i64,
    pub updated_at_ms: i64,
}

impl FleetThreadRow {
    #[must_use]
    pub fn new(
        project_id: impl Into<String>,
        scope_key: impl Into<String>,
        thread_id: impl Into<String>,
    ) -> Self {
        Self {
            scope_key: scope_key.into(),
            project_id: project_id.into(),
            thread_id: thread_id.into(),
            watched: false,
            autopilot_mode: "off".to_owned(),
            model_tier: "unknown".to_owned(),
            fleet_state: "quiet".to_owned(),
            hold_reason: None,
            last_seq: 0,
            last_diff_hash: String::new(),
            last_test_sig: String::new(),
            idle_stall_count: 0,
            grill_commit_delta: 0,
            boost_rework_count: 0,
            updated_at_ms: now_epoch_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeedsYouCardInput {
    pub card_id: String,
    pub project_id: String,
    pub scope_key: String,
    pub thread_id: String,
    pub priority: i64,
    pub card_kind: String,
    pub dedupe_key: String,
    pub line1_state: String,
    pub line2_blocker: String,
    pub line3_options: Value,
    pub evidence: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeedsYouCard {
    pub card_id: String,
    pub project_id: String,
    pub scope_key: String,
    pub thread_id: String,
    pub priority: i64,
    pub card_kind: String,
    pub dedupe_key: String,
    pub status: String,
    pub line1_state: String,
    pub line2_blocker: String,
    pub line3_options: Value,
    pub evidence: Value,
    pub resolution: Option<Value>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetStats {
    pub total: usize,
    pub quiet: usize,
    pub cruising: usize,
    pub needs_you: usize,
    pub held_quota: usize,
    pub paused_circuit: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetSnapshot {
    pub global_paused: bool,
    pub needs_you_count: usize,
    pub cards: Vec<NeedsYouCard>,
    pub threads: Vec<FleetThreadRow>,
    pub stats: FleetStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetAuditEntry {
    pub id: i64,
    pub ts_ms: i64,
    pub project_id: String,
    pub scope_key: String,
    pub initiator_kind: String,
    pub actor_kind: String,
    pub watched: bool,
    pub action_kind: String,
    pub decision: String,
    pub detail_json: String,
}

fn require_non_empty(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Err(Error::Invalid)
    } else {
        Ok(trimmed)
    }
}

pub(crate) fn validate_autopilot_mode(mode: &str) -> Result<&str> {
    match mode {
        "off" | "bounded" | "red_hunter" | "blue_solver" => Ok(mode),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn validate_model_tier(tier: &str) -> Result<&str> {
    match tier {
        "unknown" | "unlimited" | "limited" => Ok(tier),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn validate_fleet_state(state: &str) -> Result<&str> {
    match state {
        "quiet" | "cruising" | "needs_you" | "held_quota" | "paused_circuit" | "done" => Ok(state),
        _ => Err(Error::Invalid),
    }
}

fn validate_card_kind(kind: &str) -> Result<&str> {
    match kind {
        "circuit_break" | "defer_redline" | "grill_mini" | "boost_proposal" | "pr_ready" => {
            Ok(kind)
        }
        _ => Err(Error::Invalid),
    }
}

fn validate_initiator_kind(kind: &str) -> Result<&str> {
    match kind {
        "person" | "fleet_scheduler" | "work_bus" | "grill_periodic" | "boost_periodic" => Ok(kind),
        _ => Err(Error::Invalid),
    }
}

fn validate_actor_kind(kind: &str) -> Result<&str> {
    match kind {
        "companion_ember" | "human_card_action" => Ok(kind),
        _ => Err(Error::Invalid),
    }
}

fn validate_audit_decision(decision: &str) -> Result<&str> {
    match decision {
        "allowed" | "deferred" | "blocked_redline" | "skipped_zero_delta" | "circuit_tripped" => {
            Ok(decision)
        }
        _ => Err(Error::Invalid),
    }
}

const THREAD_COLS: &str = "scope_key, project_id, thread_id, watched, autopilot_mode, model_tier, \
    fleet_state, hold_reason, last_seq, last_diff_hash, last_test_sig, idle_stall_count, \
    grill_commit_delta, boost_rework_count, updated_at_ms";

fn decode_thread_row(row: &Row<'_>) -> rusqlite::Result<FleetThreadRow> {
    Ok(FleetThreadRow {
        scope_key: row.get(0)?,
        project_id: row.get(1)?,
        thread_id: row.get(2)?,
        watched: row.get::<_, i64>(3)? != 0,
        autopilot_mode: row.get(4)?,
        model_tier: row.get(5)?,
        fleet_state: row.get(6)?,
        hold_reason: row.get(7)?,
        last_seq: row.get(8)?,
        last_diff_hash: row.get(9)?,
        last_test_sig: row.get(10)?,
        idle_stall_count: row.get(11)?,
        grill_commit_delta: row.get(12)?,
        boost_rework_count: row.get(13)?,
        updated_at_ms: row.get(14)?,
    })
}

const CARD_COLS: &str = "card_id, project_id, scope_key, thread_id, priority, card_kind, \
    dedupe_key, status, line1_state, line2_blocker, line3_options_json, evidence_json, \
    resolution_json, created_at_ms, updated_at_ms";

fn decode_card_row(row: &Row<'_>) -> Result<NeedsYouCard> {
    let options_raw: String = row.get(10)?;
    let evidence_raw: String = row.get(11)?;
    let resolution_raw: Option<String> = row.get(12)?;
    Ok(NeedsYouCard {
        card_id: row.get(0)?,
        project_id: row.get(1)?,
        scope_key: row.get(2)?,
        thread_id: row.get(3)?,
        priority: row.get(4)?,
        card_kind: row.get(5)?,
        dedupe_key: row.get(6)?,
        status: row.get(7)?,
        line1_state: row.get(8)?,
        line2_blocker: row.get(9)?,
        line3_options: serde_json::from_str(&options_raw)?,
        evidence: serde_json::from_str(&evidence_raw)?,
        resolution: resolution_raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?,
        created_at_ms: row.get(13)?,
        updated_at_ms: row.get(14)?,
    })
}

fn read_thread_conn(db: &Connection, scope_key: &str) -> Result<Option<FleetThreadRow>> {
    Ok(db
        .query_row(
            &format!("SELECT {THREAD_COLS} FROM companion_fleet_threads WHERE scope_key = ?1"),
            [scope_key],
            decode_thread_row,
        )
        .optional()?)
}

fn write_thread_conn(db: &Connection, row: &FleetThreadRow) -> Result<()> {
    db.execute(
        "INSERT INTO companion_fleet_threads (
            scope_key, project_id, thread_id, watched, autopilot_mode, model_tier,
            fleet_state, hold_reason, last_seq, last_diff_hash, last_test_sig,
            idle_stall_count, grill_commit_delta, boost_rework_count, updated_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
        ON CONFLICT(scope_key) DO UPDATE SET
            project_id = excluded.project_id,
            thread_id = excluded.thread_id,
            watched = excluded.watched,
            autopilot_mode = excluded.autopilot_mode,
            model_tier = excluded.model_tier,
            fleet_state = excluded.fleet_state,
            hold_reason = excluded.hold_reason,
            last_seq = excluded.last_seq,
            last_diff_hash = excluded.last_diff_hash,
            last_test_sig = excluded.last_test_sig,
            idle_stall_count = excluded.idle_stall_count,
            grill_commit_delta = excluded.grill_commit_delta,
            boost_rework_count = excluded.boost_rework_count,
            updated_at_ms = excluded.updated_at_ms",
        params![
            row.scope_key,
            row.project_id,
            row.thread_id,
            i64::from(row.watched),
            row.autopilot_mode,
            row.model_tier,
            row.fleet_state,
            row.hold_reason,
            row.last_seq,
            row.last_diff_hash,
            row.last_test_sig,
            row.idle_stall_count,
            row.grill_commit_delta,
            row.boost_rework_count,
            row.updated_at_ms,
        ],
    )?;
    Ok(())
}

fn read_global_paused_opt_conn(db: &Connection) -> Result<Option<bool>> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM companion_fleet_meta WHERE key = ?1",
            [FLEET_GLOBAL_PAUSED_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.map(|v| matches!(v.as_str(), "true" | "1")))
}

fn write_global_paused_conn(db: &Connection, paused: bool, now_ms: i64) -> Result<()> {
    let value = if paused { "true" } else { "false" };
    db.execute(
        "INSERT INTO companion_fleet_meta (key, value, updated_at_ms)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at_ms = excluded.updated_at_ms",
        params![FLEET_GLOBAL_PAUSED_KEY, value, now_ms],
    )?;
    Ok(())
}

fn insert_audit_conn(db: &Connection, entry: &FleetAuditEntry) -> Result<i64> {
    let project_id = require_non_empty(&entry.project_id)?;
    let scope_key = require_non_empty(&entry.scope_key)?;
    let initiator_kind = validate_initiator_kind(&entry.initiator_kind)?;
    let actor_kind = validate_actor_kind(&entry.actor_kind)?;
    let action_kind = require_non_empty(&entry.action_kind)?;
    let decision = validate_audit_decision(&entry.decision)?;
    let detail_str = if entry.detail_json.trim().is_empty() {
        "{}"
    } else {
        let _: Value = serde_json::from_str(&entry.detail_json)?;
        entry.detail_json.as_str()
    };
    let ts_ms = if entry.ts_ms > 0 {
        entry.ts_ms
    } else {
        now_epoch_ms()
    };
    db.execute(
        "INSERT INTO companion_audit_log (
            ts_ms, project_id, scope_key, initiator_kind, actor_kind,
            watched, action_kind, decision, detail_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            ts_ms,
            project_id,
            scope_key,
            initiator_kind,
            actor_kind,
            i64::from(entry.watched),
            action_kind,
            decision,
            detail_str,
        ],
    )?;
    Ok(db.last_insert_rowid())
}

impl Store {
    pub(crate) fn fleet_global_paused_opt(&self) -> Result<Option<bool>> {
        read_global_paused_opt_conn(&self.db)
    }

    pub fn fleet_global_paused(&self) -> Result<bool> {
        Ok(self.fleet_global_paused_opt()?.unwrap_or(false))
    }

    pub fn set_fleet_global_paused(&mut self, paused: bool) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_global_paused_conn(&tx, paused, now_epoch_ms())?;
        tx.commit()?;
        Ok(())
    }

    pub fn fleet_thread(&self, scope_key: &str) -> Result<Option<FleetThreadRow>> {
        read_thread_conn(&self.db, scope_key)
    }

    pub(crate) fn has_open_needs_you_cards(
        &self,
        project_id: &str,
        scope_key: &str,
    ) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM companion_needs_you
                WHERE project_id = ?1 AND scope_key = ?2 AND status = 'open'
            )",
            params![project_id, scope_key],
            |r| r.get(0),
        )?)
    }

    pub fn upsert_fleet_thread(&mut self, row: &FleetThreadRow) -> Result<()> {
        require_non_empty(&row.scope_key)?;
        require_non_empty(&row.project_id)?;
        require_non_empty(&row.thread_id)?;
        validate_autopilot_mode(&row.autopilot_mode)?;
        validate_model_tier(&row.model_tier)?;
        validate_fleet_state(&row.fleet_state)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        write_thread_conn(&tx, row)?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_fleet_watched(
        &mut self,
        project_id: &str,
        scope_key: &str,
        thread_id: &str,
        watched: bool,
        model_tier: Option<&str>,
    ) -> Result<FleetThreadRow> {
        let project_id = require_non_empty(project_id)?;
        let scope_key = require_non_empty(scope_key)?;
        let thread_id = require_non_empty(thread_id)?;
        let validated_tier = model_tier.map(validate_model_tier).transpose()?;
        let now = now_epoch_ms();

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if watched {
            tx.execute(
                "UPDATE companion_fleet_threads
                 SET watched = 0, updated_at_ms = ?1
                 WHERE project_id = ?2 AND scope_key != ?3 AND watched != 0",
                params![now, project_id, scope_key],
            )?;
        }

        let mut row = read_thread_conn(&tx, scope_key)?
            .unwrap_or_else(|| FleetThreadRow::new(project_id, scope_key, thread_id));
        row.project_id = project_id.to_owned();
        row.thread_id = thread_id.to_owned();
        row.watched = watched;
        if let Some(tier) = validated_tier {
            row.model_tier = tier.to_owned();
        }
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;

        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "person".to_owned(),
                actor_kind: "human_card_action".to_owned(),
                watched,
                action_kind: "set_watched".to_owned(),
                decision: "allowed".to_owned(),
                detail_json: json!({
                    "threadId": thread_id,
                    "watched": watched,
                    "modelTier": row.model_tier,
                })
                .to_string(),
            },
        )?;

        tx.commit()?;
        Ok(row)
    }

    pub fn set_fleet_mode(
        &mut self,
        project_id: &str,
        scope_key: &str,
        thread_id: &str,
        mode: Option<&str>,
        global_paused: Option<bool>,
    ) -> Result<(FleetThreadRow, bool)> {
        let project_id = require_non_empty(project_id)?;
        let scope_key = require_non_empty(scope_key)?;
        let thread_id = require_non_empty(thread_id)?;
        if mode.is_none() && global_paused.is_none() {
            return Err(Error::Invalid);
        }
        let validated_mode = mode.map(validate_autopilot_mode).transpose()?;
        let now = now_epoch_ms();

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(paused) = global_paused {
            write_global_paused_conn(&tx, paused, now)?;
        }
        let effective_paused = read_global_paused_opt_conn(&tx)?.unwrap_or(false);

        let mut row = read_thread_conn(&tx, scope_key)?
            .unwrap_or_else(|| FleetThreadRow::new(project_id, scope_key, thread_id));
        row.project_id = project_id.to_owned();
        row.thread_id = thread_id.to_owned();
        if let Some(next_mode) = validated_mode {
            row.autopilot_mode = next_mode.to_owned();
            if next_mode != "off" && row.fleet_state == "quiet" {
                row.fleet_state = "cruising".to_owned();
            } else if next_mode == "off" && row.fleet_state == "cruising" {
                row.fleet_state = "quiet".to_owned();
            }
        }
        row.updated_at_ms = now;
        write_thread_conn(&tx, &row)?;

        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                initiator_kind: "person".to_owned(),
                actor_kind: "human_card_action".to_owned(),
                watched: row.watched,
                action_kind: "set_mode".to_owned(),
                decision: "allowed".to_owned(),
                detail_json: json!({
                    "threadId": thread_id,
                    "autopilotMode": row.autopilot_mode,
                    "globalPaused": effective_paused,
                })
                .to_string(),
            },
        )?;

        tx.commit()?;
        Ok((row, effective_paused))
    }

    pub fn upsert_needs_you_card(&mut self, card: &NeedsYouCardInput) -> Result<NeedsYouCard> {
        let project_id = require_non_empty(&card.project_id)?;
        let scope_key = require_non_empty(&card.scope_key)?;
        let thread_id = require_non_empty(&card.thread_id)?;
        let dedupe_key = require_non_empty(&card.dedupe_key)?;
        let line1_state = require_non_empty(&card.line1_state)?;
        let line2_blocker = require_non_empty(&card.line2_blocker)?;
        if !(0..=2).contains(&card.priority) {
            return Err(Error::Invalid);
        }
        let card_kind = validate_card_kind(&card.card_kind)?;
        let card_id = if card.card_id.trim().is_empty() {
            format!("ny_{}", &sha256_hex(dedupe_key.as_bytes())[..24])
        } else {
            card.card_id.trim().to_owned()
        };
        let options_json = serde_json::to_string(&card.line3_options)?;
        let evidence_json = serde_json::to_string(&card.evidence)?;
        let now = now_epoch_ms();

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx
            .query_row(
                &format!("SELECT {CARD_COLS} FROM companion_needs_you WHERE dedupe_key = ?1"),
                [dedupe_key],
                |r| Ok(decode_card_row(r)),
            )
            .optional()?
            .transpose()?;

        let stored = if let Some(mut prev) = existing {
            if prev.project_id != project_id {
                return Err(Error::Invalid);
            }
            if prev.status == "open" {
                tx.execute(
                    "UPDATE companion_needs_you
                     SET priority = ?1,
                         card_kind = ?2,
                         line1_state = ?3,
                         line2_blocker = ?4,
                         line3_options_json = ?5,
                         evidence_json = ?6,
                         updated_at_ms = ?7
                     WHERE card_id = ?8",
                    params![
                        card.priority,
                        card_kind,
                        line1_state,
                        line2_blocker,
                        options_json,
                        evidence_json,
                        now,
                        prev.card_id,
                    ],
                )?;
                prev.priority = card.priority;
                prev.card_kind = card_kind.to_owned();
                prev.line1_state = line1_state.to_owned();
                prev.line2_blocker = line2_blocker.to_owned();
                prev.line3_options = card.line3_options.clone();
                prev.evidence = card.evidence.clone();
                prev.updated_at_ms = now;
            }
            prev
        } else {
            tx.execute(
                "INSERT INTO companion_needs_you (
                    card_id, project_id, scope_key, thread_id, priority, card_kind,
                    dedupe_key, status, line1_state, line2_blocker, line3_options_json,
                    evidence_json, resolution_json, created_at_ms, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'open', ?8, ?9, ?10, ?11, NULL, ?12, ?13)",
                params![
                    card_id,
                    project_id,
                    scope_key,
                    thread_id,
                    card.priority,
                    card_kind,
                    dedupe_key,
                    line1_state,
                    line2_blocker,
                    options_json,
                    evidence_json,
                    now,
                    now,
                ],
            )?;
            NeedsYouCard {
                card_id,
                project_id: project_id.to_owned(),
                scope_key: scope_key.to_owned(),
                thread_id: thread_id.to_owned(),
                priority: card.priority,
                card_kind: card_kind.to_owned(),
                dedupe_key: dedupe_key.to_owned(),
                status: "open".to_owned(),
                line1_state: line1_state.to_owned(),
                line2_blocker: line2_blocker.to_owned(),
                line3_options: card.line3_options.clone(),
                evidence: card.evidence.clone(),
                resolution: None,
                created_at_ms: now,
                updated_at_ms: now,
            }
        };

        if stored.status == "open" {
            let mut thread_row = read_thread_conn(&tx, &stored.scope_key)?.unwrap_or_else(|| {
                FleetThreadRow::new(project_id, &stored.scope_key, &stored.thread_id)
            });
            thread_row.project_id = project_id.to_owned();
            thread_row.thread_id.clone_from(&stored.thread_id);
            thread_row.fleet_state = "needs_you".to_owned();
            thread_row.updated_at_ms = now;
            write_thread_conn(&tx, &thread_row)?;
        }

        tx.commit()?;
        Ok(stored)
    }

    pub fn resolve_needs_you_card(
        &mut self,
        project_id: &str,
        card_id: &str,
        option_id: &str,
        action: &str,
    ) -> Result<NeedsYouCard> {
        let project_id = require_non_empty(project_id)?;
        let card_id = require_non_empty(card_id)?;
        let (next_status, audit_decision) = match action {
            "resolve" => ("resolved", "allowed"),
            "defer_digest" => ("deferred_digest", "deferred"),
            "dismiss" | "less_noise" => ("dismissed", "allowed"),
            _ => return Err(Error::Invalid),
        };
        if action == "resolve" && option_id.trim().is_empty() {
            return Err(Error::Invalid);
        }
        let now = now_epoch_ms();

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut card) = tx
            .query_row(
                &format!("SELECT {CARD_COLS} FROM companion_needs_you WHERE card_id = ?1"),
                [card_id],
                |r| Ok(decode_card_row(r)),
            )
            .optional()?
            .transpose()?
        else {
            return Err(Error::NotFound);
        };
        if card.project_id != project_id {
            return Err(Error::NotFound);
        }

        let resolution = json!({
            "action": action,
            "optionId": option_id,
            "resolvedAtMs": now,
        });
        let resolution_json = serde_json::to_string(&resolution)?;
        tx.execute(
            "UPDATE companion_needs_you
             SET status = ?1, resolution_json = ?2, updated_at_ms = ?3
             WHERE card_id = ?4",
            params![next_status, resolution_json, now, card_id],
        )?;
        card.status = next_status.to_owned();
        card.resolution = Some(resolution);
        card.updated_at_ms = now;

        let remaining_open: i64 = tx.query_row(
            "SELECT COUNT(*) FROM companion_needs_you
             WHERE project_id = ?1 AND scope_key = ?2 AND status = 'open'",
            params![project_id, card.scope_key],
            |r| r.get(0),
        )?;

        let mut thread_row = read_thread_conn(&tx, &card.scope_key)?
            .unwrap_or_else(|| FleetThreadRow::new(project_id, &card.scope_key, &card.thread_id));
        thread_row.project_id = project_id.to_owned();
        thread_row.thread_id.clone_from(&card.thread_id);
        if remaining_open == 0 {
            if thread_row.fleet_state == "needs_you" {
                thread_row.fleet_state = if thread_row.autopilot_mode != "off" {
                    "cruising".to_owned()
                } else {
                    "quiet".to_owned()
                };
            }
        } else {
            thread_row.fleet_state = "needs_you".to_owned();
        }
        thread_row.updated_at_ms = now;
        write_thread_conn(&tx, &thread_row)?;

        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: card.scope_key.clone(),
                initiator_kind: "person".to_owned(),
                actor_kind: "human_card_action".to_owned(),
                watched: thread_row.watched,
                action_kind: format!("resolve_card:{action}"),
                decision: audit_decision.to_owned(),
                detail_json: json!({
                    "cardId": card.card_id,
                    "cardKind": card.card_kind,
                    "optionId": option_id,
                    "action": action,
                    "status": card.status,
                    "fleetState": thread_row.fleet_state,
                })
                .to_string(),
            },
        )?;

        tx.commit()?;
        Ok(card)
    }

    pub fn fleet_snapshot(&self, project_id: &str) -> Result<FleetSnapshot> {
        let project_id = require_non_empty(project_id)?;
        let snapshot_tx = self.db.unchecked_transaction()?;
        let global_paused = read_global_paused_opt_conn(&snapshot_tx)?.unwrap_or(false);

        let needs_you_count_i64: i64 = snapshot_tx.query_row(
            "SELECT COUNT(*) FROM companion_needs_you WHERE project_id = ?1 AND status = 'open'",
            [project_id],
            |r| r.get(0),
        )?;
        let needs_you_count = usize::try_from(needs_you_count_i64).map_err(|_| Error::Invalid)?;

        let mut card_stmt = snapshot_tx.prepare(&format!(
            "SELECT {CARD_COLS}
             FROM companion_needs_you
             WHERE project_id = ?1 AND status = 'open'
             ORDER BY priority ASC, updated_at_ms DESC, card_id ASC
             LIMIT 100"
        ))?;
        let mut cards = Vec::new();
        let mut card_rows = card_stmt.query([project_id])?;
        while let Some(row) = card_rows.next()? {
            cards.push(decode_card_row(row)?);
        }
        drop(card_rows);
        drop(card_stmt);

        let mut thread_stmt = snapshot_tx.prepare(&format!(
            "SELECT {THREAD_COLS}
             FROM companion_fleet_threads
             WHERE project_id = ?1
             ORDER BY watched DESC, updated_at_ms DESC, scope_key ASC
             LIMIT 100"
        ))?;
        let threads = thread_stmt
            .query_map([project_id], decode_thread_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(thread_stmt);

        let mut stats = FleetStats::default();
        let mut stat_stmt = snapshot_tx.prepare(
            "SELECT fleet_state, COUNT(*)
             FROM companion_fleet_threads
             WHERE project_id = ?1
             GROUP BY fleet_state",
        )?;
        let mut stat_rows = stat_stmt.query([project_id])?;
        while let Some(row) = stat_rows.next()? {
            let state: String = row.get(0)?;
            let count = usize::try_from(row.get::<_, i64>(1)?).map_err(|_| Error::Invalid)?;
            stats.total = stats.total.saturating_add(count);
            match state.as_str() {
                "quiet" => stats.quiet = count,
                "cruising" => stats.cruising = count,
                "needs_you" => stats.needs_you = count,
                "held_quota" => stats.held_quota = count,
                "paused_circuit" => stats.paused_circuit = count,
                _ => {}
            }
        }
        drop(stat_rows);
        drop(stat_stmt);
        snapshot_tx.commit()?;

        Ok(FleetSnapshot {
            global_paused,
            needs_you_count,
            cards,
            threads,
            stats,
        })
    }

    pub fn append_fleet_audit(&mut self, entry: &FleetAuditEntry) -> Result<i64> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = insert_audit_conn(&tx, entry)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn recent_fleet_audit(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<Vec<FleetAuditEntry>> {
        let project_id = require_non_empty(project_id)?;
        let capped = i64::try_from(limit.min(500)).map_err(|_| Error::Invalid)?;
        let mut stmt = self.db.prepare(
            "SELECT id, ts_ms, project_id, scope_key, initiator_kind, actor_kind,
                    watched, action_kind, decision, detail_json
             FROM companion_audit_log
             WHERE project_id = ?1
             ORDER BY ts_ms DESC, id DESC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![project_id, capped], |r| {
                Ok(FleetAuditEntry {
                    id: r.get(0)?,
                    ts_ms: r.get(1)?,
                    project_id: r.get(2)?,
                    scope_key: r.get(3)?,
                    initiator_kind: r.get(4)?,
                    actor_kind: r.get(5)?,
                    watched: r.get::<_, i64>(6)? != 0,
                    action_kind: r.get(7)?,
                    decision: r.get(8)?,
                    detail_json: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn fleet_fingerprint_matches(
        &self,
        scope_key: &str,
        seq: i64,
        diff_hash: &str,
        test_sig: &str,
    ) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM companion_fleet_threads
                WHERE scope_key = ?1
                  AND last_seq = ?2
                  AND last_diff_hash = ?3
                  AND last_test_sig = ?4
            )",
            params![scope_key, seq, diff_hash, test_sig],
            |r| r.get(0),
        )?)
    }
}
