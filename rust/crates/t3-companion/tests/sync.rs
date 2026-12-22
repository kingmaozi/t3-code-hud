use serde_json::json;
use std::fs;
use t3_companion::*;

#[test]
fn remote_blocked_and_database_bytes() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-sync-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t")?;
    let sk_fake = ["sk", "-fake-test-abcdefghijk"].concat();
    let secrets = [
        "fakeTestPassword99",
        sk_fake.as_str(),
        "fake@example.com",
        "13812345678",
        "AAAAxyz",
        "rootExample",
    ];
    let texts = [
        "SECRET_KEY=fakeTestPassword99",
        sk_fake.as_str(),
        "fake@example.com",
        "13812345678",
        "data:image/png;base64,AAAAxyz",
        "PROD_ROOT_PASSWORD=rootExample",
    ];
    let rows:Vec<_>=texts.iter().enumerate().map(|(i,t)|json!({"messageId":format!("m{i}"),"role":"user","text":t,"createdAt":"2026-10-01T00:00:00Z"})).collect();
    let mut payload = json!({"threadId":"t","sequence":6,"messages":rows});
    payload["messages"][5]["messageId"] = json!(sk_fake);
    let report = db.ingest_remote_projection(&scope, &payload)?;
    assert_eq!(report.blocked, 1);
    let mapped = format!(
        "cid_{}",
        &t3_core::sha256_hex(format!("{}\0{sk_fake}", scope.canonical()?).as_bytes())[..32]
    );
    assert!(db.message(&scope, &mapped)?.is_none());
    let conn = rusqlite::Connection::open(&path)?;
    assert_eq!(
        conn.query_row("SELECT message_id FROM blocked_messages", [], |r| r
            .get::<_, String>(0))?,
        mapped
    );
    drop(conn);
    let repeated = db.ingest_remote_projection(&scope, &payload)?;
    assert_eq!(repeated.changed, 0);
    assert_eq!(repeated.blocked, 1);
    let outgoing = serde_json::to_string(&db.read_message_around(&scope, "m2", 3, 0, 4096)?)?;
    for raw in secrets {
        assert!(!outgoing.contains(raw));
    }
    assert!(db.sync_local(&scope, &path).is_err());
    for entry in fs::read_dir(&dir)? {
        let bytes = fs::read(entry?.path())?;
        for raw in secrets {
            assert!(!bytes.windows(raw.len()).any(|b| b == raw.as_bytes()));
        }
    }
    drop(db);
    let bytes = fs::read(path)?;
    for raw in secrets {
        assert!(!bytes.windows(raw.len()).any(|b| b == raw.as_bytes()));
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn local_incremental_and_waiting() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-local-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let path = dir.join("source.sqlite");
    let src = rusqlite::Connection::open(&path)?;
    src.execute_batch("CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
    INSERT INTO orchestration_events VALUES('thread','t',1),('thread','x',8),('other','t',99);
    CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at TEXT,streaming INTEGER) STRICT;")?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        src.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    for (i, mut row) in [
        json!({"text":"目标"}),
        json!({"createdBy":"agent"}),
        json!({"delegatedCompletion":{}}),
        json!({"text":"Delegated task xyz"}),
        json!({"createdAt":"bad"}),
        json!({"delegatedCompletion":false}),
    ]
    .into_iter()
    .enumerate()
    {
        row["text"] = row.get("text").cloned().unwrap_or(json!("abc"));
        let ts = row["createdAt"].as_str().unwrap_or("2026-01-01T00:00:00Z");
        src.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('t',?,'user',?,?,0)",
            [i.to_string(), row.to_string(), ts.into()],
        )?;
    }
    let mut db = Store::in_memory(Config::default())?;
    let s = ScopeKey::new("local", "p", "w", "t")?;
    assert_eq!(db.sync_local(&s, &path)?.sequence, 1);
    for i in 0..6 {
        assert_eq!(
            db.message(&s, &i.to_string())?
                .is_some_and(|m| m.actor == Actor::Human),
            matches!(i, 0 | 5)
        );
    }
    for (table, status) in [
        ("runtime_requests", "pending"),
        ("turn_items", "waiting"),
        ("runs", "waiting"),
    ] {
        src.execute_batch(&format!(
            "INSERT INTO orchestration_v2_projection_{table} VALUES('t','{status}')"
        ))?;
        assert_eq!(
            db.sync_local(&s, &path)?.state,
            TurnLifecycleState::WaitingUser
        );
        src.execute_batch(&format!("DELETE FROM orchestration_v2_projection_{table}"))?;
    }
    src.execute_batch("DELETE FROM orchestration_v2_projection_messages WHERE message_id='0';INSERT INTO orchestration_events VALUES('thread','t',2)")?;
    db.sync_local(&s, &path)?;
    assert!(db.message(&s, "0")?.is_none());
    drop(src);
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn streaming_finalize_and_recheck() -> Result<()> {
    use TurnLifecycleState::*;
    use std::time::Duration;
    let mut db = Store::in_memory(Config::default())?;
    let s = ScopeKey::new("connect", "p", "w", "t")?;
    let mut v = json!({"threadId":"t","sequence":1,"messages":[{"messageId":"m","createdAt":100,"text":"partial","role":"assistant","streaming":true}]});
    assert_eq!(db.ingest_remote_projection(&s, &v)?.state, Running);
    v["messages"][0]["streaming"] = false.into();
    v["messages"][0]["text"] = "final".into();
    let report = db.ingest_remote_projection(&s, &v)?;
    assert_eq!(
        db.message(&s, "m")?.ok_or(Error::Invalid)?.redacted_text,
        "final"
    );
    let mut life = sync::Lifecycle::default();

    assert_eq!(life.observe(&s, &report, 0), Running);
    assert_eq!(life.observe(&s, &report, 1), CandidateDone);
    assert_eq!(life.observe(&s, &report, 1), Verifying);
    std::thread::sleep(Duration::from_millis(510));
    assert_eq!(life.observe(&s, &report, 1), Verifying);
    let fresh = db.ingest_remote_projection(&s, &v)?;
    assert_eq!(life.observe(&s, &fresh, 1), Idle);
    v["sequence"] = 0.into();
    assert!(db.ingest_remote_projection(&s, &v).is_err());
    Ok(())
}
#[test]
fn remote_deltas_and_unversioned_tombstones() -> Result<()> {
    let mut db = Store::in_memory(Config::default())?;
    let s = ScopeKey::new("connect", "p", "w", "t")?;
    let v = json!({"threadId":"t","sequence":1,"messages":[{"messageId":"m","createdAt":100,"text":"original","role":"user","version":8}]});
    db.ingest_remote_projection(&s, &v)?;
    db.ingest_remote_projection(
        &s,
        &json!({"threadId":"t","sequence":2,"messages":[{"messageId":"m","deleted":true}]}),
    )?;
    assert!(db.message(&s, "m")?.is_none());
    Ok(())
}
#[test]
fn local_sync_accepts_long_percent_encoded_message_id() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-antigravity-id-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("source.sqlite");
    let src = rusqlite::Connection::open(&path)?;
    src.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1);
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at TEXT,streaming INTEGER) STRICT;",
    )?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        src.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    let long_id = format!(
        "antigravity%3Asession%3Aturn%3A{}/part@1+final",
        "x".repeat(240)
    );
    assert!(long_id.len() > 256 && long_id.len() <= 512);
    let neighbor_payload = json!({"text": "neighbor message"}).to_string();
    let long_payload = json!({"text": "antigravity synced body"}).to_string();
    src.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t',?,'user',?,?,0)",
        ["m-prev", neighbor_payload.as_str(), "2026-01-01T00:00:00Z"],
    )?;
    src.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t',?,'assistant',?,?,0)",
        [
            long_id.as_str(),
            long_payload.as_str(),
            "2026-01-01T00:00:01Z",
        ],
    )?;
    let mut db = Store::in_memory(Config::default())?;
    let s = ScopeKey::new("local", "p", "w", "t")?;
    let report = db.sync_local(&s, &path)?;
    assert_eq!(report.sequence, 1);
    assert_eq!(report.changed, 2);
    assert_eq!(report.blocked, 0);
    let stored = db.message(&s, &long_id)?.ok_or(Error::Invalid)?;
    assert_eq!(stored.message_id, long_id);
    assert_eq!(stored.redacted_text, "antigravity synced body");
    let window = db.read_message_around(&s, &long_id, 1, 0, 4096)?;
    assert_eq!(window.len(), 2);
    assert_eq!(window[0].message_id, "m-prev");
    assert_eq!(window[1].message_id, long_id);
    assert_eq!(window[1].redacted_text, "antigravity synced body");
    drop(src);
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn local_state_detects_interrupted_from_requested_at_and_ordinal_runs() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-runs-order-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let s = ScopeKey::new("local", "p", "w", "t")?;

    let req_path = dir.join("requested_at.sqlite");
    let req_src = rusqlite::Connection::open(&req_path)?;
    req_src.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1);
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at TEXT,streaming INTEGER) STRICT;
        CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT,ordinal INTEGER,requested_at TEXT,completed_at TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_runs VALUES
            ('t','completed',1,'2026-01-01T00:00:00Z','2026-01-01T00:00:05Z'),
            ('t','interrupted',2,'2026-01-01T00:01:00Z','2026-01-01T00:01:05Z');",
    )?;
    let mut db = Store::in_memory(Config::default())?;
    assert_eq!(
        db.sync_local(&s, &req_path)?.state,
        TurnLifecycleState::Interrupted
    );
    req_src.execute_batch(
        "INSERT INTO orchestration_v2_projection_runs VALUES
            ('t','completed',3,'2026-01-01T00:02:00Z','2026-01-01T00:02:05Z');",
    )?;
    assert_eq!(
        db.sync_local(&s, &req_path)?.state,
        TurnLifecycleState::CandidateDone
    );
    req_src.execute_batch(
        "INSERT INTO orchestration_v2_projection_runs VALUES
            ('t','failed',4,'2026-01-01T00:02:00Z','2026-01-01T00:02:05Z');",
    )?;
    assert_eq!(
        db.sync_local(&s, &req_path)?.state,
        TurnLifecycleState::Interrupted
    );
    drop(req_src);

    let ord_path = dir.join("ordinal_only.sqlite");
    let ord_src = rusqlite::Connection::open(&ord_path)?;
    ord_src.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1);
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at TEXT,streaming INTEGER) STRICT;
        CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT,ordinal INTEGER) STRICT;
        CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_runs VALUES
            ('t','completed',1),
            ('t','failed',2);",
    )?;
    let mut db_ord = Store::in_memory(Config::default())?;
    assert_eq!(
        db_ord.sync_local(&s, &ord_path)?.state,
        TurnLifecycleState::Interrupted
    );
    ord_src.execute_batch(
        "INSERT INTO orchestration_v2_projection_runs VALUES ('t','completed',3);",
    )?;
    assert_eq!(
        db_ord.sync_local(&s, &ord_path)?.state,
        TurnLifecycleState::CandidateDone
    );
    drop(ord_src);

    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn open_default_rejects_unsafe_slugs() -> Result<()> {
    // Isolate HOME in a child, without mutating the parallel test runner's environment.
    if std::env::var_os("COMPANION_SLUG_CHILD").is_none() {
        let home = std::env::temp_dir()
            .canonicalize()?
            .join(format!("bunny-slug-{}", std::process::id()));
        fs::create_dir(&home)?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "open_default_rejects_unsafe_slugs"])
            .env("HOME", &home)
            .env("COMPANION_SLUG_CHILD", "1")
            .status()?;
        let empty = fs::read_dir(&home)?.next().is_none();
        fs::remove_dir_all(home)?;
        assert!(status.success() && empty);
        return Ok(());
    }
    let over_limit = "a".repeat(129);
    for bad in [
        "",
        ".",
        "..",
        "bad%slug",
        "bad/slug",
        "bad:slug",
        "bad@slug",
        "bad+slug",
        over_limit.as_str(),
    ] {
        assert!(matches!(
            Store::open_default(bad, Config::default()),
            Err(Error::Invalid)
        ));
    }
    Ok(())
}

#[test]
fn mapped_stream_finalizes_without_new_event_and_filters_runs() -> Result<()> {
    let path = std::env::temp_dir().join(format!("bunny-mapped-{}.sqlite", std::process::id()));
    let src = rusqlite::Connection::open(&path)?;
    src.execute_batch("CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1);
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER,streaming INTEGER,run_id TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT,run_id TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;")?;
    for status in ["rolled_back", "queued", "cancelled", "canceled"] {
        src.execute(
            "INSERT INTO orchestration_v2_projection_runs VALUES('t',?1,?1)",
            [status],
        )?;
        src.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('t',?1,'user','{}',1,0,?1)",
            [status],
        )?;
    }
    let raw = "x".repeat(664);
    src.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t',?,'assistant','{}',2,1,NULL)",
        [&raw],
    )?;
    let mirror = path.canonicalize()?.with_extension("mirror");
    let mut db = Store::open(&mirror, Config::default())?;
    let s = ScopeKey::new("local", "p", "w", "t")?;
    let id = format!(
        "cid_{}",
        &t3_core::sha256_hex(format!("{}\0{raw}", s.canonical()?).as_bytes())[..32]
    );
    assert_eq!(db.sync_local(&s, &path)?.changed, 1);
    assert!(db.message(&s, &id)?.is_some_and(|m| m.streaming));
    src.execute(
        "UPDATE orchestration_v2_projection_messages SET streaming=0",
        [],
    )?;
    assert_eq!(db.sync_local(&s, &path)?.changed, 1);
    let msg = db.message(&s, &id)?.ok_or(Error::Invalid)?;
    assert!(!msg.streaming);
    assert_eq!(json!(msg.actor), "main_assistant");
    drop(db);
    let conn = rusqlite::Connection::open(&mirror)?;
    conn.execute_batch(
        "UPDATE companion_messages SET actor='AgentCallback'; PRAGMA user_version=1;",
    )?;
    let mut upgraded = Store::open(&mirror, Config::default())?;
    assert_eq!(
        upgraded.message(&s, &id)?.ok_or(Error::Invalid)?.actor,
        Actor::MainAssistant
    );
    upgraded.sync_local(&s, &path)?;
    assert_eq!(
        conn.query_row(
            "SELECT actor FROM companion_messages WHERE message_id=?",
            [&id],
            |r| r.get::<_, String>(0)
        )?,
        "MainAssistant"
    );
    drop(upgraded);
    drop(conn);
    fs::remove_file(mirror)?;
    drop(src);
    fs::remove_file(path)?;
    Ok(())
}

#[test]
fn mapped_ids_are_scoped_reserved_and_revocable() -> Result<()> {
    let mut db = Store::in_memory(Config::default())?;
    for thread in ["a", "b"] {
        let s = ScopeKey::new("remote", "p", "w", thread)?;
        assert!(matches!(
            db.upsert_redacted_message(&s, &Incoming::human(" ", 1, "body")),
            Err(Error::Invalid)
        ));
        let sk_fake = ["sk", "-fake-test-abcdefghijk"].concat();
        for raw in [
            "cid_reserved",
            sk_fake.as_str(),
            "invalid id",
            &"x".repeat(513),
        ] {
            let id = format!(
                "cid_{}",
                &t3_core::sha256_hex(format!("{}\0{raw}", s.canonical()?).as_bytes())[..32]
            );
            db.upsert_redacted_message(&s, &Incoming::human(raw, 1, "body"))?;
            assert!(db.message(&s, &id)?.is_some());
            db.revoke_by_source_message(&s, raw)?;
            assert!(db.message(&s, &id)?.is_none());
        }
    }
    Ok(())
}

#[test]
fn monitor_and_delegated_messages_are_callbacks() -> Result<()> {
    let mut db = Store::in_memory(Config::default())?;
    let s = ScopeKey::new("remote", "p", "w", "t")?;
    db.ingest_remote_projection(
        &s,
        &json!({"threadId":"t","sequence":1,"messages":[
        {"messageId":"a","createdAt":1,"role":"user","notification":{"source":{"kind":"monitor"}}},
        {"messageId":"b","createdAt":2,"role":"assistant","delegatedCompletion":{}},
        {"messageId":"c","createdAt":3,"role":"assistant","delegatedCompletion":false}]}),
    )?;
    for (id, actor) in [
        ("a", "subagent_callback"),
        ("b", "subagent_callback"),
        ("c", "main_assistant"),
    ] {
        assert_eq!(
            json!(db.message(&s, id)?.ok_or(Error::Invalid)?.actor),
            actor
        );
    }
    Ok(())
}

#[test]
fn mirror_v2_resets_only_cursors_once() -> Result<()> {
    let dir = std::env::temp_dir()
        .canonicalize()?
        .join(format!("mirror-v2-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let path = dir.join("mirror.sqlite");
    let s = ScopeKey::new("local", "p", "w", "t")?;
    let mut db = Store::open(&path, Config::default())?;
    db.upsert_redacted_message(&s, &Incoming::human("m", 1, "ship"))?;
    let claim = Claim::anchor(
        &s,
        &db.message(&s, "m")?.ok_or(Error::Invalid)?,
        "c",
        Kind::Goal,
        Polarity::Require,
        "ship",
    )?;
    db.append_ledger_delta_cas(&s, 0, &[claim])?;
    db.add_forgotten_rule(&s, "private")?;
    drop(db);
    let conn = rusqlite::Connection::open(&path)?;
    conn.execute_batch("PRAGMA user_version=1; INSERT INTO sync_cursors VALUES('k',5,'[]',0); INSERT INTO user_habits VALUES('k','x','a','b','c');")?;
    let db = Store::open(&path, Config::default())?;
    assert_eq!(db.claims(&s)?.len(), 1);
    assert_eq!(db.revision(&s)?, 1);
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        3
    );
    for (table, count) in [
        ("sync_cursors", 0),
        ("forgotten_rules", 1),
        ("user_habits", 1),
    ] {
        assert_eq!(
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            count
        );
    }
    conn.execute("INSERT INTO sync_cursors VALUES('k',6,'[]',0)", [])?;
    drop(db);
    drop(Store::open(&path, Config::default())?);
    assert_eq!(
        conn.query_row("SELECT sequence FROM sync_cursors", [], |r| r
            .get::<_, i64>(0))?,
        6
    );
    drop(conn);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn mapped_full_snapshot_and_tombstone_preserve_then_revoke_claims() -> Result<()> {
    let mut db = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t")?;
    let raw = "x".repeat(550);
    let mut projection = json!({"threadId":"t","full":true,"sequence":1,"messages":[{"messageId":raw,"role":"user","createdAt":1,"version":7,"text":"ship"}]});
    db.ingest_remote_projection(&scope, &projection)?;
    let source = db
        .search_messages_fts(&scope, "ship", 1)?
        .pop()
        .ok_or(Error::Invalid)?;
    let claim = Claim::anchor(&scope, &source, "c", Kind::Goal, Polarity::Require, "ship")?;
    assert_eq!(claim.source_message_id, source.message_id);
    assert!(!json!(claim).to_string().contains(&raw));
    db.append_ledger_delta_cas(&scope, 0, &[claim])?;
    projection["sequence"] = json!(2);
    assert_eq!(db.ingest_remote_projection(&scope, &projection)?.changed, 0);
    assert_eq!(db.claims(&scope)?.len(), 1);
    db.ingest_remote_projection(
        &scope,
        &json!({"threadId":"t","sequence":3,"messages":[{"messageId":raw,"deleted":true}]}),
    )?;
    assert!(db.message(&scope, &source.message_id)?.is_none());
    assert!(db.claims(&scope)?.is_empty());
    Ok(())
}

#[test]
fn partial_remote_snapshot_preserves_older_messages_summaries_and_claims() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-partial-preserve-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t")?;
    let key = scope.canonical()?;
    let raw_long = format!(
        "keep full anchor; {}",
        "architecture_segment_01, verification_payload_02; ".repeat(20)
    );
    db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t",
            "full": true,
            "sequence": 1,
            "messages": [
                {"messageId": "m0", "role": "user", "createdAt": 100, "version": 1, "text": "early milestone ship"},
                {"messageId": "m_long", "role": "user", "createdAt": 200, "version": 1, "text": raw_long}
            ]
        }),
    )?;
    let msg0 = db.message(&scope, "m0")?.ok_or(Error::Invalid)?;
    let msg_long = db.message(&scope, "m_long")?.ok_or(Error::Invalid)?;
    let full_text = msg_long.redacted_text.clone();

    let conn = rusqlite::Connection::open(&path)?;
    let digest = t3_core::sha256_hex(b"summary-fixture");
    for (node_id, seq) in [("node-m0", msg0.seq), ("node-mlong", msg_long.seq)] {
        conn.execute(
            "INSERT INTO summary_nodes(scope_key,node_id,level,parent_id,msg_seq_start,msg_seq_end,turn_count,summary_text,verbatim_sha256,status)
             VALUES(?,?,0,NULL,?,?,1,'summary',?,'active')",
            rusqlite::params![&key, node_id, seq, seq, &digest],
        )?;
    }
    assert_eq!(db.summary_roots(&scope)?.len(), 2);

    let claim0 = Claim::anchor(
        &scope,
        &msg0,
        "claim-m0",
        Kind::Goal,
        Polarity::Require,
        "ship",
    )?;
    let claim_long = Claim::anchor(
        &scope,
        &msg_long,
        "claim-mlong",
        Kind::Goal,
        Polarity::Require,
        "keep full anchor",
    )?;
    db.append_ledger_delta_cas(&scope, 0, &[claim0, claim_long])?;
    assert_eq!(db.claims(&scope)?.len(), 2);

    let clipped_text = format!(
        "{}...{}",
        &full_text[..80],
        &full_text[full_text.len() - 80..]
    );
    assert_ne!(clipped_text, full_text);

    db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t",
            "full": false,
            "sequence": 2,
            "messages": [
                {"messageId": "m_long", "role": "user", "createdAt": 200, "version": 1, "clipped": true, "text": clipped_text},
                {"messageId": "m_new", "role": "user", "createdAt": 300, "version": 1, "text": "latest window message"}
            ]
        }),
    )?;

    let m0_deleted: i64 = conn.query_row(
        "SELECT deleted FROM companion_messages WHERE scope_key=? AND message_id='m0'",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(m0_deleted, 0);
    assert_eq!(
        db.message(&scope, "m0")?
            .ok_or(Error::Invalid)?
            .redacted_text,
        msg0.redacted_text
    );
    assert_eq!(
        db.message(&scope, "m_long")?
            .ok_or(Error::Invalid)?
            .redacted_text,
        full_text
    );
    assert_eq!(db.summary_roots(&scope)?.len(), 2);
    let invalidated: i64 = conn.query_row(
        "SELECT COUNT(*) FROM summary_nodes WHERE scope_key=? AND status='invalidated'",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(invalidated, 0);
    let active_claims = db.claims(&scope)?;
    assert_eq!(active_claims.len(), 2);
    assert!(active_claims.iter().any(|c| c.source_message_id == "m0"));
    assert!(
        active_claims
            .iter()
            .any(|c| c.source_message_id == "m_long")
    );
    assert_eq!(
        db.message(&scope, "m_new")?
            .ok_or(Error::Invalid)?
            .redacted_text,
        "latest window message"
    );

    drop(conn);
    drop(db);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn partial_remote_snapshot_preserves_blocked_count_when_blocked_message_rolls_off() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-partial-blocked-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t")?;
    let key = scope.canonical()?;
    let conn = rusqlite::Connection::open(&path)?;

    let r1 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t",
            "full": true,
            "sequence": 1,
            "messages": [
                {"messageId": "m_secret", "role": "user", "createdAt": 100, "version": 1, "text": "PROD_ROOT_PASSWORD=rootExample"},
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "initial safe context"}
            ]
        }),
    )?;
    assert_eq!(r1.blocked, 1);
    let b1: i64 = conn.query_row(
        "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(b1, 1);

    let r2 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t",
            "full": false,
            "sequence": 2,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "initial safe context"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 1, "text": "newer safe turn"}
            ]
        }),
    )?;
    assert!(r2.blocked >= 1);
    let b2: i64 = conn.query_row(
        "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
        [&key],
        |r| r.get(0),
    )?;
    assert!(b2 >= 1);

    let r3 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t",
            "full": true,
            "sequence": 3,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "initial safe context"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 1, "text": "newer safe turn"}
            ]
        }),
    )?;
    assert_eq!(r3.blocked, 0);
    let b3: i64 = conn.query_row(
        "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(b3, 0);

    drop(conn);
    drop(db);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn clipped_previously_blocked_message_remains_blocked_even_in_full_snapshot() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-clipped-blocked-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t")?;
    let key = scope.canonical()?;
    let conn = rusqlite::Connection::open(&path)?;

    let r1 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t",
            "full": true,
            "sequence": 1,
            "messages": [
                {"messageId": "m_big", "role": "user", "createdAt": 100, "version": 1, "text": "safe prefix PROD_ROOT_PASSWORD=rootExample safe suffix"}
            ]
        }),
    )?;
    assert_eq!(r1.blocked, 1);
    assert!(db.message(&scope, "m_big")?.is_none());

    let r2 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t",
            "full": true,
            "sequence": 2,
            "messages": [
                {"messageId": "m_big", "role": "user", "createdAt": 100, "version": 1, "clipped": true, "text": "safe prefix ... safe suffix"}
            ]
        }),
    )?;
    assert_eq!(r2.blocked, 1);
    let b2: i64 = conn.query_row(
        "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(b2, 1);
    assert!(db.message(&scope, "m_big")?.is_none());

    drop(conn);
    drop(db);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn local_incremental_edit_or_delete_clears_blocked_count() -> Result<()> {
    let dir =
        std::env::temp_dir().join(format!("bunny-local-blocked-clear-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src_path = dir.join("source.sqlite");
    let mirror_path = dir.join("mirror.sqlite");
    let src = rusqlite::Connection::open(&src_path)?;
    src.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER,payload_json TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at TEXT,streaming INTEGER) STRICT;",
    )?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        src.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    src.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m1','user',?,'2026-01-01T00:00:01Z',0)",
        [json!({"text":"PROD_ROOT_PASSWORD=secretOne"}).to_string()],
    )?;
    src.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m_other','user',?,'2026-01-01T00:00:02Z',0)",
        [json!({"text":"PROD_ROOT_PASSWORD=secretTwo"}).to_string()],
    )?;
    src.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m_safe','user',?,'2026-01-01T00:00:03Z',0)",
        [json!({"text":"initial safe body"}).to_string()],
    )?;
    src.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',1,NULL)",
        [],
    )?;

    let mut db = Store::open(&mirror_path, Config::default())?;
    let s = ScopeKey::new("local", "p", "w", "t")?;
    let key = s.canonical()?;
    let conn = rusqlite::Connection::open(&mirror_path)?;

    let r1 = db.sync_local(&s, &src_path)?;
    assert_eq!(r1.blocked, 2);
    assert_eq!(
        conn.query_row(
            "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
            [&key],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );

    // Incremental event adding unrelated message m2 (batch.full == false) keeps blocked == 2.
    src.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m2','user',?,'2026-01-01T00:00:04Z',0)",
        [json!({"text":"unrelated safe turn"}).to_string()],
    )?;
    src.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',2,?)",
        [json!({"messageId":"m2"}).to_string()],
    )?;
    let r2 = db.sync_local(&s, &src_path)?;
    assert_eq!(r2.blocked, 2);
    assert!(db.message(&s, "m2")?.is_some());

    // Incremental edit of m1 to safe body drops blocked from 2 -> 1 (m_other still active).
    src.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=? WHERE message_id='m1'",
        [json!({"text":"m1 cleaned safely"}).to_string()],
    )?;
    src.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',3,?)",
        [json!({"messageId":"m1"}).to_string()],
    )?;
    let r3 = db.sync_local(&s, &src_path)?;
    assert_eq!(r3.blocked, 1);
    assert_eq!(
        db.message(&s, "m1")?.ok_or(Error::Invalid)?.redacted_text,
        "m1 cleaned safely"
    );
    assert_eq!(
        conn.query_row(
            "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
            [&key],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );

    // Incremental delete of m_other drops blocked from 1 -> 0.
    src.execute(
        "DELETE FROM orchestration_v2_projection_messages WHERE message_id='m_other'",
        [],
    )?;
    src.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',4,?)",
        [json!({"messageId":"m_other"}).to_string()],
    )?;
    let r4 = db.sync_local(&s, &src_path)?;
    assert_eq!(r4.blocked, 0);
    assert_eq!(
        conn.query_row(
            "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
            [&key],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );

    // Same-version safe -> secret -> safe edit on m_safe clears blocked_count cleanly.
    src.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=? WHERE message_id='m_safe'",
        [json!({"text":"PROD_ROOT_PASSWORD=temporaryLeak"}).to_string()],
    )?;
    src.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',5,?)",
        [json!({"messageId":"m_safe"}).to_string()],
    )?;
    let r5 = db.sync_local(&s, &src_path)?;
    assert_eq!(r5.blocked, 1);
    assert!(db.message(&s, "m_safe")?.is_none());

    src.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=? WHERE message_id='m_safe'",
        [json!({"text":"m_safe restored clean"}).to_string()],
    )?;
    src.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',6,?)",
        [json!({"messageId":"m_safe"}).to_string()],
    )?;
    let r6 = db.sync_local(&s, &src_path)?;
    assert_eq!(r6.blocked, 0);
    assert_eq!(
        db.message(&s, "m_safe")?
            .ok_or(Error::Invalid)?
            .redacted_text,
        "m_safe restored clean"
    );

    drop(conn);
    drop(db);
    drop(src);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn remote_windowed_rollback_and_edit_clear_tail_blocked_count() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-remote-win-block-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t-win-block")?;
    let key = scope.canonical()?;
    let conn = rusqlite::Connection::open(&path)?;

    // Seq 1: full snapshot with blocked m0 and safe m_safe.
    let r1 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-block",
            "full": true,
            "sequence": 1,
            "messages": [
                {"messageId": "m0", "role": "user", "createdAt": 100, "version": 1, "text": "PROD_ROOT_PASSWORD=earlySecret"},
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe anchor"}
            ]
        }),
    )?;
    assert_eq!(r1.blocked, 1);

    // Seq 2: windowed > 512 KiB, m0 outside window (alive in omittedMessageIds), m_tail blocked inside window.
    let r2 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-block",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m0"],
            "omittedMessageIdsComplete": true,
            "sequence": 2,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe anchor"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 1, "text": "PROD_ROOT_PASSWORD=tailSecret"}
            ]
        }),
    )?;
    assert_eq!(r2.blocked, 2);

    // Seq 3: m_tail edited to safe body -> blocked drops from 2 -> 1 (m0 still active outside window).
    let r3 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-block",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m0"],
            "omittedMessageIdsComplete": true,
            "sequence": 3,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe anchor"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 2, "text": "tail clean text"}
            ]
        }),
    )?;
    assert_eq!(r3.blocked, 1);
    assert_eq!(
        db.message(&scope, "m_tail")?
            .ok_or(Error::Invalid)?
            .redacted_text,
        "tail clean text"
    );

    // Seq 4 & 5: m_tail2 blocked then explicitly deleted -> blocked returns to 1.
    let r4 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-block",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m0"],
            "omittedMessageIdsComplete": true,
            "sequence": 4,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe anchor"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 2, "text": "tail clean text"},
                {"messageId": "m_tail2", "role": "user", "createdAt": 400, "version": 1, "text": "PROD_ROOT_PASSWORD=tail2Secret"}
            ]
        }),
    )?;
    assert_eq!(r4.blocked, 2);

    let r5 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-block",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m0"],
            "omittedMessageIdsComplete": true,
            "sequence": 5,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe anchor"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 2, "text": "tail clean text"},
                {"messageId": "m_tail2", "deleted": true}
            ]
        }),
    )?;
    assert_eq!(r5.blocked, 1);

    // Seq 6 & 7: m_tail3 blocked then rolled back / vanished (absent from messages and omittedMessageIds) -> blocked returns to 1.
    let r6 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-block",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m0"],
            "omittedMessageIdsComplete": true,
            "sequence": 6,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe anchor"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 2, "text": "tail clean text"},
                {"messageId": "m_tail3", "role": "user", "createdAt": 500, "version": 1, "text": "PROD_ROOT_PASSWORD=tail3Secret"}
            ]
        }),
    )?;
    assert_eq!(r6.blocked, 2);

    let r7 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-block",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m0"],
            "omittedMessageIdsComplete": true,
            "sequence": 7,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe anchor"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 2, "text": "tail clean text"}
            ]
        }),
    )?;
    assert_eq!(r7.blocked, 1);

    // Seq 8: m0 disappears from omittedMessageIds (deleted outside window) -> blocked clears to 0.
    let r8 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-block",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": [],
            "omittedMessageIdsComplete": true,
            "sequence": 8,
            "messages": [
                {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe anchor"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 2, "text": "tail clean text"}
            ]
        }),
    )?;
    assert_eq!(r8.blocked, 0);
    assert_eq!(
        conn.query_row(
            "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
            [&key],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );

    // Malformed omittedMessageIds must be rejected as Invalid.
    assert!(matches!(
        db.ingest_remote_projection(
            &scope,
            &json!({
                "threadId": "t-win-block",
                "full": false,
                "windowed": true,
                "omittedMessageIds": ["ok", " "],
                "omittedMessageIdsComplete": true,
                "sequence": 9,
                "messages": []
            }),
        ),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        db.ingest_remote_projection(
            &scope,
            &json!({
                "threadId": "t-win-block",
                "full": false,
                "windowed": true,
                "omittedMessageIds": "not-an-array",
                "omittedMessageIdsComplete": true,
                "sequence": 9,
                "messages": []
            }),
        ),
        Err(Error::Invalid)
    ));

    drop(conn);
    drop(db);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn remote_windowed_preserves_older_messages_summaries_claims_while_removing_rolled_back_tail()
-> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-remote-win-keep-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t-win-keep")?;
    let key = scope.canonical()?;

    db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-keep",
            "full": true,
            "sequence": 1,
            "messages": [
                {"messageId": "m0", "role": "user", "createdAt": 100, "version": 1, "text": "early milestone ship"},
                {"messageId": "m_keep", "role": "user", "createdAt": 200, "version": 1, "text": "keep in window"},
                {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 1, "text": "tentative tail goal"}
            ]
        }),
    )?;
    let msg0 = db.message(&scope, "m0")?.ok_or(Error::Invalid)?;
    let msg_keep = db.message(&scope, "m_keep")?.ok_or(Error::Invalid)?;
    let msg_tail = db.message(&scope, "m_tail")?.ok_or(Error::Invalid)?;

    let conn = rusqlite::Connection::open(&path)?;
    let digest = t3_core::sha256_hex(b"summary-win-keep");
    for (node_id, seq) in [("node-m0", msg0.seq), ("node-mkeep", msg_keep.seq)] {
        conn.execute(
            "INSERT INTO summary_nodes(scope_key,node_id,level,parent_id,msg_seq_start,msg_seq_end,turn_count,summary_text,verbatim_sha256,status)
             VALUES(?,?,0,NULL,?,?,1,'summary',?,'active')",
            rusqlite::params![&key, node_id, seq, seq, &digest],
        )?;
    }
    let claim0 = Claim::anchor(&scope, &msg0, "c-m0", Kind::Goal, Polarity::Require, "ship")?;
    let claim_tail = Claim::anchor(
        &scope,
        &msg_tail,
        "c-mtail",
        Kind::Goal,
        Polarity::Require,
        "tentative",
    )?;
    db.append_ledger_delta_cas(&scope, 0, &[claim0, claim_tail])?;
    assert_eq!(db.claims(&scope)?.len(), 2);

    // Windowed snapshot: m0 is alive in omittedMessageIds; m_tail rolled back (absent everywhere).
    db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-keep",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m0"],
            "omittedMessageIdsComplete": true,
            "sequence": 2,
            "messages": [
                {"messageId": "m_keep", "role": "user", "createdAt": 200, "version": 1, "text": "keep in window"}
            ]
        }),
    )?;

    // m0, its summary, and its claim remain 100% intact.
    assert_eq!(
        db.message(&scope, "m0")?
            .ok_or(Error::Invalid)?
            .redacted_text,
        "early milestone ship"
    );
    assert_eq!(db.summary_roots(&scope)?.len(), 2);
    let invalidated: i64 = conn.query_row(
        "SELECT COUNT(*) FROM summary_nodes WHERE scope_key=? AND status='invalidated'",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(invalidated, 0);

    // Rolled-back m_tail and its claim are cleaned up.
    assert!(db.message(&scope, "m_tail")?.is_none());
    let claims = db.claims(&scope)?;
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].source_message_id, "m0");

    drop(conn);
    drop(db);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn remote_windowed_converges_stale_streaming_state_outside_window() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-remote-win-stream-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t-win-stream")?;
    let key = scope.canonical()?;
    let conn = rusqlite::Connection::open(&path)?;

    // Seq 1: full snapshot stores streaming message m_s.
    let r1 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-stream",
            "full": true,
            "running": true,
            "sequence": 1,
            "messages": [
                {"messageId": "m_u", "role": "user", "createdAt": 100, "version": 1, "text": "please summarize"},
                {"messageId": "m_s", "role": "assistant", "createdAt": 200, "version": 1, "text": "partial answer", "streaming": true}
            ]
        }),
    )?;
    assert_eq!(r1.state, TurnLifecycleState::Running);
    assert!(db.message(&scope, "m_s")?.ok_or(Error::Invalid)?.streaming);

    // Seq 2: m_s slides out of window while STILL streaming (omittedStreaming: true) -> must stay Running.
    let r2 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-stream",
            "full": false,
            "windowed": true,
            "omittedStreaming": true,
            "omittedMessageIds": ["m_u", "m_s"],
            "omittedMessageIdsComplete": true,
            "running": true,
            "sequence": 2,
            "messages": [
                {"messageId": "m_new", "role": "assistant", "createdAt": 300, "version": 1, "text": "later reply"}
            ]
        }),
    )?;
    assert_eq!(r2.state, TurnLifecycleState::Running);
    assert!(db.message(&scope, "m_s")?.ok_or(Error::Invalid)?.streaming);
    let pending2: String = conn.query_row(
        "SELECT pending_finalize FROM sync_cursors WHERE scope_key=?",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(pending2, r#"["m_s"]"#);

    // Seq 3: m_s finishes streaming outside window (omittedStreaming: false), while in-window m_live is streaming.
    let r3 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-stream",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m_u", "m_s"],
            "omittedMessageIdsComplete": true,
            "running": true,
            "sequence": 3,
            "messages": [
                {"messageId": "m_new", "role": "assistant", "createdAt": 300, "version": 1, "text": "later reply"},
                {"messageId": "m_live", "role": "assistant", "createdAt": 400, "version": 1, "text": "in-window streaming", "streaming": true}
            ]
        }),
    )?;
    assert_eq!(r3.state, TurnLifecycleState::Running);
    assert!(!db.message(&scope, "m_s")?.ok_or(Error::Invalid)?.streaming);
    assert!(
        db.message(&scope, "m_live")?
            .ok_or(Error::Invalid)?
            .streaming
    );

    // Seq 4: m_live finishes -> state enters CandidateDone and pending_finalize is "[]".
    let r4 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-win-stream",
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": ["m_u", "m_s"],
            "omittedMessageIdsComplete": true,
            "running": false,
            "sequence": 4,
            "messages": [
                {"messageId": "m_new", "role": "assistant", "createdAt": 300, "version": 1, "text": "later reply"},
                {"messageId": "m_live", "role": "assistant", "createdAt": 400, "version": 1, "text": "in-window finished", "streaming": false}
            ]
        }),
    )?;
    assert_eq!(r4.state, TurnLifecycleState::CandidateDone);
    assert!(!db.message(&scope, "m_s")?.ok_or(Error::Invalid)?.streaming);
    let pending4: String = conn.query_row(
        "SELECT pending_finalize FROM sync_cursors WHERE scope_key=?",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(pending4, "[]");

    drop(conn);
    drop(db);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn legacy_v168_blocked_cursor_migrates_safely_on_upgrade() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-legacy-v168-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;

    // Part A: Remote legacy v1.6.8 DB (user_version=3, blocked_count=1, blocked_messages populated, no active_blocked_messages table).
    let remote_path = dir.join("remote_legacy.sqlite");
    let remote_scope = ScopeKey::new("remote", "p", "w", "t-legacy-remote")?;
    let remote_key = remote_scope.canonical()?;
    {
        let mut db = Store::open(&remote_path, Config::default())?;
        let r1 = db.ingest_remote_projection(
            &remote_scope,
            &json!({
                "threadId": "t-legacy-remote",
                "full": true,
                "sequence": 1,
                "messages": [
                    {"messageId": "m_secret", "role": "user", "createdAt": 100, "version": 1, "text": "PROD_ROOT_PASSWORD=legacySecret"},
                    {"messageId": "m_safe", "role": "user", "createdAt": 200, "version": 1, "text": "safe"}
                ]
            }),
        )?;
        assert_eq!(r1.blocked, 1);
    }
    {
        let raw = rusqlite::Connection::open(&remote_path)?;
        raw.execute_batch("DROP TABLE IF EXISTS active_blocked_messages;")?;
        assert_eq!(
            raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
            3
        );
    }
    {
        let mut db = Store::open(&remote_path, Config::default())?;
        // First remote partial delta (full:false without omittedMessageIdsComplete) must NOT silently drop blocked_count to 0.
        let r2 = db.ingest_remote_projection(
            &remote_scope,
            &json!({
                "threadId": "t-legacy-remote",
                "full": false,
                "sequence": 2,
                "messages": [
                    {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 1, "text": "newer safe turn"}
                ]
            }),
        )?;
        assert_eq!(r2.blocked, 1);

        // Once authoritative windowed snapshot proves m_secret is gone, blocked_count clears to 0.
        let r3 = db.ingest_remote_projection(
            &remote_scope,
            &json!({
                "threadId": "t-legacy-remote",
                "full": false,
                "windowed": true,
                "omittedStreaming": false,
                "omittedMessageIds": ["m_safe"],
                "omittedMessageIdsComplete": true,
                "sequence": 3,
                "messages": [
                    {"messageId": "m_tail", "role": "user", "createdAt": 300, "version": 1, "text": "newer safe turn"}
                ]
            }),
        )?;
        assert_eq!(r3.blocked, 0);
        let raw = rusqlite::Connection::open(&remote_path)?;
        assert_eq!(
            raw.query_row(
                "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
                [&remote_key],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
    }

    // Part B: Local legacy v1.6.8 DB forces one full reconciliation on first sync_local after upgrade, then clears on incremental delete.
    let src_path = dir.join("local_src.sqlite");
    let mirror_path = dir.join("local_mirror.sqlite");
    let local_scope = ScopeKey::new("local", "p", "w", "t-legacy-local")?;
    let src = rusqlite::Connection::open(&src_path)?;
    src.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER,payload_json TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at TEXT,streaming INTEGER) STRICT;",
    )?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        src.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    src.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t-legacy-local','m_secret','user',?,'2026-01-01T00:00:01Z',0)",
        [json!({"text":"PROD_ROOT_PASSWORD=localLegacy"}).to_string()],
    )?;
    src.execute(
        "INSERT INTO orchestration_events VALUES('thread','t-legacy-local',1,NULL)",
        [],
    )?;
    {
        let mut db = Store::open(&mirror_path, Config::default())?;
        assert_eq!(db.sync_local(&local_scope, &src_path)?.blocked, 1);
    }
    {
        let raw = rusqlite::Connection::open(&mirror_path)?;
        raw.execute_batch("DROP TABLE IF EXISTS active_blocked_messages;")?;
    }
    {
        let mut db = Store::open(&mirror_path, Config::default())?;
        // Incremental event for unrelated m_ok triggers forced full reconcile because active_blocked_messages is empty while old.blocked > 0.
        src.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('t-legacy-local','m_ok','user',?,'2026-01-01T00:00:02Z',0)",
            [json!({"text":"extra ok"}).to_string()],
        )?;
        src.execute(
            "INSERT INTO orchestration_events VALUES('thread','t-legacy-local',2,?)",
            [json!({"messageId":"m_ok"}).to_string()],
        )?;
        assert_eq!(db.sync_local(&local_scope, &src_path)?.blocked, 1);

        // Subsequent incremental deletion of m_secret clears blocked_count to 0.
        src.execute(
            "DELETE FROM orchestration_v2_projection_messages WHERE message_id='m_secret'",
            [],
        )?;
        src.execute(
            "INSERT INTO orchestration_events VALUES('thread','t-legacy-local',3,?)",
            [json!({"messageId":"m_secret"}).to_string()],
        )?;
        assert_eq!(db.sync_local(&local_scope, &src_path)?.blocked, 0);
    }

    drop(src);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn same_version_unblocked_message_does_not_reblock_when_later_clipped() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-sync-unblock-clip-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("connect", "p", "w", "t-unblock-clip")?;
    let key = scope.canonical()?;

    // 1. Same version=1 message initially contains a Block-level secret.
    let r1 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-unblock-clip",
            "sequence": 1,
            "full": true,
            "messages": [
                {"messageId": "m1", "role": "user", "version": 1, "createdAt": 100, "text": "PROD_ROOT_PASSWORD=secretValue"}
            ]
        }),
    )?;
    assert_eq!(r1.blocked, 1);
    assert!(db.message(&scope, "m1")?.is_none());

    // 2. User edits m1 in place (same version=1, unclipped) to a clean long message (> 65536 chars).
    let clean_long = format!("safe-head-{}-safe-tail", "a".repeat(70_000));
    let r2 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-unblock-clip",
            "sequence": 2,
            "full": true,
            "messages": [
                {"messageId": "m1", "role": "user", "version": 1, "createdAt": 100, "text": clean_long}
            ]
        }),
    )?;
    assert_eq!(r2.blocked, 0);
    assert_eq!(
        db.message(&scope, "m1")?
            .ok_or(Error::Invalid)?
            .redacted_text,
        clean_long
    );

    // 3. Thread later exceeds 512 KiB and m1 arrives marked clipped:true at version=1.
    // Must NOT ghost-reblock, and must preserve the previously stored full clean text.
    let r3 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-unblock-clip",
            "sequence": 3,
            "full": false,
            "windowed": true,
            "omittedStreaming": false,
            "omittedMessageIds": [],
            "omittedMessageIdsComplete": true,
            "messages": [
                {"messageId": "m1", "role": "user", "version": 1, "createdAt": 100, "text": "safe-head-\n…\n-safe-tail", "clipped": true},
                {"messageId": "m2", "role": "assistant", "version": 1, "createdAt": 200, "text": "clean follow-up"}
            ]
        }),
    )?;
    assert_eq!(r3.blocked, 0);
    assert_eq!(
        db.message(&scope, "m1")?
            .ok_or(Error::Invalid)?
            .redacted_text,
        clean_long
    );
    let conn = rusqlite::Connection::open(&path)?;
    let cursor_blocked: i64 = conn.query_row(
        "SELECT blocked_count FROM sync_cursors WHERE scope_key=?",
        [&key],
        |r| r.get(0),
    )?;
    let active_blocked: i64 = conn.query_row(
        "SELECT count(*) FROM active_blocked_messages WHERE scope_key=?",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(cursor_blocked, 0);
    assert_eq!(active_blocked, 0);
    drop(conn);
    drop(db);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn clipped_reblock_removes_prior_live_message_and_maintains_db_invariant() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("bunny-sync-clip-remove-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let mut db = Store::open(&path, Config::default())?;
    let scope = ScopeKey::new("connect", "p", "w", "t-clip-remove")?;
    let key = scope.canonical()?;

    // 1. m1(version=1) lands clean with deleted=0 and an active claim anchored to it.
    let r1 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-clip-remove",
            "sequence": 1,
            "full": true,
            "messages": [
                {"messageId": "m1", "role": "user", "version": 1, "createdAt": 100, "text": "keep desktop only"}
            ]
        }),
    )?;
    assert_eq!(r1.blocked, 0);
    let msg1 = db.message(&scope, "m1")?.ok_or(Error::Invalid)?;
    let claim = Claim::anchor(
        &scope,
        &msg1,
        "claim-m1",
        Kind::Goal,
        Polarity::Require,
        "keep desktop only",
    )?;
    db.append_ledger_delta_cas(&scope, 0, &[claim])?;
    assert_eq!(db.claims(&scope)?.len(), 1);

    // 2. Record version=2 as blocked in blocked_messages while version=1 is still live (deleted=0).
    let conn = rusqlite::Connection::open(&path)?;
    conn.execute(
        "INSERT INTO blocked_messages(scope_key,message_id,version) VALUES(?,?,2)",
        rusqlite::params![&key, "m1"],
    )?;

    // 3. Incoming clipped version=2 hits the clipped blocked guard and MUST call remove(),
    // so active_blocked_messages and companion_messages(deleted=0) never coexist.
    let r2 = db.ingest_remote_projection(
        &scope,
        &json!({
            "threadId": "t-clip-remove",
            "sequence": 2,
            "full": true,
            "messages": [
                {"messageId": "m1", "role": "user", "version": 2, "createdAt": 100, "text": "head\n…\ntail", "clipped": true}
            ]
        }),
    )?;
    assert_eq!(r2.blocked, 1);
    assert!(db.message(&scope, "m1")?.is_none());
    let live_rows: i64 = conn.query_row(
        "SELECT count(*) FROM companion_messages WHERE scope_key=? AND message_id='m1' AND deleted=0",
        [&key],
        |r| r.get(0),
    )?;
    let active_rows: i64 = conn.query_row(
        "SELECT count(*) FROM active_blocked_messages WHERE scope_key=? AND message_id='m1'",
        [&key],
        |r| r.get(0),
    )?;
    assert_eq!(live_rows, 0);
    assert_eq!(active_rows, 1);
    assert!(
        db.claims(&scope)?
            .iter()
            .all(|c| c.status == ClaimStatus::Revoked),
        "claims anchored to removed clipped-blocked message must be revoked"
    );
    drop(conn);
    drop(db);
    fs::remove_dir_all(dir)?;
    Ok(())
}
