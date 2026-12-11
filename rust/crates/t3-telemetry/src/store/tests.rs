//! Core aggregation, reader deduplication, AGY double-count guard, and rate-refresh tests.

use super::*;
use crate::jsonl_tail::JsonlFormat;
use crate::protobuf::{encode_bytes_field, encode_varint_field};
use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::{T3Error, T3Result};

pub(super) fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!(
        "t3-tel-store-{label}-{}-{nanos}",
        std::process::id()
    ))
}

pub(super) fn encode_ts(sec: u64) -> Vec<u8> {
    encode_varint_field(1, sec)
}

#[test]
fn missing_sqlite_returns_empty_and_never_creates_file() -> T3Result<()> {
    let root = unique_temp_dir("missing");
    let missing_db = root.join("nonexistent-statev2.sqlite");
    assert!(!missing_db.exists());

    let paths = TelemetryPaths {
        statev2_db: missing_db.clone(),
        model_rates_path: root.join("usage-model-rates.json"),
        muse_sessions_root: root.join("muse"),
        muse_index_db: root.join("muse-index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: root.join("agy"),
        devin_sessions_db: root.join("devin.db"),
    };

    let mut agg = TelemetryAggregator::new(paths);
    let snap = agg.aggregate_thread(Some("thread-none"))?;
    assert!(!snap.ok);
    assert_eq!(snap.source, "empty");
    assert!(agg.list_projects()?.is_empty());
    assert!(!missing_db.exists());
    Ok(())
}

#[test]
fn readonly_aggregator_combines_statev2_agy_protobuf_and_subagents() -> T3Result<()> {
    let root = unique_temp_dir("full");
    fs::create_dir_all(&root)?;

    let state_db_path = root.join("statev2.sqlite");
    let conv_id = "11111111-2222-3333-4444-555555555555";
    let agy_conv_dir = root
        .join("agy")
        .join("acct1")
        .join("antigravity-acp")
        .join("conversations");
    fs::create_dir_all(&agy_conv_dir)?;
    let agy_db_path = agy_conv_dir.join(format!("{conv_id}.db"));

    // 1. Create AGY conversation DB with one step_type=15 protobuf inference step.
    {
        let conn = Connection::open(&agy_db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB);",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let mut usage = Vec::new();
        usage.extend_from_slice(&encode_varint_field(2, 1_000)); // uncached
        usage.extend_from_slice(&encode_varint_field(5, 4_000)); // cache_read
        usage.extend_from_slice(&encode_varint_field(4, 0)); // cache_write
        usage.extend_from_slice(&encode_varint_field(3, 200)); // output_total
        usage.extend_from_slice(&encode_varint_field(9, 100)); // reasoning
        usage.extend_from_slice(&encode_varint_field(10, 150)); // visible_out => max(200, 250) = 250

        let model_msg = encode_bytes_field(12, b"gemini-4-neon");
        let mut meta = Vec::new();
        meta.extend_from_slice(&encode_bytes_field(1, &encode_ts(1_760_000_000)));
        meta.extend_from_slice(&encode_bytes_field(6, &encode_ts(1_760_000_001)));
        meta.extend_from_slice(&encode_bytes_field(7, &encode_ts(1_760_000_003)));
        meta.extend_from_slice(&encode_bytes_field(9, &usage));
        meta.extend_from_slice(&encode_bytes_field(24, &model_msg));

        conn.execute(
            "INSERT INTO steps (idx, step_type, metadata) VALUES (1, 15, ?1)",
            [meta],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }

    // 2. Create statev2.sqlite with main thread (AGY) + child subagent (claude sqlite-fallback).
    {
        let conn = Connection::open(&state_db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE projection_projects (
                project_id TEXT PRIMARY KEY,
                title TEXT,
                workspace_root TEXT,
                updated_at TEXT
            );
            CREATE TABLE orchestration_v2_projection_threads (
                thread_id TEXT PRIMARY KEY,
                project_id TEXT,
                title TEXT,
                default_provider TEXT,
                updated_at TEXT,
                archived_at TEXT,
                deleted_at TEXT,
                payload_json TEXT
            );
            CREATE TABLE orchestration_v2_projection_provider_sessions (
                thread_id TEXT,
                provider TEXT,
                driver TEXT,
                model TEXT,
                status TEXT,
                updated_at TEXT
            );
            CREATE TABLE orchestration_v2_projection_provider_threads (
                thread_id TEXT,
                provider_thread_id TEXT,
                driver TEXT,
                updated_at TEXT,
                payload_json TEXT
            );
            CREATE TABLE orchestration_v2_projection_provider_turns (
                thread_id TEXT,
                status TEXT,
                started_at TEXT,
                completed_at TEXT,
                payload_json TEXT
            );
            CREATE TABLE orchestration_v2_projection_subagents (
                thread_id TEXT,
                subagent_id TEXT,
                run_id TEXT,
                driver TEXT,
                child_thread_id TEXT,
                status TEXT,
                started_at TEXT,
                completed_at TEXT
            );",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        conn.execute(
            "INSERT INTO projection_projects VALUES ('proj-1', 'T3 Hub', ?1, '2026-11-16T10:00:00Z')",
            [root.to_string_lossy().to_string()],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES \
             ('main-t', 'proj-1', 'Main Task', 'antigravity', '2026-11-16T10:05:00Z', NULL, NULL, ?1)",
            [r#"{"modelSelection":{"provider":"antigravity","model":"gemini-4-neon"},"branch":"main"}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES \
             ('child-t', 'proj-1', 'Subagent', 'claude', '2026-11-16T10:04:00Z', NULL, NULL, ?1)",
            [r#"{"modelSelection":{"provider":"claude","model":"claude-sonnet-4"}}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        // Reference the same AGY convId in BOTH provider_threads AND provider_turns to test dedup.
        let pt_payload = format!(r#"{{"nativeThreadRef":{{"nativeId":"{conv_id}:turn0"}}}}"#);
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads VALUES \
             ('main-t', 'pt-1', 'antigravity', '2026-11-16T10:05:00Z', ?1)",
            [pt_payload],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let turn_payload = format!(
            r#"{{"driver":"antigravity","nativeTurnRef":{{"driver":"antigravity","nativeId":"{conv_id}:turn1"}},"turnTokenUsage":{{"inputTokens":5000,"cachedInputTokens":4000,"outputTokens":250}}}}"#
        );
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
             ('main-t', 'completed', '2026-11-16T10:00:00Z', '2026-11-16T10:00:05Z', ?1)",
            [turn_payload],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        // Child thread turn using sqlite-fallback.
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
             ('child-t', 'completed', '2026-11-16T10:01:00Z', '2026-11-16T10:01:02Z', ?1)",
            [r#"{"driver":"claude","turnTokenUsage":{"inputTokens":2000,"cachedInputTokens":1000,"outputTokens":100}}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        conn.execute(
            "INSERT INTO orchestration_v2_projection_subagents VALUES \
             ('main-t', 'sub-1', 'run-1', 'claude', 'child-t', 'completed', '2026-11-16T10:01:00Z', '2026-11-16T10:01:02Z')",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }

    let paths = TelemetryPaths {
        statev2_db: state_db_path,
        model_rates_path: root.join("usage-model-rates.json"),
        muse_sessions_root: root.join("muse"),
        muse_index_db: root.join("muse-index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: root.join("agy"),
        devin_sessions_db: root.join("devin.db"),
    };

    let mut agg = TelemetryAggregator::new(paths);
    let projects = agg.list_projects()?;
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].title, "T3 Hub");

    let snap = agg.aggregate_thread(Some("main-t"))?;
    assert!(snap.ok);
    assert_eq!(snap.source, "native");
    assert_eq!(snap.provider.as_deref(), Some("antigravity"));
    assert_eq!(snap.model.as_deref(), Some("gemini-4-neon"));
    // AGY convId was referenced twice, must be counted only once: 1000 uncached + 4000 cached, 250 output.
    assert_eq!(snap.uncached, 1_000);
    assert_eq!(snap.cached, 4_000);
    assert_eq!(snap.output, 250);
    // Direct match (5000 == 1000 + 4000) keeps 4000/5000 = 0.8 cache rate without double-subtraction.
    assert_eq!(snap.turn_cache_rate, Some(0.8));
    // Subagent aggregated cleanly.
    assert_eq!(snap.subagent_count, 1);
    assert_eq!(snap.subagent_input, 2_000);
    assert_eq!(snap.subagent_cached, 1_000);
    assert_eq!(snap.subagent_output, 100);
    assert_eq!(snap.combined_tokens, 5_250 + 2_100);

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn devin_session_reader_deduplicates_request_id() -> T3Result<()> {
    let root = unique_temp_dir("devin");
    fs::create_dir_all(&root)?;
    let devin_db = root.join("sessions.db");
    {
        let conn = Connection::open(&devin_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT);
             CREATE TABLE message_nodes (row_id INTEGER PRIMARY KEY, session_id TEXT, created_at TEXT, chat_message TEXT);",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO sessions VALUES ('dev-1', 'claude-opus-5-5')",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let msg = r#"{"role":"assistant","metadata":{"request_id":"req-1","created_at":"2026-11-16T10:00:05Z","metrics":{"input_tokens":500,"cache_read_tokens":1500,"cache_creation_tokens":100,"output_tokens":120,"total_time_ms":2000,"ttft_ms":500}}}"#;
        // Insert duplicate rows with identical request_id.
        conn.execute(
            "INSERT INTO message_nodes VALUES (1, 'dev-1', '2026-11-16T10:00:05Z', ?1)",
            [msg],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO message_nodes VALUES (2, 'dev-1', '2026-11-16T10:00:05Z', ?1)",
            [msg],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }

    let summary = read_devin_session_db(&devin_db, "dev-1", None, None)?
        .ok_or_else(|| T3Error::Other("expected devin summary".to_owned()))?;
    assert_eq!(summary.step_count, 1);
    assert_eq!(summary.uncached, 500);
    assert_eq!(summary.cached, 1_500);
    assert_eq!(summary.cache_write, 100);
    assert_eq!(summary.output, 120);
    assert_eq!(summary.last_decode_tps, Some(80.0));

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn agy_legacy_double_count_guard_subtracts_cached_when_doubled() -> T3Result<()> {
    let root = unique_temp_dir("agy-legacy");
    fs::create_dir_all(&root)?;
    let state_db = root.join("statev2.sqlite");
    {
        let conn = Connection::open(&state_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE orchestration_v2_projection_threads (
                thread_id TEXT PRIMARY KEY,
                project_id TEXT,
                title TEXT,
                default_provider TEXT,
                updated_at TEXT,
                payload_json TEXT
            );
            CREATE TABLE orchestration_v2_projection_provider_turns (
                thread_id TEXT,
                status TEXT,
                started_at TEXT,
                completed_at TEXT,
                payload_json TEXT
            );",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES \
             ('agy-leg', 'p1', 'Legacy', 'antigravity', '2026-11-16T10:00:00Z', '{}')",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        // Legacy doubled inputTokens = 9000 with cachedInputTokens = 4000 => adjusted input = 5000, uncached = 1000.
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
             ('agy-leg', 'completed', '2026-11-16T10:00:00Z', '2026-11-16T10:00:02Z', ?1)",
            [r#"{"driver":"antigravity","turnTokenUsage":{"inputTokens":9000,"cachedInputTokens":4000,"outputTokens":100}}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }

    let paths = TelemetryPaths {
        statev2_db: state_db,
        model_rates_path: root.join("rates.json"),
        muse_sessions_root: root.join("muse"),
        muse_index_db: root.join("muse-index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: root.join("agy"),
        devin_sessions_db: root.join("devin.db"),
    };
    let mut agg = TelemetryAggregator::new(paths);
    let snap = agg.aggregate_thread(Some("agy-leg"))?;
    assert!(snap.ok);
    assert_eq!(snap.source, "sqlite-fallback");
    assert_eq!(snap.uncached, 1_000);
    assert_eq!(snap.cached, 4_000);
    assert_eq!(snap.input, 5_000);
    assert_eq!(snap.turn_cache_rate, Some(0.8));

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn telemetry_aggregator_reprices_cached_jsonl_when_rates_file_refreshes_on_disk() -> T3Result<()> {
    let root = unique_temp_dir("p21-rates-disk");
    fs::create_dir_all(&root)?;
    let rates_path = root.join("usage-model-rates.json");
    let muse_log = root.join("session.jsonl");

    fs::write(
        &rates_path,
        r#"{"custom-refresh-model":{"input_cost_per_token":0.000002,"output_cost_per_token":0.000004}}"#,
    )?;
    fs::write(
        &muse_log,
        concat!(
            r#"{"recorded_at":1760000000000000,"payload":{"event":{"kind":"model_completed","model":"custom-refresh-model","usage":{"input_tokens":1000000,"output_tokens":500000}}}}"#,
            "\n"
        ),
    )?;

    let paths = TelemetryPaths {
        statev2_db: root.join("statev2.sqlite"),
        model_rates_path: rates_path.clone(),
        muse_sessions_root: root.join("muse"),
        muse_index_db: root.join("muse-index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: root.join("agy"),
        devin_sessions_db: root.join("devin.db"),
    };
    let mut agg = TelemetryAggregator::new(paths);

    let first = agg
        .tail_jsonl(&muse_log, JsonlFormat::Muse, None)?
        .ok_or_else(|| T3Error::Other("expected first summary".to_owned()))?;
    // 1M * $2/1M + 0.5M * $4/1M = $4.0
    assert!((first.usd - 4.0).abs() < 1e-9);

    // Atomically replace rates file on disk with new pricing (different inode & length).
    let rates_tmp = root.join("usage-model-rates.json.new");
    fs::write(
        &rates_tmp,
        r#"{"document":{"custom-refresh-model":{"input_cost_per_token":0.000008,"output_cost_per_token":0.000016}}}"#,
    )?;
    fs::rename(&rates_tmp, &rates_path)?;

    let second = agg
        .tail_jsonl(&muse_log, JsonlFormat::Muse, None)?
        .ok_or_else(|| T3Error::Other("expected second summary".to_owned()))?;
    // 1M * $8/1M + 0.5M * $16/1M = $16.0
    assert!((second.usd - 16.0).abs() < 1e-9);

    let _ = fs::remove_dir_all(&root);
    Ok(())
}
