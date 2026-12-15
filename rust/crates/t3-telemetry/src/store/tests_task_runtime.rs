//! Local task runtime from isolated SQLite projections.
use super::SubagentSummary;
use super::payload::parse_json_opt;
use super::queries::{load_provider_turns, load_subagent_rows};
use super::task_runtime::{TurnTiming, compute_task_runtime};
use super::tests::unique_temp_dir;
use super::{TelemetryAggregator, TelemetryPaths};
use rusqlite::Connection;
use serde_json::json;
use std::fs;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn task_runtime_tracks_descendants_after_main_finishes_and_freezes_at_last_completion() -> TestResult
{
    let root = unique_temp_dir("runtime");
    fs::create_dir_all(&root)?;
    let paths = TelemetryPaths {
        statev2_db: root.join("statev2.sqlite"),
        model_rates_path: root.join("rates.json"),
        muse_sessions_root: root.join("muse"),
        muse_index_db: root.join("muse-index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: root.join("agy"),
        devin_sessions_db: root.join("devin.db"),
    };
    let conn = Connection::open(&paths.statev2_db)?;
    conn.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT,title TEXT,default_provider TEXT,payload_json TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_provider_turns(thread_id TEXT,status TEXT,started_at ANY,completed_at ANY,payload_json TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,subagent_id TEXT,run_id TEXT,child_thread_id TEXT,status TEXT,started_at ANY,completed_at ANY) STRICT;
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,role TEXT,run_id TEXT,created_at ANY,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES ('t','p','main','codex','{}');
        INSERT INTO orchestration_v2_projection_messages VALUES ('t','user','current','1970-01-01T00:00:10Z','{}');
        INSERT INTO orchestration_v2_projection_provider_turns VALUES
          ('t','completed',7999,90000,NULL),('t','completed',11000,14000,NULL);
        INSERT INTO orchestration_v2_projection_subagents VALUES
          ('t','parent','current','child','completed',11000,13000),
          ('child','grandchild','nested',NULL,' Running ',12000,' '),
          ('t','old','previous',NULL,'completed',7999,99000),
          ('t','stale','previous',NULL,'running',7000,NULL),
          ('t','closed','current',NULL,'running',11000,12000);
    "#)?;
    let mut agg = TelemetryAggregator::new(paths);
    let active = serde_json::to_value(agg.aggregate_thread(Some("t"))?)?;
    assert_eq!(active["isRunning"], false);
    let runtime = &active["taskRuntime"];
    assert_eq!(runtime["mainRunning"], false);
    assert_eq!(runtime["isRunning"], true);
    assert_eq!(runtime["activeSubagentCount"], 2);
    assert_eq!(runtime["startedAtMs"], 10000);
    assert!(runtime["elapsedMs"].as_u64().is_some_and(|ms| ms > 0));
    assert_eq!(runtime["completedAtMs"], json!(null));

    conn.execute("UPDATE orchestration_v2_projection_subagents SET completed_at=16000 WHERE subagent_id='grandchild'", [])?;
    let previous = agg.aggregate_thread(Some("t"))?.task_runtime;
    assert!(previous.is_running);
    assert_eq!(previous.active_subagent_count, 1);
    assert_eq!(previous.completed_at_ms, None);
    conn.execute("UPDATE orchestration_v2_projection_subagents SET completed_at=18000 WHERE subagent_id='stale'", [])?;
    let done = serde_json::to_value(agg.aggregate_thread(Some("t"))?)?;
    assert_eq!(
        done["taskRuntime"],
        json!({
            "mainRunning":false, "isRunning":false, "activeSubagentCount":0,
            "startedAtMs":10000, "completedAtMs":16000, "elapsedMs":6000
        })
    );
    // Numeric completion in a payload must also stop a stale "running" turn.
    conn.execute_batch(
        r#"
        INSERT INTO orchestration_v2_projection_provider_turns VALUES
          ('t','running',NULL,NULL,'{"startedAt":17000,"completedAt":19000}');
    "#,
    )?;
    let final_task = agg.aggregate_thread(Some("t"))?.task_runtime;
    assert!(!final_task.main_running && !final_task.is_running);
    assert_eq!(final_task.completed_at_ms, Some(19000));
    assert_eq!(final_task.elapsed_ms, Some(9000));
    drop(agg);
    drop(conn);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn only_human_messages_start_the_task_and_elapsed_tracks_the_clock() -> TestResult {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,role TEXT,message_id TEXT,run_id TEXT,created_at ANY,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES
          ('t','user','a','previous',1000,'{}'),
          ('t','user','b','now',10000,'{"createdBy":"user","text":"Delegated task by hand","delegatedCompletion":false}'),
          ('t','user','c','now','12000','{"delegatedCompletion":null}'),
          ('t','user','d','other',13000,'{"createdBy":"agent"}'),
          ('t','user','e','other',14000,'{"delegatedCompletion":{}}'),
          ('t','user','f','other',15000,'{"delegatedCompletion":0}'),
          ('t','user','g','other',16000,'{"text":"  Delegated task completed"}'),
          ('t','assistant','h','other',17000,NULL),
          ('other','user','i','other',18000,NULL);
        WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<25)
        INSERT INTO orchestration_v2_projection_messages
          SELECT 't','user','notice','other',20000+n,'{"delegatedCompletion":true}' FROM seq;
    "#)?;
    let read = |now| compute_task_runtime(&conn, "t", true, &[], &[], now);
    let running = read(19000)?;
    assert!(running.main_running && running.is_running);
    assert_eq!(running.started_at_ms, Some(10000));
    assert_eq!(running.completed_at_ms, None);
    assert_eq!(running.elapsed_ms, Some(9000));
    assert_eq!(read(20000)?.elapsed_ms, Some(10000));
    assert_eq!(read(9999)?.elapsed_ms, Some(0));
    Ok(())
}

#[test]
fn run_start_before_recent_twenty_is_scoped_to_thread_and_human_role() -> TestResult {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,role TEXT,run_id TEXT,created_at INTEGER,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES
          ('other','user','r',1,NULL), ('t','assistant','r',2,NULL),
          ('t','user','r',3,'{"createdBy":"agent"}'),('t','user','r',4,'{"text":"Delegated task returned"}'),
          ('t','user','r',5000,'malformed');
        WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<25)
        INSERT INTO orchestration_v2_projection_messages
          SELECT 't','user','r',10000+n,NULL FROM seq;
    "#)?;
    let result = compute_task_runtime(&conn, "t", false, &[], &[], 20000)?;
    assert_eq!(result.started_at_ms, Some(5000));
    assert_eq!(result.elapsed_ms, None);
    Ok(())
}

#[test]
fn payload_only_messages_use_run_id_and_skew_when_scoping_subagents() -> TestResult {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,role TEXT,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES
          ('t','user','{"runId":" r ","createdAt":"1970-01-01T08:00:10+08:00"}'),
          ('t','user','{"runId":"r","createdAt":12000}');
        CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,run_id TEXT,status TEXT,started_at ANY,completed_at ANY) STRICT;
        INSERT INTO orchestration_v2_projection_subagents VALUES
          ('t',NULL,'running',7999,NULL), ('t',NULL,'running',8000,NULL),
          ('t',NULL,'running',NULL,NULL), ('t','r',' running ',NULL,NULL),
          ('t','r','running',7000,NULL), ('t','old','running',12500,NULL);
    "#)?;
    let subs = load_subagent_rows(&conn, "t")?
        .into_iter()
        .map(|row| SubagentSummary {
            subagent_id: row.subagent_id,
            run_id: row.run_id,
            child_thread_id: row.child_thread_id,
            driver: row.driver,
            status: row.status,
            started_at: row.started_at,
            completed_at: row.completed_at,
        })
        .collect::<Vec<_>>();
    let result = compute_task_runtime(&conn, "t", false, &subs, &[], 16000)?;
    assert_eq!(result.started_at_ms, Some(10000));
    assert!(!result.main_running && result.is_running);
    assert_eq!(result.active_subagent_count, 6);
    assert_eq!(result.elapsed_ms, Some(6000));
    let mut finished = subs;
    for sub in &mut finished {
        sub.completed_at = Some(
            match (sub.started_at.as_deref(), sub.run_id.as_deref()) {
                (Some("8000"), _) => "18000",
                (None, Some("r")) => "17000",
                (Some("12500"), _) => "16000",
                _ => "99000",
            }
            .to_owned(),
        );
    }
    let done = compute_task_runtime(&conn, "t", false, &finished, &[], 100000)?;
    assert_eq!(done.completed_at_ms, Some(18000));
    Ok(())
}

#[test]
fn agent_wakeup_keeps_human_task_clock_until_later_child_finishes() -> TestResult {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,role TEXT,run_id TEXT,created_at INTEGER,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES
          ('t','user','ordinal:126',10000,'{"createdBy":"user"}'),
          ('t','user','ordinal:127',16000,'{"createdBy":"agent"}');
    "#)?;
    let first = SubagentSummary {
        subagent_id: Some("A".to_owned()),
        run_id: Some("ordinal:126".to_owned()),
        child_thread_id: None,
        driver: None,
        status: Some("completed".to_owned()),
        started_at: Some("11000".to_owned()),
        completed_at: Some("15000".to_owned()),
    };
    let second = SubagentSummary {
        subagent_id: Some("B".to_owned()),
        run_id: Some("ordinal:127".to_owned()),
        status: Some("running".to_owned()),
        started_at: Some("17000".to_owned()),
        completed_at: None,
        ..first.clone()
    };
    let mut subs = [first, second];
    for status in [
        "running",
        "starting",
        "pending",
        "waiting",
        "queued",
        " IN_PROGRESS ",
    ] {
        subs[1].status = Some(status.to_owned());
        let active = compute_task_runtime(&conn, "t", false, &subs, &[], 25000)?;
        assert_eq!(active.started_at_ms, Some(10000));
        assert!(active.is_running);
        assert_eq!(active.active_subagent_count, 1);
        assert_eq!(active.completed_at_ms, None);
        assert_eq!(active.elapsed_ms, Some(15000));
    }
    subs[1].status = Some("completed".to_owned());
    subs[1].completed_at = Some("27000".to_owned());
    let done = compute_task_runtime(&conn, "t", false, &subs, &[], 30000)?;
    assert!(!done.is_running);
    assert_eq!(done.active_subagent_count, 0);
    assert_eq!(done.completed_at_ms, Some(27000));
    assert_eq!(done.elapsed_ms, Some(17000));
    subs[1].started_at = None;
    let unrelated = compute_task_runtime(&conn, "t", false, &subs, &[], 30000)?;
    assert_eq!(unrelated.completed_at_ms, Some(15000));
    subs[1].run_id = Some("ordinal:126".to_owned());
    let matching = compute_task_runtime(&conn, "t", false, &subs, &[], 30000)?;
    assert_eq!(matching.completed_at_ms, Some(27000));
    Ok(())
}

#[test]
fn missing_or_nonhuman_messages_fall_back_to_latest_turn_columns_or_payload() -> TestResult {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_provider_turns(thread_id TEXT,started_at ANY,completed_at ANY,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_provider_turns VALUES
          ('t',11000,13000,NULL), ('t',8000,19000,NULL), ('other',22000,23000,NULL);
    "#)?;
    let read = || -> t3_core::T3Result<_> {
        let turns = load_provider_turns(&conn, "t")?
            .iter()
            .filter_map(|row| {
                TurnTiming::from_row(row, parse_json_opt(row.payload_json.as_deref()).as_ref())
            })
            .collect::<Vec<_>>();
        compute_task_runtime(&conn, "t", false, &[], &turns, 30000)
    };
    let first = read()?;
    assert_eq!(first.started_at_ms, Some(11000));
    assert_eq!(first.completed_at_ms, Some(13000));
    assert_eq!(first.elapsed_ms, Some(2000));
    conn.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,role TEXT,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES ('t','user','{"createdBy":"agent","createdAt":25000}');
        INSERT INTO orchestration_v2_projection_provider_turns VALUES
          ('t','bad',NULL,'{"startedAt":"20000","completedAt":22000}'),
          ('t',18000,23000,NULL), ('t',19999,19000,NULL);
    "#)?;
    let last = read()?;
    assert_eq!(last.started_at_ms, Some(20000));
    assert_eq!(last.completed_at_ms, Some(23000));
    assert_eq!(last.elapsed_ms, Some(3000));
    Ok(())
}

#[test]
fn missing_columns_and_missing_timestamps_leave_timing_unknown() -> TestResult {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,created_at INTEGER) STRICT;")?;
    let empty = compute_task_runtime(&conn, "t", true, &[], &[], 20000)?;
    assert!(empty.is_running && empty.main_running);
    assert_eq!(empty.started_at_ms, None);
    assert_eq!(empty.elapsed_ms, None);
    conn.execute_batch("ALTER TABLE orchestration_v2_projection_messages ADD COLUMN role TEXT;
        INSERT INTO orchestration_v2_projection_messages VALUES ('t',10000,'user'),('t',12000,'user');")?;
    let latest = compute_task_runtime(&conn, "t", false, &[], &[], 20000)?;
    assert_eq!(latest.started_at_ms, Some(12000));
    assert_eq!(latest.completed_at_ms, None);
    assert_eq!(latest.elapsed_ms, None);
    Ok(())
}

#[test]
fn task_runtime_keeps_timing_for_pending_subagent_and_active_thread_run() -> TestResult {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(
        "CREATE TABLE orchestration_v2_projection_messages(message_id TEXT, thread_id TEXT, role TEXT, run_id TEXT, created_at ANY, payload_json TEXT) STRICT;
         INSERT INTO orchestration_v2_projection_messages VALUES ('m1','t','user','r1','10000',NULL);",
    )?;
    let waiting_sub = SubagentSummary {
        subagent_id: Some("s1".to_owned()),
        run_id: Some("r1".to_owned()),
        driver: None,
        child_thread_id: None,
        status: Some("waiting".to_owned()),
        started_at: Some("11000".to_owned()),
        completed_at: None,
    };
    let rt = compute_task_runtime(&conn, "t", false, &[waiting_sub], &[], 25000)?;
    assert!(rt.is_running);
    assert_eq!(rt.active_subagent_count, 1);
    assert_eq!(rt.elapsed_ms, Some(15000));

    conn.execute_batch(
        "CREATE TABLE orchestration_v2_projection_runs (run_id TEXT, thread_id TEXT, status TEXT) STRICT;
         INSERT INTO orchestration_v2_projection_runs VALUES ('r1', 't', 'running');",
    )?;
    for status in [
        "running",
        "starting",
        "queued",
        "preparing",
        "waiting",
        "pending",
    ] {
        conn.execute(
            "UPDATE orchestration_v2_projection_runs SET status=?1",
            [status],
        )?;
        let run_rt = compute_task_runtime(&conn, "t", false, &[], &[], 32000)?;
        assert!(run_rt.is_running);
        assert_eq!(run_rt.elapsed_ms, Some(22000));
        assert_eq!(run_rt.completed_at_ms, None);
    }
    Ok(())
}
