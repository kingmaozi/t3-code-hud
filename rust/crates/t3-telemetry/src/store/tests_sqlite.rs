//! Security anchoring, mixed-session deduplication, zero-SHM, SQL blob bounds,
//! and read-only SQLite PRAGMA audit tests.

use super::paths::{find_antigravity_conv_db, find_muse_session_jsonl_guarded};
use super::ro_vfs::{STRICT_RO_VFS_NAME, ensure_strict_ro_vfs_registered};
use super::sqlite::{open_readonly_sqlite_with_mode, sidecar_path};
use super::tests::unique_temp_dir;
use super::*;
use crate::protobuf::{MAX_PROTO_BYTES, encode_bytes_field, encode_varint_field};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::Path;
use t3_core::{T3Error, T3Result, sha256_hex};

fn query_pragma_i64(conn: &Connection, pragma: &str) -> T3Result<i64> {
    conn.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))
        .map_err(|err| T3Error::Sqlite(err.to_string()))
}

fn file_fingerprint(path: &Path) -> T3Result<(u64, String)> {
    let bytes = fs::read(path)?;
    let len = u64::try_from(bytes.len()).unwrap_or(0);
    Ok((len, sha256_hex(&bytes)))
}

fn wal_trio_fingerprints(db_path: &Path) -> T3Result<[(u64, String); 3]> {
    Ok([
        file_fingerprint(db_path)?,
        file_fingerprint(&sidecar_path(db_path, "-wal"))?,
        file_fingerprint(&sidecar_path(db_path, "-shm"))?,
    ])
}

#[test]
fn rejects_invalid_telemetry_ids_cross_profile_agy_and_muse_symlink_escapes() -> T3Result<()> {
    // 1. Strict ID validation regex ^[A-Za-z0-9._-]{1,128}$ rejecting /, \, .., \0.
    for valid in [
        "11111111-2222-3333-4444-555555555555",
        "sess_01.alpha-2",
        "a",
    ] {
        assert!(is_safe_telemetry_id(valid), "expected valid id: {valid:?}");
    }
    let too_long = "a".repeat(129);
    for invalid in [
        "",
        ".",
        "..",
        "../escape",
        "foo/../bar",
        "foo/bar",
        "foo\\bar",
        "foo..bar",
        "abc\0def",
        "bad space",
        too_long.as_str(),
    ] {
        assert!(
            !is_safe_telemetry_id(invalid),
            "expected invalid id rejection: {invalid:?}"
        );
    }

    let root = unique_temp_dir("p20-anchors");
    let muse_sessions = root.join("muse_sessions");
    let agy_root = root.join("agy");
    let outside_dir = root.join("outside");
    fs::create_dir_all(&muse_sessions)?;
    fs::create_dir_all(&outside_dir)?;

    // 2. AGY profile scoping: when provider_instance_id is specified, NEVER blind-scan other profiles.
    let conv_id = "22222222-3333-4444-5555-666666666666";
    let prof_a_dir = agy_root
        .join("profile-a")
        .join("antigravity-acp")
        .join("conversations");
    let prof_b_dir = agy_root
        .join("profile-b")
        .join("antigravity-acp")
        .join("conversations");
    fs::create_dir_all(&prof_a_dir)?;
    fs::create_dir_all(&prof_b_dir)?;
    let db_a = prof_a_dir.join(format!("{conv_id}.db"));
    let db_b = prof_b_dir.join(format!("{conv_id}.db"));
    fs::write(&db_a, b"dummy-a")?;

    let paths = TelemetryPaths {
        statev2_db: root.join("statev2.sqlite"),
        model_rates_path: root.join("rates.json"),
        muse_sessions_root: muse_sessions.clone(),
        muse_index_db: root.join("session-index.db"),
        codex_sessions_root: root.join("codex"),
        agy_providers_root: agy_root,
        devin_sessions_db: root.join("devin.db"),
    };

    // Illegal convId is always rejected.
    assert_eq!(
        find_antigravity_conv_db(&paths, "../escape", Some("profile-a")),
        None
    );
    // Illegal profileId is always rejected.
    assert_eq!(
        find_antigravity_conv_db(&paths, conv_id, Some("../outside")),
        None
    );
    // Requesting profile-b when only profile-a exists MUST return None (no cross-profile steal).
    assert_eq!(
        find_antigravity_conv_db(&paths, conv_id, Some("profile-b")),
        None
    );
    // Once profile-b exists, requesting profile-b resolves strictly to profile-b, not profile-a.
    fs::write(&db_b, b"dummy-b")?;
    let found_b = find_antigravity_conv_db(&paths, conv_id, Some("profile-b"));
    assert!(found_b.as_ref().is_some_and(|p| p.ends_with(format!(
        "profile-b/antigravity-acp/conversations/{conv_id}.db"
    ))));

    // 3. Muse session-index.db path anchoring via SafePathGuard (reject outside path & symlink).
    let outside_jsonl = outside_dir.join("secret.jsonl");
    fs::write(
        &outside_jsonl,
        "{\"recorded_at\":1760000000000000,\"payload\":{\"event\":{\"kind\":\"model_completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}}\n",
    )?;

    let inside_good_dir = muse_sessions
        .join("2026")
        .join("11")
        .join("17")
        .join("good-sess");
    fs::create_dir_all(&inside_good_dir)?;
    let inside_good_jsonl = inside_good_dir.join("session.jsonl");
    fs::write(&inside_good_jsonl, "{}\n")?;

    #[cfg(unix)]
    let symlink_jsonl = {
        let link_dir = muse_sessions.join("symlink-sess");
        fs::create_dir_all(&link_dir)?;
        let link_path = link_dir.join("session.jsonl");
        std::os::unix::fs::symlink(&outside_jsonl, &link_path)?;
        link_path
    };

    {
        let conn =
            Connection::open(&paths.muse_index_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE sessions (session_id TEXT PRIMARY KEY, session_log_path TEXT);",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO sessions VALUES ('outside-sess', ?1)",
            [outside_jsonl.to_string_lossy().to_string()],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO sessions VALUES ('good-sess', ?1)",
            [inside_good_jsonl.to_string_lossy().to_string()],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        #[cfg(unix)]
        conn.execute(
            "INSERT INTO sessions VALUES ('symlink-sess', ?1)",
            [symlink_jsonl.to_string_lossy().to_string()],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }

    // Illegal nativeId rejected.
    assert!(find_muse_session_jsonl_guarded(&paths, "../escape").is_none());
    // Outside session_log_path rejected.
    assert!(find_muse_session_jsonl_guarded(&paths, "outside-sess").is_none());
    // Symlink pointing outside muse_sessions_root rejected.
    #[cfg(unix)]
    assert!(find_muse_session_jsonl_guarded(&paths, "symlink-sess").is_none());
    // Regular non-symlink file inside muse_sessions_root accepted.
    assert!(find_muse_session_jsonl_guarded(&paths, "good-sess").is_some());

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn same_driver_mixed_native_and_missing_log_sessions_both_counted_without_drop() -> T3Result<()> {
    let root = unique_temp_dir("p21-dedup");
    let codex_dir = root.join("codex").join("2026").join("11");
    fs::create_dir_all(&codex_dir)?;

    // Session A has a readable native Codex JSONL log.
    let sess_a_jsonl = codex_dir.join("rollout-codex-sess-a.jsonl");
    let sess_a_content = concat!(
        r#"{"timestamp":"2026-11-16T10:00:00.000Z","type":"event_msg","payload":{"type":"task_started","thread_settings":{"model":"gpt-6.2-sol"}}}"#,
        "\n",
        r#"{"timestamp":"2026-11-16T10:00:02.000Z","type":"token_usage_record","payload":{"usage":{"input_tokens":1500,"cached_input_tokens":500,"cache_write_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":20}}}"#,
        "\n"
    );
    fs::write(&sess_a_jsonl, sess_a_content)?;

    // Session B (SAME driver: "codex") has NO native JSONL log on disk; its usage only lives in provider_turns.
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
            CREATE TABLE orchestration_v2_projection_provider_sessions (
                thread_id TEXT, provider TEXT, driver TEXT, model TEXT, status TEXT, updated_at TEXT
            );
            INSERT INTO orchestration_v2_projection_provider_sessions VALUES
                ('mixed-codex', 'opencode', 'opencode', 'old-model', 'running', '2026-11-16T10:06:00Z');
            CREATE TABLE orchestration_v2_projection_provider_threads (
                thread_id TEXT,
                provider_thread_id TEXT,
                driver TEXT,
                updated_at TEXT,
                payload_json TEXT
            );
            CREATE TABLE orchestration_v2_projection_provider_turns (
                thread_id TEXT,
                provider_turn_id TEXT,
                provider_thread_id TEXT,
                status TEXT,
                started_at TEXT,
                completed_at TEXT,
                payload_json TEXT
            );",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES \
             ('mixed-codex', 'p1', 'Mixed Codex', 'codex', '2026-11-16T10:05:00Z', ?1)",
            [r#"{"activeProviderThreadId":"pt-b","modelSelection":{"provider":"codex","model":"gpt-6.2-sol"}}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads VALUES \
             ('mixed-codex', 'pt-a', 'codex', '2026-11-16T10:01:00Z', ?1)",
            [r#"{"nativeThreadRef":{"nativeId":"codex-sess-a"}}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads VALUES \
             ('mixed-codex', 'pt-b', 'codex', '2026-11-16T10:03:00Z', ?1)",
            [r#"{"nativeThreadRef":{"nativeId":"codex-sess-b"}}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        // Turn for Session A (covered by native JSONL -> MUST be skipped, never double-counted).
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
             ('mixed-codex', 'turn-a1', 'pt-a', 'completed', '2026-11-16T10:00:00Z', '2026-11-16T10:00:02Z', ?1)",
            [r#"{"driver":"codex","providerThreadId":"pt-a","turnTokenUsage":{"inputTokens":1500,"cachedInputTokens":500,"outputTokens":100},"tokenUsage":{"usedTokens":9999,"updatedAt":"2026-11-16T10:07:00Z"}}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        // Turn for Session B (missing native JSONL -> MUST be included!).
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
             ('mixed-codex', 'turn-b1', 'pt-b', 'completed', '2026-11-16T10:02:00Z', '2026-11-16T10:02:04Z', ?1)",
            [r#"{"driver":"codex","providerThreadId":"pt-b","turnTokenUsage":{"inputTokens":3000,"cachedInputTokens":1000,"outputTokens":200,"reasoningTokens":40},"tokenUsage":{"usedTokens":3200,"updatedAt":"2026-11-16T10:02:04Z"}}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        // Duplicate row with identical provider_turn_id 'turn-b1' -> MUST be deduplicated.
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
             ('mixed-codex', 'turn-b1', 'pt-b', 'completed', '2026-11-16T10:02:00Z', '2026-11-16T10:02:04Z', ?1)",
            [r#"{"driver":"codex","providerThreadId":"pt-b","turnTokenUsage":{"inputTokens":3000,"cachedInputTokens":1000,"outputTokens":200,"reasoningTokens":40}}"#],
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
    let snap = agg.aggregate_thread(Some("mixed-codex"))?;
    assert!(snap.ok);
    assert_eq!(snap.source, "native");
    // Session A (native): uncached=1000, cached=500, output=100, reasoning=20
    // Session B (turn fallback, deduped): uncached=2000, cached=1000, output=200, reasoning=40
    assert_eq!(snap.uncached, 3_000);
    assert_eq!(snap.cached, 1_500);
    assert_eq!(snap.input, 4_500);
    assert_eq!(snap.output, 300);
    assert_eq!(snap.reasoning, 60);
    assert_eq!(snap.step_count, 2);
    let wire = serde_json::json!(&snap);
    assert_eq!(wire["provider"], "codex");
    assert_eq!(wire["model"], "gpt-6.2-sol");
    assert_eq!(wire["isRunning"], false);
    assert_eq!(wire["contextUsed"], 3200);
    assert_eq!(wire["contextCleared"], false);
    assert_eq!(wire["contextUpdatedMs"], 1_794_823_324_000_i64);

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn open_readonly_sqlite_never_creates_shm_in_source_directory() -> T3Result<()> {
    let root = unique_temp_dir("p22-zero-shm");
    fs::create_dir_all(&root)?;

    // Case 1: WAL-header DB with no active -wal and special URI chars ('#', '?', space) in filename.
    let wal_clean_db = root.join("ext #1?wal.sqlite");
    {
        let conn = Connection::open(&wal_clean_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT);
             INSERT INTO items VALUES (1, 'hello');
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }
    let clean_wal = sidecar_path(&wal_clean_db, "-wal");
    let clean_shm = sidecar_path(&wal_clean_db, "-shm");
    let _ = fs::remove_file(&clean_wal);
    let _ = fs::remove_file(&clean_shm);
    assert!(!clean_shm.exists());

    let opened = open_readonly_sqlite(&wal_clean_db)?
        .ok_or_else(|| T3Error::Other("expected Some(Connection)".to_owned()))?;
    let val: String = opened
        .query_row("SELECT val FROM items WHERE id = 1", [], |r| r.get(0))
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    assert_eq!(val, "hello");
    assert!(
        !clean_shm.exists(),
        "immutable open MUST NOT create -shm for WAL-header sqlite"
    );
    drop(opened);

    // Case 2: WAL-mode DB with non-empty -wal and deleted -shm MUST NOT create -shm in source dir.
    let writer_dir = root.join("writer");
    let readonly_probe_dir = root.join("probe");
    fs::create_dir_all(&writer_dir)?;
    fs::create_dir_all(&readonly_probe_dir)?;

    let src_db = writer_dir.join("active.sqlite");
    let probe_db = readonly_probe_dir.join("active.sqlite");
    let probe_wal = sidecar_path(&probe_db, "-wal");
    let probe_shm = sidecar_path(&probe_db, "-shm");
    {
        let conn = Connection::open(&src_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT);
             INSERT INTO kv VALUES ('a', '1');",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        let src_wal = sidecar_path(&src_db, "-wal");
        assert!(
            fs::metadata(&src_wal)?.len() > 0,
            "expected non-empty -wal while writer holds uncheckpointed frames"
        );
        fs::copy(&src_db, &probe_db)?;
        fs::copy(&src_wal, &probe_wal)?;
    }
    assert!(!probe_shm.exists());
    assert!(fs::metadata(&probe_wal)?.len() > 0);

    let res = open_readonly_sqlite(&probe_db);
    assert!(
        res.is_err(),
        "opening non-empty -wal without -shm must fail closed rather than creating -shm"
    );
    assert!(
        !probe_shm.exists(),
        "open_readonly_sqlite MUST NOT create -shm in source directory"
    );

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn antigravity_conv_db_skips_oversized_metadata_blob_via_sql_length_bound() -> T3Result<()> {
    let root = unique_temp_dir("p23-sql-blob");
    fs::create_dir_all(&root)?;
    let agy_db = root.join("conv.db");
    {
        let conn = Connection::open(&agy_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB);",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let mut usage = Vec::new();
        usage.extend_from_slice(&encode_varint_field(2, 500));
        usage.extend_from_slice(&encode_varint_field(3, 100));
        let small_meta = encode_bytes_field(9, &usage);

        let huge_blob = vec![0x78_u8; MAX_PROTO_BYTES + 256];
        conn.execute(
            "INSERT INTO steps (idx, step_type, metadata) VALUES (1, 15, ?1)",
            [small_meta],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO steps (idx, step_type, metadata) VALUES (2, 15, ?1)",
            [huge_blob],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }

    let summary = read_antigravity_conv_db(&agy_db, Some("gemini-4-neon"), None)?
        .ok_or_else(|| T3Error::Other("expected summary".to_owned()))?;
    assert_eq!(summary.step_count, 1);
    assert_eq!(summary.uncached, 500);
    assert_eq!(summary.output, 100);
    assert!(!summary.has_pending_unfinished_call_after_last_usage);

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn open_readonly_sqlite_enforces_hardened_pragmas_and_zero_writes_in_immutable_mode() -> T3Result<()>
{
    let root = unique_temp_dir("pragma-immutable");
    fs::create_dir_all(&root)?;
    let db_path = root.join("statev2.sqlite");

    {
        let writer = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        writer
            .execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT);
                 INSERT INTO items VALUES (1, 'immutable-ok');",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }

    let bytes_before = fs::read(&db_path)?;
    let (conn, opened_immutable) = open_readonly_sqlite_with_mode(&db_path)?
        .ok_or_else(|| T3Error::Other("expected Some((Connection, bool))".to_owned()))?;
    assert!(
        opened_immutable,
        "expected immutable=1 URI mode when no active -wal exists"
    );

    assert_eq!(query_pragma_i64(&conn, "query_only")?, 1);
    assert_eq!(query_pragma_i64(&conn, "busy_timeout")?, 5_000);
    assert_eq!(query_pragma_i64(&conn, "foreign_keys")?, 1);
    assert_eq!(query_pragma_i64(&conn, "cache_size")?, -64_000);

    let val: String = conn
        .query_row("SELECT val FROM items WHERE id = 1", [], |r| r.get(0))
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    assert_eq!(val, "immutable-ok");

    // Any write attempt MUST fail and leave database bytes and directory sidecars completely untouched.
    assert!(
        conn.execute("INSERT INTO items VALUES (2, 'forbidden')", [])
            .is_err()
    );
    assert!(conn.execute("CREATE TABLE evil (id INTEGER)", []).is_err());
    drop(conn);

    assert!(!sidecar_path(&db_path, "-wal").exists());
    assert!(!sidecar_path(&db_path, "-shm").exists());
    assert_eq!(
        fs::read(&db_path)?,
        bytes_before,
        "immutable read-only open must perform zero disk writes"
    );

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn open_readonly_sqlite_enforces_hardened_pragmas_and_zero_writes_in_active_wal_mode()
-> T3Result<()> {
    let root = unique_temp_dir("pragma-active-wal");
    fs::create_dir_all(&root)?;
    let db_path = root.join("active-statev2.sqlite");

    // Hold a live WAL writer with uncheckpointed frames so both -wal (non-empty) and -shm exist.
    let writer = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    writer
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT);
             INSERT INTO kv VALUES ('live', 'frame-1');",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

    let wal_path = sidecar_path(&db_path, "-wal");
    let shm_path = sidecar_path(&db_path, "-shm");
    assert!(
        fs::metadata(&wal_path)?.len() > 0,
        "expected non-empty -wal sidecar"
    );
    assert!(shm_path.is_file(), "expected existing -shm sidecar");

    let trio_before = wal_trio_fingerprints(&db_path)?;
    assert!(trio_before[1].0 > 0, "expected non-empty -wal bytes");
    assert!(trio_before[2].0 > 0, "expected non-empty -shm bytes");

    let (conn, opened_immutable) = open_readonly_sqlite_with_mode(&db_path)?
        .ok_or_else(|| T3Error::Other("expected Some((Connection, bool))".to_owned()))?;
    assert!(
        !opened_immutable,
        "expected non-immutable read-only mode when active -wal and -shm exist"
    );

    assert_eq!(query_pragma_i64(&conn, "query_only")?, 1);
    assert_eq!(query_pragma_i64(&conn, "busy_timeout")?, 5_000);
    assert_eq!(query_pragma_i64(&conn, "foreign_keys")?, 1);
    assert_eq!(query_pragma_i64(&conn, "cache_size")?, -64_000);

    // Live WAL frame must be visible strictly read-only.
    let val: String = conn
        .query_row("SELECT v FROM kv WHERE k = 'live'", [], |r| r.get(0))
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    assert_eq!(val, "frame-1");

    // Any write attempt MUST be blocked by strict RO VFS + SQLITE_OPEN_READ_ONLY + query_only=ON.
    assert!(
        conn.execute("INSERT INTO kv VALUES ('bad', 'write')", [])
            .is_err()
    );
    assert!(conn.execute("CREATE TABLE evil (id INTEGER)", []).is_err());

    // Confirm public entrypoint enforces the exact same PRAGMAs and reads live WAL frames.
    let pub_conn = open_readonly_sqlite(&db_path)?
        .ok_or_else(|| T3Error::Other("expected Some(Connection)".to_owned()))?;
    assert_eq!(query_pragma_i64(&pub_conn, "query_only")?, 1);
    assert_eq!(query_pragma_i64(&pub_conn, "busy_timeout")?, 5_000);
    assert_eq!(query_pragma_i64(&pub_conn, "foreign_keys")?, 1);
    assert_eq!(query_pragma_i64(&pub_conn, "cache_size")?, -64_000);
    let pub_val: String = pub_conn
        .query_row("SELECT v FROM kv WHERE k = 'live'", [], |r| r.get(0))
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    assert_eq!(pub_val, "frame-1");

    // Verify byte-for-byte zero change across .sqlite, -wal, and -shm while open and after close.
    assert_eq!(
        wal_trio_fingerprints(&db_path)?,
        trio_before,
        "active WAL+SHM read must not mutate .sqlite, -wal, or -shm while open"
    );

    drop(pub_conn);
    drop(conn);

    assert_eq!(
        wal_trio_fingerprints(&db_path)?,
        trio_before,
        "active WAL+SHM read and close must leave .sqlite, -wal, and -shm byte-for-byte unchanged"
    );

    // Confirm writer still sees exactly 1 row (zero writes occurred).
    let count: i64 = writer
        .query_row("SELECT COUNT(*) FROM kv", [], |r| r.get(0))
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    assert_eq!(count, 1);
    drop(writer);

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn open_readonly_sqlite_refuses_dirty_wal_recovery_without_modifying_sidecars() -> T3Result<()> {
    let root = unique_temp_dir("dirty-wal-zero-write");
    let writer_dir = root.join("writer");
    let zeroed_dir = root.join("zeroed-shm");
    let stale_dir = root.join("stale-shm");
    fs::create_dir_all(&writer_dir)?;
    fs::create_dir_all(&zeroed_dir)?;
    fs::create_dir_all(&stale_dir)?;

    let src_db = writer_dir.join("state.sqlite");
    let zeroed_db = zeroed_dir.join("state.sqlite");
    let stale_db = stale_dir.join("state.sqlite");
    {
        let writer = Connection::open(&src_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT);
                 INSERT INTO kv VALUES ('crash', 'unrecovered-frame');",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let src_wal = sidecar_path(&src_db, "-wal");
        let src_shm = sidecar_path(&src_db, "-shm");
        let shm_bytes = fs::read(&src_shm)?;
        assert!(fs::metadata(&src_wal)?.len() > 0);
        assert!(!shm_bytes.is_empty());

        // Case A: unrecovered -wal + zeroed -shm (simulates crash/corrupted shm header).
        fs::copy(&src_db, &zeroed_db)?;
        fs::copy(&src_wal, sidecar_path(&zeroed_db, "-wal"))?;
        fs::write(
            sidecar_path(&zeroed_db, "-shm"),
            vec![0_u8; shm_bytes.len()],
        )?;

        // Case B: unrecovered -wal + stale unattached -shm (no live writer holds DMS lock).
        fs::copy(&src_db, &stale_db)?;
        fs::copy(&src_wal, sidecar_path(&stale_db, "-wal"))?;
        fs::write(sidecar_path(&stale_db, "-shm"), &shm_bytes)?;
    }

    let zeroed_before = wal_trio_fingerprints(&zeroed_db)?;
    let zeroed_res = open_readonly_sqlite(&zeroed_db);
    assert!(
        matches!(zeroed_res, Err(T3Error::Sqlite(_))),
        "expected Err(T3Error::Sqlite) for unrecovered -wal with zeroed -shm, got {zeroed_res:?}"
    );
    assert_eq!(
        wal_trio_fingerprints(&zeroed_db)?,
        zeroed_before,
        "refused dirty WAL open MUST NOT truncate, rebuild, or mutate .sqlite/-wal/-shm"
    );

    let stale_before = wal_trio_fingerprints(&stale_db)?;
    let stale_res = open_readonly_sqlite(&stale_db);
    assert!(
        matches!(stale_res, Err(T3Error::Sqlite(_))),
        "expected Err(T3Error::Sqlite) for unrecovered -wal with stale unattached -shm, got {stale_res:?}"
    );
    assert_eq!(
        wal_trio_fingerprints(&stale_db)?,
        stale_before,
        "refused stale WAL open MUST NOT truncate, rebuild, or mutate .sqlite/-wal/-shm"
    );

    // Direct VFS guardrail: creating/opening read-write via STRICT_RO_VFS_NAME must fail closed.
    ensure_strict_ro_vfs_registered()?;
    let ghost_db = root.join("must-not-create.sqlite");
    let create_res = Connection::open_with_flags_and_vfs(
        &ghost_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        STRICT_RO_VFS_NAME,
    );
    assert!(
        create_res.is_err(),
        "strict RO VFS must reject SQLITE_OPEN_CREATE/READ_WRITE"
    );
    assert!(
        !ghost_db.exists(),
        "strict RO VFS must never create a database file"
    );

    let _ = fs::remove_dir_all(&root);
    Ok(())
}
