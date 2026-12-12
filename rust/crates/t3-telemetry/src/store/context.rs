//! Select the active context separately from lifetime cost and token accounting.
use super::{
    Connection, DriverContextInfo, HashSet, T3Error, T3Result, Value, is_missing_schema_error,
    parse_iso8601_ms, parse_json_opt,
};

#[derive(Default)]
pub(super) struct Window {
    discarded: HashSet<String>,
    rewound: bool,
    stamp: Option<f64>,
    used: Option<u64>,
    max: Option<u64>,
}

fn sql_error(error: rusqlite::Error) -> T3Error {
    T3Error::Sqlite(error.to_string())
}

impl Window {
    pub(super) fn new(conn: &Connection, thread: &str) -> T3Result<Self> {
        let mut stmt = match conn.prepare_cached(
            "SELECT a.attempt_id FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_run_attempts a ON a.run_id=r.run_id AND a.thread_id=r.thread_id
             WHERE r.thread_id=?1 AND r.status='rolled_back'",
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

    pub(super) fn observe(&mut self, attempt: Option<&str>, turn: Option<&Value>) {
        let id = attempt.or_else(|| turn?.get("runAttemptId")?.as_str());
        if id.is_some_and(|id| self.discarded.contains(id)) {
            self.rewound = true;
            return;
        }
        if let Some(report) = turn.and_then(|t| t.get("tokenUsage"))
            && let Some(ms) = report
                .get("updatedAt")
                .and_then(Value::as_str)
                .and_then(parse_iso8601_ms)
            && self.stamp.is_none_or(|last| ms >= last)
            && let Some(used) = report.get("usedTokens").and_then(Value::as_u64)
        {
            self.stamp = Some(ms);
            self.used = Some(used);
            self.max = report
                .get("maxTokens")
                .and_then(Value::as_u64)
                .filter(|&v| v > 0);
        }
    }

    pub(super) fn compact(
        &mut self,
        conn: &Connection,
        thread: &str,
        active: Option<&str>,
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
            let json: String = row.get(0).map_err(sql_error)?;
            let updated: String = row.get(1).map_err(sql_error)?;
            let Some(item) = parse_json_opt(Some(&json)) else {
                continue;
            };
            let Some(ms) = parse_iso8601_ms(
                item.get("completedAt")
                    .and_then(Value::as_str)
                    .unwrap_or(&updated),
            ) else {
                continue;
            };
            let previous = self.stamp.or_else(|| {
                provider
                    .filter(|p| p.used.is_some() && !self.rewound)?
                    .updated_ms
            });
            if previous.is_none_or(|last| ms > last) {
                self.stamp = Some(ms);
                self.used = item.get("afterTokenCount").and_then(Value::as_u64);
            }
        }
        Ok(())
    }

    pub(super) fn apply(&self, telemetry: &mut super::SingleThreadTelemetry) {
        if self.rewound || self.stamp.is_some() {
            telemetry.context_used = self.used;
            if self.max.is_some() {
                telemetry.context_max = self.max;
                telemetry.context_max_source = Some("reported".to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{TelemetryPaths, ThreadAggregationTarget, aggregate_single_thread};
    use super::*;

    #[test]
    fn rewind_and_compaction_keep_billing_history() -> Result<(), Box<dyn std::error::Error>> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(r#"
          CREATE TABLE orchestration_v2_projection_provider_threads(thread_id TEXT, provider_thread_id TEXT, driver TEXT, updated_at TEXT, payload_json TEXT) STRICT;
          CREATE TABLE orchestration_v2_projection_provider_turns(thread_id TEXT,provider_thread_id TEXT,provider_turn_id TEXT,run_attempt_id TEXT,payload_json TEXT) STRICT;
          CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,run_id TEXT,status TEXT) STRICT;
          CREATE TABLE orchestration_v2_projection_run_attempts(thread_id TEXT,run_id TEXT,attempt_id TEXT) STRICT;
          CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,run_id TEXT,provider_thread_id TEXT,type TEXT,status TEXT,updated_at TEXT,payload_json TEXT) STRICT;
          INSERT INTO orchestration_v2_projection_provider_threads VALUES('t','pt','opencode','2026-12-12T10:02:00Z','{"contextUsage":null}');
          INSERT INTO orchestration_v2_projection_runs VALUES('t','r1','completed'),('t','r2','rolled_back');
          INSERT INTO orchestration_v2_projection_run_attempts VALUES('t','r1','a1'),('t','r2','a2');
          INSERT INTO orchestration_v2_projection_provider_turns VALUES
          ('t','pt','one','a1','{"driver":"opencode","turnTokenUsage":{"inputTokens":12000,"outputTokens":100},"tokenUsage":{"updatedAt":"2026-12-12T10:00:00Z","usedTokens":12100,"maxTokens":200000}}'),
          ('t','pt','two','a2','{"driver":"opencode","turnTokenUsage":{"inputTokens":78100,"outputTokens":100},"tokenUsage":{"updatedAt":"2026-12-12T10:01:00Z","usedTokens":78200}}'),
          ('t','other','three',null,'{"driver":"opencode","tokenUsage":{"updatedAt":"2026-12-12T10:05:00Z","usedTokens":180000}}');
        "#)?;
        let root = super::super::tests::unique_temp_dir("context");
        let paths = TelemetryPaths {
            statev2_db: root.join("statev2.sqlite"),
            model_rates_path: root.join("rates.json"),
            muse_sessions_root: root.join("muse"),
            muse_index_db: root.join("muse-index.db"),
            codex_sessions_root: root.join("codex"),
            agy_providers_root: root.join("agy"),
            devin_sessions_db: root.join("devin.db"),
        };
        let read = || {
            aggregate_single_thread(
                &conn,
                &paths,
                &mut Default::default(),
                None,
                ThreadAggregationTarget {
                    thread_id: "t",
                    fallback_provider: Some("opencode"),
                    fallback_model: None,
                    active_provider_thread_id: Some("pt"),
                },
            )
        };
        let before = read()?;
        assert_eq!(before.context_used, Some(12100));
        assert_eq!(before.context_max, Some(200000));
        assert_eq!(before.input + before.output, 90300);
        conn.execute_batch("UPDATE orchestration_v2_projection_runs SET status='rolled_back'")?;
        assert_eq!(read()?.context_used, None);
        conn.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='running' WHERE run_id='r2'",
        )?;
        assert_eq!(read()?.context_used, Some(78200));
        conn.execute_batch(r#"INSERT INTO orchestration_v2_projection_turn_items VALUES ('t','r2','pt','compaction','completed','2026-12-12T10:03:00Z','{"afterTokenCount":500}')"#)?;
        assert_eq!(read()?.context_used, Some(500));
        conn.execute_batch(r#"INSERT INTO orchestration_v2_projection_turn_items VALUES
          ('t','r1','pt','compaction','completed','2026-12-12T10:05:00Z','{"afterTokenCount":900}'),
          ('t','r2','pt','compaction','completed','2026-12-12T10:08:00Z','{"afterTokenCount":300,"completedAt":"2026-12-12T10:02:00Z"}'),
          ('t','r2','other','compaction','completed','2026-12-12T10:07:00Z','{"afterTokenCount":800}')"#)?;
        assert_eq!(read()?.context_used, Some(500));
        Ok(())
    }
}
