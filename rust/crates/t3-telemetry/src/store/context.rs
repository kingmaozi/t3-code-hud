//! Select the active context separately from lifetime cost and token accounting.
use super::payload::{normalize_effective_driver, parse_json_opt};
use super::sqlite::is_missing_schema_error;
use super::types::{DriverContextInfo, SingleThreadTelemetry};
use crate::jsonl_tail::parse_iso8601_ms;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashSet;
use t3_core::{T3Error, T3Result};

#[derive(Default)]
pub(super) struct Window {
    discarded: HashSet<String>,
    rewound: bool,
    discarded_ms: Option<i64>,
    stamp: Option<i64>,
    used: Option<u64>,
    max: Option<u64>,
}

fn sql_error(error: rusqlite::Error) -> T3Error {
    T3Error::Sqlite(error.to_string())
}

fn timestamp(raw: &str) -> Option<i64> {
    parse_iso8601_ms(raw).map(|ms| ms as i64)
}

// Match Number.isSafeInteger in projectedContext, including zero.
pub(super) fn token_count(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    (n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n as u64)
}

impl Window {
    pub(super) fn new(conn: &Connection, thread: &str) -> T3Result<Self> {
        let mut stmt = match conn.prepare_cached(
            "SELECT a.attempt_id FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_run_attempts a ON a.run_id=r.run_id AND a.thread_id=r.thread_id
             WHERE r.thread_id=?1 AND r.status='rolled_back' AND a.attempt_id IS NOT NULL AND a.attempt_id<>''",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_missing_schema_error(&err) => return Ok(Self::default()),
            Err(err) => return Err(sql_error(err)),
        };
        let discarded = stmt
            .query_map([thread], |row| row.get(0))
            .map_err(sql_error)?
            .collect::<rusqlite::Result<HashSet<String>>>()
            .map_err(sql_error)?;
        Ok(Self {
            discarded,
            ..Self::default()
        })
    }

    pub(super) fn is_discarded(&self, attempt: Option<&str>, turn: Option<&Value>) -> bool {
        attempt
            .filter(|id| !id.is_empty())
            .or_else(|| turn?.get("runAttemptId")?.as_str())
            .is_some_and(|id| self.discarded.contains(id))
    }

    pub(super) fn observe(&mut self, attempt: Option<&str>, turn: Option<&Value>) {
        let report = turn.and_then(|t| t.get("tokenUsage"));
        let ms = report
            .and_then(|r| r.get("updatedAt")?.as_str())
            .and_then(timestamp);
        if self.is_discarded(attempt, turn) {
            self.rewound = true;
            // Discarded reports block stale live data, but must never outrank a kept event.
            self.discarded_ms = self.discarded_ms.max(ms);
            return;
        }
        if let (Some(report), Some(ms)) = (report, ms)
            && self.stamp.is_none_or(|last| ms >= last)
            && let Some(used) = report.get("usedTokens").and_then(token_count)
        {
            self.stamp = Some(ms);
            self.used = Some(used);
            self.max = report
                .get("maxTokens")
                .and_then(token_count)
                .filter(|&v| v > 0);
        }
    }

    pub(super) fn compact(
        &mut self,
        conn: &Connection,
        thread: &str,
        active: Option<&str>,
        driver: Option<&str>,
        provider: Option<&DriverContextInfo>,
    ) -> T3Result<()> {
        let mut stmt = match conn.prepare_cached(
            "SELECT i.payload_json, i.updated_at FROM orchestration_v2_projection_turn_items i
             LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=i.thread_id AND r.run_id=i.run_id
             WHERE i.thread_id=?1 AND i.type='compaction' AND i.status='completed' AND r.status IS NOT 'rolled_back'
             AND (i.provider_thread_id IS NULL OR i.provider_thread_id=?2)",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_missing_schema_error(&err) => return Ok(()),
            Err(err) => return Err(sql_error(err)),
        };
        let mut rows = stmt.query((thread, active)).map_err(sql_error)?;
        while let Some(row) = rows.next().map_err(sql_error)? {
            let json: Option<String> = row.get(0).map_err(sql_error)?;
            let updated: Option<String> = row.get(1).map_err(sql_error)?;
            let Some(item) = parse_json_opt(json.as_deref()).filter(Value::is_object) else {
                continue;
            };
            let item_driver = normalize_effective_driver(
                item.pointer("/nativeTurnRef/driver")
                    .or_else(|| item.get("driver"))
                    .and_then(Value::as_str),
                item.get("providerInstanceId").and_then(Value::as_str),
            );
            if self.is_discarded(None, Some(&item))
                || item
                    .get("providerThreadId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.is_empty() && Some(id) != active)
                || driver
                    .zip(item_driver.as_deref())
                    .is_some_and(|(a, b)| a != b)
            {
                continue;
            }
            let Some(ms) = item
                .get("completedAt")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or(updated.as_deref())
                .and_then(timestamp)
            else {
                continue;
            };
            let previous = self.stamp.or_else(|| {
                provider
                    .filter(|p| p.used.is_some() && !self.rewound)?
                    .updated_ms
                    .map(|ms| ms as i64)
            });
            if previous.is_none_or(|last| ms > last) {
                self.stamp = Some(ms);
                self.used = item.get("afterTokenCount").and_then(token_count);
            }
        }
        Ok(())
    }

    pub(super) fn apply(self, mut telemetry: SingleThreadTelemetry) -> SingleThreadTelemetry {
        if self.rewound || self.stamp.is_some() {
            telemetry.context_used = self.used;
            telemetry.context_updated_ms = self.stamp.max(self.discarded_ms);
            telemetry.context_cleared = self.used.is_none();
            if self.max.is_some() {
                telemetry.context_max = self.max;
                telemetry.context_max_source = Some("reported".to_owned());
            }
        }
        telemetry
    }
}
