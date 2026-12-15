//! Exercise projected turns and native samples through the public snapshot.
use super::tests::{encode_ts, unique_temp_dir};
use super::{TelemetryAggregator, TelemetryPaths};
use crate::protobuf::{encode_bytes_field, encode_varint_field};
use rusqlite::Connection;
use std::fs;
use std::path::Path;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn setup(root: &Path) -> TestResult<(Connection, TelemetryAggregator)> {
    fs::create_dir_all(root.join("agy"))?;
    let paths = TelemetryPaths {
        statev2_db: root.join("statev2.sqlite"),
        model_rates_path: root.join("rates.json"),
        muse_sessions_root: root.join("muse"),
        muse_index_db: root.join("muse-index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: root.join("agy"),
        devin_sessions_db: root.join("devin.db"),
    };
    let db = Connection::open(&paths.statev2_db)?;
    db.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT,title TEXT,default_provider TEXT,payload_json TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_provider_sessions(thread_id TEXT,provider TEXT,driver TEXT,model TEXT,status TEXT,updated_at ANY) STRICT;
        CREATE TABLE orchestration_v2_projection_provider_turns(thread_id TEXT,provider_turn_id TEXT,turn_id TEXT,status TEXT,started_at ANY,completed_at ANY,payload_json TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,turn_id TEXT,driver TEXT,updated_at ANY,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES ('t','p','main','codex','{}');
        INSERT INTO orchestration_v2_projection_provider_sessions VALUES ('t','codex','codex','test','running',11000);
        INSERT INTO orchestration_v2_projection_provider_turns VALUES
          ('t','old','other-id','completed',1000,11000,'{"driver":"codex","turnTokenUsage":{"inputTokens":100,"cachedInputTokens":70,"outputTokens":300}}');
        INSERT INTO orchestration_v2_projection_turn_items VALUES
          ('t','other-id','codex',4000,'{"type":"tool","startedAt":0,"completedAt":4000}'),
          ('t','old','codex',6000,'{"type":"tool","startedAt":3000,"completedAt":6000}'),
          ('t','old','muse',11000,'{"type":"tool","startedAt":6000,"completedAt":11000}'),
          ('t','foreign','codex',11000,'{"type":"tool","startedAt":6000,"completedAt":11000}');
    "#)?;
    Ok((db, TelemetryAggregator::new(paths)))
}

#[test]
fn stale_running_session_does_not_mask_completion_or_restore_old_turn_metrics() -> TestResult {
    let root = unique_temp_dir("session-state");
    let (db, mut agg) = setup(&root)?;
    let done = agg.aggregate_thread(Some("t"))?;
    assert!(!done.is_running && !done.running_without_active_turn);
    assert!(!done.task_runtime.main_running);
    assert_eq!(done.tok_per_sec, Some(60.0));
    assert_eq!(done.last_decode_tps, Some(60.0));
    assert_eq!(done.e2e_tok_per_sec, Some(30.0));
    assert_eq!(done.turn_cache_rate, Some(0.7));
    db.execute(
        "UPDATE orchestration_v2_projection_provider_sessions SET updated_at=12000",
        [],
    )?;
    let waiting = agg.aggregate_thread(Some("t"))?;
    assert!(waiting.is_running && waiting.running_without_active_turn);
    assert!(waiting.active_turn_ids.is_empty() && waiting.active_turn_id.is_none());
    assert_eq!(waiting.prev_turn_rate, Some(0.7));
    assert_eq!(waiting.prev_decode_tps, Some(60.0));
    assert_eq!(waiting.turn_cache_rate, None);
    assert_eq!(waiting.last_decode_tps, None);
    assert_eq!(waiting.current_turn_estimate_tps, None);
    db.execute_batch(r#"INSERT INTO orchestration_v2_projection_provider_turns VALUES
        ('t','other-driver',NULL,'completed',13000,14000,'{"driver":"muse","turnTokenUsage":{"inputTokens":100,"cachedInputTokens":12,"outputTokens":50}}')"#)?;
    let other = agg.aggregate_thread(Some("t"))?;
    assert!(other.is_running && other.running_without_active_turn);
    assert_eq!(other.prev_decode_tps, Some(60.0));
    assert_eq!(other.prev_turn_rate, Some(0.7));
    drop((db, agg));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn active_turn_estimate_requires_current_identity_driver_and_time() -> TestResult {
    let root = unique_temp_dir("active-turn");
    let (db, mut agg) = setup(&root)?;
    db.execute_batch(r#"
        INSERT INTO orchestration_v2_projection_provider_turns VALUES
          ('t','provider','turn','starting',12000,NULL,'{"driver":"codex","id":"turn","nativeTurnRef":{"nativeId":"native"},"turnTokenUsage":{"usageStatus":"unavailable"}}');
        INSERT INTO orchestration_v2_projection_turn_items VALUES
          ('t','provider','codex',17000,'{"type":"assistant_message","startedAt":12000,"outputTokens":90}'),
          ('t',NULL,'codex',16000,'{"type":"tool","providerTurnId":"provider","startedAt":14000,"completedAt":16000}'),
          ('t','native','codex',18000,'{"type":"reasoning","startedAt":17000,"usage":{"output_tokens":70}}'),
          ('t','turn','codex',18000,'{"type":"reasoning","startedAt":11000,"outputTokens":500}'),
          ('t','native','codex',18000,'{"type":"reasoning","driver":"muse","startedAt":17000,"outputTokens":500}'),
          ('t','old','codex',18000,'{"type":"reasoning","startedAt":17000,"outputTokens":500}'),
          ('t',NULL,'codex',18000,'{"type":"reasoning","startedAt":17000,"outputTokens":500}');
    "#)?;
    for status in ["running", "starting", "pending", "in_progress", "waiting"] {
        db.execute("UPDATE orchestration_v2_projection_provider_turns SET status=? WHERE provider_turn_id='provider'",[status])?;
        let active = agg.aggregate_thread(Some("t"))?;
        assert!(active.is_running && !active.running_without_active_turn);
        assert_eq!(active.active_turn_ids, ["provider", "turn", "native"]);
        assert_eq!(active.active_turn_id.as_deref(), Some("provider"));
        assert_eq!(active.prev_turn_rate, Some(0.7));
        assert_eq!(active.prev_decode_tps, Some(60.0));
        assert_eq!(active.current_turn_estimate_tps, Some(40.0));
        assert_eq!(active.turn_cache_rate, None);
        assert_eq!(active.last_decode_tps, None);
    }
    db.execute_batch(r#"
        DELETE FROM orchestration_v2_projection_turn_items WHERE turn_id IS NOT NULL;
        UPDATE orchestration_v2_projection_provider_turns SET payload_json='{"driver":"codex","turnTokenUsage":{"outputTokens":50}}' WHERE provider_turn_id='provider';
    "#)?;
    assert_eq!(
        agg.aggregate_thread(Some("t"))?.current_turn_estimate_tps,
        Some(25.0)
    );
    db.execute_batch(r#"
        INSERT INTO orchestration_v2_projection_turn_items VALUES ('t','provider','codex',17000,'{"type":"assistant_message","startedAt":16000,"content":["abc",{"text":"中文"}]}');
    "#)?;
    assert_eq!(
        agg.aggregate_thread(Some("t"))?.current_turn_estimate_tps,
        Some(2.3)
    );
    drop((db, agg));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn agy_direct_match_uses_latest_native_step_window_and_never_skips_unavailable_turn() -> TestResult
{
    let root = unique_temp_dir("agy-cache-window");
    let (db, mut agg) = setup(&root)?;
    let native = Connection::open(root.join("agy/11111111-2222-3333-4444-555555555555.db"))?;
    native.execute_batch(
        "CREATE TABLE steps(idx INTEGER PRIMARY KEY,step_type INTEGER,metadata BLOB) STRICT",
    )?;
    for (idx, sec) in [(1, 1_759_999_900), (2, 1_760_000_000)] {
        let usage = [
            encode_varint_field(2, 3000),
            encode_varint_field(5, 2000),
            encode_varint_field(3, 200),
            encode_varint_field(10, 200),
        ]
        .concat();
        let meta = [
            encode_bytes_field(1, &encode_ts(sec)),
            encode_bytes_field(6, &encode_ts(sec + 1)),
            encode_bytes_field(7, &encode_ts(sec + 3)),
            encode_bytes_field(9, &usage),
        ]
        .concat();
        native.execute(
            "INSERT INTO steps VALUES (?1,15,?2)",
            rusqlite::params![idx, meta],
        )?;
    }
    db.execute_batch(r#"
        UPDATE orchestration_v2_projection_provider_sessions SET provider='antigravity',driver='antigravity';
        INSERT INTO orchestration_v2_projection_provider_turns VALUES
          ('t','last',NULL,'completed',1760000000000,1760000004000,'{"nativeTurnRef":{"driver":"antigravity","nativeId":"11111111-2222-3333-4444-555555555555:last"},"turnTokenUsage":{"inputTokens":5000,"cachedInputTokens":2000,"outputTokens":200}}');
    "#)?;
    let done = agg.aggregate_thread(Some("t"))?;
    assert_eq!(done.source, "native");
    assert_eq!(done.turn_cache_rate, Some(0.4));
    assert_eq!(done.prev_turn_rate, Some(0.4));
    assert_eq!(done.prev_decode_tps, Some(100.0));
    db.execute_batch(r#"INSERT INTO orchestration_v2_projection_provider_turns VALUES
        ('t','new',NULL,'running',1760000010000,NULL,'{"driver":"antigravity","turnTokenUsage":{"usageStatus":"unavailable"}}');"#)?;
    let active = agg.aggregate_thread(Some("t"))?;
    assert_eq!(active.prev_turn_rate, Some(0.4));
    assert_eq!(active.prev_decode_tps, Some(100.0));
    assert_eq!(active.turn_cache_rate, None);
    assert_eq!(active.last_call_cache_rate, None);
    assert_eq!(active.last_decode_tps, None);
    drop((native, db, agg));
    fs::remove_dir_all(root)?;
    Ok(())
}
