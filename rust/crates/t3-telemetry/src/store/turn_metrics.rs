//! Attribute projected items and native samples to one provider turn at a time.
use super::payload::{turn_cache_rate, val_nonneg_u64};
use super::sqlite::table_columns;
use super::task_runtime::projected_ms;
use super::types::ProviderTurnRow;
use crate::jsonl_tail::UsageSummary;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::{T3Error, T3Result};

#[derive(Default)]
pub(super) struct TurnMetrics {
    pub active_ids: Vec<String>,
    pub latest_completion: Option<i64>,
    pub prev_rate: Option<f64>,
    pub prev_speed: Option<f64>,
    pub estimate: Option<f64>,
}

fn identities(p: &Value, columns: &[Option<&str>]) -> Vec<String> {
    let mut ids = Vec::new();
    for id in columns
        .iter()
        .copied()
        .chain(
            [
                "/turnId",
                "/providerTurnId",
                "/turn_id",
                "/providerTurn/id",
                "/turn/id",
                "/nativeTurnRef/nativeId",
            ]
            .map(|key| p.pointer(key).and_then(Value::as_str)),
        )
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !ids.iter().any(|s| s == id) {
            ids.push(id.to_owned());
        }
    }
    ids
}

pub(super) struct Turn {
    pub ids: Vec<String>,
    pub driver: Option<String>,
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub completed: bool,
    waits: Vec<(i64, i64)>,
    samples: Vec<(i64, i64, f64)>,
    updated: Option<i64>,
}

impl Turn {
    pub fn new(row: &ProviderTurnRow, p: &Value, driver: Option<String>) -> Self {
        let ids = identities(
            p,
            &[
                row.provider_turn_id.as_deref(),
                row.turn_id.as_deref(),
                row.id.as_deref(),
                p["id"].as_str(),
            ],
        );
        let start = projected_ms(row.started_at.as_deref(), p.get("startedAt"));
        let end = projected_ms(row.completed_at.as_deref(), p.get("completedAt"));
        let status = row
            .status
            .as_deref()
            .or_else(|| p["status"].as_str())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let completed = status == "completed"
            || (end.is_some()
                && end >= start
                && !matches!(
                    status.as_str(),
                    "running"
                        | "starting"
                        | "pending"
                        | "in_progress"
                        | "waiting"
                        | "interrupted"
                        | "failed"
                        | "error"
                        | "cancelled"
                        | "canceled"
                ));
        Self {
            ids,
            driver,
            start,
            end,
            completed,
            waits: Vec::new(),
            samples: Vec::new(),
            updated: None,
        }
    }

    fn net_seconds(&self, start: i64, end: i64) -> f64 {
        let mut cursor = start;
        let mut wait = 0_i64;
        for &(s, e) in &self.waits {
            if s >= end {
                break;
            }
            let overlap = e.min(end).saturating_sub(cursor.max(s)).max(0);
            wait = wait.saturating_add(overlap);
            cursor = cursor.max(e);
        }
        end.saturating_sub(start).saturating_sub(wait).max(0) as f64 / 1000.0
    }

    pub fn durations(&self) -> Option<(f64, f64)> {
        let (s, e) = (self.start?, self.end?);
        (e > s).then(|| (e.saturating_sub(s) as f64 / 1000.0, self.net_seconds(s, e)))
    }

    pub fn decode(&self, p: &Value) -> Option<f64> {
        let usage = &p["turnTokenUsage"];
        let out = val_nonneg_u64(usage.get("outputTokens")) as f64;
        let (_, sec) = self.durations()?;
        (self.completed
            && usage["usageStatus"] != "unavailable"
            && out >= 15.0
            && sec > 0.05
            && out / sec <= 1500.0)
            .then(|| out / sec)
    }

    pub fn estimate(&self, p: &Value) -> Option<f64> {
        let start = self.start?;
        let (mut tokens, mut seconds) = (0.0, 0.0);
        for &(s, e, out) in &self.samples {
            let sec = self.net_seconds(s, e);
            if sec > 0.05 && out > 0.0 && out / sec <= 1500.0 {
                tokens += out;
                seconds += sec;
            }
        }
        if seconds == 0.0 {
            tokens = p["turnTokenUsage"]["outputTokens"].as_f64()?;
            seconds = self.net_seconds(start, self.updated.unwrap_or_else(now_ms));
        }
        let rate = tokens / seconds;
        (seconds > 0.05 && rate > 0.0 && rate <= 1500.0).then(|| (rate * 10.0).round() / 10.0)
    }

    pub fn contains(&self, ms: Option<f64>, grace: f64) -> bool {
        ms.is_some_and(|t| {
            self.start.is_some_and(|s| t >= s as f64 - 50.0)
                && self.end.is_none_or(|e| t <= e as f64 + grace)
        })
    }

    pub fn cache_rate(&self, p: &Value, native: Option<&UsageSummary>) -> Option<f64> {
        let driver = self.driver.as_deref();
        let rate = turn_cache_rate(p, driver)?;
        let Some(summary) = native.filter(|_| driver == Some("antigravity")) else {
            return Some(rate);
        };
        let (prompt, cached) = summary
            .usage_steps
            .iter()
            .filter(|step| self.contains(step.event_ms, 2000.0))
            .fold((0_u64, 0_u64), |(prompt, cached), step| {
                (
                    prompt.saturating_add(step.prompt),
                    cached.saturating_add(step.cached),
                )
            });
        let usage = &p["turnTokenUsage"];
        let inp = usage["inputTokens"].as_f64()?;
        let tol = 100.0_f64.max(prompt as f64 * 0.02);
        if prompt > 0
            && (inp - prompt as f64).abs() <= tol
            && (inp - prompt.saturating_add(cached) as f64).abs() > tol
        {
            return Some((val_nonneg_u64(usage.get("cachedInputTokens")) as f64).min(inp) / inp);
        }
        Some(rate)
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn item_tokens(p: &Value) -> f64 {
    if let Some(n) = [
        "/outputTokens",
        "/output_tokens",
        "/output",
        "/usage/outputTokens",
        "/usage/output_tokens",
        "/tokenCount",
        "/estimatedTokens",
    ]
    .iter()
    .find_map(|key| p.pointer(key)?.as_f64().filter(|v| *v > 0.0))
    {
        return n;
    }
    let weight = |s: &str| {
        s.encode_utf16()
            .map(|c| if c > 0x2e80 { 0.72 } else { 0.27 })
            .sum::<f64>()
    };
    let mut count = 0.0;
    for v in [&p["text"], &p["delta"], &p["content"]] {
        if let Some(s) = v.as_str() {
            count += weight(s);
        }
        if let Some(parts) = v.as_array() {
            count += parts
                .iter()
                .filter_map(|part| part.as_str().or_else(|| part["text"].as_str()))
                .map(weight)
                .sum::<f64>();
        }
    }
    if count > 0.0 {
        count
    } else {
        p["charCount"].as_f64().unwrap_or_default() * 0.28
    }
}

// Index identities once. Never subtract another turn's tool, even if wall times overlap.
pub(super) fn attach_items(
    conn: &Connection,
    thread: &str,
    turns: &mut [Turn],
    running: bool,
) -> T3Result<()> {
    if turns.is_empty() {
        return Ok(());
    }
    let cols = table_columns(conn, "orchestration_v2_projection_turn_items")?;
    if !cols.contains("thread_id") || !cols.contains("payload_json") {
        return Ok(());
    }
    let mut index: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, turn) in turns.iter().enumerate() {
        for id in &turn.ids {
            index.entry(id.clone()).or_default().push(i);
        }
    }
    if index.is_empty() {
        return Ok(());
    }
    let columns = [
        "turn_id",
        "provider_turn_id",
        "driver",
        "provider",
        "updated_at",
        "type",
    ]
    .map(|name| {
        if cols.contains(name) {
            format!("CAST({name} AS TEXT)")
        } else {
            "NULL".to_owned()
        }
    })
    .join(", ");
    let sql = format!(
        "SELECT payload_json, {columns} FROM orchestration_v2_projection_turn_items WHERE thread_id=?1"
    );
    let err = |e: rusqlite::Error| T3Error::Sqlite(e.to_string());
    let mut stmt = conn.prepare_cached(&sql).map_err(err)?;
    let mut rows = stmt.query([thread]).map_err(err)?;
    let latest = turns.len() - 1;
    let now = now_ms();
    while let Some(row) = rows.next().map_err(err)? {
        let string = |i: usize| row.get_ref(i).ok()?.as_str().ok();
        let Some(p) = super::payload::parse_json_opt(string(0)) else {
            continue;
        };
        let ids = identities(&p, &[string(1), string(2)]);
        let drivers = [string(3), string(4)]
            .into_iter()
            .chain(
                [
                    "/driver",
                    "/provider",
                    "/nativeTurnRef/driver",
                    "/nativeItemRef/driver",
                    "/payload/driver",
                    "/payload/provider",
                    "/payload/nativeTurnRef/driver",
                    "/payload/nativeItemRef/driver",
                ]
                .map(|key| p.pointer(key).and_then(Value::as_str)),
            )
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut drivers = drivers;
        let driver = drivers.next();
        if drivers.any(|d| Some(d) != driver) {
            continue;
        }
        let mut candidates = ids
            .iter()
            .filter_map(|id| index.get(id))
            .flatten()
            .copied()
            .filter(|&i| {
                driver.is_none_or(|d| {
                    turns[i].driver.as_deref().is_none_or(|drv| {
                        drv == d
                            || (drv == "acpRegistry" && d.starts_with("acpRegistry_"))
                            || (d == "acpRegistry" && drv.starts_with("acpRegistry_"))
                    })
                })
            });
        let Some(i) = candidates.next() else { continue };
        if candidates.any(|j| j != i) {
            continue;
        }
        let turn = &mut turns[i];
        let active = running && i == latest;
        let start = projected_ms(None, p.get("startedAt"));
        let end = projected_ms(None, p.get("completedAt"));
        let updated =
            projected_ms(None, p.get("updatedAt")).or_else(|| projected_ms(string(5), None));
        if active {
            turn.updated = turn
                .updated
                .max(start)
                .max(end)
                .max(updated)
                .filter(|ms| Some(*ms) >= turn.start);
        }
        let Some(s) = start else { continue };
        match p["type"].as_str().or_else(|| string(6)).unwrap_or_default() {
            "assistant_message" | "reasoning" => {
                if active && turn.start.is_some_and(|ts| s >= ts) {
                    turn.samples
                        .push((s, end.or(updated).unwrap_or(now), item_tokens(&p)));
                }
            }
            "root_turn" | "user_message" | "checkpoint" | "notification" | "" => {}
            _ => {
                let live = active
                    && Some(s) >= turn.start
                    && p["completedAt"].is_null()
                    && matches!(
                        p["status"].as_str().unwrap_or_default(),
                        "" | "running" | "pending" | "starting" | "waiting" | "in_progress"
                    );
                if let Some(e) = end.or_else(|| live.then(|| now.max(updated.unwrap_or_default())))
                    && e > s
                    && e.saturating_sub(s) < 600_000
                {
                    turn.waits.push((s, e));
                }
            }
        }
    }
    for turn in turns {
        turn.waits.sort_unstable();
    }
    Ok(())
}
