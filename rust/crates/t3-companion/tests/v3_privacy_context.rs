use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use t3_companion::{
    config::Settings,
    runner::{CompanionRunner, Output, Usage},
    server::Service,
    *,
};
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<(String, String)>>,
    hold: AtomicBool,
    reply: Mutex<Option<Value>>,
}
impl CompanionRunner for Fake {
    fn run(&self, c: &Settings, p: &str, _: &AtomicBool) -> Result<Output> {
        let first = {
            let mut calls = self.calls.lock().map_err(|_| Error::Invalid)?;
            calls.push((c.model_id.clone(), p.into()));
            calls.len() == 1
        };
        let start = Instant::now();
        while self.hold.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut result =
            json!({"type":"Final","schema_version":3,"verdict":"complete","text":"answer"});
        if first {
            result["working_delta"] = json!({"constraints":"first-limit"});
        }
        let reply = self.reply.lock().map_err(|_| Error::Invalid)?;
        Ok(Output {
            text: reply.as_ref().unwrap_or(&result).to_string(),
            usage: Usage::default(),
        })
    }
}
struct Fixture(PathBuf, Arc<Service>, Arc<Fake>);
impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let dir = std::env::temp_dir()
            .canonicalize()?
            .join(format!("v3-{name}-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let f = Arc::new(Fake::default());
        Ok(Self(
            dir.clone(),
            Arc::new(Service::new(&dir, f.clone())?),
            f,
        ))
    }
    fn local(&self) -> Result<PathBuf> {
        let d = self
            .0
            .join("companion")
            .join(brief::project_brief_key("p")?);
        fs::create_dir_all(&d)?;
        Ok(d)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn params() -> Value {
    json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"ask","text":"private-sentinel","protocolVersion":3})
}
fn call(s: &Service, a: &str, p: &Value) -> Value {
    let r = s.dispatch(&format!("companion:{a}"), p);
    assert_eq!(r["ok"], true, "{a}: {r}");
    r
}
#[test]
fn no_public_brief_or_vault() -> Result<()> {
    let f = Fixture::new("private")?;
    let mut p = params();
    p["environmentId"] = json!("local");
    assert_eq!(
        f.1.dispatch("companion:brief:promote", &p)["code"],
        "PROTOCOL_RETIRED"
    );
    p["op"] = json!("add");
    p["baseRevision"] = json!(0);
    p["item"] = json!({"id":"a","kind":"goal","text":"private-sentinel"});
    call(&f.1, "strategy:apply", &p);
    assert!(!f.local()?.join("PROJECT_BRIEF.json").exists());
    assert!(!f.0.join("memory").exists());
    assert!(
        !call(&f.1, "brief:get", &p)
            .to_string()
            .contains("private-sentinel")
    );
    Ok(())
}
#[test]
fn migrate_once_and_do_not_resurrect() -> Result<()> {
    let f = Fixture::new("migration")?;
    let d = f.local()?;
    let path = d.join("companion.sqlite");
    rusqlite::Connection::open(&path)?.execute_batch("PRAGMA user_version=2")?;
    let b = json!({"schemaVersion":1,"ctoMode":"explore","confirmedRules":[{"id":"x","text":"confirmed","kind":"prohibition","polarity":"forbid","sourceThreadId":"t","promotedAtMs":1}],"advisorNotes":[{"summary":"not-confirmed"}]});
    fs::write(d.join("PROJECT_BRIEF.json"), b.to_string())?;
    let mut p = params();
    p["environmentId"] = json!("local");
    let card = call(&f.1, "strategy:get", &p);
    assert_eq!(card["mode"], "active");
    assert_eq!(card["items"][0]["text"], "confirmed");
    assert!(!card.to_string().contains("not-confirmed"));
    assert!(!d.join("PROJECT_BRIEF.json").exists());
    p["op"] = json!("remove");
    p["id"] = json!("x");
    p["baseRevision"] = card["revision"].clone();
    call(&f.1, "strategy:apply", &p);
    let reopened = Service::new(&f.0, f.2.clone())?;
    fs::write(d.join("PROJECT_BRIEF.json"), b.to_string())?;
    assert!(brief::read_brief(&f.0, &brief::project_brief_key("p")?)?.is_none());
    assert_eq!(call(&reopened, "strategy:get", &p)["items"], json!([]));
    assert!(!d.join("PROJECT_BRIEF.json").exists());
    assert_eq!(
        rusqlite::Connection::open(path)?
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        3
    );
    Ok(())
}
#[test]
fn observation_retention_keeps_advisor_baseline_outside_the_limit() -> Result<()> {
    let f = Fixture::new("observation-retention")?;
    let path = f.local()?.join("companion.sqlite");
    Store::open(&path, Config::default())?;
    let db = rusqlite::Connection::open(path)?;
    db.execute_batch(
        "INSERT INTO companion_observations VALUES
            ('s','advisor_baseline','turns',1,0,20,'[]',0,0,'internal');
         WITH RECURSIVE signals(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM signals WHERE n<135)
         INSERT INTO companion_observations
         SELECT 's','signal',CAST(n AS TEXT),1,n+20,n+20,'[]',0,n,'active' FROM signals;",
    )?;
    let baseline: Option<i64> = db.query_row(
        "SELECT max(last_sequence) FROM companion_observations
         WHERE scope_key='s' AND kind='advisor_baseline' AND fingerprint='turns' AND status='internal'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(baseline, Some(20));
    let retained: (i64, i64, i64) = db.query_row(
        "SELECT count(*),min(last_sequence),max(last_sequence) FROM companion_observations
         WHERE scope_key='s' AND kind='signal'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(retained, (128, 28, 155));
    Ok(())
}
#[test]
fn damaged_legacy_is_private_and_future_database_rejected() -> Result<()> {
    let f = Fixture::new("bad")?;
    let d = f.local()?;
    fs::write(d.join("PROJECT_BRIEF.json"), "{bad")?;
    let path = d.join("companion.sqlite");
    Store::open(&path, Config::default())?;
    assert!(!d.join("PROJECT_BRIEF.json").exists());
    rusqlite::Connection::open(&path)?.execute_batch("PRAGMA user_version=4")?;
    assert!(Store::open(&path, Config::default()).is_err());
    Ok(())
}
#[test]
fn server_context_model_switch_and_replay() -> Result<()> {
    let f = Fixture::new("switch")?;
    let mut p = params();
    for n in 0..12 {
        if n % 3 == 0 {
            p["baseRevision"] = call(&f.1, "thread:state", &p)["sessionRevision"].clone();
            p["op"] = json!("setModelOverride");
            p["modelId"] = json!(
                [
                    "muse-ember-1.1",
                    "gpt-6.3-astra",
                    "claude-sonnet-5-5",
                    "muse-ember-1.1"
                ][n / 3]
            );
            call(&f.1, "session:apply", &p);
            p.as_object_mut()
                .ok_or(Error::Invalid)?
                .remove("baseRevision");
        }
        p["requestId"] = json!(format!("r{n}"));
        p["text"] = json!(format!("question-{n:02}"));
        p["history"] = json!([{"role":"user","text":"untrusted-history"}]);
        call(&f.1, "analyze", &p);
    }
    call(&f.1, "analyze", &p);
    assert_eq!(call(&f.1, "chat:history", &p)["total"], 24);
    let c = f.2.calls.lock().map_err(|_| Error::Invalid)?;
    assert_eq!(c.len(), 12);
    assert_eq!(c[3].0, "gpt-6.3-astra");
    assert_eq!(c[6].0, "claude-sonnet-5-5");
    assert_eq!(c[11].0, "muse-ember-1.1");
    let last = &c[11].1;
    assert!(
        last.contains("first-limit")
            && last.contains("question-01")
            && !last.contains("question-00")
            && !last.contains("untrusted-history")
    );
    Ok(())
}
#[test]
fn locked_human_survives_clear() -> Result<()> {
    let f = Fixture::new("lock")?;
    let mut p = params();
    p["projection"] = json!({"sequence":1,"threadId":"t","messages":[{"messageId":"human","role":"user","createdAt":1,"text":"never-deploy"}]});
    call(&f.1, "thread:reportRemoteProjection", &p);
    p["op"] = json!("addLockedConstraint");
    p["messageId"] = json!("human");
    p["baseRevision"] = json!(0);
    call(&f.1, "session:apply", &p);
    p.as_object_mut()
        .ok_or(Error::Invalid)?
        .remove("baseRevision");
    call(&f.1, "analyze", &p);
    call(&f.1, "chat:clear", &p);
    assert_eq!(call(&f.1, "chat:history", &p)["total"], 0);
    p["projection"]["sequence"] = json!(2);
    p["projection"]["full"] = json!(true);
    p["projection"]["messages"] = json!([]);
    call(&f.1, "thread:reportRemoteProjection", &p);
    call(&f.1, "analyze", &p);
    assert!(
        f.2.calls.lock().map_err(|_| Error::Invalid)?[1]
            .1
            .contains("never-deploy")
    );
    Ok(())
}
#[test]
fn cancel_and_state_do_not_wait_for_inference() -> Result<()> {
    let f = Fixture::new("cancel")?;
    let p = params();
    let service = f.1.clone();
    f.2.hold.store(true, Ordering::Release);
    let h = std::thread::spawn(move || service.dispatch("companion:analyze", &params()));
    let start = Instant::now();
    while f.2.calls.lock().map_err(|_| Error::Invalid)?.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(5));
    }
    let start = Instant::now();
    call(&f.1, "thread:state", &p);
    call(&f.1, "cancel", &p);
    f.2.hold.store(false, Ordering::Release);
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(h.join().map_err(|_| Error::Invalid)?["code"], "CANCELLED");
    assert_eq!(call(&f.1, "chat:history", &p)["total"], 0);
    Ok(())
}
#[test]
fn config_preserves_remote_isolation() -> Result<()> {
    let f = Fixture::new("config")?;
    let mut p = params();
    call(&f.1, "analyze", &p);
    call(
        &f.1,
        "config:set",
        &json!({"config":{"livelyMotion":false}}),
    );
    assert_eq!(call(&f.1, "chat:history", &p)["total"], 2);
    p["projectId"] = json!("other");
    assert_eq!(call(&f.1, "chat:history", &p)["total"], 0);
    Ok(())
}
#[test]
fn interrupted_archive_recovers_only_adjacent_pairs_and_confirmed_rules() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("resume")?;
    let d = f.local()?;
    let path = d.join("companion.sqlite");
    let key = ScopeKey::new("local", "p", "w", "t")?.canonical()?;
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(include_str!("../src/schema.sql"))?;
    db.execute_batch("PRAGMA user_version=2;")?;
    for (role, text) in [
        ("assistant", "orphan"),
        ("user", "unanswered"),
        ("user", "question"),
        ("assistant", "answer"),
        ("user", "last"),
    ] {
        db.execute("INSERT INTO companion_chat_turns(scope_key,project_id,thread_id,role,redacted_text,created_at_ms) VALUES(?,'p','t',?,?,1)",[key.as_str(),role,text])?;
    }
    drop(db);
    let bytes=json!({"schemaVersion":1,"ctoMode":"explore","confirmedRules":[],"claims":[{"text":"do not import"}]}).to_string();
    let hash = t3_core::sha256_hex(bytes.as_bytes());
    fs::write(d.join(format!(".private-brief-{hash}.json")), bytes)?;
    let mut p = params();
    p["environmentId"] = json!("local");
    let c = call(&f.1, "strategy:get", &p);
    assert_eq!(c["mode"], "active");
    assert_eq!(c["items"], json!([]));
    let h = call(&f.1, "chat:history", &p);
    assert_eq!(h["total"], 2);
    assert_eq!(h["turns"][0]["text"], "question");
    assert_eq!(h["turns"][1]["text"], "answer");
    let db = rusqlite::Connection::open(&path)?;
    assert_eq!(db.query_row("SELECT count(*) FROM pragma_table_list WHERE strict=1 AND name IN ('companion_strategy','companion_session','companion_exchanges','companion_observations')",[],|r|r.get::<_,i64>(0))?,4);
    assert_eq!(
        db.query_row("SELECT legacy_digest FROM companion_strategy", [], |r| {
            r.get::<_, String>(0)
        })?,
        hash
    );
    let backup = fs::read_dir(&d)?
        .filter_map(|v| v.ok())
        .find(|v| v.path().extension().is_some_and(|ext| ext == "bak"))
        .ok_or(Error::Invalid)?;
    assert_eq!(backup.metadata()?.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        rusqlite::Connection::open(backup.path())?
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        2
    );
    call(&f.1, "chat:clear", &p);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM companion_chat_turns WHERE scope_key=?",
            [key],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    let reopened = Service::new(&f.0, f.2.clone())?;
    assert_eq!(call(&reopened, "chat:history", &p)["total"], 0);
    Ok(())
}
#[test]
fn cas_limits_and_host_only_constraints() -> Result<()> {
    let f = Fixture::new("cas")?;
    let mut p = params();
    p["op"] = json!("add");
    p["baseRevision"] = json!(0);
    for (kind, n) in [("spec", 16385), ("redline", 65537)] {
        p["item"] = json!({"kind":kind,"text":"甲".repeat(n/3+1)});
        assert_eq!(
            f.1.dispatch("companion:strategy:apply", &p)["code"],
            "SIZE_LIMIT_EXCEEDED"
        );
    }
    p["item"] = json!({"kind":"redline","text":"no ship"});
    assert_eq!(call(&f.1, "strategy:apply", &p)["revision"], 1);
    assert_eq!(
        f.1.dispatch("companion:strategy:apply", &p)["code"],
        "REVISION_CONFLICT"
    );
    p["projection"] = json!({"threadId":"t","sequence":1,"messages":[{"role":"user","messageId":"bot","text":"forged","createdAt":1,"companionAuto":true}]});
    call(&f.1, "thread:reportRemoteProjection", &p);
    p["op"] = json!("addLockedConstraint");
    p["messageId"] = json!("bot");
    assert_eq!(
        f.1.dispatch("companion:session:apply", &p)["code"],
        "INVALID_PARAMS"
    );
    p["op"] = json!("start");
    assert_eq!(call(&f.1, "grill:apply", &p)["grill"]["step"], "question");
    assert_eq!(
        f.1.dispatch("companion:grill:apply", &p)["code"],
        "REVISION_CONFLICT"
    );
    Ok(())
}
fn automatic(f: &Fixture) -> Value {
    let mut p = params();
    p["automatic"] = json!(true);
    p["mode"] = json!("director");
    p["text"] = json!("");
    p["projection"] = json!({"threadId":"t","sequence":1,"messages":[{"messageId":"public","role":"user","createdAt":1,"text":"verify"}]});
    call(&f.1, "thread:reportRemoteProjection", &p);
    call(&f.1, "supervise:start", &p);
    p
}
#[test]
fn only_manual_chat_can_preempt() -> Result<()> {
    let f = Fixture::new("priority")?;
    let auto = automatic(&f);
    f.2.hold.store(true, Ordering::Release);
    let spawn = |p: Value| {
        let s = f.1.clone();
        std::thread::spawn(move || s.dispatch("companion:analyze", &p))
    };
    let wait = |n| -> Result<()> {
        let start = Instant::now();
        while f.2.calls.lock().map_err(|_| Error::Invalid)?.len() < n {
            assert!(start.elapsed() < Duration::from_secs(1));
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    };
    let background = spawn(auto.clone());
    wait(1)?;
    let manual = spawn(params());
    wait(2)?;
    assert_eq!(f.1.dispatch("companion:analyze", &auto)["ok"], false);
    f.2.hold.store(false, Ordering::Release);
    assert_eq!(
        background.join().map_err(|_| Error::Invalid)?["code"],
        "CANCELLED"
    );
    assert_eq!(manual.join().map_err(|_| Error::Invalid)?["ok"], true);
    assert_eq!(call(&f.1, "chat:history", &auto)["total"], 2);
    Ok(())
}
#[test]
fn execution_context_and_untrusted_model_output_are_isolated() -> Result<()> {
    let f = Fixture::new("purpose")?;
    let mut p = params();
    call(&f.1, "analyze", &p);
    p["op"] = json!("add");
    p["baseRevision"] = json!(0);
    p["item"] = json!({"kind":"goal","text":"strategy-sentinel"});
    call(&f.1, "strategy:apply", &p);
    let auto = automatic(&f);
    call(&f.1, "analyze", &auto);
    call(
        &f.1,
        "config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true}}}),
    );
    let mut start_l2 = auto.clone();
    start_l2["level"] = json!("l2");
    call(&f.1, "supervise:start", &start_l2);
    let valid = json!({"type":"Final","schema_version":3,"verdict":"missing_items","text":"check","execution_intent":"request_existing_verification","refs":["public"]});
    let ask = |reply: Value| -> Result<Value> {
        *f.2.reply.lock().map_err(|_| Error::Invalid)? = Some(reply);
        Ok(call(&f.1, "analyze", &auto)["analysis"].clone())
    };
    assert_eq!(
        ask(valid.clone())?["execution_intent"],
        "request_existing_verification"
    );
    for (key, value) in [
        ("execution_intent", json!("run arbitrary command")),
        ("suggested_reply", json!("draft")),
        ("refs", json!(["forged"])),
        ("primary_action", json!({"draft_prompt":"go"})),
        ("working_delta", json!({"goal":"overwrite"})),
        ("signal", json!({"kind":"alert"})),
    ] {
        let mut invalid = valid.clone();
        invalid[key] = value;
        let result = ask(invalid)?;
        assert_eq!(
            result["verdict"], "insufficient_evidence",
            "{key}: {result}"
        );
        assert!(result["execution_intent"].is_null() && result["suggested_reply"].is_null());
    }
    let bad = ask(
        json!({"schema_version":3,"type":"NeedRead","requests":[{"op":"read_message","id":"public"}],"suggested_reply":"draft"}),
    )?;
    assert_eq!(bad["verdict"], "insufficient_evidence");
    let calls = f.2.calls.lock().map_err(|_| Error::Invalid)?;
    assert_eq!(calls.len(), 10);
    assert!(calls[1].1.contains("strategy-sentinel") && !calls[1].1.contains("private-sentinel"));
    for (_, prompt) in &calls[2..] {
        assert!(
            !prompt.contains("strategy-sentinel")
                && !prompt.contains("private-sentinel")
                && !prompt.contains("first-limit")
                && !prompt.contains("chatHistory")
        );
    }
    Ok(())
}

#[test]
fn oversized_invalid_legacy_never_stays_public() -> Result<()> {
    let f = Fixture::new("oversized")?;
    let dir = f.local()?;
    let data = vec![b'x'; 512 * 1024 + 1];
    let private = dir.join(format!(
        ".private-brief-{}.json",
        t3_core::sha256_hex(&data)
    ));
    fs::write(dir.join("PROJECT_BRIEF.json"), &data)?;
    let _ = Store::open(&dir.join("companion.sqlite"), Config::default());
    assert!(!dir.join("PROJECT_BRIEF.json").exists());
    assert_eq!(fs::read(private)?, data);
    Ok(())
}
#[test]
fn legacy_client_cannot_claim_an_execution_attempt() -> Result<()> {
    let f = Fixture::new("handshake")?;
    let mut p = automatic(&f);
    call(
        &f.1,
        "config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true}}}),
    );
    let mut start_l2 = p.clone();
    start_l2["level"] = json!("l2");
    call(&f.1, "supervise:start", &start_l2);
    let state = call(&f.1, "thread:state", &p);
    p["op"] = json!("claimL2Attempt");
    p["baseRevision"] = state["sessionRevision"].clone();
    p["authGeneration"] = state["authGeneration"].clone();
    p["sourceSequence"] = json!(1);
    p["draftDigest"] = json!("a".repeat(64));
    p["attemptId"] = json!("legacy-client");
    p.as_object_mut()
        .ok_or(Error::Invalid)?
        .remove("protocolVersion");
    assert_eq!(f.1.dispatch("companion:session:apply", &p)["ok"], false);
    p["protocolVersion"] = json!(2);
    assert_eq!(f.1.dispatch("companion:session:apply", &p)["ok"], false);
    assert!(call(&f.1, "thread:state", &p)["pendingL2"].is_null());
    Ok(())
}

#[test]
fn structured_summary_preserves_trailing_corrections_and_valid_json() -> Result<()> {
    let f = Fixture::new("summary")?;
    let mut p = params();
    let mut messages = vec![];
    for n in 0..17 {
        let (role, end) = match n {
            0 => ("user", "目标"),
            1 => ("user", "但是不要上线"),
            2 => ("user", "如何验收？"),
            16 => ("assistant", "验证完成"),
            _ => ("user", "继续"),
        };
        messages.push(json!({"role":role,"messageId":format!("m{n}"),"createdAt":n+1,"text":format!("{}{end}","\"".repeat(150))}));
    }
    p["projection"] = json!({"threadId":"t","sequence":1,"messages":messages});
    call(&f.1, "thread:reportRemoteProjection", &p);
    call(&f.1, "analyze", &p);
    let calls = f.2.calls.lock().map_err(|_| Error::Invalid)?;
    let evidence: Value =
        serde_json::from_str(calls[0].1.rsplit_once("证据=").ok_or(Error::Invalid)?.1)?;
    let summary: Value =
        serde_json::from_str(evidence["summaries"][0][1].as_str().ok_or(Error::Invalid)?)?;
    for (key, end) in [
        ("goal", "目标"),
        ("correction", "但是不要上线"),
        ("openQuestion", "如何验收？"),
        ("result", "验证完成"),
    ] {
        assert!(
            summary[key].as_str().is_some_and(|s| s.ends_with(end)),
            "{summary}"
        );
    }
    Ok(())
}

fn migrate_legacy_rules(name: &str, texts: Vec<String>) -> Result<Value> {
    let f = Fixture::new(name)?;
    let dir = f.local()?;
    let path = dir.join("companion.sqlite");
    rusqlite::Connection::open(&path)?.execute_batch("PRAGMA user_version=2")?;
    let brief = brief::ProjectBrief {
        confirmed_rules: texts
            .into_iter()
            .enumerate()
            .map(|(i, text)| brief::BriefRule {
                id: format!("rule-{i}"),
                kind: Kind::Prohibition,
                polarity: Polarity::Forbid,
                text,
                source_thread_id: "t".into(),
                promoted_at_ms: 1,
            })
            .collect(),
        ..Default::default()
    };
    let bytes = serde_json::to_vec(&brief)?;
    let digest = t3_core::sha256_hex(&bytes);
    let archive = dir.join(format!(".private-brief-{digest}.json"));
    fs::write(dir.join("PROJECT_BRIEF.json"), &bytes)?;
    // Interrupt the first attempt between VACUUM and archive publication.
    fs::create_dir(&archive)?;
    assert!(Store::open(&path, Config::default()).is_err());
    fs::remove_dir(&archive)?;
    Store::open(&path, Config::default())?;
    Store::open(&path, Config::default())?;
    assert_eq!(fs::read(archive)?, bytes);
    assert!(!dir.join("PROJECT_BRIEF.json").exists());
    let db = rusqlite::Connection::open(path)?;
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        3
    );
    let (stored, items): (String, String) = db.query_row(
        "SELECT legacy_digest,items_json FROM companion_strategy",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(stored, digest);
    assert_eq!(
        fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "bak"))
            .count(),
        1
    );
    Ok(serde_json::from_str(&items)?)
}

#[test]
fn r2_legacy_large_card_keeps_whole_rules_within_budget() -> Result<()> {
    let items = migrate_legacy_rules("large-card", vec!["x".repeat(1024); 96])?;
    let rules = items.as_array().ok_or(Error::Invalid)?;
    assert!(!rules.is_empty() && rules.len() < 96);
    assert!(rules.iter().all(|r| r["text"] == "x".repeat(1024)));
    assert!(serde_json::to_vec(&items)?.len() <= 65536);
    Ok(())
}

#[test]
fn r2_legacy_blocked_rule_does_not_block_upgrade() -> Result<()> {
    let pem_marker = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let items = migrate_legacy_rules(
        "blocked-card",
        vec!["before".into(), pem_marker, "after".into()],
    )?;
    assert_eq!(items.as_array().ok_or(Error::Invalid)?.len(), 2);
    assert_eq!(items[0]["text"], "before");
    assert_eq!(items[1]["text"], "after");
    Ok(())
}

#[test]
fn r2_overflow_returns_safe_final_without_inference() -> Result<()> {
    let f = Fixture::new("overflow")?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let mut db = Store::open(&f.local()?.join("companion.sqlite"), Config::default())?;
    let text = "禁".repeat(8001);
    let path = f.0.join("state.sqlite");
    let source_db = rusqlite::Connection::open(&path)?;
    source_db.execute_batch("CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1);
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES('t','p');
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER) STRICT;")?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        source_db.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    source_db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m','user',?,1)",
        [json!({"text":text}).to_string()],
    )?;
    db.sync_local(&scope, &path)?;
    let source = db.message(&scope, "m")?.ok_or(Error::Invalid)?;
    let claim = Claim::anchor(
        &scope,
        &source,
        "c",
        Kind::Prohibition,
        Polarity::Forbid,
        &text,
    )?;
    db.append_ledger_delta_cas(&scope, 0, &[claim])?;
    assert!(matches!(
        db.render_prompt(&scope, 8000),
        Err(Error::ConstraintOverflow)
    ));
    drop(db);
    let mut p = params();
    p["environmentId"] = json!("local");
    p["statePath"] = json!(path);
    let out = call(&f.1, "analyze", &p);
    assert_eq!(out["analysis"]["verdict"], "insufficient_evidence");
    for key in ["suggested_reply", "execution_intent", "primary_action"] {
        assert_eq!(out["analysis"].get(key), Some(&Value::Null));
    }
    assert!(f.2.calls.lock().map_err(|_| Error::Invalid)?.is_empty());
    assert_eq!(call(&f.1, "chat:history", &p)["total"], 0);
    Ok(())
}

#[test]
fn r2_replay_restores_business_words_only() -> Result<()> {
    let f = Fixture::new("replay-words")?;
    call(
        &f.1,
        "config:set",
        &json!({"config":{"redaction":{"customWords":["MoonCo"]}}}),
    );
    let mut p = params();
    p["requestId"] = json!("repeat");
    let fake_key = ["sk", "-", "testfixture123"].concat();
    *f.2.reply.lock().map_err(|_| Error::Invalid)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "missing_items",
        "text": format!("check MoonCo {fake_key}"),
        "suggested_reply": format!("verify MoonCo {fake_key}")
    }));
    let first = call(&f.1, "analyze", &p);
    let replay = call(&f.1, "analyze", &p);
    assert_eq!(replay["replayed"], true);
    assert_eq!(f.2.calls.lock().map_err(|_| Error::Invalid)?.len(), 1);
    for key in ["text", "suggested_reply"] {
        let s = first["analysis"][key].as_str().ok_or(Error::Invalid)?;
        assert!(s.contains("MoonCo") && s.contains("{{API_KEY_") && !s.contains(&fake_key));
        assert_eq!(replay["analysis"][key], s);
    }
    for (key, value) in first["analysis"].as_object().ok_or(Error::Invalid)? {
        assert!(
            replay["analysis"].get(key).is_some(),
            "missing {key}: {value}"
        );
    }
    assert_eq!(replay["analysis"].get("primary_action"), Some(&Value::Null));
    Ok(())
}

#[test]
fn supervise_returns_current_session_authorization() -> Result<()> {
    let f = Fixture::new("supervise-authorization")?;
    let p = params();
    let initial = call(&f.1, "thread:state", &p);
    for (action, active, delta) in [
        ("supervise:start", true, 1),
        ("supervise:start", true, 1),
        ("supervise:stop", false, 2),
        ("supervise:stop", false, 2),
    ] {
        let reply = call(&f.1, action, &p);
        let current = call(&f.1, "thread:state", &p);
        assert_eq!(reply["supervising"], active);
        for field in ["sessionRevision", "authGeneration"] {
            let base = initial[field].as_u64().ok_or(Error::Invalid)?;
            assert_eq!(reply[field], base + delta, "{action} {field}");
            assert_eq!(reply[field], current[field]);
        }
    }
    Ok(())
}
