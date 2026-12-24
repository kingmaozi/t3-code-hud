use crate::stall_detector::StallReport;
use crate::{Error, Result, ScopeKey, Store};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use t3_core::sha256_hex;
use t3_memory::time::{generate_mem_id, generate_revision_id, now_epoch_ms};

pub const FLEET_GLOBAL_PAUSED_KEY: &str = "global_paused";
pub const FLEET_AUTH_GENERATION_KEY: &str = "auth_generation";
pub const FATIGUE_FAILURE_THRESHOLD: usize = 5;
pub const CLAIMED_DISPATCH_TIMEOUT_MS: i64 = 90_000;

pub(crate) fn generate_uuid_v4() -> String {
    let rev = generate_revision_id();
    rev.strip_prefix("rev_").unwrap_or(&rev).to_owned()
}

pub(crate) fn generate_prefixed_hex_id(prefix: &str) -> String {
    let mem = generate_mem_id();
    let hex = mem.strip_prefix("mem_").unwrap_or(&mem);
    format!("{prefix}_{hex}")
}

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
    #[serde(default)]
    pub repeat_tool_count: i64,
    #[serde(default)]
    pub repeat_error_count: i64,
    #[serde(default)]
    pub zero_diff_turns: i64,
    #[serde(default)]
    pub spinning_on: String,
    #[serde(default)]
    pub stall_severity: String,
    #[serde(default)]
    pub suggested_action: String,
    #[serde(default)]
    pub stall_updated_at_ms: i64,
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
            repeat_tool_count: 0,
            repeat_error_count: 0,
            zero_diff_turns: 0,
            spinning_on: String::new(),
            stall_severity: "ok".to_owned(),
            suggested_action: "continue".to_owned(),
            stall_updated_at_ms: 0,
        }
    }

    /// Recompute `zero_diff_turns`, `stall_severity`, and `suggested_action`
    /// directly from persisted `(repeat_tool_count, repeat_error_count,
    /// idle_stall_count)` using the single `classify_stall` table so idle-only
    /// `warn`/`stuck` cleanly returns to `ok` after progress, completion,
    /// mode change, or card resume while preserving repeat-tool/error severity.
    pub fn sync_stall_from_idle(&mut self) {
        self.zero_diff_turns = self.idle_stall_count.max(0);
        let (severity, suggested_action) = crate::stall_detector::classify_stall(
            self.repeat_tool_count,
            self.repeat_error_count,
            self.zero_diff_turns,
        );
        self.stall_severity = severity.as_str().to_owned();
        self.suggested_action = suggested_action.to_owned();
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoloopBudget {
    pub global_dispatch_used: i64,
    pub global_dispatch_cap: i64,
    pub window_start_ms: i64,
    #[serde(default)]
    pub open_blocker_defects: Option<i64>,
    #[serde(default)]
    pub codegraph_cycles: Option<i64>,
}

impl Default for AutoloopBudget {
    fn default() -> Self {
        Self {
            global_dispatch_used: 0,
            global_dispatch_cap: crate::autoloop_budget::AUTOLOOP_GLOBAL_DISPATCH_CAP_DEFAULT,
            window_start_ms: 0,
            open_blocker_defects: None,
            codegraph_cycles: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetSnapshot {
    pub global_paused: bool,
    pub needs_you_count: usize,
    pub cards: Vec<NeedsYouCard>,
    pub threads: Vec<FleetThreadRow>,
    pub stats: FleetStats,
    #[serde(default)]
    pub autoloop: AutoloopBudget,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetDispatchPermit {
    pub attempt_id: String,
    pub project_id: String,
    pub scope_key: String,
    pub thread_id: String,
    pub command_id: String,
    pub message_id: String,
    pub auth_generation: i64,
    pub draft_digest: String,
    pub prompt_text: String,
    pub work_item_id: Option<String>,
    pub initiator_kind: String,
    pub status: String,
    pub ws_sequence: Option<i64>,
    pub error_text: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewFleetDispatchInput {
    pub project_id: String,
    pub scope_key: String,
    pub thread_id: String,
    pub prompt_text: String,
    pub work_item_id: Option<String>,
    pub initiator_kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedNeedsYouOutcome {
    pub card: NeedsYouCard,
    pub dispatch_permit: Option<FleetDispatchPermit>,
    pub boundary: Option<Value>,
}

pub(crate) fn require_non_empty(raw: &str) -> Result<&str> {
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

pub(crate) fn validate_initiator_kind(kind: &str) -> Result<&str> {
    match kind {
        "person" | "fleet_scheduler" | "work_bus" | "grill_periodic" | "boost_periodic" => Ok(kind),
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn validate_report_dispatch_status(status: &str) -> Result<&str> {
    match status {
        "sent" | "outcome_unknown" | "failed" | "cancelled" => Ok(status),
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
    grill_commit_delta, boost_rework_count, updated_at_ms, repeat_tool_count, \
    repeat_error_count, zero_diff_turns, spinning_on, stall_severity, suggested_action, \
    stall_updated_at_ms";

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
        repeat_tool_count: row.get(15)?,
        repeat_error_count: row.get(16)?,
        zero_diff_turns: row.get(17)?,
        spinning_on: row.get(18)?,
        stall_severity: row.get(19)?,
        suggested_action: row.get(20)?,
        stall_updated_at_ms: row.get(21)?,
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

pub(crate) fn read_thread_conn(db: &Connection, scope_key: &str) -> Result<Option<FleetThreadRow>> {
    Ok(db
        .query_row(
            &format!("SELECT {THREAD_COLS} FROM companion_fleet_threads WHERE scope_key = ?1"),
            [scope_key],
            decode_thread_row,
        )
        .optional()?)
}

pub(crate) fn write_thread_conn(db: &Connection, row: &FleetThreadRow) -> Result<()> {
    db.execute(
        "INSERT INTO companion_fleet_threads (
            scope_key, project_id, thread_id, watched, autopilot_mode, model_tier,
            fleet_state, hold_reason, last_seq, last_diff_hash, last_test_sig,
            idle_stall_count, grill_commit_delta, boost_rework_count, updated_at_ms,
            repeat_tool_count, repeat_error_count, zero_diff_turns, spinning_on,
            stall_severity, suggested_action, stall_updated_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                  ?16, ?17, ?18, ?19, ?20, ?21, ?22)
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
            updated_at_ms = excluded.updated_at_ms,
            repeat_tool_count = excluded.repeat_tool_count,
            repeat_error_count = excluded.repeat_error_count,
            zero_diff_turns = excluded.zero_diff_turns,
            spinning_on = excluded.spinning_on,
            stall_severity = excluded.stall_severity,
            suggested_action = excluded.suggested_action,
            stall_updated_at_ms = excluded.stall_updated_at_ms",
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
            row.repeat_tool_count,
            row.repeat_error_count,
            row.zero_diff_turns,
            row.spinning_on,
            row.stall_severity,
            row.suggested_action,
            row.stall_updated_at_ms,
        ],
    )?;
    Ok(())
}

pub(crate) fn read_global_paused_opt_conn(db: &Connection) -> Result<Option<bool>> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM companion_fleet_meta WHERE key = ?1",
            [FLEET_GLOBAL_PAUSED_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.map(|v| matches!(v.as_str(), "true" | "1")))
}

pub(crate) fn read_auth_generation_conn(db: &Connection) -> Result<i64> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM companion_fleet_meta WHERE key = ?1",
            [FLEET_AUTH_GENERATION_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&g| g >= 1)
        .unwrap_or(1))
}

pub(crate) fn write_auth_generation_conn(
    db: &Connection,
    generation: i64,
    now_ms: i64,
) -> Result<()> {
    let clamped = generation.max(1);
    db.execute(
        "INSERT INTO companion_fleet_meta (key, value, updated_at_ms)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at_ms = excluded.updated_at_ms",
        params![FLEET_AUTH_GENERATION_KEY, clamped.to_string(), now_ms],
    )?;
    Ok(())
}

pub(crate) fn bump_auth_generation_conn(db: &Connection, now_ms: i64) -> Result<i64> {
    let next = read_auth_generation_conn(db)?.saturating_add(1);
    write_auth_generation_conn(db, next, now_ms)?;
    Ok(next)
}

pub(crate) fn sync_min_auth_generation_conn(
    db: &Connection,
    min_gen: i64,
    now_ms: i64,
) -> Result<i64> {
    let cur = read_auth_generation_conn(db)?;
    if min_gen > cur {
        write_auth_generation_conn(db, min_gen, now_ms)?;
        Ok(min_gen)
    } else {
        Ok(cur)
    }
}

fn write_global_paused_conn(db: &Connection, paused: bool, now_ms: i64) -> Result<()> {
    let was_paused = read_global_paused_opt_conn(db)?.unwrap_or(false);
    let value = if paused { "true" } else { "false" };
    db.execute(
        "INSERT INTO companion_fleet_meta (key, value, updated_at_ms)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at_ms = excluded.updated_at_ms",
        params![FLEET_GLOBAL_PAUSED_KEY, value, now_ms],
    )?;
    if paused && !was_paused {
        let _ = bump_auth_generation_conn(db, now_ms)?;
    }
    Ok(())
}

fn autoloop_cycles_key(project_id: &str) -> String {
    format!("autoloop_codegraph_cycles:{project_id}")
}

fn autoloop_defects_key(project_id: &str) -> String {
    format!("autoloop_open_blocker_defects:{project_id}")
}

fn read_meta_i64_conn(db: &Connection, key: &str) -> Result<Option<i64>> {
    let raw: Option<String> = db
        .query_row(
            "SELECT value FROM companion_fleet_meta WHERE key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|s| s.trim().parse::<i64>().ok()))
}

fn write_meta_i64_conn(db: &Connection, key: &str, value: i64, now_ms: i64) -> Result<()> {
    db.execute(
        "INSERT INTO companion_fleet_meta (key, value, updated_at_ms)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET
            value = excluded.value,
            updated_at_ms = excluded.updated_at_ms",
        params![key, value.to_string(), now_ms],
    )?;
    Ok(())
}

fn delete_meta_key_conn(db: &Connection, key: &str) -> Result<()> {
    db.execute("DELETE FROM companion_fleet_meta WHERE key = ?1", [key])?;
    Ok(())
}

/// Per-project inspection signals for snapshots: `(codegraph_cycles,
/// open_blocker_defects)`. The 24h dispatch counters live in the hub-level
/// budget (`HubAutoloopBudget`), not in this per-project meta table; the
/// service layer overlays them onto the snapshot.
pub(crate) fn read_autoloop_signals_conn(
    db: &Connection,
    project_id: &str,
) -> Result<(Option<i64>, Option<i64>)> {
    let codegraph_cycles = read_meta_i64_conn(db, &autoloop_cycles_key(project_id))?;
    let open_blocker_defects = read_meta_i64_conn(db, &autoloop_defects_key(project_id))?;
    Ok((codegraph_cycles, open_blocker_defects))
}

/// Update only the seven stall projection columns. Deliberately touches no
/// lifecycle columns (`fleet_state`, `hold_reason`, `idle_stall_count`, ...)
/// so a background stall write can never clobber a whip-owned circuit state.
/// Returns whether a thread row existed and was updated.
pub(crate) fn write_stall_conn(
    db: &Connection,
    scope_key: &str,
    report: &StallReport,
    now_ms: i64,
) -> Result<bool> {
    let updated = db.execute(
        "UPDATE companion_fleet_threads SET
            repeat_tool_count = ?2,
            repeat_error_count = ?3,
            zero_diff_turns = ?4,
            spinning_on = ?5,
            stall_severity = ?6,
            suggested_action = ?7,
            stall_updated_at_ms = ?8
         WHERE scope_key = ?1",
        params![
            scope_key,
            report.repeat_tool_count,
            report.repeat_error_count,
            report.zero_diff_turns,
            report.spinning_on,
            report.severity.as_str(),
            report.suggested_action,
            now_ms,
        ],
    )?;
    Ok(updated > 0)
}

const DISPATCH_COLS: &str = "attempt_id, project_id, scope_key, thread_id, command_id, message_id, \
    auth_generation, draft_digest, prompt_text, work_item_id, initiator_kind, status, \
    ws_sequence, error_text, created_at_ms, updated_at_ms";

pub(crate) fn decode_dispatch_row(row: &Row<'_>) -> rusqlite::Result<FleetDispatchPermit> {
    Ok(FleetDispatchPermit {
        attempt_id: row.get(0)?,
        project_id: row.get(1)?,
        scope_key: row.get(2)?,
        thread_id: row.get(3)?,
        command_id: row.get(4)?,
        message_id: row.get(5)?,
        auth_generation: row.get(6)?,
        draft_digest: row.get(7)?,
        prompt_text: row.get(8)?,
        work_item_id: row.get(9)?,
        initiator_kind: row.get(10)?,
        status: row.get(11)?,
        ws_sequence: row.get(12)?,
        error_text: row.get(13)?,
        created_at_ms: row.get(14)?,
        updated_at_ms: row.get(15)?,
    })
}

pub(crate) fn insert_dispatch_conn(
    db: &Connection,
    input: &NewFleetDispatchInput,
    now_ms: i64,
) -> Result<FleetDispatchPermit> {
    let project_id = require_non_empty(&input.project_id)?;
    let scope_key = require_non_empty(&input.scope_key)?;
    let thread_id = require_non_empty(&input.thread_id)?;
    let prompt_text = require_non_empty(&input.prompt_text)?;
    if crate::whip_engine::detect_whip_redline(prompt_text).is_some() {
        return Err(Error::Invalid);
    }
    let initiator_kind = validate_initiator_kind(&input.initiator_kind)?;
    let auth_generation = read_auth_generation_conn(db)?;
    let attempt_id = generate_prefixed_hex_id("fd");
    let command_id = generate_uuid_v4();
    let message_id = generate_uuid_v4();
    let draft_digest = sha256_hex(prompt_text.as_bytes());
    let work_item_id = input
        .work_item_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    db.execute(
        "INSERT INTO companion_fleet_dispatches (
            attempt_id, project_id, scope_key, thread_id, command_id, message_id,
            auth_generation, draft_digest, prompt_text, work_item_id, initiator_kind,
            status, ws_sequence, error_text, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', NULL, NULL, ?12, ?13)",
        params![
            attempt_id,
            project_id,
            scope_key,
            thread_id,
            command_id,
            message_id,
            auth_generation,
            draft_digest,
            prompt_text,
            work_item_id,
            initiator_kind,
            now_ms,
            now_ms,
        ],
    )?;

    Ok(FleetDispatchPermit {
        attempt_id,
        project_id: project_id.to_owned(),
        scope_key: scope_key.to_owned(),
        thread_id: thread_id.to_owned(),
        command_id,
        message_id,
        auth_generation,
        draft_digest,
        prompt_text: prompt_text.to_owned(),
        work_item_id,
        initiator_kind: initiator_kind.to_owned(),
        status: "pending".to_owned(),
        ws_sequence: None,
        error_text: None,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    })
}

pub(crate) fn active_outcome_unknown_conn(
    db: &Connection,
    project_id: &str,
    scope_key: &str,
) -> Result<Option<FleetDispatchPermit>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT {DISPATCH_COLS}
                 FROM companion_fleet_dispatches
                 WHERE project_id = ?1 AND scope_key = ?2 AND status = 'outcome_unknown'
                 ORDER BY updated_at_ms DESC, rowid DESC
                 LIMIT 1"
            ),
            params![project_id, scope_key],
            decode_dispatch_row,
        )
        .optional()?)
}

pub(crate) fn active_inflight_or_unknown_conn(
    db: &Connection,
    project_id: &str,
    scope_key: &str,
) -> Result<Option<FleetDispatchPermit>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT {DISPATCH_COLS}
                 FROM companion_fleet_dispatches
                 WHERE project_id = ?1
                   AND scope_key = ?2
                   AND status IN ('claimed', 'outcome_unknown')
                 ORDER BY CASE WHEN status = 'outcome_unknown' THEN 0 ELSE 1 END ASC,
                          updated_at_ms DESC,
                          rowid DESC
                 LIMIT 1"
            ),
            params![project_id, scope_key],
            decode_dispatch_row,
        )
        .optional()?)
}

pub(crate) fn recover_stale_claimed_dispatches_conn(
    tx: &Connection,
    project_id: &str,
    now_ms: i64,
) -> Result<Vec<FleetDispatchPermit>> {
    let cutoff_ms = now_ms.saturating_sub(CLAIMED_DISPATCH_TIMEOUT_MS);
    let stale_rows: Vec<FleetDispatchPermit> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT {DISPATCH_COLS}
             FROM companion_fleet_dispatches
             WHERE project_id = ?1
               AND status = 'claimed'
               AND updated_at_ms <= ?2
             ORDER BY updated_at_ms ASC, rowid ASC"
        ))?;
        stmt.query_map(params![project_id, cutoff_ms], decode_dispatch_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut escalated = Vec::with_capacity(stale_rows.len());
    for mut permit in stale_rows {
        let changed = tx.execute(
            "UPDATE companion_fleet_dispatches
             SET status = 'outcome_unknown',
                 error_text = 'claimed_dispatch_ack_timeout',
                 updated_at_ms = ?1
             WHERE attempt_id = ?2 AND status = 'claimed'",
            params![now_ms, permit.attempt_id],
        )?;
        if changed != 1 {
            continue;
        }
        permit.status = "outcome_unknown".to_owned();
        permit.error_text = Some("claimed_dispatch_ack_timeout".to_owned());
        permit.updated_at_ms = now_ms;

        let mut thread_row = read_thread_conn(tx, &permit.scope_key)?.unwrap_or_else(|| {
            FleetThreadRow::new(project_id, &permit.scope_key, &permit.thread_id)
        });
        thread_row.project_id = project_id.to_owned();
        thread_row.thread_id.clone_from(&permit.thread_id);
        thread_row.fleet_state = "paused_circuit".to_owned();
        thread_row.hold_reason = Some("outcome_unknown".to_owned());
        thread_row.updated_at_ms = now_ms;
        write_thread_conn(tx, &thread_row)?;

        let _ = upsert_needs_you_card_conn(
            tx,
            &NeedsYouCardInput {
                card_id: String::new(),
                project_id: project_id.to_owned(),
                scope_key: permit.scope_key.clone(),
                thread_id: permit.thread_id.clone(),
                priority: 0,
                card_kind: "circuit_break".to_owned(),
                dedupe_key: format!("outcome_unknown:{}:{}", permit.scope_key, permit.attempt_id),
                line1_state: "OUTCOME_UNKNOWN · 投递回执超时，已锁定新指令派发".to_owned(),
                line2_blocker: format!(
                    "已认领指令 {} (消息 {}) 超过 90s 未回报投递结果，已自动升级为 outcome_unknown 并锁定新 command_id。",
                    permit.command_id, permit.message_id
                ),
                line3_options: json!([
                    {"id": "confirm_delivered", "label": "已送达（解除锁定）"},
                    {"id": "confirm_not_delivered", "label": "未送达（作废并允许重试）"},
                    {"id": "pause_thread", "label": "保持熔断暂停"}
                ]),
                evidence: json!({
                    "attemptId": permit.attempt_id,
                    "commandId": permit.command_id,
                    "messageId": permit.message_id,
                    "wsSequence": permit.ws_sequence,
                    "errorText": permit.error_text,
                }),
            },
            now_ms,
            true,
        )?;

        insert_audit_conn(
            tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now_ms,
                project_id: project_id.to_owned(),
                scope_key: permit.scope_key.clone(),
                initiator_kind: permit.initiator_kind.clone(),
                actor_kind: "companion_ember".to_owned(),
                watched: thread_row.watched,
                action_kind: "recover_dispatch:claimed_timeout".to_owned(),
                decision: "circuit_tripped".to_owned(),
                detail_json: json!({
                    "attemptId": permit.attempt_id,
                    "commandId": permit.command_id,
                    "messageId": permit.message_id,
                    "errorText": permit.error_text,
                })
                .to_string(),
            },
        )?;
        escalated.push(permit);
    }

    Ok(escalated)
}

pub(crate) fn consecutive_failed_dispatches_conn(
    db: &Connection,
    project_id: &str,
    scope_key: &str,
) -> Result<usize> {
    let mut stmt = db.prepare(
        "SELECT status
         FROM companion_fleet_dispatches
         WHERE project_id = ?1
           AND scope_key = ?2
         ORDER BY updated_at_ms DESC, rowid DESC
         LIMIT 32",
    )?;
    let mut rows = stmt.query(params![project_id, scope_key])?;
    let mut streak = 0usize;
    while let Some(row) = rows.next()? {
        let status: String = row.get(0)?;
        if status == "failed" {
            streak += 1;
        } else {
            break;
        }
    }
    Ok(streak)
}

pub(crate) fn upsert_needs_you_card_conn(
    tx: &Connection,
    card: &NeedsYouCardInput,
    now: i64,
    preserve_terminal_hold: bool,
) -> Result<NeedsYouCard> {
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
        tx.execute(
            "UPDATE companion_needs_you
             SET scope_key = ?1,
                 thread_id = ?2,
                 priority = ?3,
                 card_kind = ?4,
                 status = 'open',
                 line1_state = ?5,
                 line2_blocker = ?6,
                 line3_options_json = ?7,
                 evidence_json = ?8,
                 resolution_json = NULL,
                 updated_at_ms = ?9
             WHERE card_id = ?10",
            params![
                scope_key,
                thread_id,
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
        prev.scope_key = scope_key.to_owned();
        prev.thread_id = thread_id.to_owned();
        prev.priority = card.priority;
        prev.card_kind = card_kind.to_owned();
        prev.status = "open".to_owned();
        prev.line1_state = line1_state.to_owned();
        prev.line2_blocker = line2_blocker.to_owned();
        prev.line3_options = card.line3_options.clone();
        prev.evidence = card.evidence.clone();
        prev.resolution = None;
        prev.updated_at_ms = now;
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
        let mut thread_row = read_thread_conn(tx, &stored.scope_key)?.unwrap_or_else(|| {
            FleetThreadRow::new(project_id, &stored.scope_key, &stored.thread_id)
        });
        thread_row.project_id = project_id.to_owned();
        thread_row.thread_id.clone_from(&stored.thread_id);
        let keep_hold = preserve_terminal_hold
            && matches!(
                thread_row.fleet_state.as_str(),
                "paused_circuit" | "held_quota"
            );
        if !keep_hold {
            thread_row.fleet_state = "needs_you".to_owned();
        }
        thread_row.updated_at_ms = now;
        write_thread_conn(tx, &thread_row)?;
    }

    Ok(stored)
}

pub(crate) fn insert_audit_conn(db: &Connection, entry: &FleetAuditEntry) -> Result<i64> {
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

    pub fn sync_fleet_global_paused(&mut self, paused: bool) -> Result<()> {
        if self.fleet_global_paused_opt()? == Some(paused) {
            return Ok(());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = if paused { "true" } else { "false" };
        tx.execute(
            "INSERT INTO companion_fleet_meta (key, value, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at_ms = excluded.updated_at_ms",
            params![FLEET_GLOBAL_PAUSED_KEY, value, now_epoch_ms()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn fleet_auth_generation(&self) -> Result<i64> {
        read_auth_generation_conn(&self.db)
    }

    pub fn bump_fleet_auth_generation(&mut self) -> Result<i64> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next = bump_auth_generation_conn(&tx, now_epoch_ms())?;
        tx.commit()?;
        Ok(next)
    }

    pub fn sync_min_fleet_auth_generation(&mut self, min_gen: i64) -> Result<i64> {
        if min_gen <= 1 && self.fleet_auth_generation()? >= 1 {
            return self.fleet_auth_generation();
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let synced = sync_min_auth_generation_conn(&tx, min_gen, now_epoch_ms())?;
        tx.commit()?;
        Ok(synced)
    }

    pub fn fleet_thread(&self, scope_key: &str) -> Result<Option<FleetThreadRow>> {
        read_thread_conn(&self.db, scope_key)
    }

    /// Persist a deterministic stall projection for one scope. Only the seven
    /// stall columns are written; lifecycle state stays whip-owned.
    pub fn write_stall_report(
        &mut self,
        scope_key: &str,
        report: &StallReport,
        now_ms: i64,
    ) -> Result<bool> {
        let scope_key = require_non_empty(scope_key)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = write_stall_conn(&tx, scope_key, report, now_ms)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Persist per-project autoloop inspection signals. `None` clears the
    /// project key (unknown must never masquerade as a healthy zero).
    pub fn record_autoloop_signals(
        &mut self,
        project_id: &str,
        codegraph_cycles: Option<i64>,
        open_blocker_defects: Option<i64>,
        now_ms: i64,
    ) -> Result<()> {
        let project_id = require_non_empty(project_id)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match codegraph_cycles {
            Some(cycles) => {
                write_meta_i64_conn(&tx, &autoloop_cycles_key(project_id), cycles, now_ms)?;
            }
            None => {
                delete_meta_key_conn(&tx, &autoloop_cycles_key(project_id))?;
            }
        }
        match open_blocker_defects {
            Some(defects) => {
                write_meta_i64_conn(&tx, &autoloop_defects_key(project_id), defects, now_ms)?;
            }
            None => {
                delete_meta_key_conn(&tx, &autoloop_defects_key(project_id))?;
            }
        }
        tx.commit()?;
        Ok(())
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

    /// Atomically project a background `FleetWorker` delta inside a single
    /// `BEGIN IMMEDIATE` transaction. If a concurrent connection (`evaluate`,
    /// `resolveCard`, etc.) has already moved the row into a terminal or
    /// protected lifecycle state (`paused_circuit`, `held_quota`, `done`),
    /// this method performs ZERO writes and returns `Ok(None)` so the worker
    /// can never clobber a circuit lock via cross-connection TOCTOU.
    #[allow(
        clippy::too_many_arguments,
        reason = "atomic worker delta projection binds all scope coordinates and fingerprint fields"
    )]
    pub fn project_worker_delta_if_non_terminal(
        &mut self,
        project_id: &str,
        scope_key: &str,
        thread_id: &str,
        seq: i64,
        diff_hash: &str,
        test_sig: &str,
        now_ms: i64,
    ) -> Result<Option<(FleetThreadRow, bool, bool)>> {
        require_non_empty(project_id)?;
        require_non_empty(scope_key)?;
        require_non_empty(thread_id)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = read_thread_conn(&tx, scope_key)?;
        if existing.as_ref().is_some_and(|r| {
            matches!(
                r.fleet_state.as_str(),
                "paused_circuit" | "held_quota" | "done"
            )
        }) {
            tx.commit()?;
            return Ok(None);
        }
        let diff_changed = existing
            .as_ref()
            .is_none_or(|r| r.last_diff_hash != diff_hash);
        let test_changed = existing
            .as_ref()
            .is_none_or(|r| r.last_test_sig != test_sig);
        let has_open_cards: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM companion_needs_you
                WHERE project_id = ?1 AND scope_key = ?2 AND status = 'open'
            )",
            params![project_id, scope_key],
            |r| r.get(0),
        )?;
        let mut next =
            existing.unwrap_or_else(|| FleetThreadRow::new(project_id, scope_key, thread_id));
        next.project_id = project_id.to_owned();
        next.thread_id = thread_id.to_owned();
        next.last_seq = seq;
        next.last_diff_hash = diff_hash.to_owned();
        next.last_test_sig = test_sig.to_owned();
        next.fleet_state = if has_open_cards {
            "needs_you".to_owned()
        } else if next.autopilot_mode != "off" {
            "cruising".to_owned()
        } else {
            "quiet".to_owned()
        };
        next.updated_at_ms = now_ms;
        write_thread_conn(&tx, &next)?;
        tx.commit()?;
        Ok(Some((next, diff_changed, test_changed)))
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
            if row.fleet_state == "paused_circuit"
                && active_outcome_unknown_conn(&tx, project_id, scope_key)?.is_none()
            {
                let remaining_open_circuit: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM companion_needs_you
                     WHERE project_id = ?1 AND scope_key = ?2 AND status = 'open' AND card_kind = 'circuit_break'",
                    params![project_id, scope_key],
                    |r| r.get(0),
                )?;
                if remaining_open_circuit == 0 {
                    if next_mode != "off" {
                        tx.execute(
                            "UPDATE companion_fleet_dispatches
                             SET status = 'cancelled',
                                 error_text = COALESCE(error_text, '') || ' [reset_on_resume]',
                                 updated_at_ms = ?1
                             WHERE project_id = ?2 AND scope_key = ?3 AND status = 'failed'",
                            params![now, project_id, scope_key],
                        )?;
                    }
                    row.hold_reason = None;
                    row.idle_stall_count = 0;
                    row.sync_stall_from_idle();
                    let has_open: bool = tx.query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM companion_needs_you
                            WHERE project_id = ?1 AND scope_key = ?2 AND status = 'open'
                        )",
                        params![project_id, scope_key],
                        |r| r.get(0),
                    )?;
                    row.fleet_state = if has_open {
                        "needs_you".to_owned()
                    } else if next_mode != "off" {
                        "cruising".to_owned()
                    } else {
                        "quiet".to_owned()
                    };
                }
            } else if next_mode != "off" && row.fleet_state == "quiet" {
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
        let now = now_epoch_ms();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored = upsert_needs_you_card_conn(&tx, card, now, false)?;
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
        Ok(self
            .resolve_needs_you_card_with_effects(project_id, card_id, option_id, action, None)?
            .card)
    }

    pub fn resolve_needs_you_card_with_effects(
        &mut self,
        project_id: &str,
        card_id: &str,
        option_id: &str,
        action: &str,
        hub: Option<&Path>,
    ) -> Result<ResolvedNeedsYouOutcome> {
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

        let mut post_commit_grill_scope: Option<ScopeKey> = None;
        let mut boundary = None;
        if card.card_kind == "grill_mini" && action == "resolve" {
            let card_scope = recover_card_scope(&card)?;
            let (rule_text, trigger_opt, level_opt) =
                extract_grill_boundary_choice(&card, option_id);
            let saved_boundary = crate::wiki::boundary_custom_add_in_tx(
                &tx,
                &self.config,
                &mut self.sessions,
                &card_scope,
                &rule_text,
                trigger_opt.as_deref(),
                level_opt.as_deref(),
                now,
            )?;
            boundary = Some(saved_boundary);
            post_commit_grill_scope = Some(card_scope);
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

        if card.card_kind == "circuit_break" && action == "resolve" {
            if option_id == "resume" {
                tx.execute(
                    "UPDATE companion_fleet_dispatches
                     SET status = 'cancelled',
                         error_text = COALESCE(error_text, '') || ' [reset_on_resume]',
                         updated_at_ms = ?1
                     WHERE project_id = ?2 AND scope_key = ?3 AND status = 'failed'",
                    params![now, project_id, card.scope_key],
                )?;
            }
            if let Some(aid) = card.evidence.get("attemptId").and_then(Value::as_str) {
                let next_dispatch_status = match option_id {
                    "confirm_delivered" => Some("sent"),
                    "confirm_not_delivered" | "retry" => Some("cancelled"),
                    _ => None,
                };
                if let Some(ds) = next_dispatch_status {
                    tx.execute(
                        "UPDATE companion_fleet_dispatches
                         SET status = ?1, updated_at_ms = ?2
                         WHERE attempt_id = ?3 AND project_id = ?4 AND status = 'outcome_unknown'",
                        params![ds, now, aid, project_id],
                    )?;
                }
            }
        }

        let remaining_open: i64 = tx.query_row(
            "SELECT COUNT(*) FROM companion_needs_you
             WHERE project_id = ?1 AND scope_key = ?2 AND status = 'open'",
            params![project_id, card.scope_key],
            |r| r.get(0),
        )?;
        let remaining_open_circuit: i64 = tx.query_row(
            "SELECT COUNT(*) FROM companion_needs_you
             WHERE project_id = ?1
               AND scope_key = ?2
               AND status = 'open'
               AND card_kind = 'circuit_break'",
            params![project_id, card.scope_key],
            |r| r.get(0),
        )?;

        let mut thread_row = read_thread_conn(&tx, &card.scope_key)?
            .unwrap_or_else(|| FleetThreadRow::new(project_id, &card.scope_key, &card.thread_id));
        thread_row.project_id = project_id.to_owned();
        thread_row.thread_id.clone_from(&card.thread_id);
        if card.card_kind == "grill_mini" && action == "resolve" {
            thread_row.grill_commit_delta = 0;
        }
        if card.card_kind == "boost_proposal" && action == "resolve" && option_id == "approve" {
            thread_row.boost_rework_count = 0;
        }

        if action == "resolve" && option_id == "pause_thread" {
            thread_row.fleet_state = "paused_circuit".to_owned();
            if thread_row.hold_reason.is_none() {
                thread_row.hold_reason = Some("paused_circuit".to_owned());
            }
        } else {
            let resume_circuit = card.card_kind == "circuit_break"
                && action == "resolve"
                && !matches!(option_id, "abort" | "pause_thread");
            if resume_circuit {
                thread_row.idle_stall_count = 0;
                thread_row.sync_stall_from_idle();
                let has_other_unknown =
                    active_outcome_unknown_conn(&tx, project_id, &card.scope_key)?.is_some();
                if !has_other_unknown && remaining_open_circuit == 0 {
                    thread_row.hold_reason = None;
                    thread_row.fleet_state = if remaining_open > 0 {
                        "needs_you".to_owned()
                    } else if thread_row.autopilot_mode != "off" {
                        "cruising".to_owned()
                    } else {
                        "quiet".to_owned()
                    };
                }
            } else if remaining_open == 0 {
                if thread_row.fleet_state == "needs_you" {
                    thread_row.fleet_state = if thread_row.autopilot_mode != "off" {
                        "cruising".to_owned()
                    } else {
                        "quiet".to_owned()
                    };
                }
            } else if !matches!(
                thread_row.fleet_state.as_str(),
                "paused_circuit" | "held_quota"
            ) {
                thread_row.fleet_state = "needs_you".to_owned();
            }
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

        let mut dispatch_permit = None;
        if card.card_kind == "boost_proposal" && action == "resolve" && option_id == "approve" {
            let prompt_text = format!(
                "[Companion Boost Approved] 性能优化提案已由人工批准（{}）。请在隔离 worktree 中先建立可复现基准测试（benchmark），实施优化并复测；仅当实测性能提升 >= 15% 且全部测试全绿时保留变更。",
                card.line2_blocker
            );
            if let Some(rule) = crate::whip_engine::detect_whip_redline(&prompt_text) {
                if !matches!(
                    thread_row.fleet_state.as_str(),
                    "paused_circuit" | "held_quota"
                ) {
                    thread_row.fleet_state = "needs_you".to_owned();
                    thread_row.updated_at_ms = now;
                    write_thread_conn(&tx, &thread_row)?;
                }
                let _ = upsert_needs_you_card_conn(
                    &tx,
                    &NeedsYouCardInput {
                        card_id: String::new(),
                        project_id: project_id.to_owned(),
                        scope_key: card.scope_key.clone(),
                        thread_id: card.thread_id.clone(),
                        priority: 0,
                        card_kind: "defer_redline".to_owned(),
                        dedupe_key: format!("card_dispatch_redline:{}:{}", card.card_id, rule),
                        line1_state: format!(
                            "SKIPPED_FOR_PERSON · 性能提案派发命中高危红线 ({rule})"
                        ),
                        line2_blocker: format!(
                            "提案自动派发文案命中不可豁免红线 `{rule}`，已禁止无头自动投递并转交人工确认。"
                        ),
                        line3_options: json!([
                            {"id": "ack_skip", "label": "保持跳过（由人工处理）"},
                            {"id": "dismiss", "label": "忽略该项"}
                        ]),
                        evidence: json!({
                            "status": "SKIPPED_FOR_PERSON",
                            "rule": rule,
                            "sourceCardId": card.card_id,
                            "cardKind": card.card_kind,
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
                        scope_key: card.scope_key.clone(),
                        initiator_kind: "boost_periodic".to_owned(),
                        actor_kind: "human_card_action".to_owned(),
                        watched: thread_row.watched,
                        action_kind: "boost_dispatch:redline_blocked".to_owned(),
                        decision: "blocked_redline".to_owned(),
                        detail_json: json!({
                            "cardId": card.card_id,
                            "rule": rule,
                            "status": "SKIPPED_FOR_PERSON",
                        })
                        .to_string(),
                    },
                )?;
            } else {
                let permit = insert_dispatch_conn(
                    &tx,
                    &NewFleetDispatchInput {
                        project_id: project_id.to_owned(),
                        scope_key: card.scope_key.clone(),
                        thread_id: card.thread_id.clone(),
                        prompt_text,
                        work_item_id: None,
                        initiator_kind: "boost_periodic".to_owned(),
                    },
                    now,
                )?;
                insert_audit_conn(
                    &tx,
                    &FleetAuditEntry {
                        id: 0,
                        ts_ms: now,
                        project_id: project_id.to_owned(),
                        scope_key: card.scope_key.clone(),
                        initiator_kind: "boost_periodic".to_owned(),
                        actor_kind: "human_card_action".to_owned(),
                        watched: thread_row.watched,
                        action_kind: "boost_dispatch_queued".to_owned(),
                        decision: "allowed".to_owned(),
                        detail_json: json!({
                            "cardId": card.card_id,
                            "attemptId": permit.attempt_id,
                            "commandId": permit.command_id,
                        })
                        .to_string(),
                    },
                )?;
                dispatch_permit = Some(permit);
            }
        }

        if let Some(ref saved_boundary) = boundary {
            let clean_rule_text = saved_boundary["plainText"].as_str().ok_or(Error::Invalid)?;
            let prompt_text = format!(
                "[Companion Boundary Regression Test] 新确认的项目边界规则已写入边界台账：{clean_rule_text}。请为该边界规则补充对应的回归测试并运行验证门禁确保全绿。"
            );
            if let Some(rule) = crate::whip_engine::detect_whip_redline(&prompt_text) {
                if !matches!(
                    thread_row.fleet_state.as_str(),
                    "paused_circuit" | "held_quota"
                ) {
                    thread_row.fleet_state = "needs_you".to_owned();
                    thread_row.updated_at_ms = now;
                    write_thread_conn(&tx, &thread_row)?;
                }
                let _ = upsert_needs_you_card_conn(
                    &tx,
                    &NeedsYouCardInput {
                        card_id: String::new(),
                        project_id: card.project_id.clone(),
                        scope_key: card.scope_key.clone(),
                        thread_id: card.thread_id.clone(),
                        priority: 0,
                        card_kind: "defer_redline".to_owned(),
                        dedupe_key: format!("card_dispatch_redline:{}:{}", card.card_id, rule),
                        line1_state: format!(
                            "SKIPPED_FOR_PERSON · 边界规则回归派发命中高危红线 ({rule})"
                        ),
                        line2_blocker: format!(
                            "边界规则已入库，但回归派发文案命中不可豁免红线 `{rule}`，已禁止无头自动投递。"
                        ),
                        line3_options: json!([
                            {"id": "ack_skip", "label": "保持跳过（由人工处理）"},
                            {"id": "dismiss", "label": "忽略该项"}
                        ]),
                        evidence: json!({
                            "status": "SKIPPED_FOR_PERSON",
                            "rule": rule,
                            "sourceCardId": card.card_id,
                            "boundaryId": saved_boundary["boundaryId"],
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
                        project_id: card.project_id.clone(),
                        scope_key: card.scope_key.clone(),
                        initiator_kind: "grill_periodic".to_owned(),
                        actor_kind: "human_card_action".to_owned(),
                        watched: thread_row.watched,
                        action_kind: "grill_boundary_dispatch:redline_blocked".to_owned(),
                        decision: "blocked_redline".to_owned(),
                        detail_json: json!({
                            "cardId": card.card_id,
                            "boundaryId": saved_boundary["boundaryId"],
                            "rule": rule,
                            "status": "SKIPPED_FOR_PERSON",
                        })
                        .to_string(),
                    },
                )?;
            } else {
                let permit = insert_dispatch_conn(
                    &tx,
                    &NewFleetDispatchInput {
                        project_id: card.project_id.clone(),
                        scope_key: card.scope_key.clone(),
                        thread_id: card.thread_id.clone(),
                        prompt_text,
                        work_item_id: None,
                        initiator_kind: "grill_periodic".to_owned(),
                    },
                    now,
                )?;
                insert_audit_conn(
                    &tx,
                    &FleetAuditEntry {
                        id: 0,
                        ts_ms: now,
                        project_id: card.project_id.clone(),
                        scope_key: card.scope_key.clone(),
                        initiator_kind: "grill_periodic".to_owned(),
                        actor_kind: "human_card_action".to_owned(),
                        watched: thread_row.watched,
                        action_kind: "grill_boundary_dispatch_queued".to_owned(),
                        decision: "allowed".to_owned(),
                        detail_json: json!({
                            "cardId": card.card_id,
                            "boundaryId": saved_boundary["boundaryId"],
                            "attemptId": permit.attempt_id,
                            "commandId": permit.command_id,
                        })
                        .to_string(),
                    },
                )?;
                dispatch_permit = Some(permit);
            }
        }

        tx.commit()?;

        if let (Some(card_scope), Some(hub_path)) = (post_commit_grill_scope.as_ref(), hub) {
            let _ = crate::wiki::sync_custom_boundaries_section(self, card_scope, hub_path);
        }

        Ok(ResolvedNeedsYouOutcome {
            card,
            dispatch_permit,
            boundary,
        })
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
        let (codegraph_cycles, open_blocker_defects) =
            read_autoloop_signals_conn(&snapshot_tx, project_id)?;
        let autoloop = AutoloopBudget {
            codegraph_cycles,
            open_blocker_defects,
            ..AutoloopBudget::default()
        };
        snapshot_tx.commit()?;

        Ok(FleetSnapshot {
            global_paused,
            needs_you_count,
            cards,
            threads,
            stats,
            autoloop,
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

    pub fn queue_fleet_dispatch(
        &mut self,
        input: &NewFleetDispatchInput,
    ) -> Result<FleetDispatchPermit> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let permit = insert_dispatch_conn(&tx, input, now_epoch_ms())?;
        tx.commit()?;
        Ok(permit)
    }

    pub fn fleet_dispatch(&self, attempt_id: &str) -> Result<Option<FleetDispatchPermit>> {
        let attempt_id = require_non_empty(attempt_id)?;
        Ok(self
            .db
            .query_row(
                &format!(
                    "SELECT {DISPATCH_COLS}
                     FROM companion_fleet_dispatches
                     WHERE attempt_id = ?1"
                ),
                [attempt_id],
                decode_dispatch_row,
            )
            .optional()?)
    }

    pub fn list_fleet_dispatches(
        &self,
        project_id: &str,
        scope_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<FleetDispatchPermit>> {
        let project_id = require_non_empty(project_id)?;
        let capped = i64::try_from(limit.min(500)).map_err(|_| Error::Invalid)?;
        if let Some(sk) = scope_key {
            let sk = require_non_empty(sk)?;
            let mut stmt = self.db.prepare(&format!(
                "SELECT {DISPATCH_COLS}
                 FROM companion_fleet_dispatches
                 WHERE project_id = ?1 AND scope_key = ?2
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT ?3"
            ))?;
            let rows = stmt
                .query_map(params![project_id, sk, capped], decode_dispatch_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        } else {
            let mut stmt = self.db.prepare(&format!(
                "SELECT {DISPATCH_COLS}
                 FROM companion_fleet_dispatches
                 WHERE project_id = ?1
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT ?2"
            ))?;
            let rows = stmt
                .query_map(params![project_id, capped], decode_dispatch_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        }
    }

    pub fn active_outcome_unknown_dispatch(
        &self,
        project_id: &str,
        scope_key: &str,
    ) -> Result<Option<FleetDispatchPermit>> {
        let project_id = require_non_empty(project_id)?;
        let scope_key = require_non_empty(scope_key)?;
        active_outcome_unknown_conn(&self.db, project_id, scope_key)
    }

    pub fn active_inflight_or_unknown_dispatch(
        &self,
        project_id: &str,
        scope_key: &str,
    ) -> Result<Option<FleetDispatchPermit>> {
        let project_id = require_non_empty(project_id)?;
        let scope_key = require_non_empty(scope_key)?;
        active_inflight_or_unknown_conn(&self.db, project_id, scope_key)
    }

    pub fn recover_stale_claimed_dispatches(
        &mut self,
        project_id: &str,
        now_ms: i64,
    ) -> Result<Vec<FleetDispatchPermit>> {
        let project_id = require_non_empty(project_id)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let escalated = recover_stale_claimed_dispatches_conn(&tx, project_id, now_ms)?;
        tx.commit()?;
        Ok(escalated)
    }

    pub fn consecutive_failed_dispatches(
        &self,
        project_id: &str,
        scope_key: &str,
    ) -> Result<usize> {
        let project_id = require_non_empty(project_id)?;
        let scope_key = require_non_empty(scope_key)?;
        consecutive_failed_dispatches_conn(&self.db, project_id, scope_key)
    }

    pub fn claim_fleet_dispatch(
        &mut self,
        project_id: &str,
        scope_key: &str,
        attempt_id: Option<&str>,
        expected_auth_generation: Option<i64>,
    ) -> Result<Option<FleetDispatchPermit>> {
        self.claim_fleet_dispatch_with_options(
            project_id,
            scope_key,
            attempt_id,
            expected_auth_generation,
            None,
            false,
        )
    }

    pub fn claim_fleet_dispatch_with_pause(
        &mut self,
        project_id: &str,
        scope_key: &str,
        attempt_id: Option<&str>,
        expected_auth_generation: Option<i64>,
        external_paused: bool,
    ) -> Result<Option<FleetDispatchPermit>> {
        self.claim_fleet_dispatch_with_options(
            project_id,
            scope_key,
            attempt_id,
            expected_auth_generation,
            if external_paused { Some(true) } else { None },
            false,
        )
    }

    pub fn claim_fleet_dispatch_with_options(
        &mut self,
        project_id: &str,
        scope_key: &str,
        attempt_id: Option<&str>,
        expected_auth_generation: Option<i64>,
        authoritative_paused: Option<bool>,
        project_wide: bool,
    ) -> Result<Option<FleetDispatchPermit>> {
        let project_id = require_non_empty(project_id)?;
        let scope_key = require_non_empty(scope_key)?;
        let now = now_epoch_ms();

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let paused = match authoritative_paused {
            Some(p) => p,
            None => read_global_paused_opt_conn(&tx)?.unwrap_or(false),
        };
        if paused {
            return Err(Error::CasConflict);
        }
        let recovered = recover_stale_claimed_dispatches_conn(&tx, project_id, now)?;
        let current_gen = read_auth_generation_conn(&tx)?;
        if expected_auth_generation.is_some_and(|expected| expected != current_gen) {
            if !recovered.is_empty() {
                tx.commit()?;
            }
            return Err(Error::CasConflict);
        }

        let target = if let Some(raw_aid) = attempt_id.filter(|s| !s.trim().is_empty()) {
            let aid = raw_aid.trim();
            let Some(row) = tx
                .query_row(
                    &format!(
                        "SELECT {DISPATCH_COLS}
                         FROM companion_fleet_dispatches
                         WHERE attempt_id = ?1 AND project_id = ?2"
                    ),
                    params![aid, project_id],
                    decode_dispatch_row,
                )
                .optional()?
            else {
                if !recovered.is_empty() {
                    tx.commit()?;
                }
                return Err(Error::NotFound);
            };
            if row.status != "pending" {
                if !recovered.is_empty() {
                    tx.commit()?;
                }
                return Err(Error::CasConflict);
            }
            if row.auth_generation != current_gen {
                tx.execute(
                    "UPDATE companion_fleet_dispatches
                     SET status = 'cancelled',
                         error_text = 'stale_auth_generation',
                         updated_at_ms = ?1
                     WHERE attempt_id = ?2 AND status = 'pending'",
                    params![now, row.attempt_id],
                )?;
                tx.commit()?;
                return Err(Error::CasConflict);
            }
            if let Some(ref wid) = row.work_item_id {
                let lease_valid: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM companion_work_items
                        WHERE id = ?1
                          AND project_id = ?2
                          AND status = 'leased'
                          AND lease_owner = ?3
                          AND lease_expires_at_ms IS NOT NULL
                          AND lease_expires_at_ms > ?4
                    )",
                    params![wid, project_id, row.scope_key, now],
                    |r| r.get(0),
                )?;
                if !lease_valid {
                    tx.execute(
                        "UPDATE companion_fleet_dispatches
                         SET status = 'cancelled',
                             error_text = 'work_item_lease_inactive',
                             updated_at_ms = ?1
                         WHERE attempt_id = ?2 AND status = 'pending'",
                        params![now, row.attempt_id],
                    )?;
                    tx.commit()?;
                    return Err(Error::CasConflict);
                }
            }
            if active_inflight_or_unknown_conn(&tx, project_id, &row.scope_key)?.is_some()
                || read_thread_conn(&tx, &row.scope_key)?
                    .is_some_and(|t| t.fleet_state == "paused_circuit")
            {
                if !recovered.is_empty() {
                    tx.commit()?;
                }
                return Err(Error::CasConflict);
            }
            Some(row)
        } else if project_wide {
            let cancelled_stale = tx.execute(
                "UPDATE companion_fleet_dispatches
                 SET status = 'cancelled',
                     error_text = 'stale_auth_generation',
                     updated_at_ms = ?1
                 WHERE project_id = ?2
                   AND status = 'pending'
                   AND auth_generation != ?3",
                params![now, project_id, current_gen],
            )?;
            let _ = tx.execute(
                "UPDATE companion_fleet_dispatches
                 SET status = 'cancelled',
                     error_text = 'work_item_lease_inactive',
                     updated_at_ms = ?1
                 WHERE project_id = ?2
                   AND status = 'pending'
                   AND work_item_id IS NOT NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM companion_work_items w
                       WHERE w.id = companion_fleet_dispatches.work_item_id
                         AND w.project_id = companion_fleet_dispatches.project_id
                         AND w.status = 'leased'
                         AND w.lease_owner = companion_fleet_dispatches.scope_key
                         AND w.lease_expires_at_ms IS NOT NULL
                         AND w.lease_expires_at_ms > ?1
                   )",
                params![now, project_id],
            )?;
            let oldest = tx
                .query_row(
                    &format!(
                        "SELECT {DISPATCH_COLS}
                         FROM companion_fleet_dispatches d
                         WHERE d.project_id = ?1
                           AND d.status = 'pending'
                           AND d.auth_generation = ?2
                           AND (
                               d.work_item_id IS NULL
                               OR EXISTS (
                                   SELECT 1 FROM companion_work_items w
                                   WHERE w.id = d.work_item_id
                                     AND w.project_id = d.project_id
                                     AND w.status = 'leased'
                                     AND w.lease_owner = d.scope_key
                                     AND w.lease_expires_at_ms IS NOT NULL
                                     AND w.lease_expires_at_ms > ?3
                               )
                           )
                           AND NOT EXISTS (
                               SELECT 1 FROM companion_fleet_dispatches d2
                               WHERE d2.project_id = d.project_id
                                 AND d2.scope_key = d.scope_key
                                 AND d2.status IN ('claimed', 'outcome_unknown')
                           )
                           AND NOT EXISTS (
                               SELECT 1 FROM companion_fleet_threads t
                               WHERE t.scope_key = d.scope_key
                                 AND t.fleet_state = 'paused_circuit'
                           )
                         ORDER BY d.created_at_ms ASC, d.rowid ASC
                         LIMIT 1"
                    ),
                    params![project_id, current_gen, now],
                    decode_dispatch_row,
                )
                .optional()?;
            if oldest.is_none() && cancelled_stale > 0 {
                tx.commit()?;
                return Err(Error::CasConflict);
            }
            oldest
        } else {
            if active_inflight_or_unknown_conn(&tx, project_id, scope_key)?.is_some()
                || read_thread_conn(&tx, scope_key)?
                    .is_some_and(|t| t.fleet_state == "paused_circuit")
            {
                if !recovered.is_empty() {
                    tx.commit()?;
                }
                return Err(Error::CasConflict);
            }
            let cancelled_stale = tx.execute(
                "UPDATE companion_fleet_dispatches
                 SET status = 'cancelled',
                     error_text = 'stale_auth_generation',
                     updated_at_ms = ?1
                 WHERE project_id = ?2
                   AND scope_key = ?3
                   AND status = 'pending'
                   AND auth_generation != ?4",
                params![now, project_id, scope_key, current_gen],
            )?;
            let _ = tx.execute(
                "UPDATE companion_fleet_dispatches
                 SET status = 'cancelled',
                     error_text = 'work_item_lease_inactive',
                     updated_at_ms = ?1
                 WHERE project_id = ?2
                   AND scope_key = ?3
                   AND status = 'pending'
                   AND work_item_id IS NOT NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM companion_work_items w
                       WHERE w.id = companion_fleet_dispatches.work_item_id
                         AND w.project_id = companion_fleet_dispatches.project_id
                         AND w.status = 'leased'
                         AND w.lease_owner = companion_fleet_dispatches.scope_key
                         AND w.lease_expires_at_ms IS NOT NULL
                         AND w.lease_expires_at_ms > ?1
                   )",
                params![now, project_id, scope_key],
            )?;
            let oldest = tx
                .query_row(
                    &format!(
                        "SELECT {DISPATCH_COLS}
                         FROM companion_fleet_dispatches d
                         WHERE d.project_id = ?1
                           AND d.scope_key = ?2
                           AND d.status = 'pending'
                           AND d.auth_generation = ?3
                           AND (
                               d.work_item_id IS NULL
                               OR EXISTS (
                                   SELECT 1 FROM companion_work_items w
                                   WHERE w.id = d.work_item_id
                                     AND w.project_id = d.project_id
                                     AND w.status = 'leased'
                                     AND w.lease_owner = d.scope_key
                                     AND w.lease_expires_at_ms IS NOT NULL
                                     AND w.lease_expires_at_ms > ?4
                               )
                           )
                         ORDER BY d.created_at_ms ASC, d.rowid ASC
                         LIMIT 1"
                    ),
                    params![project_id, scope_key, current_gen, now],
                    decode_dispatch_row,
                )
                .optional()?;
            if oldest.is_none() && cancelled_stale > 0 {
                tx.commit()?;
                return Err(Error::CasConflict);
            }
            oldest
        };

        let Some(mut permit) = target else {
            tx.commit()?;
            return Ok(None);
        };

        let changed = tx.execute(
            "UPDATE companion_fleet_dispatches
             SET status = 'claimed', updated_at_ms = ?1
             WHERE attempt_id = ?2
               AND project_id = ?3
               AND scope_key = ?4
               AND status = 'pending'
               AND auth_generation = ?5",
            params![
                now,
                permit.attempt_id,
                project_id,
                permit.scope_key,
                current_gen,
            ],
        )?;
        if changed != 1 {
            if !recovered.is_empty() {
                tx.commit()?;
            }
            return Err(Error::CasConflict);
        }
        permit.status = "claimed".to_owned();
        permit.updated_at_ms = now;

        let watched = read_thread_conn(&tx, &permit.scope_key)?.is_some_and(|r| r.watched);
        insert_audit_conn(
            &tx,
            &FleetAuditEntry {
                id: 0,
                ts_ms: now,
                project_id: project_id.to_owned(),
                scope_key: permit.scope_key.clone(),
                initiator_kind: permit.initiator_kind.clone(),
                actor_kind: "companion_ember".to_owned(),
                watched,
                action_kind: "claim_dispatch".to_owned(),
                decision: "allowed".to_owned(),
                detail_json: json!({
                    "attemptId": permit.attempt_id,
                    "commandId": permit.command_id,
                    "messageId": permit.message_id,
                    "authGeneration": permit.auth_generation,
                    "claimedByScopeKey": scope_key,
                    "projectWide": project_wide,
                })
                .to_string(),
            },
        )?;

        tx.commit()?;
        Ok(Some(permit))
    }

    pub fn report_fleet_dispatch(
        &mut self,
        project_id: &str,
        scope_key: &str,
        attempt_id: &str,
        status: &str,
        ws_sequence: Option<i64>,
        error_text: Option<&str>,
    ) -> Result<FleetDispatchPermit> {
        let project_id = require_non_empty(project_id)?;
        let _caller_scope_key = require_non_empty(scope_key)?;
        let attempt_id = require_non_empty(attempt_id)?;
        let status = validate_report_dispatch_status(status)?;
        let now = now_epoch_ms();

        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut permit) = tx
            .query_row(
                &format!(
                    "SELECT {DISPATCH_COLS}
                     FROM companion_fleet_dispatches
                     WHERE attempt_id = ?1 AND project_id = ?2"
                ),
                params![attempt_id, project_id],
                decode_dispatch_row,
            )
            .optional()?
        else {
            return Err(Error::NotFound);
        };

        let prev_status = permit.status.clone();
        if matches!(prev_status.as_str(), "sent" | "cancelled") {
            if prev_status == status {
                return Ok(permit);
            }
            return Err(Error::CasConflict);
        }
        if prev_status == "outcome_unknown" {
            match status {
                "sent" => {
                    if !ws_sequence.is_some_and(|seq| seq >= 0) {
                        return Err(Error::Invalid);
                    }
                }
                "outcome_unknown" => {}
                _ => return Err(Error::CasConflict),
            }
        }

        let target_scope_key = permit.scope_key.clone();
        let cleaned_err = error_text
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let next_ws_seq = ws_sequence.or(permit.ws_sequence);
        tx.execute(
            "UPDATE companion_fleet_dispatches
             SET status = ?1,
                 ws_sequence = ?2,
                 error_text = ?3,
                 updated_at_ms = ?4
             WHERE attempt_id = ?5",
            params![status, next_ws_seq, cleaned_err, now, attempt_id],
        )?;
        permit.status = status.to_owned();
        permit.ws_sequence = next_ws_seq;
        permit.error_text.clone_from(&cleaned_err);
        permit.updated_at_ms = now;

        let mut thread_row = read_thread_conn(&tx, &target_scope_key)?.unwrap_or_else(|| {
            FleetThreadRow::new(project_id, &target_scope_key, &permit.thread_id)
        });
        thread_row.project_id = project_id.to_owned();
        thread_row.thread_id.clone_from(&permit.thread_id);

        match status {
            "outcome_unknown" => {
                thread_row.fleet_state = "paused_circuit".to_owned();
                thread_row.hold_reason = Some("outcome_unknown".to_owned());
                thread_row.updated_at_ms = now;
                write_thread_conn(&tx, &thread_row)?;
                let _ = upsert_needs_you_card_conn(
                    &tx,
                    &NeedsYouCardInput {
                        card_id: String::new(),
                        project_id: project_id.to_owned(),
                        scope_key: target_scope_key.clone(),
                        thread_id: permit.thread_id.clone(),
                        priority: 0,
                        card_kind: "circuit_break".to_owned(),
                        dedupe_key: format!("outcome_unknown:{target_scope_key}:{attempt_id}"),
                        line1_state: "OUTCOME_UNKNOWN · 投递状态未明，已锁定新指令派发".to_owned(),
                        line2_blocker: format!(
                            "指令 {} (消息 {}) 未收到确切投递回执，严禁生成新 command_id，请先人工核实。",
                            permit.command_id, permit.message_id
                        ),
                        line3_options: json!([
                            {"id": "confirm_delivered", "label": "已送达（解除锁定）"},
                            {"id": "confirm_not_delivered", "label": "未送达（作废并允许重试）"},
                            {"id": "pause_thread", "label": "保持熔断暂停"}
                        ]),
                        evidence: json!({
                            "attemptId": permit.attempt_id,
                            "commandId": permit.command_id,
                            "messageId": permit.message_id,
                            "wsSequence": permit.ws_sequence,
                            "errorText": permit.error_text,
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
                        scope_key: target_scope_key,
                        initiator_kind: permit.initiator_kind.clone(),
                        actor_kind: "companion_ember".to_owned(),
                        watched: thread_row.watched,
                        action_kind: "report_dispatch:outcome_unknown".to_owned(),
                        decision: "circuit_tripped".to_owned(),
                        detail_json: json!({
                            "attemptId": permit.attempt_id,
                            "commandId": permit.command_id,
                            "messageId": permit.message_id,
                            "wsSequence": permit.ws_sequence,
                        })
                        .to_string(),
                    },
                )?;
            }
            "failed" => {
                let streak =
                    consecutive_failed_dispatches_conn(&tx, project_id, &target_scope_key)?;
                if streak >= FATIGUE_FAILURE_THRESHOLD {
                    thread_row.fleet_state = "paused_circuit".to_owned();
                    thread_row.hold_reason = Some("fatigue_limit".to_owned());
                    thread_row.updated_at_ms = now;
                    write_thread_conn(&tx, &thread_row)?;
                    let _ = upsert_needs_you_card_conn(
                        &tx,
                        &NeedsYouCardInput {
                            card_id: String::new(),
                            project_id: project_id.to_owned(),
                            scope_key: target_scope_key.clone(),
                            thread_id: permit.thread_id.clone(),
                            priority: 0,
                            card_kind: "circuit_break".to_owned(),
                            dedupe_key: format!("fatigue_limit:{target_scope_key}"),
                            line1_state: format!("疲劳熔断 · 连续 {streak} 次派发失败已自动休眠"),
                            line2_blocker: format!(
                                "线程 {} 连续派发失败达上限 ({FATIGUE_FAILURE_THRESHOLD} 次)，请检查运行环境后恢复。",
                                permit.thread_id
                            ),
                            line3_options: json!([
                                {"id": "resume", "label": "已排查，解除熔断"},
                                {"id": "pause_thread", "label": "保持暂停"}
                            ]),
                            evidence: json!({
                                "attemptId": permit.attempt_id,
                                "consecutiveFailures": streak,
                                "errorText": permit.error_text,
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
                            scope_key: target_scope_key,
                            initiator_kind: permit.initiator_kind.clone(),
                            actor_kind: "companion_ember".to_owned(),
                            watched: thread_row.watched,
                            action_kind: "report_dispatch:fatigue_limit".to_owned(),
                            decision: "circuit_tripped".to_owned(),
                            detail_json: json!({
                                "attemptId": permit.attempt_id,
                                "consecutiveFailures": streak,
                                "errorText": permit.error_text,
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
                            scope_key: target_scope_key,
                            initiator_kind: permit.initiator_kind.clone(),
                            actor_kind: "companion_ember".to_owned(),
                            watched: thread_row.watched,
                            action_kind: "report_dispatch:failed".to_owned(),
                            decision: "deferred".to_owned(),
                            detail_json: json!({
                                "attemptId": permit.attempt_id,
                                "consecutiveFailures": streak,
                                "errorText": permit.error_text,
                            })
                            .to_string(),
                        },
                    )?;
                }
            }
            "sent" => {
                if prev_status == "outcome_unknown" {
                    let resolution = json!({
                        "action": "auto_reconciled_sent",
                        "optionId": "confirm_delivered",
                        "wsSequence": permit.ws_sequence,
                        "resolvedAtMs": now,
                    });
                    let resolution_json = serde_json::to_string(&resolution)?;
                    tx.execute(
                        "UPDATE companion_needs_you
                         SET status = 'resolved',
                             resolution_json = ?1,
                             updated_at_ms = ?2
                         WHERE project_id = ?3
                           AND dedupe_key = ?4
                           AND status = 'open'",
                        params![
                            resolution_json,
                            now,
                            project_id,
                            format!("outcome_unknown:{target_scope_key}:{attempt_id}"),
                        ],
                    )?;
                    let still_unknown =
                        active_outcome_unknown_conn(&tx, project_id, &target_scope_key)?.is_some();
                    if !still_unknown {
                        let remaining_open: i64 = tx.query_row(
                            "SELECT COUNT(*) FROM companion_needs_you
                             WHERE project_id = ?1 AND scope_key = ?2 AND status = 'open'",
                            params![project_id, target_scope_key],
                            |r| r.get(0),
                        )?;
                        let remaining_open_circuit: i64 = tx.query_row(
                            "SELECT COUNT(*) FROM companion_needs_you
                             WHERE project_id = ?1
                               AND scope_key = ?2
                               AND status = 'open'
                               AND card_kind = 'circuit_break'",
                            params![project_id, target_scope_key],
                            |r| r.get(0),
                        )?;
                        if remaining_open_circuit == 0
                            && (thread_row.fleet_state == "needs_you"
                                || (thread_row.fleet_state == "paused_circuit"
                                    && thread_row.hold_reason.as_deref()
                                        == Some("outcome_unknown")))
                        {
                            thread_row.hold_reason = None;
                            thread_row.fleet_state = if remaining_open > 0 {
                                "needs_you".to_owned()
                            } else if thread_row.autopilot_mode != "off" {
                                "cruising".to_owned()
                            } else {
                                "quiet".to_owned()
                            };
                            thread_row.updated_at_ms = now;
                            write_thread_conn(&tx, &thread_row)?;
                        }
                    }
                }
                insert_audit_conn(
                    &tx,
                    &FleetAuditEntry {
                        id: 0,
                        ts_ms: now,
                        project_id: project_id.to_owned(),
                        scope_key: target_scope_key,
                        initiator_kind: permit.initiator_kind.clone(),
                        actor_kind: "companion_ember".to_owned(),
                        watched: thread_row.watched,
                        action_kind: "report_dispatch:sent".to_owned(),
                        decision: "allowed".to_owned(),
                        detail_json: json!({
                            "attemptId": permit.attempt_id,
                            "commandId": permit.command_id,
                            "messageId": permit.message_id,
                            "wsSequence": permit.ws_sequence,
                            "reconciledFromOutcomeUnknown": prev_status == "outcome_unknown",
                        })
                        .to_string(),
                    },
                )?;
            }
            _ => {
                insert_audit_conn(
                    &tx,
                    &FleetAuditEntry {
                        id: 0,
                        ts_ms: now,
                        project_id: project_id.to_owned(),
                        scope_key: target_scope_key,
                        initiator_kind: permit.initiator_kind.clone(),
                        actor_kind: "companion_ember".to_owned(),
                        watched: thread_row.watched,
                        action_kind: format!("report_dispatch:{status}"),
                        decision: "allowed".to_owned(),
                        detail_json: json!({
                            "attemptId": permit.attempt_id,
                            "commandId": permit.command_id,
                            "messageId": permit.message_id,
                            "wsSequence": permit.ws_sequence,
                        })
                        .to_string(),
                    },
                )?;
            }
        }

        tx.commit()?;
        Ok(permit)
    }
}

fn recover_card_scope(card: &NeedsYouCard) -> Result<ScopeKey> {
    if let Some(scope_val) = card.evidence.get("scope")
        && let Ok(parsed) = serde_json::from_value::<ScopeKey>(scope_val.clone())
    {
        return Ok(parsed);
    }
    if let Ok([env, proj, wt, tid]) = serde_json::from_str::<[String; 4]>(&card.scope_key)
        && let Ok(parsed) = ScopeKey::new(&env, &proj, &wt, &tid)
    {
        return Ok(parsed);
    }
    ScopeKey::new("local", &card.project_id, "default", &card.thread_id)
}

fn truncate_chars_limit(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn extract_grill_boundary_choice(
    card: &NeedsYouCard,
    option_id: &str,
) -> (String, Option<String>, Option<String>) {
    let matched = card.line3_options.as_array().and_then(|arr| {
        arr.iter()
            .find(|item| item["id"].as_str() == Some(option_id))
    });

    let explicit_rule = matched.and_then(|opt| {
        opt.get("boundaryRule")
            .or_else(|| opt.get("plainText"))
            .or_else(|| opt.get("rule"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    });

    let rule_text = if let Some(explicit) = explicit_rule {
        explicit
    } else if let Some(label_rule) = matched.and_then(|opt| {
        opt.get("label")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(|label| {
                truncate_chars_limit(
                    &format!("{}：{}", card.line2_blocker.trim(), label.trim()),
                    200,
                )
            })
    }) {
        label_rule
    } else {
        format!("{} ({})", card.line2_blocker.trim(), option_id.trim())
    };

    let trigger = matched
        .and_then(|opt| opt.get("triggerText").and_then(Value::as_str))
        .or_else(|| card.evidence.get("triggerText").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let level = matched
        .and_then(|opt| opt.get("level").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    (rule_text, trigger, level)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;
    use crate::stall_detector::{StallReport, StallSeverity};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "t3-phase2-fleet-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("phase2 fleet test dir {}: {e}", dir.display());
        }
        dir
    }

    fn cleanup(dir: &Path) {
        if let Err(e) = std::fs::remove_dir_all(dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("phase2 fleet cleanup {}: {e}", dir.display());
        }
    }

    fn paused_row(project: &str, scope: &str, thread: &str) -> FleetThreadRow {
        let mut row = FleetThreadRow::new(project, scope, thread);
        row.fleet_state = "paused_circuit".to_owned();
        row.hold_reason = Some("stall_limit".to_owned());
        row.idle_stall_count = 2;
        row
    }

    fn stuck_report() -> StallReport {
        StallReport {
            repeat_tool_count: 5,
            repeat_error_count: 3,
            zero_diff_turns: 2,
            spinning_on: "cargo test".to_owned(),
            severity: StallSeverity::Stuck,
            suggested_action: "switch_approach".to_owned(),
        }
    }

    #[test]
    fn migration_008_reopen_and_old_columns_upgrade_are_idempotent() -> Result<()> {
        let dir = temp_dir("migrate");
        let path = dir.join("companion.sqlite");
        let scope = "local:proj-a::wt-1:thread-1";
        {
            let mut store = Store::open(&path, Config::default())?;
            store.upsert_fleet_thread(&paused_row("proj-a", scope, "thread-1"))?;
        }
        // Simulate a pre-008 (007-era) library: drop every stall column.
        {
            let conn = Connection::open(&path)?;
            for col in [
                "repeat_tool_count",
                "repeat_error_count",
                "zero_diff_turns",
                "spinning_on",
                "stall_severity",
                "suggested_action",
                "stall_updated_at_ms",
            ] {
                conn.execute(
                    &format!("ALTER TABLE companion_fleet_threads DROP COLUMN {col}"),
                    [],
                )?;
            }
        }
        {
            let store = Store::open(&path, Config::default())?;
            let row = store.fleet_thread(scope)?.ok_or(Error::Invalid)?;
            assert_eq!(row.fleet_state, "paused_circuit");
            assert_eq!(row.hold_reason.as_deref(), Some("stall_limit"));
            assert_eq!(row.idle_stall_count, 2);
            assert_eq!(row.repeat_tool_count, 0);
            assert_eq!(row.stall_severity, "ok");
            assert_eq!(row.suggested_action, "continue");
            assert_eq!(row.stall_updated_at_ms, 0);
        }
        // Repeat open must not error (008 guard) and must preserve data.
        {
            let mut store = Store::open(&path, Config::default())?;
            assert!(store.write_stall_report(scope, &stuck_report(), 42)?);
            let row = store.fleet_thread(scope)?.ok_or(Error::Invalid)?;
            assert_eq!(row.stall_severity, "stuck");
            assert_eq!(row.suggested_action, "switch_approach");
            assert_eq!(row.spinning_on, "cargo test");
            assert_eq!(row.stall_updated_at_ms, 42);
        }
        cleanup(&dir);
        Ok(())
    }

    #[test]
    fn write_stall_never_clobbers_lifecycle_columns() -> Result<()> {
        let mut store = Store::in_memory(Config::default())?;
        let scope = "local:proj-a::wt-1:thread-1";
        let mut row = paused_row("proj-a", scope, "thread-1");
        row.updated_at_ms = 777;
        store.upsert_fleet_thread(&row)?;
        assert!(store.write_stall_report(scope, &stuck_report(), 999)?);
        let after = store.fleet_thread(scope)?.ok_or(Error::Invalid)?;
        assert_eq!(after.fleet_state, "paused_circuit");
        assert_eq!(after.hold_reason.as_deref(), Some("stall_limit"));
        assert_eq!(after.idle_stall_count, 2);
        assert_eq!(after.updated_at_ms, 777);
        assert_eq!(after.repeat_tool_count, 5);
        assert_eq!(after.repeat_error_count, 3);
        assert_eq!(after.zero_diff_turns, 2);
        assert_eq!(after.stall_updated_at_ms, 999);
        // Missing scope is a no-op, never an insert.
        assert!(!store.write_stall_report("local:proj-a::wt-1:ghost", &stuck_report(), 1)?);
        assert!(store.fleet_thread("local:proj-a::wt-1:ghost")?.is_none());
        Ok(())
    }

    #[test]
    fn autoloop_snapshot_defaults_until_hub_budget_overlays() -> Result<()> {
        // Store-level snapshots carry default budget trio + meta signals;
        // the Service layer overlays the hub-level counters. Budget
        // consume/expiry/persistence semantics live in autoloop_budget.rs.
        let store = Store::in_memory(Config::default())?;
        let snap = store.fleet_snapshot("proj-a")?;
        assert_eq!(snap.autoloop.global_dispatch_used, 0);
        assert_eq!(snap.autoloop.global_dispatch_cap, 20);
        assert_eq!(snap.autoloop.window_start_ms, 0);
        assert_eq!(snap.autoloop.codegraph_cycles, None);
        assert_eq!(snap.autoloop.open_blocker_defects, None);
        Ok(())
    }

    #[test]
    fn autoloop_signals_and_threads_stay_project_scoped() -> Result<()> {
        let mut store = Store::in_memory(Config::default())?;
        let scope_a = "local:proj-a::wt-1:thread-1";
        let scope_b = "local:proj-b::wt-1:thread-2";
        store.upsert_fleet_thread(&FleetThreadRow::new("proj-a", scope_a, "thread-1"))?;
        store.upsert_fleet_thread(&FleetThreadRow::new("proj-b", scope_b, "thread-2"))?;
        assert!(store.write_stall_report(scope_a, &stuck_report(), 10)?);
        store.record_autoloop_signals("proj-a", Some(3), Some(2), 10)?;
        store.record_autoloop_signals("proj-b", Some(9), None, 10)?;

        let snap_a = store.fleet_snapshot("proj-a")?;
        assert_eq!(snap_a.autoloop.codegraph_cycles, Some(3));
        assert_eq!(snap_a.autoloop.open_blocker_defects, Some(2));
        assert_eq!(snap_a.threads.len(), 1);
        assert_eq!(snap_a.threads[0].scope_key, scope_a);
        assert_eq!(snap_a.threads[0].stall_severity, "stuck");

        let snap_b = store.fleet_snapshot("proj-b")?;
        assert_eq!(snap_b.autoloop.codegraph_cycles, Some(9));
        // proj-b defects were recorded as None (cleared), never proj-a's 2.
        assert_eq!(snap_b.autoloop.open_blocker_defects, None);
        assert_eq!(snap_b.threads.len(), 1);
        assert_eq!(snap_b.threads[0].scope_key, scope_b);
        assert_eq!(snap_b.threads[0].stall_severity, "ok");

        // Clearing proj-a signals must not disturb proj-b.
        store.record_autoloop_signals("proj-a", None, None, 11)?;
        let snap_a2 = store.fleet_snapshot("proj-a")?;
        assert_eq!(snap_a2.autoloop.codegraph_cycles, None);
        assert_eq!(snap_a2.autoloop.open_blocker_defects, None);
        let snap_b2 = store.fleet_snapshot("proj-b")?;
        assert_eq!(snap_b2.autoloop.codegraph_cycles, Some(9));

        // CamelCase snapshot contract.
        let value = serde_json::to_value(&snap_b2).unwrap_or(serde_json::Value::Null);
        assert_eq!(value["autoloop"]["globalDispatchCap"], 20);
        assert_eq!(value["autoloop"]["globalDispatchUsed"], 0);
        assert_eq!(value["autoloop"]["windowStartMs"], 0);
        assert_eq!(value["autoloop"]["codegraphCycles"], 9);
        assert!(value["autoloop"]["openBlockerDefects"].is_null());
        assert_eq!(value["threads"][0]["repeatToolCount"], 0);
        assert_eq!(value["threads"][0]["stallSeverity"], "ok");
        assert_eq!(value["threads"][0]["stallUpdatedAtMs"], 0);
        Ok(())
    }

    #[test]
    fn project_worker_delta_never_clobbers_terminal_states() -> Result<()> {
        let mut store = Store::in_memory(Config::default())?;
        for (idx, state) in ["paused_circuit", "held_quota", "done"].iter().enumerate() {
            let scope = format!("local:proj-a::wt:term-{idx}");
            let mut row = FleetThreadRow::new("proj-a", &scope, format!("term-{idx}"));
            row.autopilot_mode = "red_hunter".to_owned();
            row.fleet_state = (*state).to_owned();
            row.hold_reason = Some((*state).to_owned());
            row.last_seq = 5;
            row.idle_stall_count = 3;
            store.upsert_fleet_thread(&row)?;

            let projected = store.project_worker_delta_if_non_terminal(
                "proj-a",
                &scope,
                &format!("term-{idx}"),
                99,
                "new-diff",
                "new-test",
                9_999,
            )?;
            assert!(
                projected.is_none(),
                "terminal state {state} must reject worker lifecycle overwrite"
            );
            let after = store.fleet_thread(&scope)?.ok_or(Error::Invalid)?;
            assert_eq!(after.fleet_state, *state);
            assert_eq!(after.hold_reason.as_deref(), Some(*state));
            assert_eq!(after.last_seq, 5);
            assert_eq!(after.idle_stall_count, 3);
        }

        let ok_scope = "local:proj-a::wt:active-1";
        let mut active = FleetThreadRow::new("proj-a", ok_scope, "active-1");
        active.autopilot_mode = "red_hunter".to_owned();
        active.fleet_state = "cruising".to_owned();
        active.last_diff_hash = "d1".to_owned();
        active.last_test_sig = "t1".to_owned();
        store.upsert_fleet_thread(&active)?;
        let projected = store.project_worker_delta_if_non_terminal(
            "proj-a", ok_scope, "active-1", 12, "d2", "t1", 12_345,
        )?;
        let (next, diff_changed, test_changed) = projected.ok_or(Error::Invalid)?;
        assert!(diff_changed);
        assert!(!test_changed);
        assert_eq!(next.fleet_state, "cruising");
        assert_eq!(next.last_seq, 12);
        Ok(())
    }
}
