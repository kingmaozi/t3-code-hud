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
    for (name, turns) in [
        ("consecutive_missing", 1),
        ("memory_hygiene_due", 10),
        ("large_diff_drift", 1),
    ] {
        let f = Fixture::new(name)?;
        f.projection(turns)?;
        let mut p = f.params();
        if name == "large_diff_drift" {
            let status = std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(f.0.join("project"))
                .status()?;
            assert!(status.success());
            for i in 0..8 {
                fs::write(f.0.join(format!("project/f{i}")), "test")?;
            }
            fs::create_dir(f.0.join("task-plans"))?;
            fs::write(
                f.0.join("task-plans/t.json"),
                json!({"threadId":"t","steps":[{"text":"pending","status":"pending"}]}).to_string(),
            )?;
        }
        let s = f.service("echo '# advice'")?;
        p["automatic"] = json!(true);
        assert_eq!(
            s.dispatch("companion:advisor:run", &p)["code"],
            "INVALID_PARAMS"
        );
        s.dispatch("companion:supervise:start", &p);
        if name == "consecutive_missing" {
            for _ in 0..2 {
                assert_eq!(
                    s.dispatch("companion:thread:state", &p)["advisorHint"]["triggerReason"],
                    Value::Null
                );
                assert_eq!(
                    s.dispatch("companion:analyze", &p)["analysis"]["verdict"],
                    "missing_items"
                );
            }
        }
        let v = s.dispatch("companion:thread:state", &p);
        assert_eq!(v["advisorHint"]["triggerReason"], name, "{v}");
        p["trigger"] = json!("bogus");
        assert_eq!(
            s.dispatch("companion:advisor:run", &p)["code"],
            "INVALID_PARAMS"
        );
        p["trigger"] = json!(name);
        let v = s.dispatch("companion:advisor:run", &p);
        assert_eq!(v["brief"]["advisorNotes"][0]["trigger"], name, "{v}");
        let hint = &s.dispatch("companion:thread:state", &p)["advisorHint"];
        assert_eq!(hint["autoRunsUsed"], 1);
        assert_eq!(hint["maxAutoPerThread"], 20);
        assert_eq!(hint["threadTurns"], turns);
        assert_eq!(hint["triggerReason"], Value::Null);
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
        assert_eq!(
            s.dispatch("companion:advisor:run", &p)["advice"]["summary"],
            "# advice"
        );
    }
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
    assert!(
        prompt.contains("oversized_dirty_files")
            && prompt.contains("大白话")
            && prompt.contains("验收")
    );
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
        let promoted = service.dispatch("companion:brief:promote", &second);
        fs::write(f.0.join("released"), "")?;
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
fn stalled_progress_trigger_and_plan_reanchor() -> Result<()> {
    let f = Fixture::new("stalled")?;
    f.projection(6)?;
    fs::create_dir(f.0.join("task-plans"))?;
    let plan_path = f.0.join("task-plans/t.json");
    fs::write(
        &plan_path,
        json!({"threadId":"t","steps":[{"text":"a","status":"pending"},{"text":"b","status":"pending"}]})
            .to_string(),
    )?;
    let s = f.service("echo '# stalled advice'")?;
    let mut p = f.params();
    s.dispatch("companion:supervise:start", &p);
    let v = s.dispatch("companion:thread:state", &p);
    assert_eq!(v["advisorHint"]["triggerReason"], "stalled_progress", "{v}");
    assert_eq!(v["advisorHint"]["threadTurns"], 6);
    fs::write(
        &plan_path,
        json!({"threadId":"t","steps":[{"text":"a","status":"completed"},{"text":"b","status":"pending"}]})
            .to_string(),
    )?;
    let v = s.dispatch("companion:thread:state", &p);
    assert_eq!(v["advisorHint"]["triggerReason"], Value::Null, "{v}");
    let db = rusqlite::Connection::open(f.0.join("projection.sqlite"))?;
    for i in 7..=12 {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('t',?,'user',?,?)",
            rusqlite::params![
                format!("m{i}"),
                json!({"text":"ship"}).to_string(),
                i as i64
            ],
        )?;
    }
    db.execute(
        "INSERT INTO orchestration_events VALUES('thread','t',2)",
        [],
    )?;
    let v = s.dispatch("companion:thread:state", &p);
    assert_eq!(v["advisorHint"]["triggerReason"], "stalled_progress", "{v}");
    assert_eq!(v["advisorHint"]["threadTurns"], 12);
    p["automatic"] = json!(true);
    p["trigger"] = json!("stalled_progress");
    let run = s.dispatch("companion:advisor:run", &p);
    assert_eq!(
        run["brief"]["advisorNotes"][0]["trigger"], "stalled_progress",
        "{run}"
    );
    let after = s.dispatch("companion:thread:state", &p);
    assert_eq!(
        after["advisorHint"]["triggerReason"],
        Value::Null,
        "{after}"
    );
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
        v["advisorHint"]["triggerReason"], "project_turns_due",
        "{v}"
    );
    p["automatic"] = json!(true);
    p["trigger"] = json!("project_turns_due");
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
