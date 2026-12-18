use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};
use t3_companion::{
    advisor::{AdvisorRunner, GeminiCliAdvisor},
    brief::*,
    config::Settings,
    runner::{CompanionRunner, Output, Usage},
    server::Service,
    *,
};
struct Fixture(PathBuf);
impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("brief-{name}-{}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("project"))?;
        Ok(Self(root))
    }
    fn params(&self) -> Value {
        json!({"environmentId":"local","projectId":"p","worktreeId":"w","threadId":"t","projectRoot":self.0.join("project"),"statePath":self.0.join("projection.sqlite")})
    }
    fn dir(&self) -> Result<PathBuf> {
        Ok(self.0.join("companion").join(project_brief_key("p")?))
    }
    fn cli(&self, body: &str) -> Result<GeminiCliAdvisor> {
        let path = self.0.join("advisor");
        fs::write(
            &path,
            format!(
                r#"#!/bin/sh
if [ "$1" = status ]; then
    echo '{{"available":true,"policy":{{"enabled":true}}}}'
    exit 0
fi
[ "$1" = advise ] && [ "$2" = --cwd ] && [ "$4" = --mode ] && [ "$5" = plan ] && [ "$6" = --brief ] || exit 9
{body}
"#
            ),
        )?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        Ok(GeminiCliAdvisor::with_binary(path))
    }
    fn service(&self, body: &str) -> Result<Service> {
        Service::with_advisor(&self.0, Arc::new(Missing), Arc::new(self.cli(body)?))
    }
    fn projection(&self, turns: usize) -> Result<()> {
        let db = rusqlite::Connection::open(self.0.join("projection.sqlite"))?;
        db.execute_batch("CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1);
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES('t','p');
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER) STRICT;")?;
        for i in 1..=turns {
            db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES('t',?,'user',?,?)",
                rusqlite::params![
                    format!("m{i}"),
                    json!({"text":"ship"}).to_string(),
                    i as i64
                ],
            )?;
        }
        for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
            db.execute_batch(&format!("CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"))?;
        }
        Ok(())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
struct Missing;
impl CompanionRunner for Missing {
    fn run(&self, _: &Settings, _: &str, _: &AtomicBool) -> Result<Output> {
        Ok(Output{text:json!({"type":"Final","verdict":"missing_items","text":"pending","primary_action":{"draft_prompt":"fix"}}).to_string(),usage:Usage::default()})
    }
}
fn blocked() -> String {
    ["PROD", "_ROOT_", "PASSWORD", "=synthetic"].concat()
}
fn sample() -> String {
    ["sk", "-synthetic", "1010101010"].concat()
}

#[test]
fn brief_lifecycle_atomic_redaction_and_remote_denial() -> Result<()> {
    let f = Fixture::new("lifecycle")?;
    let s = f.service("exit 9")?;
    let mut p = f.params();
    p["environmentId"] = json!("remote");
    for action in [
        "companion:brief:get",
        "companion:brief:refresh",
        "companion:brief:promote",
        "companion:brief:dismiss",
        "companion:advisor:run",
    ] {
        assert_eq!(s.dispatch(action, &p)["code"], "INVALID_PARAMS");
    }
    assert!(!f.dir()?.exists());
    assert_eq!(
        s.dispatch("companion:thread:state", &p)["advisorHint"],
        Value::Null
    );
    p["environmentId"] = json!("local");
    assert_eq!(
        s.dispatch("companion:brief:get", &p)["brief"]["schemaVersion"],
        1
    );
    fs::write(f.0.join("project/README.md"), "text")?;
    p["text"] = json!(sample());
    let v = s.dispatch("companion:brief:promote", &p);
    assert_eq!(v["ok"], true, "{v}");
    assert!(
        v["markdown"]
            .as_str()
            .is_some_and(|s| s.contains("{{API_KEY_"))
    );
    let file = f.dir()?.join("PROJECT_BRIEF.json");
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    let before = fs::read_to_string(&file)?;
    assert!(!before.contains(&sample()));
    p["text"] = json!(blocked());
    assert_eq!(
        s.dispatch("companion:brief:promote", &p)["code"],
        "REDACTION_BLOCKED"
    );
    assert_eq!(fs::read_to_string(&file)?, before);
    p["text"] = json!("不要重启");
    p["kind"] = json!("prohibition");
    let v = s.dispatch("companion:brief:promote", &p);
    assert_eq!(v["brief"]["confirmedRules"][0]["polarity"], "forbid");
    p["id"] = v["brief"]["confirmedRules"][0]["id"].clone();
    let v = s.dispatch("companion:brief:refresh", &p);
    assert_eq!(
        v["brief"]["workspaceSnapshot"]["tree"][0], "README.md",
        "{v}"
    );
    assert_eq!(
        s.dispatch("companion:brief:dismiss", &p)["brief"]["confirmedRules"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    fs::remove_file(&file)?;
    symlink(f.0.join("project/README.md"), &file)?;
    assert!(load_brief(&f.0, &project_brief_key("p")?).is_err());
    assert!(save_brief(&f.0, &project_brief_key("p")?, &ProjectBrief::default()).is_err());
    assert_eq!(fs::read_to_string(f.0.join("project/README.md"))?, "text");
    Ok(())
}
#[test]
fn confirmed_ledger_and_caps() -> Result<()> {
    let f = Fixture::new("ledger")?;
    let s = f.service("exit 9")?;
    let p = f.params();
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let dir = f.dir()?;
    fs::create_dir(&dir)?;
    let mut db = Store::open(&dir.join("companion.sqlite"), Config::default())?;
    db.upsert_redacted_message(&scope, &Incoming::human("m", 1, "计划 漏项"))?;
    let msg = db.message(&scope, "m")?.ok_or(Error::Invalid)?;
    let ops = [
        Claim::anchor(&scope, &msg, "a", Kind::Goal, Polarity::Require, "计划")?,
        Claim::anchor(&scope, &msg, "b", Kind::Gap, Polarity::Require, "漏项")?,
    ];
    let rev = db.append_ledger_delta_cas(&scope, 0, &ops)?;
    let rev = db.confirm_claim_cas(&scope, rev, "a")?;
    db.confirm_claim_cas(&scope, rev, "b")?;
    let v = s.dispatch("companion:brief:refresh", &p);
    assert_eq!(v["brief"]["confirmedRules"][0]["text"], "计划", "{v}");
    assert_eq!(v["brief"]["openGaps"][0]["text"], "漏项");
    let mut brief = ProjectBrief::default();
    for i in 0..50 {
        brief.confirmed_rules.push(BriefRule {
            id: i.to_string(),
            kind: Kind::Goal,
            polarity: Polarity::Require,
            text: "长".repeat(200),
            source_thread_id: "t".into(),
            promoted_at_ms: i,
        });
        brief.open_gaps.push(BriefGap {
            id: i.to_string(),
            text: "长".repeat(200),
            source_thread_id: "t".into(),
            updated_at_ms: i,
        });
    }
    let key = project_brief_key("p")?;
    save_brief(&f.0, &key, &brief)?;
    let brief = load_brief(&f.0, &key)?;
    assert_eq!(brief.confirmed_rules.len(), 40);
    assert_eq!(brief.open_gaps.len(), 20);
    assert!(render_brief_markdown(&brief, None).len() <= 6144);
    Ok(())
}
#[test]
fn automatic_boundaries_cooldown_and_manual_override() -> Result<()> {
    let f = Fixture::new("bootstrap")?;
    f.projection(1)?;
    let mut p = f.params();
    let s = f.service("echo '# advice'")?;
    p["automatic"] = json!(true);
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "INVALID_PARAMS"
    );
    s.dispatch("companion:supervise:start", &p);
    let v = s.dispatch("companion:thread:state", &p);
    assert_eq!(
        v["advisorHint"]["triggerReason"], "project_bootstrap",
        "{v}"
    );
    assert_eq!(v["advisorHint"]["nextAdvisorTurnsRemaining"], 0);
    p["trigger"] = json!("bogus");
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "INVALID_PARAMS"
    );
    p["trigger"] = json!("project_bootstrap");
    let v = s.dispatch("companion:advisor:run", &p);
    assert_eq!(
        v["brief"]["advisorNotes"][0]["trigger"], "project_bootstrap",
        "{v}"
    );
    assert_eq!(v["brief"]["lastAdvisorProjectTurns"], 1);
    let hint = &s.dispatch("companion:thread:state", &p)["advisorHint"];
    assert_eq!(hint["autoRunsUsed"], 1);
    assert_eq!(hint["maxAutoPerThread"], 20);
    assert_eq!(hint["threadTurns"], 1);
    assert_eq!(hint["triggerReason"], Value::Null);
    assert_eq!(hint["nextAdvisorTurnsRemaining"], 20);
    assert!(
        hint["cooldownRemainingSecs"]
            .as_u64()
            .is_some_and(|s| s > 890 && s <= 900)
    );
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "INVALID_PARAMS"
    );
    p["automatic"] = json!(false);
    let manual = s.dispatch("companion:advisor:run", &p);
    assert_eq!(manual["advice"]["summary"], "# advice");
    assert_eq!(manual["brief"]["advisorNotes"][0]["trigger"], "manual");
    Ok(())
}
#[test]
fn cli_redaction_exit_codes_and_notes() -> Result<()> {
    let f = Fixture::new("cli")?;
    let mut p = f.params();
    for (exit, code) in [
        (11, "REDACTION_BLOCKED"),
        (3, "ADVISOR_NEEDS_INTERACTION"),
        (4, "DEADLINE_EXCEEDED"),
        (5, "COMPANION_UNAVAILABLE"),
    ] {
        let s = f.service(&format!("exit {exit}"))?;
        assert_eq!(s.dispatch("companion:advisor:run", &p)["code"], code);
    }
    let s=f.service(&format!(r#"printf '%s' "$7" > "$3/../captured"
head -c 200000 /dev/zero >&2
echo '{}'"#,json!({"plan":format!("{}{}",sample(),"长".repeat(1700)),"driftDetected":true,"nextSuggestion":sample(),"draftPrompt":"test"})))?;
    assert_eq!(
        s.dispatch("companion:advisor:status", &json!({}))["available"],
        true
    );
    p["question"] = json!(blocked());
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "REDACTION_BLOCKED"
    );
    assert!(!f.0.join("captured").exists());
    p["question"] = json!(sample());
    for _ in 0..4 {
        let v = s.dispatch("companion:advisor:run", &p);
        assert_eq!(v["advice"]["driftDetected"], true, "{v}");
        assert!(!v.to_string().contains(&sample()));
    }
    let prompt = fs::read_to_string(f.0.join("captured"))?;
    assert!(prompt.contains("oversized_dirty_files") && prompt.contains("验收"));
    assert!(prompt.contains("非空草稿只写一段") && prompt.contains("大白话指令"));
    assert!(prompt.contains("不出现双段标题"));
    assert!(!prompt.contains("【大白话目标（可直接改）】"));
    assert!(!prompt.contains("【给主 AI 的工程细节】"));
    assert!(!prompt.contains("【给执行 AI 的技术明细】"));
    assert!(!prompt.contains(&sample()) && prompt.contains("{{API_KEY_"));
    let brief = load_brief(&f.0, &project_brief_key("p")?)?;
    assert_eq!(brief.advisor_notes.len(), 3);
    assert_eq!(brief.advisor_notes[0].summary.chars().count(), 1500);
    assert_eq!(
        f.service(&format!("echo '{}'", blocked()))?
            .dispatch("companion:advisor:run", &p)["code"],
        "REDACTION_BLOCKED"
    );
    Ok(())
}
#[test]
fn cli_timeout_and_scope_cancel() -> Result<()> {
    let f = Fixture::new("cancel")?;
    let cli = f.cli("sleep 6")?;
    assert!(matches!(
        cli.advise(
            &f.0,
            "clean",
            Duration::from_millis(50),
            &AtomicBool::new(false)
        ),
        Err(Error::Deadline)
    ));
    let s = f.service(
        r#"touch "$3/../started"
sleep 6
echo unexpected"#,
    )?;
    let p = f.params();
    let start = Instant::now();
    thread::scope(|scope| -> Result<()> {
        let task = scope.spawn(|| s.dispatch("companion:advisor:run", &p));
        while !f.0.join("started").exists() && start.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(f.0.join("started").exists());
        assert_eq!(s.dispatch("companion:cancel", &p)["cancelled"], true);
        assert_eq!(
            task.join().map_err(|_| Error::Unavailable)?["code"],
            "CANCELLED"
        );
        Ok(())
    })?;
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(!f.dir()?.join("PROJECT_BRIEF.json").exists());
    Ok(())
}
#[test]
fn advise_timeout_cap_allows_over_240s_up_to_1800s() {
    use t3_companion::advisor::{MAX_ADVISE_TIMEOUT, capped_advise_timeout};
    // 方案 A（全员 Carbon + 30 分钟预算）：旧 240s 硬顶放宽至 1800s。
    assert_eq!(MAX_ADVISE_TIMEOUT, Duration::from_secs(1800));
    assert_eq!(
        capped_advise_timeout(Duration::from_secs(241)),
        Duration::from_secs(241)
    );
    assert_eq!(
        capped_advise_timeout(Duration::from_secs(1800)),
        Duration::from_secs(1800)
    );
    assert_eq!(
        capped_advise_timeout(Duration::from_secs(3600)),
        Duration::from_secs(1800)
    );
    assert_eq!(
        capped_advise_timeout(Duration::from_secs(5)),
        Duration::from_secs(5)
    );
}
#[test]
fn config_defaults_and_validation() -> Result<()> {
    let old: Settings = serde_json::from_str("{}")?;
    assert!(old.advisor.enabled && old.advisor.auto_escalate);
    assert_eq!(old.advisor.max_auto_per_thread, 20);
    assert_eq!(old.advisor.turns_hygiene_threshold, 10);
    assert_eq!(old.advisor.stalled_turns_threshold, 6);
    assert_eq!(old.advisor.project_turns_threshold, 20);
    assert_eq!(old.advisor.project_sessions_threshold, 4);
    for (field, value) in [
        ("cooldownMins", 0),
        ("cooldownMins", 241),
        ("maxAutoPerThread", 0),
        ("maxAutoPerThread", 51),
        ("dirtyFilesThreshold", 0),
        ("dirtyFilesThreshold", 201),
        ("turnsHygieneThreshold", 3),
        ("turnsHygieneThreshold", 201),
        ("stalledTurnsThreshold", 2),
        ("stalledTurnsThreshold", 51),
        ("projectTurnsThreshold", 5),
        ("projectTurnsThreshold", 501),
        ("projectSessionsThreshold", 1),
        ("projectSessionsThreshold", 51),
    ] {
        let config: Settings = serde_json::from_value(json!({"advisor":{(field):value}}))?;
        assert!(config.validate().is_err());
    }
    Ok(())
}

#[test]
fn another_thread_can_promote_during_advice_without_lost_update() -> Result<()> {
    let f = Fixture::new("interleave")?;
    let service = f.service(
        r#"touch "$3/../started"
i=0
while [ ! -e "$3/../released" ]; do
  i=$((i+1))
  [ "$i" -lt 150 ] || exit 8
  sleep 0.02
done
echo complete"#,
    )?;
    let p = f.params();
    thread::scope(|scope| -> Result<()> {
        let task = scope.spawn(|| service.dispatch("companion:advisor:run", &p));
        let start = Instant::now();
        while !f.0.join("started").exists() && start.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(f.0.join("started").exists());
        let mut second = f.params();
        second["threadId"] = json!("other");
        second["text"] = json!("并发写入");
        let busy = service.dispatch("companion:advisor:run", &second);
        let cancelled = service.dispatch("companion:cancel", &second);
        let promoted = service.dispatch("companion:brief:promote", &second);
        fs::write(f.0.join("released"), "")?;
        assert_eq!(busy["code"], "COMPANION_UNAVAILABLE");
        assert_eq!(cancelled["cancelled"], true);
        assert_eq!(promoted["ok"], true);
        let result = task.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(result["brief"]["confirmedRules"][0]["text"], "并发写入");
        assert_eq!(result["brief"]["advisorNotes"][0]["summary"], "complete");
        Ok(())
    })
}

#[test]
fn anchored_promote_survives_refresh_and_dedupes_on_confirm() -> Result<()> {
    let f = Fixture::new("anchored-promote")?;
    let s = f.service("exit 9")?;
    let p = f.params();
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let dir = f.dir()?;
    fs::create_dir(&dir)?;
    let mut db = Store::open(&dir.join("companion.sqlite"), Config::default())?;
    db.upsert_redacted_message(&scope, &Incoming::human("m1", 1, "禁止重启服务"))?;
    db.upsert_redacted_message(&scope, &Incoming::human("m2", 2, "漏项待确认"))?;
    let m1 = db.message(&scope, "m1")?.ok_or(Error::Invalid)?;
    let m2 = db.message(&scope, "m2")?.ok_or(Error::Invalid)?;
    let ops = [
        Claim::anchor(
            &scope,
            &m1,
            "prohibit",
            Kind::Prohibition,
            Polarity::Forbid,
            "禁止重启服务",
        )?,
        Claim::anchor(
            &scope,
            &m2,
            "gap",
            Kind::Gap,
            Polarity::Require,
            "漏项待确认",
        )?,
    ];
    let rev = db.append_ledger_delta_cas(&scope, 0, &ops)?;

    let mut pp = p.clone();
    pp["claimId"] = json!("prohibit");
    let v = s.dispatch("companion:brief:promote", &pp);
    assert_eq!(v["ok"], true, "{v}");
    assert!(
        v["brief"]["confirmedRules"]
            .as_array()
            .is_some_and(|a| a.iter().any(|r| r["text"] == "禁止重启服务")),
        "{v}"
    );

    let mut pp = p.clone();
    pp["claimId"] = json!("gap");
    let v = s.dispatch("companion:brief:promote", &pp);
    assert_eq!(v["ok"], true, "{v}");
    assert!(
        v["brief"]["openGaps"]
            .as_array()
            .is_some_and(|a| a.iter().any(|g| g["text"] == "漏项待确认")),
        "{v}"
    );
    assert!(
        v["brief"]["confirmedRules"]
            .as_array()
            .is_some_and(|a| a.iter().all(|r| r["text"] != "漏项待确认")),
        "{v}"
    );

    let v = s.dispatch("companion:brief:refresh", &p);
    assert_eq!(v["ok"], true, "{v}");
    assert!(
        v["brief"]["confirmedRules"]
            .as_array()
            .is_some_and(|a| a.iter().any(|r| r["text"] == "禁止重启服务"
                && r["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("promoted-claim-")))),
        "{v}"
    );
    assert!(
        v["brief"]["openGaps"]
            .as_array()
            .is_some_and(|a| a.iter().any(|g| g["text"] == "漏项待确认"
                && g["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("promoted-claim-")))),
        "{v}"
    );

    let rev = db.confirm_claim_cas(&scope, rev, "prohibit")?;
    let _ = rev;
    let v = s.dispatch("companion:brief:refresh", &p);
    assert_eq!(v["ok"], true, "{v}");
    let for_text: Vec<&Value> = v["brief"]["confirmedRules"]
        .as_array()
        .map(|a| a.iter().filter(|r| r["text"] == "禁止重启服务").collect())
        .unwrap_or_default();
    assert_eq!(for_text.len(), 1, "{v}");
    assert!(
        for_text[0]["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("claim-") && !id.starts_with("promoted-")),
        "{v}"
    );
    assert!(
        v["brief"]["openGaps"]
            .as_array()
            .is_some_and(|a| a.iter().any(|g| g["text"] == "漏项待确认")),
        "{v}"
    );

    let mut fp = p.clone();
    fp["term"] = json!("漏项待确认");
    let v = s.dispatch("companion:ledger:forget", &fp);
    assert_eq!(v["ok"], true, "{v}");
    let v = s.dispatch("companion:brief:refresh", &p);
    assert_eq!(v["ok"], true, "{v}");
    assert!(
        v["brief"]["openGaps"]
            .as_array()
            .is_some_and(|a| a.iter().all(|g| g["text"] != "漏项待确认")),
        "{v}"
    );
    assert!(
        v["brief"]["confirmedRules"]
            .as_array()
            .is_some_and(|a| a.iter().all(|r| r["text"] != "漏项待确认")),
        "{v}"
    );
    Ok(())
}

#[test]
fn advisor_unwraps_fenced_structured_plan_and_falls_back_to_text() -> Result<()> {
    let f = Fixture::new("advisor-fence")?;
    let inner = json!({"summary":"发现偏航","driftDetected":true,"memoryHygieneNeeded":true,"nextSuggestion":"先核对台账","draftPrompt":"请补齐漏项"});
    let fenced = format!("```json\n{inner}\n```");
    let outer = json!({"plan": fenced}).to_string();
    let check = |r: &t3_companion::advisor::AdvisorResult| {
        assert_eq!(r.summary, "发现偏航");
        assert!(r.drift_detected);
        assert!(r.memory_hygiene_needed);
        assert_eq!(r.next_suggestion.as_deref(), Some("先核对台账"));
        assert_eq!(r.draft_prompt.as_deref(), Some("请补齐漏项"));
    };
    let cli = f.cli(&format!("printf '%s' '{outer}'"))?;
    check(&cli.advise(
        &f.0.join("project"),
        "brief",
        Duration::from_secs(5),
        &AtomicBool::new(false),
    )?);
    let cli = f.cli(&format!("printf '%s' '{fenced}'"))?;
    check(&cli.advise(
        &f.0.join("project"),
        "brief",
        Duration::from_secs(5),
        &AtomicBool::new(false),
    )?);
    let cli = f.cli("echo plain-advice")?;
    let r = cli.advise(
        &f.0.join("project"),
        "brief",
        Duration::from_secs(5),
        &AtomicBool::new(false),
    )?;
    assert_eq!(r.summary, "plain-advice");
    assert!(!r.drift_detected && !r.memory_hygiene_needed);
    Ok(())
}

#[test]
fn explicit_null_params_are_accepted() -> Result<()> {
    let f = Fixture::new("nulls")?;
    let s = f.service("exit 9")?;
    let mut p = f.params();
    p["claimId"] = Value::Null;
    p["kind"] = Value::Null;
    p["polarity"] = Value::Null;
    p["text"] = json!("手动规则");
    let v = s.dispatch("companion:brief:promote", &p);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["brief"]["confirmedRules"][0]["text"], "手动规则");
    assert_eq!(v["brief"]["confirmedRules"][0]["kind"], "goal");
    assert_eq!(v["brief"]["confirmedRules"][0]["polarity"], "require");
    let mut bad = p.clone();
    bad["text"] = json!("另一条规则");
    bad["kind"] = json!(123);
    assert_eq!(
        s.dispatch("companion:brief:promote", &bad)["code"],
        "INVALID_PARAMS"
    );
    let s = f.service("echo null-ok")?;
    let mut p = f.params();
    p["question"] = Value::Null;
    p["trigger"] = Value::Null;
    p["automatic"] = Value::Null;
    let v = s.dispatch("companion:advisor:run", &p);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["advice"]["summary"], "null-ok");
    assert_eq!(v["brief"]["advisorNotes"][0]["trigger"], "manual");
    Ok(())
}

#[test]
fn unavailable_or_disabled_cli_fails_closed() -> Result<()> {
    let f = Fixture::new("status")?;
    let path = f.0.join("advisor");
    let cli = GeminiCliAdvisor::with_binary(path.clone());
    assert!(!cli.status().available);
    for status in [
        "exit 2",
        r#"echo '{"available":true,"policy":{"enabled":false}}'"#,
    ] {
        fs::write(&path, format!("#!/bin/sh\n{status}\n"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        let result = cli.status();
        assert!(!result.available && result.reason.is_some());
    }
    Ok(())
}

#[test]
fn only_twenty_new_project_turns_trigger_after_bootstrap() -> Result<()> {
    let f = Fixture::new("strict")?;
    f.projection(1)?;
    let mut p = f.params();
    p["automatic"] = json!(true);
    let s = f.service("echo initial")?;
    s.dispatch("companion:supervise:start", &p);
    let run = s.dispatch("companion:advisor:run", &p);
    assert_eq!(
        run["brief"]["advisorNotes"][0]["trigger"], "project_bootstrap",
        "{run}"
    );
    drop(s);
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(f.0.join("project"))
            .status()?
            .success()
    );
    for i in 0..20 {
        fs::write(f.0.join(format!("project/f{i}")), "test")?;
    }
    fs::create_dir(f.0.join("task-plans"))?;
    fs::write(
        f.0.join("task-plans/t.json"),
        json!({"threadId":"t","steps":[{"text":"pending","status":"pending"}]}).to_string(),
    )?;
    let db = rusqlite::Connection::open(f.0.join("projection.sqlite"))?;
    db.execute_batch(
        "INSERT INTO orchestration_v2_projection_threads VALUES('a','p'), ('b','p'), ('c','p');
        INSERT INTO orchestration_events VALUES('thread','t',2);",
    )?;
    for i in 2..=20 {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?,?,'user',?,?)",
            rusqlite::params![
                if i <= 15 { "t" } else { "a" },
                format!("m{i}"),
                json!({"text":"ship"}).to_string(),
                i
            ],
        )?;
    }
    let s = f.service("echo due")?;
    s.dispatch("companion:supervise:start", &p);
    for _ in 0..3 {
        assert_eq!(
            s.dispatch("companion:analyze", &p)["analysis"]["verdict"],
            "missing_items"
        );
    }
    let v = s.dispatch("companion:thread:state", &p);
    assert_eq!(v["workspaceSummary"]["dirtyFiles"], 20, "{v}");
    let h = &v["advisorHint"];
    assert_eq!(h["threadTurns"], 15);
    assert_eq!(h["projectSessions"], 4);
    assert_eq!(h["projectTurns"], 20);
    assert_eq!(h["triggerReason"], Value::Null);
    assert_eq!(h["nextAdvisorTurnsRemaining"], 1);
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "INVALID_PARAMS"
    );
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('b','m21','user',?,21)",
        [json!({"text":"ship"}).to_string()],
    )?;
    let v = s.dispatch("companion:thread:state", &p);
    assert_eq!(v["advisorHint"]["nextAdvisorTurnsRemaining"], 0);
    assert_eq!(v["advisorHint"]["triggerReason"], "project_turns_due");
    let run = s.dispatch("companion:advisor:run", &p);
    assert_eq!(run["brief"]["lastAdvisorProjectTurns"], 21, "{run}");
    drop(s);
    let s = f.service("exit 9")?;
    s.dispatch("companion:supervise:start", &p);
    let h = &s.dispatch("companion:thread:state", &p)["advisorHint"];
    assert_eq!(h["triggerReason"], Value::Null);
    assert_eq!(h["nextAdvisorTurnsRemaining"], 20);
    Ok(())
}

#[test]
fn project_turns_due_across_sessions_and_service_restart() -> Result<()> {
    let f = Fixture::new("project-turns")?;
    let db = rusqlite::Connection::open(f.0.join("projection.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t1',1);
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT,title TEXT,updated_at INTEGER,deleted_at INTEGER,archived_at INTEGER) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES
            ('t1','p','one',1,NULL,NULL),
            ('t2','p','two',2,NULL,NULL),
            ('t3','p','three',3,NULL,NULL),
            ('t_del','p','deleted',4,1,NULL),
            ('t_arch','p','archived',5,NULL,1),
            ('t_other','other','other',6,NULL,NULL);
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER,streaming INTEGER) STRICT;",
    )?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        db.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    let mut seq = 1i64;
    for (thread, count) in [("t1", 7), ("t2", 7), ("t3", 6)] {
        for i in 1..=count {
            let text = if thread == "t2" && i == 1 {
                "  Delegated task wording from human"
            } else {
                "ship"
            };
            db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES(?,?,'user',?,?,0)",
                rusqlite::params![
                    thread,
                    format!("{thread}-m{i}"),
                    json!({"text": text}).to_string(),
                    seq
                ],
            )?;
            seq += 1;
        }
    }
    for (id, thread, role, payload, streaming) in [
        ("x1", "t1", "assistant", json!({"text":"reply"}), 0),
        ("x2", "t1", "user", json!({"text":"streaming-col"}), 1),
        (
            "x3",
            "t1",
            "user",
            json!({"text":"streaming-json","streaming":true}),
            0,
        ),
        (
            "x4",
            "t1",
            "user",
            json!({"text":"agent","createdBy":"agent"}),
            0,
        ),
        (
            "x5",
            "t1",
            "user",
            json!({"text":"delegated","delegatedCompletion":true}),
            0,
        ),
        (
            "x6",
            "t1",
            "user",
            json!({"text":"deleted","deleted":true}),
            0,
        ),
        (
            "x7",
            "t1",
            "user",
            json!({"text":"revoked","revoked":true}),
            0,
        ),
        (
            "x8",
            "t1",
            "user",
            json!({"text":"deletedAt","deletedAt":1}),
            0,
        ),
        (
            "x9",
            "t1",
            "user",
            json!({"text":"  Delegated task check","createdBy":"system"}),
            0,
        ),
        ("x10", "t_del", "user", json!({"text":"ship"}), 0),
        ("x11", "t_arch", "user", json!({"text":"ship"}), 0),
        ("x12", "t_other", "user", json!({"text":"ship"}), 0),
    ] {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?,?,?,?,?,?)",
            rusqlite::params![thread, id, role, payload.to_string(), seq, streaming],
        )?;
        seq += 1;
    }
    let s1 = f.service("echo '# project advice'")?;
    let mut p = f.params();
    p["threadId"] = json!("t1");
    s1.dispatch("companion:supervise:start", &p);
    let v = s1.dispatch("companion:thread:state", &p);
    // Mirror threadTurns counts x3 (payload streaming, column 0); projectTurns
    // excludes it via payload check, hence 8 vs 20 (not 21).
    assert_eq!(v["advisorHint"]["threadTurns"], 8, "{v}");
    assert_eq!(v["advisorHint"]["projectTurns"], 20, "{v}");
    assert_eq!(v["advisorHint"]["projectSessions"], 3, "{v}");
    assert_eq!(
        v["advisorHint"]["triggerReason"], "project_bootstrap",
        "{v}"
    );
    p["automatic"] = json!(true);
    p["trigger"] = json!("project_bootstrap");
    let run = s1.dispatch("companion:advisor:run", &p);
    assert_eq!(run["ok"], true, "{run}");
    assert_eq!(run["brief"]["lastAdvisorProjectTurns"], 20);
    assert_eq!(run["brief"]["lastAdvisorProjectSessions"], 3);
    drop(s1);
    let s2 = f.service("echo '# restarted advice'")?;
    s2.dispatch("companion:supervise:start", &p);
    let restarted = s2.dispatch("companion:thread:state", &p);
    assert_eq!(
        restarted["advisorHint"]["triggerReason"],
        Value::Null,
        "{restarted}"
    );
    for i in 8..=26 {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('t2',?,'user',?,?,0)",
            rusqlite::params![format!("t2-m{i}"), json!({"text":"ship"}).to_string(), seq],
        )?;
        seq += 1;
    }
    let before_next = s2.dispatch("companion:thread:state", &p);
    assert_eq!(
        before_next["advisorHint"]["projectTurns"], 39,
        "{before_next}"
    );
    assert_eq!(
        before_next["advisorHint"]["triggerReason"],
        Value::Null,
        "{before_next}"
    );
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t2','t2-m27','user',?,?,0)",
        rusqlite::params![json!({"text":"ship"}).to_string(), seq],
    )?;
    let next_multiple = s2.dispatch("companion:thread:state", &p);
    assert_eq!(
        next_multiple["advisorHint"]["projectTurns"], 40,
        "{next_multiple}"
    );
    assert_eq!(
        next_multiple["advisorHint"]["triggerReason"], "project_turns_due",
        "{next_multiple}"
    );
    Ok(())
}

#[test]
fn advisor_parse_rejects_empty_and_whitespace_json_strings() -> Result<()> {
    let f = Fixture::new("parse-empty")?;
    for payload in [r#""""#, r#""   \t\n ""#] {
        let cli = f.cli(&format!("printf '%s' '{payload}'"))?;
        let res = cli.advise(
            &f.0.join("project"),
            "brief",
            Duration::from_secs(5),
            &AtomicBool::new(false),
        );
        assert!(
            matches!(res, Err(Error::Unavailable)),
            "{payload} => {res:?}"
        );
    }
    Ok(())
}

#[test]
fn revoke_claim_follows_only_evidence_dependencies_in_scope() -> Result<()> {
    let mut db = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let other = ScopeKey::new("local", "p", "w", "other")?;
    for s in [&scope, &other] {
        db.upsert_redacted_message(s, &Incoming::human("m", 1, "a b c d"))?;
        let msg = db.message(s, "m")?.ok_or(Error::Invalid)?;
        let anchor = |id| Claim::anchor(s, &msg, id, Kind::Goal, Polarity::Require, id);
        let mut b = anchor("b")?;
        b.evidence_ids.push("a".into());
        let mut c = anchor("c")?;
        c.evidence_ids.push("b".into());
        db.append_ledger_delta_cas(s, 0, &[anchor("a")?, b, c, anchor("d")?])?;
    }
    assert_eq!(db.revoke_claim(&scope, "a")?, 2);
    let remaining = db.claims(&scope)?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "d");
    assert_eq!(db.revision(&other)?, 1);
    assert_eq!(db.claims(&other)?.len(), 4);
    Ok(())
}

#[test]
fn forget_by_id_preserves_confirmed_sibling_and_future_messages() -> Result<()> {
    let f = Fixture::new("forget-id")?;
    let s = f.service("exit 9")?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let dir = f.dir()?;
    fs::create_dir(&dir)?;
    let mut db = Store::open(&dir.join("companion.sqlite"), Config::default())?;
    let key = project_brief_key("p")?;
    let rule = "不要删除原始订单";
    let preference = "报表要清爽";
    db.upsert_redacted_message(
        &scope,
        &Incoming::human("m1", 1, "不要删除原始订单，报表要清爽"),
    )?;
    let msg = db.message(&scope, "m1")?.ok_or(Error::Invalid)?;
    let first = Claim::anchor(
        &scope,
        &msg,
        "keep",
        Kind::Prohibition,
        Polarity::Forbid,
        rule,
    )?;
    let second = Claim::anchor(
        &scope,
        &msg,
        "style",
        Kind::Goal,
        Polarity::Require,
        preference,
    )?;
    let rev = db.append_ledger_delta_cas(&scope, 0, &[first, second])?;
    let mut confirm = f.params();
    confirm["baseRevision"] = json!(rev);
    confirm["id"] = json!("keep");
    assert_eq!(
        s.dispatch("companion:ledger:confirm", &confirm)["revision"],
        rev + 1
    );
    assert_eq!(load_brief(&f.0, &key)?.confirmed_rules[0].text, rule);

    let mut p = f.params();
    p["id"] = json!("style");
    let v = s.dispatch("companion:ledger:forget", &p);
    assert_eq!(v["revision"], rev + 2, "{v}");
    let claims = db.claims(&scope)?;
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].id, "keep");
    assert_eq!(claims[0].status, ClaimStatus::Confirmed);
    assert_eq!(v["brief"]["confirmedRules"][0]["text"], rule);
    assert!(v["markdown"].as_str().is_some_and(|m| m.contains(rule)));
    assert_eq!(load_brief(&f.0, &key)?.confirmed_rules[0].text, rule);
    assert!(db.message(&scope, "m1")?.is_some());
    db.upsert_redacted_message(&scope, &Incoming::human("m2", 2, "新版报表要清爽"))?;
    assert!(db.message(&scope, "m2")?.is_some());

    for args in [
        json!({"id":"style"}),
        json!({"id":"missing"}),
        json!({"id":"bad id"}),
        json!({"id":"keep","term":preference}),
        json!({"id":false,"term":preference}),
        json!({"id":"keep","term":42}),
        json!({"id":42}),
        json!({"term":[]}),
        json!({"id":null,"term":null}),
        json!({}),
    ] {
        let mut p = f.params();
        p.as_object_mut()
            .ok_or(Error::Invalid)?
            .extend(args.as_object().ok_or(Error::Invalid)?.clone());
        assert_eq!(
            s.dispatch("companion:ledger:forget", &p)["code"],
            "INVALID_PARAMS",
            "{args}"
        );
    }
    assert_eq!(db.revision(&scope)?, rev + 2);
    assert!(db.message(&scope, "m2")?.is_some());
    p["id"] = json!("keep");
    p["term"] = Value::Null;
    assert_eq!(
        s.dispatch("companion:ledger:forget", &p)["revision"],
        rev + 3
    );
    assert!(load_brief(&f.0, &key)?.confirmed_rules.is_empty());
    Ok(())
}

#[test]
fn confirm_replaces_and_forget_removes_brief_rule_immediately() -> Result<()> {
    let f = Fixture::new("ledger-live")?;
    let s = f.service("exit 9")?;
    let mut p = f.params();
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let dir = f.dir()?;
    fs::create_dir(&dir)?;
    let mut db = Store::open(&dir.join("companion.sqlite"), Config::default())?;
    let key = project_brief_key("p")?;
    for (n, text) in [(1, "旧目标"), (2, "新目标")] {
        let id = n.to_string();
        db.upsert_redacted_message(&scope, &Incoming::human(&id, n, text))?;
        let msg = db.message(&scope, &id)?.ok_or(Error::Invalid)?;
        let mut c = Claim::anchor(&scope, &msg, &id, Kind::Goal, Polarity::Require, text)?;
        if n == 2 {
            c.supersedes_id = Some("1".into());
        }
        let rev = db.append_ledger_delta_cas(&scope, db.revision(&scope)?, &[c])?;
        p["baseRevision"] = json!(rev);
        p["id"] = json!(id);
        let v = s.dispatch("companion:ledger:confirm", &p);
        assert_eq!(v["revision"], rev + 1, "{v}");
        assert_eq!(v["ok"], true);
        assert!(v["markdown"].as_str().is_some_and(|m| m.contains(text)));
        assert_eq!(v["brief"]["confirmedRules"][0]["text"], text);
        let b = load_brief(&f.0, &key)?;
        assert_eq!(b.confirmed_rules.len(), 1);
        assert_eq!(b.confirmed_rules[0].text, text);
        assert_eq!(
            s.dispatch("companion:ledger:confirm", &p)["code"],
            "REVISION_CONFLICT"
        );
    }
    p.as_object_mut().ok_or(Error::Invalid)?.remove("id");
    p["term"] = json!("新目标");
    let v = s.dispatch("companion:ledger:forget", &p);
    assert_eq!(v["ok"], true);
    assert_eq!(v["brief"]["confirmedRules"], json!([]));
    assert!(
        v["markdown"]
            .as_str()
            .is_some_and(|m| !m.contains("新目标"))
    );
    assert!(load_brief(&f.0, &key)?.confirmed_rules.is_empty());
    Ok(())
}

struct Paused {
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::Barrier,
}
impl AdvisorRunner for Paused {
    fn status(&self) -> advisor::AdvisorStatus {
        advisor::AdvisorStatus {
            available: true,
            reason: None,
        }
    }
    fn advise(
        &self,
        _: &std::path::Path,
        _: &str,
        _: Duration,
        _: &AtomicBool,
    ) -> Result<advisor::AdvisorResult> {
        self.entered.send(()).map_err(|_| Error::Unavailable)?;
        self.release.wait();
        Ok(advisor::AdvisorResult {
            summary: "finished".into(),
            ..Default::default()
        })
    }
}

#[test]
fn advisor_releases_same_thread_queue() -> Result<()> {
    let f = Fixture::new("paused")?;
    f.projection(1)?;
    let mut p = f.params();
    p["text"] = json!("请改写这个测试需求");
    let (entered, started) = std::sync::mpsc::channel();
    let advisor = Arc::new(Paused {
        entered,
        release: std::sync::Barrier::new(2),
    });
    let s = Service::with_advisor(&f.0, Arc::new(Missing), advisor.clone())?;
    thread::scope(|scope| -> Result<()> {
        let task = scope.spawn(|| s.dispatch("companion:advisor:run", &p));
        started
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| Error::Unavailable)?;
        let (send, recv) = std::sync::mpsc::channel();
        let (service, params) = (&s, &p);
        scope.spawn(move || {
            for action in [
                "companion:analyze",
                "companion:thread:state",
                "companion:ledger:list",
                "companion:rewrite",
            ] {
                let _ = send.send(service.dispatch(action, params));
            }
        });
        let results = (0..4)
            .map(|_| recv.recv_timeout(Duration::from_secs(2)))
            .collect::<std::result::Result<Vec<_>, _>>();
        advisor.release.wait();
        let done = task.join().map_err(|_| Error::Unavailable)?;
        let results = results.map_err(|_| Error::Deadline)?;
        for v in &results {
            assert_eq!(v["ok"], true, "{v}");
        }
        assert_eq!(results[1]["advisorHint"]["advisorRunning"], true);
        assert_eq!(done["ok"], true, "{done}");
        Ok(())
    })?;
    assert_eq!(
        s.dispatch("companion:thread:state", &p)["advisorHint"]["advisorRunning"],
        false
    );
    assert_eq!(
        load_brief(&f.0, &project_brief_key("p")?)?.advisor_notes[0].summary,
        "finished"
    );
    Ok(())
}

#[test]
fn advisor_collects_guarded_redacted_project_and_session_evidence() -> Result<()> {
    let f = Fixture::new("context")?;
    f.projection(1)?;
    let project = f.0.join("project");
    let wiki = project.join("docs/architecture-wiki");
    fs::create_dir_all(&wiki)?;
    fs::write(
        project.join("AGENTS.md"),
        format!(
            "agent-rules BareFixtureWord987 {} {}",
            sample(),
            "长".repeat(4000)
        ),
    )?;
    fs::write(wiki.join("INDEX.md"), "wiki-index")?;
    for i in 1..=4 {
        fs::write(wiki.join(format!("{i}.md")), format!("wiki-body-{i}"))?;
    }
    fs::write(f.0.join("outside"), "outside-secret")?;
    symlink(f.0.join("outside"), wiki.join("0.md"))?;
    let vault_dir = f.0.join("memory");
    let vault = t3_memory::MemoryVault::open_offline(&vault_dir)?;
    vault.save(&serde_json::from_value(json!({"projectRoot":project,"title":"SyntheticAdvisorMemory","content":"SyntheticAdvisorMemory local index","kind":"constraint","tags":["pinned"]}))?)?;
    drop(vault);
    let db = rusqlite::Connection::open(f.0.join("projection.sqlite"))?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m2','assistant',?,2)",
        [json!({"text":format!("recent-reply {}",sample())}).to_string()],
    )?;
    let s = f.service(
        r#"printf '%s' "$7" > "$3/../captured"
echo complete"#,
    )?;
    let mut p = f.params();
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let dir = f.dir()?;
    fs::create_dir(&dir)?;
    let mut mirror = Store::open(&dir.join("companion.sqlite"), Config::default())?;
    mirror.sync_local(&scope, &f.0.join("projection.sqlite"))?;
    let msg = mirror.message(&scope, "m1")?.ok_or(Error::Invalid)?;
    let c = Claim::anchor(
        &scope,
        &msg,
        "pending",
        Kind::Goal,
        Polarity::Require,
        "ship",
    )?;
    mirror.append_ledger_delta_cas(&scope, 0, &[c])?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m3','user',?,3)",
        [json!({"text":"latest-owner password=BareFixtureWord987"}).to_string()],
    )?;
    db.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',2)",
        [],
    )?;
    p["memoryEnabled"] = json!(true);
    p["vaultDir"] = json!(vault_dir);
    let v = s.dispatch("companion:advisor:run", &p);
    assert_eq!(v["ok"], true, "{v}");
    let captured = f.0.join("captured");
    let prompt = fs::read_to_string(&captured)?;
    for evidence in [
        "AGENTS.md",
        "agent-rules",
        "docs/architecture-wiki/INDEX.md",
        "wiki-index",
        "wiki-body-1",
        "wiki-body-3",
        "SyntheticAdvisorMemory",
        "recent-reply",
        "latest-owner",
        "anchored",
        "{{API_KEY_",
    ] {
        assert!(prompt.contains(evidence), "missing {evidence}");
    }
    let (_, docs) = prompt.split_once("wiki_docs\n").ok_or(Error::Invalid)?;
    let (docs, tail) = docs.split_once("\nproject_memory=").ok_or(Error::Invalid)?;
    assert!(docs.len() + "wiki_docs\n".len() <= 8192);
    let (_, session) = tail.split_once("\nrecent\n").ok_or(Error::Invalid)?;
    assert!(session.len() + "recent\n".len() <= 4096);
    assert_eq!(session.matches("ship").count(), 2);
    for denied in [
        "outside-secret",
        "wiki-body-4",
        "BareFixtureWord987",
        &sample(),
    ] {
        assert!(!prompt.contains(denied));
    }
    p["vaultDir"] = Value::Null;
    assert_eq!(s.dispatch("companion:advisor:run", &p)["ok"], true);
    assert!(fs::read_to_string(&captured)?.contains("SyntheticAdvisorMemory"));
    p["vaultDir"] = json!("relative");
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "INVALID_PARAMS"
    );
    p["memoryEnabled"] = json!(false);
    assert_eq!(s.dispatch("companion:advisor:run", &p)["ok"], true);
    assert!(!fs::read_to_string(&captured)?.contains("SyntheticAdvisorMemory"));
    fs::remove_file(&captured)?;
    fs::write(wiki.join("1.md"), blocked())?;
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "REDACTION_BLOCKED"
    );
    assert!(!captured.exists());
    fs::write(wiki.join("1.md"), "clean")?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m4','user',?,4)",
        [json!({"text":blocked()}).to_string()],
    )?;
    db.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',3)",
        [],
    )?;
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "REDACTION_BLOCKED"
    );
    assert!(!captured.exists());
    Ok(())
}

#[test]
fn config_change_cancels_advisor_and_discards_late_success() -> Result<()> {
    let f = Fixture::new("config-cancel")?;
    f.projection(1)?;
    let p = f.params();
    let (entered, started) = std::sync::mpsc::channel();
    let advisor = Arc::new(Paused {
        entered,
        release: std::sync::Barrier::new(2),
    });
    let s = Service::with_advisor(&f.0, Arc::new(Missing), advisor.clone())?;
    thread::scope(|scope| -> Result<()> {
        let task = scope.spawn(|| s.dispatch("companion:advisor:run", &p));
        started
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| Error::Unavailable)?;
        let changed = s.dispatch(
            "companion:config:set",
            &json!({"config":{"advisor":{"autoEscalate":false}}}),
        );
        let analysis = s.dispatch("companion:analyze", &p);
        advisor.release.wait();
        let done = task.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(changed["ok"], true, "{changed}");
        assert_eq!(analysis["ok"], true, "{analysis}");
        assert_eq!(done["code"], "CANCELLED", "{done}");
        Ok(())
    })?;
    assert_eq!(
        s.dispatch("companion:thread:state", &p)["advisorHint"]["advisorRunning"],
        false
    );
    assert!(!f.dir()?.join("PROJECT_BRIEF.json").exists());
    Ok(())
}

#[test]
fn failed_auto_reserves_quota_and_releases_project() -> Result<()> {
    let f = Fixture::new("failed-auto")?;
    f.projection(3)?;
    let mut p = f.params();
    let s = f.service("exit 4")?;
    s.dispatch("companion:supervise:start", &p);
    p["automatic"] = json!(true);
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "DEADLINE_EXCEEDED"
    );
    let h = &s.dispatch("companion:thread:state", &p)["advisorHint"];
    assert_eq!(h["advisorRunning"], false);
    assert_eq!(h["autoRunsUsed"], 1);
    assert_eq!(h["nextAdvisorTurnsRemaining"], 20);
    assert_eq!(h["triggerReason"], Value::Null);
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "INVALID_PARAMS"
    );
    assert!(!f.dir()?.join("PROJECT_BRIEF.json").exists());
    p["automatic"] = json!(false);
    assert_eq!(
        s.dispatch("companion:advisor:run", &p)["code"],
        "DEADLINE_EXCEEDED"
    );
    Ok(())
}
