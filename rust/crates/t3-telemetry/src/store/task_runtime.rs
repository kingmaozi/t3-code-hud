//! Task time spans human follow-ups and all descendants of the same run.
use super::payload::parse_json_opt;
use super::sqlite::{is_missing_schema_error, table_columns};
use super::types::ProviderTurnRow;
use super::{SubagentSummary, TaskRuntime};
use crate::jsonl_tail::parse_iso8601_ms;
use rusqlite::{Connection, Row};
use serde_json::Value;
use std::cmp::Reverse;
use t3_core::{T3Error, T3Result};

const MESSAGE_LIMIT: usize = 20;
const START_SKEW_MS: i64 = 2_000;

pub(super) fn timestamp(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    raw.parse::<i64>().ok().or_else(|| {
        parse_iso8601_ms(raw)
            .or_else(|| raw.parse::<f64>().ok())
            .filter(|ms| ms.is_finite())
            .map(|ms| ms as i64)
    })
}

pub(super) fn projected_ms(column: Option<&str>, value: Option<&Value>) -> Option<i64> {
    column.and_then(timestamp).or_else(|| match value? {
        Value::String(s) => timestamp(s),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|ms| ms as i64)),
        _ => None,
    })
}

pub(super) struct TurnTiming {
    pub(super) start: i64,
    pub(super) end: Option<i64>,
}

impl TurnTiming {
    pub(super) fn from_row(row: &ProviderTurnRow, payload: Option<&Value>) -> Option<Self> {
        Some(Self {
            start: projected_ms(
                row.started_at.as_deref(),
                payload.and_then(|p| p.get("startedAt")),
            )?,
            end: projected_ms(
                row.completed_at.as_deref(),
                payload.and_then(|p| p.get("completedAt")),
            ),
        })
    }
}

struct HumanMessage {
    created_ms: i64,
    run_id: Option<String>,
}

fn human_message(row: &Row<'_>) -> Option<HumanMessage> {
    let payload = parse_json_opt(row.get::<_, String>(2).ok().as_deref()).unwrap_or_default();
    let creator = payload.get("createdBy").and_then(Value::as_str);
    if creator == Some("agent")
        || !matches!(
            payload.get("delegatedCompletion"),
            None | Some(Value::Null | Value::Bool(false))
        )
        || (creator != Some("user")
            && payload
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.trim_start().starts_with("Delegated task ")))
    {
        return None;
    }
    let created_ms = projected_ms(
        row.get::<_, String>(1).ok().as_deref(),
        payload.get("createdAt"),
    )?;
    let run_id = row
        .get::<_, String>(0)
        .ok()
        .or_else(|| match payload.get("runId")? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty());
    Some(HumanMessage { created_ms, run_id })
}

fn task_start(conn: &Connection, thread: &str) -> T3Result<Option<HumanMessage>> {
    let cols = table_columns(conn, "orchestration_v2_projection_messages")?;
    if !cols.contains("thread_id")
        || !cols.contains("role")
        || !(cols.contains("created_at") || cols.contains("payload_json"))
    {
        return Ok(None);
    }
    let column = |name: &str| {
        if cols.contains(name) {
            format!("CAST({name} AS TEXT)")
        } else {
            "NULL".to_owned()
        }
    };
    // Exclude agent traffic before LIMIT so long chains of completion notices cannot
    // displace the latest human prompt. Malformed JSON can still have valid columns.
    let filter = if cols.contains("payload_json") {
        " AND CASE WHEN json_valid(payload_json) THEN
           COALESCE(json_extract(payload_json,'$.createdBy'),'user') != 'agent'
           AND COALESCE(json_type(payload_json,'$.delegatedCompletion'),'null') IN ('null','false')
         ELSE 1 END"
    } else {
        ""
    };
    let order = if !cols.contains("created_at") {
        ""
    } else if cols.contains("message_id") {
        " ORDER BY created_at DESC, message_id DESC"
    } else {
        " ORDER BY created_at DESC"
    };
    let select = format!(
        "SELECT {}, {}, {} FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND role='user'{filter}",
        column("run_id"),
        column("created_at"),
        column("payload_json")
    );
    let query = || -> rusqlite::Result<Option<HumanMessage>> {
        let mut stmt = conn.prepare_cached(&format!("{select}{order} LIMIT {MESSAGE_LIMIT}"))?;
        let mut rows = stmt.query([thread])?;
        let mut messages = Vec::new();
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            if let Some(msg) = human_message(row) {
                messages.push(msg);
            }
        }
        let Some(latest) = messages.iter().min_by_key(|m| Reverse(m.created_ms)) else {
            return Ok(None);
        };
        let mut start = latest.created_ms;
        if let Some(id) = &latest.run_id {
            for msg in &messages {
                if msg.run_id == latest.run_id {
                    start = start.min(msg.created_ms);
                }
            }
            if count == MESSAGE_LIMIT && cols.contains("run_id") {
                let mut stmt = conn.prepare_cached(&format!("{select} AND run_id=?2"))?;
                let mut rows = stmt.query([thread, id])?;
                while let Some(row) = rows.next()? {
                    if let Some(msg) = human_message(row) {
                        start = start.min(msg.created_ms);
                    }
                }
            }
        }
        Ok(Some(HumanMessage {
            created_ms: start,
            run_id: latest.run_id.clone(),
        }))
    };
    match query() {
        Ok(start) => Ok(start),
        Err(err) if is_missing_schema_error(&err) => Ok(None),
        Err(err) => Err(T3Error::Sqlite(err.to_string())),
    }
}

fn subagent_belongs_to_task(sub: &SubagentSummary, run: Option<&str>, start: Option<i64>) -> bool {
    let sub_run = sub
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(run), Some(id)) = (run, sub_run) {
        return run == id;
    }
    match (start, sub.started_at.as_deref().and_then(timestamp)) {
        (Some(task), Some(child)) => child >= task.saturating_sub(START_SKEW_MS),
        (Some(_), None) => run.is_none(),
        _ => true,
    }
}

fn is_active_subagent_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "running" | "starting" | "pending" | "waiting" | "queued"
    )
}

fn has_active_thread_run(conn: &Connection, thread: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM orchestration_v2_projection_runs \
         WHERE thread_id = ?1 \
           AND lower(trim(COALESCE(status, ''))) IN ('running', 'starting', 'queued', 'preparing', 'waiting', 'pending') \
         LIMIT 1",
        [thread],
        |_| Ok(()),
    )
    .is_ok()
}

pub(super) fn compute_task_runtime(
    conn: &Connection,
    thread: &str,
    main_running: bool,
    subs: &[SubagentSummary],
    turns: &[TurnTiming],
    now_ms: i64,
) -> T3Result<TaskRuntime> {
    let task = task_start(conn, thread)?;
    let run = task.as_ref().and_then(|m| m.run_id.as_deref());
    let started_at_ms = task
        .as_ref()
        .map(|m| m.created_ms)
        .or_else(|| turns.iter().map(|t| t.start).max());
    let scoped = subs
        .iter()
        .filter(|s| subagent_belongs_to_task(s, run, started_at_ms));
    let active_subagent_count = scoped
        .clone()
        .filter(|s| {
            s.status
                .as_deref()
                .is_some_and(is_active_subagent_status)
                && s.completed_at
                    .as_deref()
                    .is_none_or(|end| end.trim().is_empty())
        })
        .count() as u64;
    let active_run = has_active_thread_run(conn, thread);
    let is_running = main_running || active_subagent_count > 0 || active_run;
    let completed_at_ms = started_at_ms.filter(|_| !is_running).and_then(|start| {
        let threshold = start.saturating_sub(START_SKEW_MS);
        let main_ends = turns
            .iter()
            .filter(|t| t.start >= threshold)
            .filter_map(|t| t.end);
        let sub_ends = scoped.filter_map(|s| {
            // A matching run ID can establish ownership even without a start timestamp.
            let eligible = s
                .started_at
                .as_deref()
                .and_then(timestamp)
                .map_or(run.is_some(), |ms| ms >= threshold);
            s.completed_at
                .as_deref()
                .filter(|_| eligible)
                .and_then(timestamp)
        });
        main_ends.chain(sub_ends).filter(|end| *end >= start).max()
    });
    let end = if is_running {
        Some(now_ms)
    } else {
        completed_at_ms
    };
    let elapsed_ms = started_at_ms
        .zip(end)
        .map(|(start, end)| start.abs_diff(end.max(start)));
    Ok(TaskRuntime {
        is_running,
        main_running,
        active_subagent_count,
        started_at_ms,
        completed_at_ms,
        elapsed_ms,
    })
}
