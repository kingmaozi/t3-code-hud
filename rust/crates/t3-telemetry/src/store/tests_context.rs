//! Projected context must not change lifetime billing.
use super::TelemetryPaths;
use super::tests::unique_temp_dir;
use super::thread_agg::aggregate_single_thread;
use super::types::{SingleThreadTelemetry, ThreadAggregationTarget};
use crate::jsonl_tail::parse_iso8601_ms;
use rusqlite::Connection;
use t3_core::T3Result;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn read(
    conn: &Connection,
    active: Option<&str>,
    provider: Option<&str>,
) -> T3Result<SingleThreadTelemetry> {
    let root = unique_temp_dir("context");
    let paths = TelemetryPaths {
        statev2_db: root.join("statev2.sqlite"),
        model_rates_path: root.join("rates.json"),
        muse_sessions_root: root.join("muse"),
        muse_index_db: root.join("muse-index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: root.join("agy"),
        devin_sessions_db: root.join("devin.db"),
    };
    aggregate_single_thread(
        conn,
        &paths,
        &mut Default::default(),
        None,
        &mut Default::default(),
        ThreadAggregationTarget {
            thread_id: "t",
            fallback_provider: provider,
            fallback_model: None,
            active_provider_thread_id: active,
        },
    )
}

fn fixture() -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(r#"
      CREATE TABLE orchestration_v2_projection_provider_threads(thread_id TEXT, provider_thread_id TEXT, driver TEXT, updated_at TEXT, payload_json TEXT) STRICT;
      CREATE TABLE orchestration_v2_projection_provider_turns(thread_id TEXT,provider_thread_id TEXT,provider_turn_id TEXT,run_attempt_id TEXT,payload_json TEXT) STRICT;
      CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,run_id TEXT,status TEXT) STRICT;
      CREATE TABLE orchestration_v2_projection_run_attempts(thread_id TEXT,run_id TEXT,attempt_id TEXT) STRICT;
      CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,run_id TEXT,provider_thread_id TEXT,type TEXT,status TEXT,updated_at TEXT,payload_json TEXT) STRICT;
      INSERT INTO orchestration_v2_projection_provider_threads VALUES('t','pt','opencode','2026-12-12T10:02:00Z','{"contextUsage":{"usedTokens":90000}}');
      INSERT INTO orchestration_v2_projection_runs VALUES('t','r1','completed'),('t','r2','rolled_back');
      INSERT INTO orchestration_v2_projection_run_attempts VALUES('t','r1','a1'),('t','r2','a2');
      INSERT INTO orchestration_v2_projection_provider_turns VALUES
      ('t','pt','one','a1','{"driver":"opencode","turnTokenUsage":{"inputTokens":12000,"outputTokens":100},"tokenUsage":{"updatedAt":"2026-12-12T10:00:00Z","usedTokens":12100,"maxTokens":200000}}'),
      ('t','pt','two','a2','{"driver":"opencode","turnTokenUsage":{"inputTokens":78100,"outputTokens":100},"tokenUsage":{"updatedAt":"2026-12-12T10:01:00Z","usedTokens":78200}}'),
      ('t','other','three',null,'{"driver":"opencode","tokenUsage":{"updatedAt":"2026-12-12T10:05:00Z","usedTokens":180000}}');
    "#)?;
    Ok(conn)
}

#[test]
fn rewind_keeps_billing_history() -> TestResult {
    let conn = fixture()?;
    let current = || read(&conn, Some("pt"), Some("opencode"));
    let before = current()?;
    assert_eq!(before.context_used, Some(12100));
    assert_eq!(before.context_max, Some(200000));
    assert_eq!(before.context_updated_ms, stamp("2026-12-12T10:01:00Z"));
    assert!(!before.context_cleared);
    assert_eq!(before.input + before.output, 90300);
    conn.execute_batch("UPDATE orchestration_v2_projection_runs SET status='rolled_back'")?;
    let cleared = current()?;
    assert_eq!(cleared.context_used, None);
    assert!(cleared.context_cleared);
    assert_eq!(cleared.context_updated_ms, before.context_updated_ms);
    assert_eq!(cleared.input + cleared.output, 90300);
    conn.execute_batch(
        "UPDATE orchestration_v2_projection_runs SET status='running' WHERE run_id='r2'",
    )?;
    assert_eq!(current()?.context_used, Some(78200));
    Ok(())
}

fn stamp(raw: &str) -> Option<i64> {
    parse_iso8601_ms(raw).map(|ms| ms as i64)
}

#[test]
fn compaction_keeps_reported_limit_and_respects_event_order() -> TestResult {
    let conn = fixture()?;
    let current = || read(&conn, Some("pt"), Some("opencode"));
    conn.execute_batch(r#"
      INSERT INTO orchestration_v2_projection_turn_items VALUES
      ('t','r1','pt','compaction','completed','2026-12-12T10:00:30Z','{"afterTokenCount":500}'),
      ('t','r1','pt','compaction','completed','2026-12-12T10:08:00Z','{"afterTokenCount":300,"completedAt":"2026-12-12T10:00:20Z"}'),
      ('t','r2','pt','compaction','completed','2026-12-12T10:05:00Z','{"afterTokenCount":900}'),
      ('t',NULL,NULL,'compaction','completed','2026-12-12T10:06:00Z','{"runAttemptId":"a2","afterTokenCount":700}'),
      ('t',NULL,NULL,'compaction','completed','2026-12-12T10:06:00Z','{"providerThreadId":"other","afterTokenCount":600}'),
      ('t',NULL,NULL,'compaction','completed','2026-12-12T10:06:00Z','{"driver":"codex","afterTokenCount":200}'),
      ('t','r1','other','compaction','completed','2026-12-12T10:07:00Z','{"afterTokenCount":800}'),
      ('t','r1','pt','compaction','running','2026-12-12T10:10:00Z','{}');
    "#)?;
    let compact = current()?;
    assert_eq!(compact.context_used, Some(500));
    assert_eq!(compact.context_max, Some(200000));
    assert_eq!(compact.context_max_source.as_deref(), Some("reported"));
    assert_eq!(compact.context_updated_ms, stamp("2026-12-12T10:01:00Z"));
    assert!(!compact.context_cleared);
    conn.execute_batch(
        r#"INSERT INTO orchestration_v2_projection_turn_items VALUES
       ('t',NULL,NULL,'compaction','completed',NULL,'{"completedAt":"2026-12-12T10:04:00Z"}')"#,
    )?;
    let unknown = current()?;
    assert_eq!(unknown.context_used, None);
    assert!(unknown.context_cleared);
    assert_eq!(unknown.context_updated_ms, stamp("2026-12-12T10:04:00Z"));
    assert_eq!(unknown.input + unknown.output, 90300);
    conn.execute_batch(
        r#"INSERT INTO orchestration_v2_projection_turn_items VALUES
       ('t',NULL,'pt','compaction','completed','2026-12-12T10:05:00Z','{"afterTokenCount":0}')"#,
    )?;
    let zero = current()?;
    assert_eq!(zero.context_used, Some(0));
    assert!(!zero.context_cleared);
    assert_eq!(zero.context_updated_ms, stamp("2026-12-12T10:05:00Z"));
    Ok(())
}

#[test]
fn nullable_rows_and_malformed_reports_do_not_mask_zero() -> TestResult {
    let conn = fixture()?;
    conn.execute_batch(r#"
      INSERT INTO orchestration_v2_projection_run_attempts VALUES('t','r2',NULL),('else','r2','a1');
      INSERT INTO orchestration_v2_projection_turn_items VALUES
        ('t',NULL,'pt','compaction','completed','2026-12-12T10:07:00Z',NULL),
        ('t',NULL,'pt','compaction','completed',NULL,'{}'),
        ('t',NULL,'pt','compaction','completed','2026-12-12T10:07:00Z','null');
      INSERT INTO orchestration_v2_projection_provider_turns VALUES
        ('t',NULL,'zero',NULL,'{"providerThreadId":"pt","tokenUsage":{"updatedAt":"2026-12-12T10:03:00.123Z","usedTokens":0}}'),
        ('t','pt','older',NULL,'{"tokenUsage":{"updatedAt":"2026-12-12T10:02:00Z","usedTokens":1000}}'),
        ('t','pt','wrong',NULL,'{"nativeTurnRef":{"driver":"codex"},"driver":"opencode","tokenUsage":{"updatedAt":"2026-12-12T10:10:00Z","usedTokens":1234}}'),
        ('t','pt','bad-time',NULL,'{"tokenUsage":{"updatedAt":"bad","usedTokens":10}}'),
        ('t','pt','neg',NULL,'{"tokenUsage":{"updatedAt":"2026-12-12T10:08:00Z","usedTokens":-1}}'),
        ('t','pt','fraction',NULL,'{"tokenUsage":{"updatedAt":"2026-12-12T10:08:00Z","usedTokens":0.5}}'),
        ('t','pt','unsafe',NULL,'{"tokenUsage":{"updatedAt":"2026-12-12T10:08:00Z","usedTokens":9007199254740992}}'),
        ('t','pt','null',NULL,NULL);
    "#)?;
    let current = read(&conn, Some("pt"), Some("opencode"))?;
    assert_eq!(current.context_used, Some(0));
    assert!(!current.context_cleared);
    assert_eq!(
        current.context_updated_ms,
        stamp("2026-12-12T10:03:00.123Z")
    );
    Ok(())
}

#[test]
fn provider_switch_and_missing_branch_never_inherit_other_context() -> TestResult {
    let conn = fixture()?;
    conn.execute_batch(
        r#"
      INSERT INTO orchestration_v2_projection_provider_threads VALUES
        ('t','other','opencode','2026-12-12T10:10:00Z','{"contextUsage":{"usedTokens":180000}}'),
        ('t','new','codex','2026-12-12T10:06:00Z','{"contextUsage":{"usedTokens":0}}');
      INSERT INTO orchestration_v2_projection_turn_items VALUES
        ('t','r1','pt','compaction','completed','2026-12-12T10:04:00Z','{"afterTokenCount":333}');
    "#,
    )?;
    let switched = read(&conn, Some("pt"), Some("codex"))?;
    assert_eq!(switched.provider.as_deref(), Some("codex"));
    assert_eq!(switched.context_used, None);
    assert_eq!(switched.context_updated_ms, None);
    assert!(!switched.context_cleared);
    assert_eq!(switched.input + switched.output, 90300);
    assert_eq!(read(&conn, Some("new"), None)?.context_used, Some(0));
    assert_eq!(
        read(&conn, Some("missing"), Some("opencode"))?.context_used,
        None
    );
    assert_eq!(read(&conn, None, Some("codex"))?.context_used, Some(0));
    Ok(())
}

#[test]
fn legacy_schema_uses_payload_ids_and_empty_data_stays_unknown() -> TestResult {
    let conn = Connection::open_in_memory()?;
    let current = || read(&conn, Some("pt"), Some("opencode"));
    let empty = current()?;
    assert_eq!(empty.context_used, None);
    assert_eq!(empty.context_updated_ms, None);
    assert!(!empty.context_cleared);
    conn.execute_batch(r#"
      CREATE TABLE orchestration_v2_projection_provider_turns(thread_id TEXT,payload_json TEXT) STRICT;
      CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT, type TEXT) STRICT;
      INSERT INTO orchestration_v2_projection_provider_turns VALUES
        ('t','{"providerThreadId":"pt","runAttemptId":"a","tokenUsage":{"updatedAt":"2026-12-12T10:00:00Z","usedTokens":200}}');
    "#)?;
    assert_eq!(current()?.context_used, Some(200));
    conn.execute_batch(r#"
      CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,run_id TEXT,status TEXT) STRICT;
      CREATE TABLE orchestration_v2_projection_run_attempts(thread_id TEXT,run_id TEXT,attempt_id TEXT) STRICT;
      INSERT INTO orchestration_v2_projection_runs VALUES('t','r','rolled_back');
      INSERT INTO orchestration_v2_projection_run_attempts VALUES('t','r','a');
    "#)?;
    let rewound = current()?;
    assert_eq!(rewound.context_used, None);
    assert!(rewound.context_cleared);
    assert_eq!(rewound.context_updated_ms, stamp("2026-12-12T10:00:00Z"));
    Ok(())
}

#[test]
fn only_a_retained_turn_on_the_active_branch_can_supersede_selection() -> TestResult {
    let conn = fixture()?;
    let resumed = || super::queries::session_has_newer_turn(&conn, "t", "opencode", Some("pt"));
    conn.execute_batch(r#"
      CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,updated_at TEXT) STRICT;
      INSERT INTO orchestration_v2_projection_threads VALUES ('t','2026-12-12T10:00:00Z');
      INSERT INTO orchestration_v2_projection_provider_turns VALUES
        ('t','pt','before',NULL,'{"driver":"opencode","startedAt":"2026-12-12T09:59:00Z","completedAt":"2026-12-12T10:02:00Z"}'),
        ('t','pt','discarded','a2','{"driver":"opencode","startedAt":"2026-12-12T10:03:00Z"}'),
        ('t','other','sibling',NULL,'{"driver":"opencode","startedAt":"2026-12-12T10:03:00Z"}');
    "#)?;
    assert!(!resumed()?);
    conn.execute_batch(
        "UPDATE orchestration_v2_projection_runs SET status='running' WHERE run_id='r2'",
    )?;
    assert!(resumed()?);
    Ok(())
}

#[test]
fn provider_fallback_survives_older_compaction_until_an_untimed_rewind() -> TestResult {
    let conn = fixture()?;
    let current = || read(&conn, Some("pt"), Some("opencode"));
    conn.execute_batch(r#"
      UPDATE orchestration_v2_projection_provider_turns SET payload_json=NULL WHERE provider_thread_id='pt';
      UPDATE orchestration_v2_projection_runs SET status='completed';
      INSERT INTO orchestration_v2_projection_turn_items VALUES
        ('t','r2','pt','compaction','completed','2026-12-12T10:01:00Z','{"afterTokenCount":1}');
    "#)?;
    let provider = current()?;
    assert_eq!(provider.context_used, Some(90000));
    assert!(!provider.context_cleared);
    conn.execute_batch(
        "UPDATE orchestration_v2_projection_runs SET status='rolled_back' WHERE run_id='r2'",
    )?;
    let cleared = current()?;
    assert_eq!(cleared.context_used, None);
    assert_eq!(cleared.context_updated_ms, None);
    assert!(cleared.context_cleared);
    Ok(())
}
