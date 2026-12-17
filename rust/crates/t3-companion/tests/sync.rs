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
        2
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
