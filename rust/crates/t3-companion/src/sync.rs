//! The event stream is the clock. Read clock, projections and lifecycle in one
//! read-only snapshot; commit the local mirror and cursor in one immediate write.
use crate::*;
use TurnLifecycleState as State;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashSet,
    path::Path,
    time::{Duration, Instant},
};
use t3_memory::time::{format_epoch_ms_iso, parse_iso_to_epoch_ms};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub sequence: i64,
    pub changed: usize,
    pub blocked: usize,
    pub state: State,
    #[serde(skip)]
    observed_at: Instant,
}
#[derive(Default)]
pub struct Lifecycle {
    candidate: Option<(ScopeKey, i64, Instant)>,
}
impl Lifecycle {
    /// A fresh source observation is required after the verification interval.
    pub fn observe(&mut self, scope: &ScopeKey, report: &SyncReport, ledger_through: i64) -> State {
        let now = report.observed_at;
        if report.blocked > 0 {
            self.candidate = None;
            return State::Interrupted;
        }
        if report.state != State::CandidateDone || ledger_through < report.sequence {
            self.candidate = None;
            return if report.state == State::CandidateDone {
                State::Running
            } else {
                report.state
            };
        }
        match &self.candidate {
            Some((key, seq, first)) if key == scope && *seq == report.sequence => {
                if now.saturating_duration_since(*first) >= Duration::from_millis(500) {
                    State::Idle
                } else {
                    State::Verifying
                }
            }
            _ => {
                self.candidate = Some((scope.clone(), report.sequence, now));
                State::CandidateDone
            }
        }
    }
}
#[derive(Default)]
struct Cursor {
    sequence: i64,
    pending: Vec<String>,
    blocked: usize,
}
fn cursor(db: &Connection, key: &str) -> Result<Cursor> {
    let row: Option<(i64, String, i64)> = db
        .query_row(
            "SELECT sequence,pending_finalize,blocked_count FROM sync_cursors WHERE scope_key=?",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match row {
        Some((sequence, json, blocked)) => Ok(Cursor {
            blocked: usize::try_from(blocked).map_err(|_| Error::Invalid)?,
            sequence,
            pending: serde_json::from_str(&json)?,
        }),
        None => Ok(Cursor::default()),
    }
}
fn timestamp(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return (1..=253402300799999).contains(&n).then_some(n);
    }
    let s = v.as_str()?;
    if !s.is_ascii() || s.len() < 19 {
        return None;
    }
    let date = s.get(..10)?;
    let day = parse_iso_to_epoch_ms(date)?;
    if !format_epoch_ms_iso(day).starts_with(date) {
        return None;
    }
    parse_iso_to_epoch_ms(s).filter(|n| *n > 0)
}
fn parse(row: &Value, human_candidate: bool) -> Result<Incoming> {
    let id = row["messageId"]
        .as_str()
        .or_else(|| row["id"].as_str())
        .ok_or(Error::Invalid)?;
    let mut input = Incoming::human(id, 0, row["text"].as_str().unwrap_or_default());
    input.version = row["version"].as_i64().unwrap_or(1);
    input.deleted = row["deleted"] == true || row["revoked"] == true || !row["deletedAt"].is_null();
    if input.deleted {
        return Ok(input);
    }
    input.role = row["role"].as_str().ok_or(Error::Invalid)?.into();
    let created = timestamp(&row["createdAt"]);
    input.created_at_ms = created.unwrap_or_default();
    if created.is_none() {
        input.deleted = true;
        return Ok(input);
    }
    let delegated = !row["delegatedCompletion"].is_null() && row["delegatedCompletion"] != false;
    input.actor = match input.role.as_str() {
        "user"
            if row["companionAuto"] == true
                || row["createdBy"] == "companion"
                || row["source"] == "companion_auto"
                || row["actor"] == "companion_auto" =>
        {
            Actor::CompanionAuto
        }
        "user"
            if human_candidate
                && (row["createdBy"].is_null() || row["createdBy"] == "user")
                && !delegated
                && row["notification"]["source"]["kind"] != "monitor"
                && !input.text.trim_start().starts_with("Delegated task ") =>
        {
            Actor::Human
        }
        "assistant" if !delegated => Actor::MainAssistant,
        "user" | "assistant" => Actor::SubagentCallback,
        _ => Actor::System,
    };
    input.streaming = row["streaming"] == true || row["streaming"] == 1;
    if let Some(files) = row["attachments"].as_array() {
        for file in files {
            let name = file["name"]
                .as_str()
                .or_else(|| file["fileName"].as_str())
                .unwrap_or("attachment");
            let mime = file["mimeType"].as_str().unwrap_or("");
            input.attachments.push((name.into(), mime.into()));
        }
    }
    Ok(input)
}
pub(crate) fn local_state(db: &Connection, thread: &str) -> Result<State> {
    let (waiting,running):(bool,bool)=db.query_row("SELECT
        EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1 AND status='pending') OR
        EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND status='waiting') OR
        EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status='waiting'),
        EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status IN ('running','starting','queued','preparing','pending')) OR
        EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND status IN ('running','starting','pending','waiting','queued','in_progress'))",[thread],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let latest = latest_run_order(db)?;
    let interrupted = if let Some(order) = latest {
        db.query_row(&format!("SELECT status IN ('interrupted','cancelled','canceled','failed') FROM orchestration_v2_projection_runs WHERE thread_id=? ORDER BY {order} LIMIT 1"),[thread],|r|r.get::<_,bool>(0)).optional()?.unwrap_or(false)
    } else {
        false
    };
    Ok(if waiting {
        State::WaitingUser
    } else if running {
        State::Running
    } else if interrupted {
        State::Interrupted
    } else {
        State::CandidateDone
    })
}
pub(crate) fn latest_run_order(db: &Connection) -> Result<Option<&'static str>> {
    let cols = columns(db, "orchestration_v2_projection_runs")?;
    if cols.contains("requested_at") && cols.contains("ordinal") {
        return Ok(Some("requested_at DESC, ordinal DESC"));
    }
    Ok([
        ("updated_at", "updated_at DESC"),
        ("started_at", "started_at DESC"),
        ("requested_at", "requested_at DESC"),
        ("ordinal", "ordinal DESC"),
        ("created_at", "created_at DESC"),
    ]
    .into_iter()
    .find_map(|(name, order)| cols.contains(name).then_some(order)))
}
pub(crate) fn message_event_filter(columns: &HashSet<String>) -> &'static str {
    if columns.contains("event_type") {
        "AND (event_type IS NULL OR event_type NOT IN ('thread.visit-recorded','provider-session.updated'))"
    } else {
        ""
    }
}

pub(crate) fn columns(db: &Connection, table: &str) -> Result<HashSet<String>> {
    Ok(db
        .prepare("SELECT name FROM pragma_table_info(?)")?
        .query_map([table], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
const MAX_OMITTED_LIVE_IDS: usize = 65_536;

struct Batch {
    sequence: i64,
    state: State,
    rows: Vec<(Incoming, bool)>,
    full: bool,
    windowed: bool,
    omitted_streaming: bool,
    omitted_live_ids: Option<Vec<String>>,
}
fn local_batch(db: &Connection, thread: &str, old: &Cursor, force_full: bool) -> Result<Batch> {
    // Digest IDs cannot be looked up in the source projection.
    let mut ids: HashSet<String> = old
        .pending
        .iter()
        .filter(|id| !id.starts_with(store::MAPPED_ID_PREFIX))
        .cloned()
        .collect();
    let event_cols = columns(db, "orchestration_events")?;
    let payload = if event_cols.contains("payload_json") {
        "CASE WHEN json_valid(payload_json) THEN coalesce(json_extract(payload_json,'$.messageId'),json_extract(payload_json,'$.message.id')) END"
    } else {
        "NULL"
    };
    let event_filter = message_event_filter(&event_cols);
    let sql = format!(
        "SELECT sequence,{payload} FROM orchestration_events \
         WHERE aggregate_kind='thread' AND stream_id=? AND sequence>? {event_filter} \
         ORDER BY sequence"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut batch = Batch {
        sequence: old.sequence,
        state: local_state(db, thread)?,
        rows: vec![],
        full: force_full || ids.len() != old.pending.len(),
        windowed: false,
        omitted_streaming: false,
        omitted_live_ids: None,
    };
    for result in stmt.query_map(params![thread, old.sequence], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
    })? {
        let (seq, id) = result?;
        batch.sequence = seq;
        if let Some(id) = id {
            ids.insert(id);
        } else {
            batch.full = true;
        }
    }
    if !batch.full && batch.sequence == old.sequence && ids.is_empty() {
        return Ok(batch);
    }
    // Unattributed events (including rollbacks) must reconcile this thread only.
    batch.full |= old.sequence == 0;
    let cols = columns(db, "orchestration_v2_projection_messages")?;
    let runs = columns(db, "orchestration_v2_projection_runs")?;
    let visible = if cols.contains("run_id") && runs.contains("run_id") && runs.contains("status") {
        "AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runs r WHERE r.run_id=m.run_id AND r.status IN ('rolled_back','queued','cancelled','canceled'))"
    } else {
        ""
    };
    let col = |s: &str| {
        if cols.contains(s) {
            s.to_owned()
        } else {
            "NULL".into()
        }
    };
    let sql = format!(
        "SELECT message_id,role,payload_json,{}, {}, {},
        CASE WHEN json_valid(payload_json) THEN role='user'
        AND COALESCE(json_extract(payload_json,'$.createdBy'),'user') != 'agent'
        AND COALESCE(json_type(payload_json,'$.delegatedCompletion'),'null') IN ('null','false')
        ELSE 0 END
        FROM orchestration_v2_projection_messages m WHERE thread_id=?1 {visible}
        AND (?2 OR message_id IN (SELECT value FROM json_each(?3))) ORDER BY {},message_id",
        col("created_at"),
        col("streaming"),
        col("version"),
        col("created_at")
    );
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params![thread, batch.full, serde_json::to_string(&ids)?])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        ids.remove(&id);
        let mut value =
            serde_json::from_str::<Value>(&row.get::<_, String>(2)?).unwrap_or(Value::Null);
        if !value.is_object() {
            let mut bad = Incoming::human(&id, 0, "");
            bad.deleted = true;
            batch.rows.push((bad, false));
            continue;
        }
        value["messageId"] = id.into();
        value["role"] = row.get::<_, String>(1)?.into();
        if value["createdAt"].is_null() {
            value["createdAt"] = match row.get_ref(3)? {
                rusqlite::types::ValueRef::Integer(n) => n.into(),
                rusqlite::types::ValueRef::Text(b) => String::from_utf8_lossy(b).to_string().into(),
                _ => Value::Null,
            };
        }
        if let Some(streaming) = row.get::<_, Option<bool>>(4)? {
            value["streaming"] = streaming.into();
        }
        if let Some(version) = row.get::<_, Option<i64>>(5)? {
            value["version"] = version.into();
        }
        batch.rows.push((parse(&value, row.get(6)?)?, false));
    }
    for id in ids {
        let mut gone = Incoming::human(&id, 0, "");
        gone.deleted = true;
        batch.rows.push((gone, false));
    }
    Ok(batch)
}
fn l2_attempt_eligible(pending: &store::v3::L2PendingAttempt) -> bool {
    matches!(
        pending.state.as_str(),
        "claimed" | "sent_unknown" | "confirmed"
    ) && pending
        .claim_auth_generation
        .is_none_or(|auth_gen| auth_gen == pending.current_auth_generation)
}
fn l2_row_matches_pending(
    row: &Incoming,
    existing: Option<&Message>,
    batch_seq: i64,
    pending: &store::v3::L2PendingAttempt,
) -> bool {
    if row.role != "user" || !matches!(row.actor, Actor::Human | Actor::CompanionAuto) {
        return false;
    }
    if batch_seq <= pending.source_sequence
        && !existing.is_some_and(|m| m.seq > pending.source_sequence)
    {
        return false;
    }
    if row.actor != Actor::CompanionAuto && !existing.is_none_or(|m| m.streaming) {
        return false;
    }
    let raw_digest = t3_core::sha256_hex(row.text.as_bytes());
    let trimmed_digest = t3_core::sha256_hex(row.text.trim().as_bytes());
    pending.draft_digest.eq_ignore_ascii_case(&raw_digest)
        || pending.draft_digest.eq_ignore_ascii_case(&trimmed_digest)
}
impl Store {
    pub fn sync_local(&mut self, scope: &ScopeKey, path: &Path) -> Result<SyncReport> {
        if scope.environment_id != "local" {
            return Err(Error::Invalid);
        }
        let key = scope.canonical()?;
        let old = cursor(&self.db, &key)?;
        let force_full = old.blocked > 0
            && !self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM active_blocked_messages WHERE scope_key=?)",
                [&key],
                |r| r.get::<_, bool>(0),
            )?;
        let mut source =
            t3_telemetry::store::open_readonly_sqlite(path)?.ok_or(Error::Unavailable)?;
        let snapshot = source.transaction()?;
        let batch = local_batch(&snapshot, &scope.thread_id, &old, force_full)?;
        snapshot.commit()?;
        self.apply_batch(scope, old, batch)
    }
    /// Remote deltas are scoped by the host. Absence only means deletion for full snapshots.
    pub fn ingest_remote_projection(
        &mut self,
        scope: &ScopeKey,
        json: &Value,
    ) -> Result<SyncReport> {
        if scope.environment_id == "local" || json["threadId"] != scope.thread_id {
            return Err(Error::Invalid);
        }
        for (field, expected) in [
            ("environmentId", &scope.environment_id),
            ("projectId", &scope.project_id),
            ("worktreeId", &scope.worktree_id),
        ] {
            if let Some(actual) = json.get(field)
                && actual != expected.as_str()
            {
                return Err(Error::Invalid);
            }
        }
        let old = cursor(&self.db, &scope.canonical()?)?;
        let sequence = json["sequence"].as_i64().ok_or(Error::Invalid)?;
        if sequence < old.sequence {
            return Err(Error::CasConflict);
        }
        let rows = json["messages"]
            .as_array()
            .ok_or(Error::Invalid)?
            .iter()
            .map(|v| Ok((parse(v, true)?, v["clipped"] == true)))
            .collect::<Result<Vec<_>>>()?;
        let state = if json["waitingUser"] == true {
            State::WaitingUser
        } else if json["interrupted"] == true {
            State::Interrupted
        } else if json["running"] == true || json["activeSubagent"] == true {
            State::Running
        } else {
            State::CandidateDone
        };
        let full = json["full"] == true;
        let windowed = !full && json["windowed"] == true;
        let omitted_streaming = json["omittedStreaming"] == true;
        let omitted_live_ids = match json.get("omittedMessageIds") {
            None => None,
            Some(value) => {
                let arr = value.as_array().ok_or(Error::Invalid)?;
                if arr.len() > MAX_OMITTED_LIVE_IDS {
                    return Err(Error::Invalid);
                }
                let mut ids = Vec::with_capacity(arr.len());
                for item in arr {
                    let raw_id = item.as_str().ok_or(Error::Invalid)?;
                    if raw_id.trim().is_empty() {
                        return Err(Error::Invalid);
                    }
                    ids.push(raw_id.to_owned());
                }
                if windowed && json["omittedMessageIdsComplete"] == true {
                    Some(ids)
                } else {
                    None
                }
            }
        };
        self.apply_batch(
            scope,
            old,
            Batch {
                sequence,
                state,
                rows,
                full,
                windowed,
                omitted_streaming,
                omitted_live_ids,
            },
        )
    }
    fn apply_batch(
        &mut self,
        scope: &ScopeKey,
        old: Cursor,
        mut batch: Batch,
    ) -> Result<SyncReport> {
        let key = scope.canonical()?;
        let mut report = SyncReport {
            sequence: batch.sequence,
            state: batch.state,
            blocked: 0,
            changed: 0,
            observed_at: Instant::now(),
        };
        let needs_legacy_backfill = old.blocked > 0
            && !self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM active_blocked_messages WHERE scope_key=?)",
                [&key],
                |r| r.get::<_, bool>(0),
            )?;
        if batch.sequence == old.sequence && old.pending.is_empty() && !needs_legacy_backfill {
            report.blocked = old.blocked;
            return Ok(report);
        }
        self.session(scope)?;
        let vault = self.sessions.get_mut(&key).ok_or(Error::Invalid)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = cursor(&tx, &key)?;
        if current.sequence != old.sequence || current.pending != old.pending {
            return Err(Error::CasConflict);
        }
        let active_before: i64 = tx.query_row(
            "SELECT count(*) FROM active_blocked_messages WHERE scope_key=?",
            [&key],
            |r| r.get(0),
        )?;
        let mut had_legacy_untracked_blocked = false;
        if old.blocked > 0 && active_before == 0 {
            let seeded = tx.execute(
                "INSERT OR IGNORE INTO active_blocked_messages(scope_key,message_id) \
                 SELECT DISTINCT b.scope_key,b.message_id FROM blocked_messages b \
                 WHERE b.scope_key=? \
                   AND NOT EXISTS(SELECT 1 FROM companion_messages m \
                     WHERE m.scope_key=b.scope_key AND m.message_id=b.message_id AND m.deleted=0)",
                [&key],
            )?;
            let has_blocked_history: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM blocked_messages WHERE scope_key=?)",
                [&key],
                |r| r.get(0),
            )?;
            had_legacy_untracked_blocked = seeded == 0 && !has_blocked_history;
        }
        let mut pending_l2 = store::v3::read_l2_pending_attempt(&tx, scope)?;
        let mapped = batch
            .rows
            .iter()
            .map(|(r, _)| store::normalize_message_id(&key, vault, &r.message_id))
            .collect::<Result<Vec<_>>>()?;
        let omitted_mapped = batch
            .omitted_live_ids
            .as_ref()
            .map(|ids| {
                ids.iter()
                    .map(|raw_id| store::normalize_message_id(&key, vault, raw_id))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?;
        let has_complete_live_ids = batch.full || omitted_mapped.is_some();
        if has_complete_live_ids {
            let mut live_ids: HashSet<&str> = batch
                .rows
                .iter()
                .zip(&mapped)
                .filter(|((row, _), _)| !row.deleted)
                .map(|(_, id)| id.as_str())
                .collect();
            if !batch.full
                && let Some(omitted) = omitted_mapped.as_ref()
            {
                live_ids.extend(omitted.iter().map(String::as_str));
            }
            let ids = tx
                .prepare(
                    "SELECT message_id FROM companion_messages WHERE scope_key=? AND deleted=0",
                )?
                .query_map([&key], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in ids {
                if !live_ids.contains(id.as_str()) {
                    store::remove(&tx, &key, &id)?;
                    report.changed += 1;
                }
            }
            let blocked_ids = tx
                .prepare("SELECT message_id FROM active_blocked_messages WHERE scope_key=?")?
                .query_map([&key], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in blocked_ids {
                if !live_ids.contains(id.as_str()) {
                    tx.execute(
                        "DELETE FROM active_blocked_messages WHERE scope_key=? AND message_id=?",
                        params![&key, &id],
                    )?;
                    report.changed += 1;
                }
            }
        }
        let selected_bind_id = if let Some(pending) = pending_l2.as_ref()
            && l2_attempt_eligible(pending)
            && pending.matched_message_id.is_none()
        {
            let mut best: Option<((bool, i64, usize), String)> = None;
            for (idx, ((row, _), id)) in batch.rows.iter().zip(&mapped).enumerate() {
                if row.deleted
                    || row.role != "user"
                    || !matches!(row.actor, Actor::Human | Actor::CompanionAuto)
                {
                    continue;
                }
                let existing = store::v3::existing_message(&tx, &key, id)?;
                if existing
                    .as_ref()
                    .is_some_and(|m| m.actor == Actor::CompanionAuto)
                {
                    continue;
                }
                if l2_row_matches_pending(row, existing.as_ref(), batch.sequence, pending) {
                    let rank = (row.actor != Actor::CompanionAuto, row.created_at_ms, idx);
                    if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                        best = Some((rank, id.clone()));
                    }
                }
            }
            best.map(|(_, id)| id)
        } else {
            None
        };
        for ((row, clipped), id) in batch.rows.iter_mut().zip(&mapped) {
            // The cursor orders projection removals, including those with no
            // message version. Preserve the last known version on the tombstone.
            if row.deleted {
                if tx.query_row("SELECT EXISTS(SELECT 1 FROM companion_messages WHERE scope_key=? AND message_id=? AND deleted=0)",params![key,id],|r|r.get::<_,bool>(0))?{
                    store::remove(&tx,&key,id)?;
                    report.changed+=1;
                }
                if tx.execute(
                    "DELETE FROM active_blocked_messages WHERE scope_key=? AND message_id=?",
                    params![&key, id],
                )? > 0
                {
                    report.changed += 1;
                }
                continue;
            }
            let existing = store::v3::existing_message(&tx, &key, id)?;
            let mut bind_attempt_id: Option<String> = None;
            if existing
                .as_ref()
                .is_some_and(|m| m.actor == Actor::CompanionAuto)
            {
                row.actor = Actor::CompanionAuto;
            } else if let Some(pending) = pending_l2.as_ref()
                && l2_attempt_eligible(pending)
                && pending.matched_message_id.as_deref().map_or(
                    selected_bind_id.as_deref() == Some(id.as_str()),
                    |matched| matched == id.as_str(),
                )
                && l2_row_matches_pending(row, existing.as_ref(), batch.sequence, pending)
            {
                row.actor = Actor::CompanionAuto;
                if pending.matched_message_id.is_none() {
                    bind_attempt_id = Some(pending.attempt_id.clone());
                }
            }
            match Store::apply_message(&tx, vault, &key, id, row, *clipped) {
                Ok(changed) => {
                    report.changed += usize::from(changed);
                    if let Some(attempt_id) = bind_attempt_id {
                        store::v3::bind_l2_matched_message(&tx, scope, &attempt_id, id)?;
                        if let Some(pending) = pending_l2.as_mut() {
                            pending.matched_message_id = Some(id.clone());
                        }
                    }
                }
                Err(Error::Blocked) => {}
                Err(e) => return Err(e),
            }
        }
        if batch.windowed && !batch.omitted_streaming {
            let live_streaming_ids: HashSet<&str> = batch
                .rows
                .iter()
                .zip(&mapped)
                .filter(|((row, _), _)| !row.deleted && row.streaming)
                .map(|(_, id)| id.as_str())
                .collect();
            let stale_streaming_ids = tx
                .prepare(
                    "SELECT message_id FROM companion_messages \
                     WHERE scope_key=? AND deleted=0 AND streaming_state=1",
                )?
                .query_map([&key], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in stale_streaming_ids {
                if !live_streaming_ids.contains(id.as_str()) {
                    tx.execute(
                        "UPDATE companion_messages SET streaming_state=0 \
                         WHERE scope_key=? AND message_id=? AND deleted=0 AND streaming_state=1",
                        params![&key, &id],
                    )?;
                    report.changed += 1;
                }
            }
        }
        let pending=tx.prepare("SELECT message_id FROM companion_messages WHERE scope_key=? AND streaming_state=1 AND deleted=0 ORDER BY seq")?.query_map([&key],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        if !pending.is_empty() && report.state == State::CandidateDone {
            report.state = State::Running;
        }
        let active_blocked: i64 = tx.query_row(
            "SELECT count(*) FROM active_blocked_messages WHERE scope_key=?",
            [&key],
            |r| r.get(0),
        )?;
        report.blocked = usize::try_from(active_blocked).map_err(|_| Error::Invalid)?;
        if had_legacy_untracked_blocked && !has_complete_live_ids {
            report.blocked = report.blocked.max(old.blocked);
        }
        tx.execute(
            "INSERT INTO sync_cursors VALUES(?,?,?,?) ON CONFLICT(scope_key) DO UPDATE SET
             sequence=excluded.sequence,pending_finalize=excluded.pending_finalize,blocked_count=excluded.blocked_count",
            params![key,batch.sequence,serde_json::to_string(&pending)?,report.blocked as i64])?;
        tx.commit()?;
        Ok(report)
    }
}
