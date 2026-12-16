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
    let payload = json!({"threadId":"t","sequence":6,"messages":rows});
    let report = db.ingest_remote_projection(&scope, &payload)?;
    assert_eq!(report.blocked, 1);
    assert!(db.message(&scope, "m5")?.is_none());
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
