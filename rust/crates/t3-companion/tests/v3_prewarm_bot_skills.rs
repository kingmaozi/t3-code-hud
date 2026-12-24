use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use t3_companion::{
    config::Settings,
    prompts_v3::*,
    protocol::AnalyzeMode,
    runner::{CompanionRunner, Output, Usage},
    server::{Service, prewarm},
    *,
};

#[derive(Default)]
struct Mock {
    calls: Mutex<Vec<String>>,
    hold: AtomicBool,
    fail: AtomicBool,
    reply: Mutex<Option<Value>>,
    null_reply: AtomicBool,
}
impl CompanionRunner for Mock {
    fn run(&self, _: &Settings, p: &str, _: &AtomicBool) -> Result<Output> {
        self.calls
            .lock()
            .map_err(|_| Error::Unavailable)?
            .push(p.into());
        let start = std::time::Instant::now();
        while self.hold.load(Ordering::Acquire) {
            if start.elapsed().as_secs() >= 5 {
                return Err(Error::Deadline);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if self.fail.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        if let Some(reply) = self.reply.lock().map_err(|_| Error::Unavailable)?.as_ref() {
            return Ok(Output {
                text: reply.to_string(),
                usage: Usage::default(),
            });
        }
        Ok(Output{text:json!({"type":"Final","schema_version":3,"verdict":"complete","text":"已完成","refs":[],"suggested_reply":"请把新增的极速预测接口跑完单元和集成测试，确认切会话不中断且返回结构完全对齐后再汇报结果。"}).to_string(),usage:Usage::default()})
    }
    fn run_with_schema(&self, s: &Settings, p: &str, _: &Value, c: &AtomicBool) -> Result<Output> {
        self.run(s, p, c)?;
        if self.null_reply.load(Ordering::Acquire) {
            return Ok(Output {
                text: json!({"suggested_reply":null}).to_string(),
                usage: Usage::default(),
            });
        }
        Ok(Output{text:json!({"suggested_reply":"请把新增的极速预测接口跑完单元和集成测试，确认切会话不中断且返回结构完全对齐后再汇报结果。"}).to_string(),usage:Usage::default()})
    }
}
struct Fixture {
    root: PathBuf,
    db: Connection,
    s: Arc<Service>,
    mock: Arc<Mock>,
    p: Value,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.root) {
            eprintln!("{e}");
        }
    }
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir().canonicalize()?.join(format!(
            "prewarm-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let project = root.join("project");
        fs::create_dir_all(&project)?;
        let path = root.join("statev2.sqlite");
        let db = Connection::open(&path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; PRAGMA cache_size=-64000;
 BEGIN IMMEDIATE;
 CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY,workspace_root TEXT) STRICT;
 CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
 CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,payload_json TEXT,updated_at TEXT,deleted_at TEXT,archived_at TEXT) STRICT;
 CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER,streaming INTEGER) STRICT;
 CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT) STRICT;
 CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
 CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
 CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;
 CREATE INDEX active_shell_idx ON orchestration_v2_projection_threads(updated_at DESC) WHERE deleted_at IS NULL AND archived_at IS NULL;
 CREATE INDEX thread_created_idx ON orchestration_v2_projection_messages(thread_id,created_at DESC,message_id DESC);
 CREATE INDEX stream_sequence ON orchestration_events(aggregate_kind,stream_id,sequence);")?;
        db.execute(
            "INSERT INTO projection_projects VALUES('p',?)",
            [project.to_string_lossy()],
        )?;
        db.execute_batch("COMMIT")?;
        let mock = Arc::new(Mock::default());
        let s = Arc::new(Service::new(&root, mock.clone())?);
        s.set_userdata_dir(&root);
        let id = t3_core::ProjectBinding::bind(&project)?.resolve_identity()?;
        let p = json!({"threadId":"done","projectId":"p","environmentId":"local","worktreeId":id.worktree().worktree_id,"projectRoot":project,"statePath":path});
        Ok(Self {
            root,
            db,
            s,
            mock,
            p,
        })
    }
    fn add(&self, id: &str) -> Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        self.db.execute("INSERT INTO orchestration_v2_projection_threads VALUES(?,'p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now'),NULL,NULL)",[id])?;
        self.db.execute(
            "INSERT INTO orchestration_events VALUES('thread',?,1)",
            [id],
        )?;
        self.db.execute("INSERT INTO orchestration_v2_projection_messages VALUES(?,'m','assistant',json_object('text','已经补好时间范围筛选并跑通了基础导出校验。'),1000,0)",[id])?;
        self.db.execute_batch("COMMIT")?;
        Ok(())
    }
    fn count(&self) -> Result<usize> {
        Ok(self
            .mock
            .calls
            .lock()
            .map_err(|_| Error::Unavailable)?
            .len())
    }
}
#[test]
fn warmed_scope_and_cache() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    let mut w = prewarm::Inspector::default();
    let stop = AtomicBool::new(false);
    prewarm::run_once(&f.s, &mut w, &stop)?;
    assert_eq!(f.count()?, 1);
    let state = f.s.dispatch("companion:thread:state", &f.p);
    assert_eq!(state["tabSuggestion"]["sequence"], 1, "{state}");
    prewarm::run_once(&f.s, &mut w, &stop)?;
    prewarm::run_once(&f.s, &mut Default::default(), &stop)?;
    assert_eq!(f.count()?, 1);
    Ok(())
}
#[test]
fn skills_status_and_prompt() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    assert_eq!(
        f.s.dispatch("companion:status", &json!({}))["botSkills"]
            .as_array()
            .map(Vec::len),
        Some(12)
    );
    let old: Settings = serde_json::from_str("{}")?;
    assert!(old.bot_skills.enabled);
    let mut cfg = old.bot_skills;
    for skill in BOT_SKILLS {
        assert!(
            select_bot_skills(
                Purpose::Execution,
                AnalyzeMode::Ask,
                Some(skill.intent),
                true,
                &cfg
            )
            .is_empty()
        );
        assert!(
            select_bot_skills(
                Purpose::Manual,
                AnalyzeMode::Ask,
                Some(skill.intent),
                false,
                &cfg
            )
            .len()
                <= 2
        );
    }
    // Verify all 6 distilled @poteto monitoring skills (supervise / creative / optimize)
    // wire cleanly into prompt assembly and obey disable toggles.
    for (intent, needle) in [
        ("bot:shift-left", "左移防复发"),
        ("bot:blast", "爆炸半径 5 级实证"),
        ("bot:reframe", "升维破框与磨深"),
        ("bot:chaos", "混沌速写多原型赛马"),
        ("bot:wish", "许愿式编程 5 维打磨"),
        ("bot:deslop", "去屎山注释与规则瘦身"),
    ] {
        let selected =
            select_bot_skills(Purpose::Manual, AnalyzeMode::Ask, Some(intent), false, &cfg);
        assert_eq!(selected.len(), 2, "{intent}");
        assert!(selected[0].contains(needle), "{intent}: {}", selected[0]);
    }
    let mut p = f.p.clone();
    p["mode"] = json!("ask");
    p["text"] = json!("对齐需求");
    for i in ["bot:foo", "armory:foo", "unknown"] {
        p["intent"] = json!(i);
        assert_eq!(
            f.s.dispatch("companion:analyze", &p)["code"],
            "INVALID_PARAMS"
        );
    }
    assert_eq!(f.count()?, 0);
    p["intent"] = json!("bot:align");
    let out = f.s.dispatch("companion:analyze", &p);
    assert_eq!(out["ok"], true, "{out}");
    let prompt = f.mock.calls.lock().map_err(|_| Error::Unavailable)?[0].clone();
    for part in [
        "①目标",
        "②边界",
        "③架构",
        "④审查",
        "⑤可验收",
        "\\n",
        "结论：",
        "选项一：",
        "推荐：选一",
        "严禁分两段",
    ] {
        assert!(prompt.contains(part), "{part}");
    }
    let set = |v: Value| {
        f.s.dispatch("companion:config:set", &json!({"config":{"botSkills":v}}))
    };
    assert_eq!(set(json!({"disabled":["bad"]}))["ok"], false);
    assert_eq!(set(json!({"disabled":["watch"]}))["ok"], true);
    assert_eq!(
        set(json!({"enabled":false}))["config"]["botSkills"],
        json!({"enabled":false,"disabled":["watch"]})
    );
    assert_eq!(
        f.s.dispatch("companion:analyze", &p)["code"],
        "INVALID_PARAMS"
    );
    assert_eq!(f.count()?, 1);
    assert_eq!(
        select_bot_skills(Purpose::Manual, AnalyzeMode::Ask, None, true, &cfg),
        vec![BOT_SKILLS[0].prompt, BOT_SKILLS[2].prompt]
    );
    assert_eq!(
        select_bot_skills(Purpose::Manual, AnalyzeMode::Ask, None, false, &cfg),
        vec![BOT_SKILLS[1].prompt, BOT_SKILLS[5].prompt]
    );
    assert_eq!(
        select_bot_skills(
            Purpose::Supervision,
            AnalyzeMode::Director,
            None,
            false,
            &cfg
        ),
        vec![BOT_SKILLS[1].prompt]
    );
    cfg.disabled.push("watch".into());
    assert!(
        select_bot_skills(
            Purpose::Supervision,
            AnalyzeMode::Director,
            None,
            false,
            &cfg
        )
        .is_empty()
    );
    cfg.enabled = false;
    assert!(
        select_bot_skills(
            Purpose::Manual,
            AnalyzeMode::Ask,
            Some("bot:align"),
            false,
            &cfg
        )
        .is_empty()
    );
    Ok(())
}

#[test]
fn filters_and_stop() -> Result<()> {
    let f = Fixture::new()?;
    for id in [
        "muted", "stream", "running", "waiting", "subagent", "sideChat", "old", "human",
        "archived", "deleted", "noevent", "done",
    ] {
        f.add(id)?;
    }
    f.db.execute_batch("BEGIN IMMEDIATE;
 UPDATE orchestration_v2_projection_messages SET streaming=1 WHERE thread_id='stream';
 UPDATE orchestration_v2_projection_messages SET role='user' WHERE thread_id='human';
 INSERT INTO orchestration_v2_projection_runs VALUES('running','running');
 INSERT INTO orchestration_v2_projection_runtime_requests VALUES('waiting','pending');
 UPDATE orchestration_v2_projection_threads SET payload_json=json_object('lineage',json_object('relationshipToParent',thread_id)) WHERE thread_id IN ('subagent','sideChat');
 UPDATE orchestration_v2_projection_threads SET updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-31 minutes') WHERE thread_id='old';
 UPDATE orchestration_v2_projection_threads SET archived_at='1' WHERE thread_id='archived';
 UPDATE orchestration_v2_projection_threads SET deleted_at='1' WHERE thread_id='deleted';
 UPDATE orchestration_events SET sequence=0 WHERE stream_id='noevent';
 COMMIT")?;
    assert_eq!(
        f.s.dispatch(
            "companion:config:set",
            &json!({"config":{"mutedThreads":["muted","done"]}})
        )["ok"],
        true
    );
    let mut w = prewarm::Inspector::default();
    prewarm::run_once(&f.s, &mut w, &AtomicBool::new(false))?;
    assert_eq!(f.count()?, 0);
    f.add("ready")?;
    prewarm::run_once(&f.s, &mut w, &AtomicBool::new(true))?;
    assert_eq!(f.count()?, 0);
    prewarm::run_once(&f.s, &mut w, &AtomicBool::new(false))?;
    assert_eq!(f.count()?, 1);
    f.db.execute_batch(
        "BEGIN IMMEDIATE; ALTER TABLE orchestration_v2_projection_threads RENAME TO legacy; COMMIT",
    )?;
    prewarm::run_once(&f.s, &mut Default::default(), &AtomicBool::new(false))?;
    assert_eq!(f.count()?, 1);
    Ok(())
}

#[test]
fn budget_and_bounded_retries() -> Result<()> {
    let f = Fixture::new()?;
    for id in ["a", "b", "c"] {
        f.add(id)?;
    }
    let mut w = prewarm::Inspector::default();
    let stop = AtomicBool::new(false);
    prewarm::run_once(&f.s, &mut w, &stop)?;
    assert_eq!(f.count()?, 2);
    prewarm::run_once(&f.s, &mut w, &stop)?;
    assert_eq!(f.count()?, 3);
    f.mock.fail.store(true, Ordering::Release);
    f.add("bad")?;
    for _ in 0..5 {
        prewarm::run_once(&f.s, &mut w, &stop)?;
    }
    assert_eq!(f.count()?, 6);
    f.db.execute_batch(
        "BEGIN IMMEDIATE; UPDATE orchestration_events SET sequence=2 WHERE stream_id='bad'; COMMIT",
    )?;
    prewarm::run_once(&f.s, &mut w, &stop)?;
    assert_eq!(f.count()?, 7);
    Ok(())
}

#[test]
fn foreground_single_flight() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.mock.hold.store(true, Ordering::Release);
    let s = f.s.clone();
    let p = f.p.clone();
    let handle = std::thread::spawn(move || s.dispatch("companion:tab:predict", &p));
    let start = std::time::Instant::now();
    while f.count()? == 0 && start.elapsed().as_secs() < 5 {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(f.count()?, 1);
    let mut w = prewarm::Inspector::default();
    let stop = AtomicBool::new(false);
    let result = prewarm::run_once(&f.s, &mut w, &stop);
    f.mock.hold.store(false, Ordering::Release);
    assert_eq!(handle.join().map_err(|_| Error::Unavailable)?["ok"], true);
    result?;
    prewarm::run_once(&f.s, &mut w, &stop)?;
    assert_eq!(f.count()?, 1);
    Ok(())
}

#[test]
fn first_local_request_and_worktree_override() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.db.execute_batch("BEGIN IMMEDIATE")?;
    f.db.execute(
        "UPDATE orchestration_v2_projection_threads SET payload_json=json_object('worktreePath',?)",
        [f.root.join("project").to_string_lossy()],
    )?;
    f.db.execute_batch(
        "UPDATE projection_projects SET workspace_root='/nonexistent-wave5'; COMMIT",
    )?;
    let service = Service::new(&f.root, f.mock.clone())?;
    assert_eq!(service.dispatch("companion:thread:state", &f.p)["ok"], true);
    prewarm::run_once(&service, &mut Default::default(), &AtomicBool::new(false))?;
    assert_eq!(f.count()?, 1);
    let calls = f.mock.calls.lock().map_err(|_| Error::Unavailable)?;
    assert!(
        BOT_SKILLS
            .iter()
            .all(|skill| !calls[0].contains(skill.prompt))
    );
    drop(calls);
    let reopened = Service::new(&f.root, f.mock.clone())?;
    assert_eq!(
        reopened.dispatch("companion:thread:state", &f.p)["tabSuggestion"]["sequence"],
        1
    );
    Ok(())
}

#[test]
fn null_prediction_completes_sequence() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.mock.null_reply.store(true, Ordering::Release);
    let mut inspector = prewarm::Inspector::default();
    for _ in 0..3 {
        prewarm::run_once(&f.s, &mut inspector, &AtomicBool::new(false))?;
    }
    assert_eq!(f.count()?, 1);
    Ok(())
}

#[test]
fn invalid_worktrees_use_workspace_scope() -> Result<()> {
    let f = Fixture::new()?;
    let link = f.root.join("link");
    std::os::unix::fs::symlink(&f.root, &link)?;
    let home = std::env::home_dir().ok_or(Error::Unavailable)?;
    let paths = [link, f.root.join("project/.."), PathBuf::from("/"), home];
    for (i, path) in paths.iter().enumerate() {
        let id = format!("bad-{i}");
        f.add(&id)?;
        f.db.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_object('worktreePath',?) WHERE thread_id=?",rusqlite::params![path.to_string_lossy(), id])?;
    }
    let mut inspector = prewarm::Inspector::default();
    for _ in 0..2 {
        prewarm::run_once(&f.s, &mut inspector, &AtomicBool::new(false))?;
    }
    for (i, path) in paths.iter().enumerate() {
        let mut p = f.p.clone();
        p["threadId"] = json!(format!("bad-{i}"));
        assert_eq!(
            f.s.dispatch("companion:thread:state", &p)["tabSuggestion"]["sequence"],
            1,
            "{path:?}"
        );
    }
    Ok(())
}

#[test]
fn numeric_worktree_does_not_abort_scan() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.add("numeric")?;
    f.db.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_object('worktreePath',123) WHERE thread_id='numeric'",[])?;
    prewarm::run_once(&f.s, &mut Default::default(), &AtomicBool::new(false))?;
    assert_eq!(f.count()?, 2);
    assert_eq!(
        f.s.dispatch("companion:thread:state", &f.p)["tabSuggestion"]["sequence"],
        1
    );
    Ok(())
}

#[test]
fn deleted_or_missing_project_skips_valid_worktree() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.add("missing")?;
    f.db.execute_batch("BEGIN IMMEDIATE;
    ALTER TABLE projection_projects ADD COLUMN deleted_at TEXT;
    UPDATE projection_projects SET deleted_at='1';
    UPDATE orchestration_v2_projection_threads SET project_id='missing' WHERE thread_id='missing';
    UPDATE orchestration_v2_projection_threads SET payload_json=json_object('worktreePath',(SELECT workspace_root FROM projection_projects));
    COMMIT")?;
    prewarm::run_once(&f.s, &mut Default::default(), &AtomicBool::new(false))?;
    assert_eq!(f.count()?, 0);
    Ok(())
}

#[test]
fn project_lookup_uses_canonical_id() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.db.execute_batch(
        "BEGIN IMMEDIATE;
    ALTER TABLE projection_projects ADD COLUMN deleted_at TEXT;
    UPDATE orchestration_v2_projection_threads SET project_id='P';
    COMMIT",
    )?;
    prewarm::run_once(&f.s, &mut Default::default(), &AtomicBool::new(false))?;
    assert_eq!(f.count()?, 1);
    assert_eq!(
        f.s.dispatch("companion:thread:state", &f.p)["tabSuggestion"]["sequence"],
        1
    );
    Ok(())
}

#[test]
fn phase1_metadata_preserves_cache() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.db.execute_batch(
        "ALTER TABLE orchestration_events ADD COLUMN event_type TEXT;
    UPDATE orchestration_events SET event_type='thread.visit-recorded'",
    )?;
    let mut w = prewarm::Inspector::default();
    let stop = AtomicBool::new(false);
    prewarm::run_once(&f.s, &mut w, &stop)?;
    assert_eq!(f.count()?, 0);
    f.db.execute_batch(
        "INSERT INTO orchestration_events VALUES('thread','done',2,'message.updated')",
    )?;
    prewarm::run_once(&f.s, &mut w, &stop)?;
    f.db.execute_batch("INSERT INTO orchestration_events VALUES('thread','done',3,'provider-session.updated'),('thread','done',4,'thread.visit-recorded')")?;
    prewarm::run_once(&f.s, &mut w, &stop)?;
    assert_eq!(f.s.dispatch("companion:tab:predict", &f.p)["cached"], true);
    assert_eq!(
        f.s.dispatch("companion:thread:state", &f.p)["tabSuggestion"]["sequence"],
        2
    );
    assert_eq!(f.count()?, 1);
    Ok(())
}

#[test]
fn phase1_backfill_fifo() -> Result<()> {
    let f = Fixture::new()?;
    let other = f.root.join("other");
    fs::create_dir_all(&other)?;
    f.db.execute(
        "INSERT INTO projection_projects VALUES('q',?)",
        [other.to_string_lossy()],
    )?;
    for i in 0..16 {
        f.add(&format!("old{i}"))?;
    }
    f.db.execute_batch("UPDATE orchestration_v2_projection_threads SET updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-29 minutes'),project_id=CASE WHEN rowid%2=0 THEN 'q' ELSE 'p' END;
    UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text','原始批次已完成导出校验')")?;
    let mut w = prewarm::Inspector::default();
    let stop = AtomicBool::new(false);
    for i in 0..8 {
        if i > 0 {
            f.add(&format!("new{i}"))?;
        }
        prewarm::run_once(&f.s, &mut w, &stop)?;
        assert_eq!(f.count()?, 2 * (i + 1));
    }
    assert!(
        f.mock
            .calls
            .lock()
            .map_err(|_| Error::Unavailable)?
            .iter()
            .all(|p| p.contains("原始批次"))
    );
    for _ in 0..4 {
        prewarm::run_once(&f.s, &mut w, &stop)?;
    }
    assert_eq!(f.count()?, 23);
    Ok(())
}

#[test]
fn phase1_popup() -> Result<()> {
    let f = Fixture::new()?;
    let old: Settings = serde_json::from_value(json!({"supervision":{"maxRounds":7}}))?;
    assert_eq!(
        serde_json::to_value(old)?["supervision"]["autoPopupOnAsk"],
        true
    );
    let set = |v: Value| {
        f.s.dispatch("companion:config:set", &json!({"config":{"supervision":v}}))
    };
    assert_eq!(set(json!({"maxRounds":7}))["ok"], true);
    let out = set(json!({"autoPopupOnAsk":false}));
    assert_eq!(out["config"]["supervision"]["maxRounds"], 7);
    assert_eq!(out["config"]["supervision"]["autoPopupOnAsk"], false);
    assert_eq!(set(json!({"unknown":true}))["ok"], false);
    Ok(())
}

#[test]
fn phase1_discussion() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    let mut p = f.p.clone();
    p["mode"] = json!("ask");
    p["text"] = json!("如何选择");
    let secret = "password=HiddenPass987";
    for flagged in [false, true] {
        let opts=(0..3).map(|i|json!({"id":format!("{i} {secret}"),"label":secret,"summary":secret,"recommended":flagged && i>0})).collect::<Vec<_>>();
        *f.mock.reply.lock().map_err(|_| Error::Unavailable)? = Some(
            json!({"type":"Final","schema_version":3,"text":"拍板","verdict":"waiting_user","discussion":{"boundary":secret,"question":secret,"options":opts}}),
        );
        let out = f.s.dispatch("companion:analyze", &p);
        let d = &out["analysis"]["discussion"];
        assert_eq!(
            d["options"][usize::from(flagged)]["recommended"],
            true,
            "{out}"
        );
        assert_eq!(d["options"][2]["recommended"], false);
        assert!(!d.to_string().contains("HiddenPass987"));
        assert!(
            d["boundary"]
                .as_str()
                .is_some_and(|s| s.contains("{{PASSWORD_"))
        );
    }
    let mut forget = f.p.clone();
    forget["term"] = json!("遗忘的业务条款");
    assert_eq!(f.s.dispatch("companion:ledger:forget", &forget)["ok"], true);
    for n in 1..=4 {
        let opts = (0..n)
            .map(|i| json!({"id":i.to_string(),"label":"方案","summary":"说明"}))
            .collect::<Vec<_>>();
        *f.mock.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
            "type":"Final","schema_version":3,"text":"拍板","verdict":"waiting_user",
            "discussion":{"boundary":"边界","question":if n==3 {"遗忘的业务条款"} else {"如何选择"},"options":opts}
        }));
        let out = f.s.dispatch("companion:analyze", &p);
        assert_eq!(out["analysis"]["verdict"], "waiting_user", "{out}");
        let d = &out["analysis"]["discussion"];
        if n == 2 {
            assert_eq!(d["options"][0]["recommended"], true);
        } else {
            assert!(d.is_null(), "{out}");
        }
    }
    Ok(())
}
