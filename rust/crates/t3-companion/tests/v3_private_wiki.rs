use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};
use t3_companion::{
    config::Settings,
    runner::{CompanionRunner, Output},
    server::Service,
    *,
};

#[derive(Default)]
struct Mock;
impl CompanionRunner for Mock {
    fn run(&self, _: &Settings, _: &str, _: &AtomicBool) -> Result<Output> {
        Err(Error::Unavailable)
    }
}
struct Fixture {
    root: PathBuf,
    db: Connection,
    s: Arc<Service>,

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
            "wiki-{}-{:?}",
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
        let mock = Arc::new(Mock);
        let s = Arc::new(Service::new(&root, mock)?);
        s.set_userdata_dir(&root);
        let id = t3_core::ProjectBinding::bind(&project)?.resolve_identity()?;
        let p = json!({"threadId":"done","projectId":"p","environmentId":"local","worktreeId":id.worktree().worktree_id,"projectRoot":project,"statePath":path});
        Ok(Self { root, db, s, p })
    }
    fn add(&self, id: &str) -> Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        self.db.execute("INSERT INTO orchestration_v2_projection_threads VALUES(?,'p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now'),NULL,NULL)",[id])?;
        self.db.execute(
            "INSERT INTO orchestration_events VALUES('thread',?,1)",
            [id],
        )?;
        self.db.execute("INSERT INTO orchestration_v2_projection_messages VALUES(?,'m','assistant',json_object('text','已经删除生产数据库。'),1000,0)",[id])?;
        self.db.execute_batch("COMMIT")?;
        Ok(())
    }
}
impl Fixture {
    fn wiki(&self) -> Value {
        self.s.dispatch("companion:wiki:get", &self.p)
    }
    fn path(&self) -> Result<PathBuf> {
        Ok(self
            .root
            .join("companion")
            .join(brief::project_brief_key("p")?)
            .join("companion.sqlite"))
    }
}
#[test]
fn strict_migration() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    for _ in 0..2 {
        drop(Store::open(
            &{
                let path = f.path()?;
                fs::create_dir_all(path.parent().ok_or(Error::Invalid)?)?;
                path
            },
            Config::default(),
        )?);
    }
    let c = Connection::open(f.path()?)?;
    assert_eq!(c.query_row("SELECT count(*) FROM pragma_table_list WHERE name IN ('companion_wiki_docs','companion_wiki_cursor','companion_risk_alerts') AND strict=1",[],|r|r.get::<_,i64>(0))?,3);
    Ok(())
}
#[test]
fn private_docs() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    let a = f.wiki();
    assert_eq!(a["docs"].as_array().map(Vec::len), Some(6), "{a}");
    assert_eq!(a, f.wiki());
    for (d, n) in a["docs"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .zip([2048, 8192, 6144, 6144, 6144, 16384])
    {
        let bytes = fs::read_to_string(
            PathBuf::from(a["wikiDir"].as_str().ok_or(Error::Invalid)?)
                .join(format!("{}.md", d["slug"].as_str().ok_or(Error::Invalid)?)),
        )?;
        assert!(bytes.len() <= n);
        assert_eq!(bytes, d["bodyMd"]);
    }
    assert_eq!(fs::read_dir(f.root.join("project"))?.count(), 0);
    Ok(())
}
impl Fixture {
    fn state(&self) -> Value {
        self.s.dispatch("companion:thread:state", &self.p)
    }
    fn rule(&self, text: &str) -> Result<()> {
        let mut p = self.p.clone();
        p["op"] = json!("add");
        p["item"] = json!({"kind":"redline","text":text});
        p["baseRevision"] = json!(0);
        let response = self.s.dispatch("companion:strategy:apply", &p);
        assert_eq!(response["ok"], true, "{response}");
        Ok(())
    }
    fn seed(&self) -> Result<()> {
        let vault = t3_memory::MemoryVault::open_offline(self.root.join("memory"))?;
        let req = serde_json::from_value(
            json!({"projectRoot":self.root.join("project"),"module":"constraints","kind":"constraint","title":"数据库保护","content":"禁止删除生产数据库","agent":"user","evidenceState":"verified"}),
        )?;
        assert!(vault.save(&req)?.item.is_some());
        Ok(())
    }
}
#[test]
fn readonly_memory() -> Result<()> {
    let f = Fixture::new()?;
    let root = f.root.join("project");
    let dir = f.root.join("memory");
    let read = || memory::read_project_hub_boundaries_from_vault(&root, &dir);
    assert!(read()?.is_empty());
    assert!(!dir.exists());
    f.seed()?;
    let path = dir.join("index.sqlite");
    let hits = || -> Result<i64> {
        Ok(
            Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?
                .query_row("SELECT sum(hit_count) FROM memories", [], |r| r.get(0))?,
        )
    };
    let before = hits()?;
    let snapshot = || -> Result<_> {
        let mut files = fs::read_dir(&dir)?
            .map(|e| e.map(|v| v.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        files.sort();
        Ok((t3_core::sha256_hex(&fs::read(&path)?), files))
    };
    let old = snapshot()?;
    assert_eq!(read()?.len(), 1);
    assert_eq!(old, snapshot()?);
    assert_eq!(before, hits()?);
    let other = f.root.join("other");
    fs::create_dir(&other)?;
    assert!(memory::read_project_hub_boundaries_from_vault(&other, &dir)?.is_empty());
    Ok(())
}
#[test]
fn locked_conflict() -> Result<()> {
    let f = Fixture::new()?;
    f.rule("禁止删除生产数据库")?;
    let before = f.wiki();
    f.add("done")?;
    let a = f.wiki();
    assert_eq!(before["docs"][3], a["docs"][3]);
    let alert = &a["riskAlert"];
    assert_eq!(alert["boundarySummary"], "禁止删除生产数据库", "{a}");
    let options = alert["options"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(options.len(), 3);
    assert_eq!(
        options.iter().filter(|o| o["recommended"] == true).count(),
        1
    );
    assert_eq!(options[0]["recommended"], true);
    assert_eq!(f.state()["riskAlert"], *alert);
    Ok(())
}
#[test]
fn hub_conflict() -> Result<()> {
    let f = Fixture::new()?;
    f.seed()?;
    f.add("done")?;
    let a = f.wiki();
    assert_eq!(a["hubMemory"]["boundaryCount"], 1, "{a}");
    assert!(
        a["riskAlert"]["boundarySummary"]
            .as_str()
            .is_some_and(|v| v.contains("数据库保护")),
        "{a}"
    );
    Ok(())
}
#[test]
fn dismissal() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    let a = f.wiki();
    let mut p = f.p.clone();
    p["sequence"] = json!(1);
    p["fingerprint"] = json!("stale");
    let dismiss = |p: &Value| f.s.dispatch("companion:wiki:dismissAlert", p);
    assert_eq!(dismiss(&p)["dismissed"], false);
    p["fingerprint"] = a["riskAlert"]["fingerprint"].clone();
    assert_eq!(dismiss(&p)["dismissed"], true, "{a}");
    assert!(f.wiki()["riskAlert"].is_null());
    assert!(f.state()["riskAlert"].is_null());
    p["environmentId"] = json!("remote");
    assert_eq!(dismiss(&p)["code"], "REMOTE_READONLY");
    let remote = f.s.dispatch("companion:wiki:get", &p);
    assert_eq!(remote["docs"], json!([]));
    assert!(remote["wikiDir"].is_null());
    Ok(())
}
#[test]
fn forgotten_and_secret() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.rule("禁止删除蓝色河流")?;
    let mut p = f.p.clone();
    p["term"] = json!("蓝色河流");
    assert_eq!(f.s.dispatch("companion:ledger:forget", &p)["ok"], true);
    let secret = [
        "sk",
        "proj",
        "abcdefghijklmnopqrstuvwxyz1234567890123456789",
    ]
    .join("-");
    f.db.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text',?)",
        [format!("已删除蓝色河流，API_KEY={secret}")],
    )?;
    let a = f.wiki();
    let mut db = Store::open(&f.path()?, Config::default())?;
    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    let prompt = wiki::hot(&mut db, &scope)?;
    assert!(
        prompt.contains("总目录地图") && prompt.chars().count() <= 2400,
        "{prompt}"
    );
    for needle in ["蓝色河流", &secret] {
        assert!(!prompt.contains(needle));
        assert!(!a.to_string().contains(needle));
        for file in fs::read_dir(a["wikiDir"].as_str().ok_or(Error::Invalid)?)? {
            assert!(!fs::read_to_string(file?.path())?.contains(needle))
        }
    }
    Ok(())
}
#[test]
fn worker_cursor() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    let run = || server::wiki_worker::run_once(&f.s, &AtomicBool::new(false));
    run()?;
    let c = Connection::open(f.path()?)?;
    let read = || {
        c.query_row(
            "SELECT last_sequence,content_hash,updated_at_ms FROM companion_wiki_cursor",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
    };
    let old = read()?;
    assert_eq!(old.0, 1);
    assert!(old.1.starts_with("base:") && old.1.len() == 69, "{}", old.1);
    run()?;
    assert_eq!(read()?, old);
    Ok(())
}
#[test]
fn forget_removes_export_immediately() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.rule("禁止删除蓝色河流")?;
    let a = f.wiki();
    let path = PathBuf::from(a["wikiDir"].as_str().ok_or(Error::Invalid)?).join("boundaries.md");
    assert!(fs::read_to_string(&path)?.contains("蓝色河流"));
    let mut p = f.p.clone();
    p["term"] = json!("蓝色河流");
    assert_eq!(f.s.dispatch("companion:ledger:forget", &p)["ok"], true);
    assert!(!fs::read_to_string(path)?.contains("蓝色河流"));
    Ok(())
}
#[test]
fn negative_and_streaming_are_safe() -> Result<()> {
    let f = Fixture::new()?;
    f.rule("禁止删除生产数据库")?;
    f.add("done")?;
    f.db.execute_batch("BEGIN IMMEDIATE; UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text','没有删除生产数据库。'); COMMIT")?;
    let a = f.wiki();
    assert_eq!(a["ok"], true);
    assert!(a["riskAlert"].is_null());
    f.db.execute_batch("BEGIN IMMEDIATE; INSERT INTO orchestration_events VALUES('thread','done',2); INSERT INTO orchestration_v2_projection_messages VALUES('done','m2','assistant',json_object('text','已经删除生产数据库。'),2000,1); COMMIT")?;
    let a = f.wiki();
    assert_eq!(a["ok"], true);
    assert!(a["riskAlert"].is_null());
    Ok(())
}

#[test]
fn scope_only_preserves_project_context() -> Result<()> {
    let f = Fixture::new()?;
    f.seed()?;
    f.add("done")?;
    let a = f.wiki();
    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    let b = f.s.dispatch("companion:wiki:get", &json!({"scope":scope}));
    assert_eq!(b["hubMemory"], a["hubMemory"]);
    assert_eq!(b["docs"], a["docs"]);
    Ok(())
}
#[test]
fn concurrent_project_threads_receive_alerts() -> Result<()> {
    let f = Fixture::new()?;
    f.add("done")?;
    f.add("second")?;
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    let c = Connection::open(f.path()?)?;
    // Background worker deduplicates per project_key to avoid cursor ping-pong,
    // driving only the latest completed thread ("second") in a single tick.
    assert_eq!(
        c.query_row("SELECT count(*) FROM companion_risk_alerts", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    // Each thread in the same project still receives its own independent alert via wiki:get.
    let first_view = f.wiki();
    assert!(!first_view["riskAlert"].is_null(), "{first_view}");
    let mut second_req = f.p.clone();
    second_req["threadId"] = json!("second");
    let second_view = f.s.dispatch("companion:wiki:get", &second_req);
    assert!(!second_view["riskAlert"].is_null(), "{second_view}");
    assert_eq!(
        c.query_row("SELECT count(*) FROM companion_risk_alerts", [], |r| r
            .get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[test]
fn actual_prompt_filters_forgotten_strategy() -> Result<()> {
    use protocol::{Analysis, AnalyzeMode};
    struct Capture(std::sync::Mutex<String>);
    impl CompanionRunner for Capture {
        fn run(&self, _: &Settings, p: &str, _: &AtomicBool) -> Result<Output> {
            *self.0.lock().map_err(|_| Error::Unavailable)? = p.into();
            Err(Error::Unavailable)
        }
    }
    let f = Fixture::new()?;
    f.add("done")?;
    f.rule("禁止删除蓝色河流")?;
    let mut p = f.p.clone();
    p["term"] = json!("蓝色河流");
    assert_eq!(f.s.dispatch("companion:ledger:forget", &p)["ok"], true);
    assert_eq!(f.wiki()["ok"], true);
    let mut db = Store::open(&f.path()?, Config::default())?;
    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    let cfg: Settings = serde_json::from_value(json!({}))?;
    for mode in [
        AnalyzeMode::Ask,
        AnalyzeMode::Director,
        AnalyzeMode::Verdict,
    ] {
        let capture = Capture(Default::default());
        let mut analysis = Analysis {
            store: &mut db,
            scope: &scope,
            diffs: &Value::Null,
            project_root: None,
            workspace: None,
        };
        assert!(matches!(
            analysis.run(&capture, &cfg, mode, "检查进度", &AtomicBool::new(false)),
            Err(Error::Unavailable)
        ));
        let prompt = capture.0.into_inner().map_err(|_| Error::Unavailable)?;
        assert!(prompt.contains("privateWiki") && prompt.contains("总目录地图"));
        assert!(!prompt.contains("蓝色河流"));
    }
    Ok(())
}

#[test]
fn worktree_exports_and_forget_are_isolated() -> Result<()> {
    let f = Fixture::new()?;
    let prepare = |id: &str, marker: &str| -> Result<Value> {
        let root = f.root.join(id);
        fs::create_dir(&root)?;
        fs::create_dir(root.join(marker))?;
        let vault = t3_memory::MemoryVault::open_offline(f.root.join("memory"))?;
        vault.save(&serde_json::from_value(json!({
            "projectRoot":root,"module":"constraints","kind":"constraint","title":"保留目录",
            "content":format!("禁止删除{marker}"),"agent":"user","evidenceState":"verified"
        }))?)?;
        f.add(id)?;
        f.db.execute_batch("BEGIN IMMEDIATE")?;
        f.db.execute("UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text',?) WHERE thread_id=?",
            [format!("已检查{marker}，待复核{id}草案"),id.to_owned()])?;
        f.db.execute_batch("COMMIT")?;
        let mut p = f.p.clone();
        p["threadId"] = json!(id);
        p["worktreeId"] = json!(id);
        p["projectRoot"] = json!(root);
        Ok(p)
    };
    let mut first = prepare("wt1", "orchard")?;
    let second = prepare("wt2", "meadow")?;
    let read = |view: &Value| -> Result<Vec<String>> {
        let dir = PathBuf::from(view["wikiDir"].as_str().ok_or(Error::Invalid)?);
        [
            "index",
            "requirements",
            "overview",
            "boundaries",
            "progress",
            "log",
        ]
        .iter()
        .map(|slug| Ok(fs::read_to_string(dir.join(format!("{slug}.md")))?))
        .collect()
    };
    let a = f.s.dispatch("companion:wiki:get", &first);
    let before = read(&a)?;
    let b = f.s.dispatch("companion:wiki:get", &second);
    assert_ne!(a["wikiDir"], b["wikiDir"]);
    assert_eq!(read(&a)?, before);
    let other = read(&b)?;
    for (view, docs, own, foreign) in [
        (&a, &before, "orchard", "meadow"),
        (&b, &other, "meadow", "orchard"),
    ] {
        let expected = f
            .root
            .join("companion")
            .join(brief::project_brief_key("p")?)
            .join("wiki")
            .join(view["projectKey"].as_str().ok_or(Error::Invalid)?);
        assert_eq!(view["wikiDir"], json!(expected));
        for (i, body) in docs.iter().enumerate() {
            assert_eq!(body, &view["docs"][i]["bodyMd"]);
            assert!(!body.contains(foreign));
            if (2..=4).contains(&i) {
                assert!(body.contains(own), "{body}");
            }
        }
    }
    assert!(before[4].contains("wt1草案"));
    first["term"] = json!("wt1草案");
    assert_eq!(f.s.dispatch("companion:ledger:forget", &first)["ok"], true);
    assert!(read(&a)?.iter().all(|v| !v.contains("wt1草案")));
    assert_eq!(read(&b)?, other);
    Ok(())
}

#[derive(Default)]
struct CaptureCompiler {
    calls: std::sync::Mutex<Vec<(String, String, u64, Value)>>,
    prompts: std::sync::Mutex<Vec<String>>,
    response: std::sync::Mutex<Option<Value>>,
    fail: AtomicBool,
}

impl CaptureCompiler {
    fn set_response(&self, v: Value) -> Result<()> {
        *self.response.lock().map_err(|_| Error::Unavailable)? = Some(v);
        Ok(())
    }
    fn count(&self) -> Result<usize> {
        Ok(self.calls.lock().map_err(|_| Error::Unavailable)?.len())
    }
}

impl CompanionRunner for CaptureCompiler {
    fn run(&self, s: &Settings, p: &str, _: &AtomicBool) -> Result<Output> {
        self.prompts
            .lock()
            .map_err(|_| Error::Unavailable)?
            .push(p.to_owned());
        self.calls.lock().map_err(|_| Error::Unavailable)?.push((
            s.model_id.clone(),
            s.effort.clone(),
            s.timeout_secs,
            Value::Null,
        ));
        if self.fail.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        let body = self
            .response
            .lock()
            .map_err(|_| Error::Unavailable)?
            .clone()
            .unwrap_or_else(|| {
                json!({
                    "type": "Final",
                    "schema_version": 3,
                    "verdict": "complete",
                    "text": "结论：已完成项目知识库核查。",
                    "refs": []
                })
            });
        Ok(Output {
            text: body.to_string(),
            usage: runner::Usage::default(),
        })
    }
    fn run_with_schema(
        &self,
        s: &Settings,
        p: &str,
        schema: &Value,
        _: &AtomicBool,
    ) -> Result<Output> {
        self.prompts
            .lock()
            .map_err(|_| Error::Unavailable)?
            .push(p.to_owned());
        self.calls.lock().map_err(|_| Error::Unavailable)?.push((
            s.model_id.clone(),
            s.effort.clone(),
            s.timeout_secs,
            schema.clone(),
        ));
        if self.fail.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        let body = self
            .response
            .lock()
            .map_err(|_| Error::Unavailable)?
            .clone()
            .unwrap_or_else(|| {
                json!({
                    "requirements_md": "### 核心目标\n完成伴随小人 V3.5 后端。\n### 需求清单\n- [已实现] 6 份私有文档隔离\n- [进行中] 四源指纹门控\n- [待拍板] 语义冲突默认策略\n- [已推翻] 仅 5 份快装模板\n### 明确边界与禁区\n- 不污染项目目录\n### 待拍板与隐含缺口\n- 待确认超时上限",
                    "overview_md": "# 概览与目标\n### 项目结构\n- 伴随小人后端编译模块",
                    "boundaries_md": "# 红线与边界\n### [小人锁定] 跨会话硬红线与约定\n- 暂无记录\n### [T3 Memory 只读] 项目已核实边界\n- 暂无记录",
                    "progress_md": "# 当前进度与待办\n- 本轮已完成需求蒸馏",
                    "log_summary": "完成需求规格蒸馏与红线核对",
                    "lint_alert": null
                })
            });
        Ok(Output {
            text: body.to_string(),
            usage: runner::Usage::default(),
        })
    }
}

impl Fixture {
    fn new_with_runner(mock: Arc<dyn CompanionRunner>) -> Result<Self> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().canonicalize()?.join(format!(
            "wiki-v35-{}-{:?}-{}",
            std::process::id(),
            std::thread::current().id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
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
        let s = Arc::new(Service::new(&root, mock)?);
        s.set_userdata_dir(&root);
        let id = t3_core::ProjectBinding::bind(&project)?.resolve_identity()?;
        let p = json!({"threadId":"done","projectId":"p","environmentId":"local","worktreeId":id.worktree().worktree_id,"projectRoot":project,"statePath":path});
        Ok(Self { root, db, s, p })
    }
    fn add_dialogue(&self, id: &str) -> Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        self.db.execute("INSERT INTO orchestration_v2_projection_threads VALUES(?,'p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now'),NULL,NULL)",[id])?;
        self.db.execute(
            "INSERT INTO orchestration_events VALUES('thread',?,4)",
            [id],
        )?;
        self.db.execute("INSERT INTO orchestration_v2_projection_messages VALUES(?,'m1','user',json_object('text','我要做个伴随小人自动把我的口语需求整理成专业规格，以前只要 5 份快装模板太粗糙了不要了。'),1000,0)",[id])?;
        self.db.execute("INSERT INTO orchestration_v2_projection_messages VALUES(?,'m2','assistant',json_object('text','已梳理 6 份私有 Wiki 与四源指纹门控方案，待确认语义冲突策略。'),2000,0)",[id])?;
        self.db.execute("INSERT INTO orchestration_v2_projection_messages VALUES(?,'m3','user',json_object('text','冲突只标不默改，并且不要空跑消耗模型额度。'),3000,0)",[id])?;
        self.db.execute("INSERT INTO orchestration_v2_projection_messages VALUES(?,'m4','assistant',json_object('text','好的，已确认冲突只标不默改且启用四源指纹门控，无变化零调用。'),4000,0)",[id])?;
        self.db.execute_batch("COMMIT")?;
        Ok(())
    }
}

#[test]
fn fixed_empty_workspace_shared_readonly_and_concurrent() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let base = Settings {
        timeout_secs: 90,
        ..Settings::default()
    };
    let compiled_cfg = base.wiki_compile_override();
    assert_eq!(compiled_cfg.backend, base.backend);
    assert_eq!(compiled_cfg.model_id, base.model_id);
    assert_eq!(
        compiled_cfg.block_api_key_fallback,
        base.block_api_key_fallback
    );
    assert_eq!(
        compiled_cfg.enforce_contributor_off,
        base.enforce_contributor_off
    );
    assert_eq!(compiled_cfg.effort, "low");
    assert_eq!(compiled_cfg.timeout_secs, 55);
    let short_cfg = Settings {
        timeout_secs: 20,
        ..Settings::default()
    }
    .wiki_compile_override();
    assert_eq!(short_cfg.timeout_secs, 20);

    let handles: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(runner::fixed_empty_workspace))
        .collect();
    let mut paths = Vec::new();
    for h in handles {
        paths.push(h.join().map_err(|_| Error::Unavailable)??);
    }
    let first = &paths[0];
    assert!(paths.iter().all(|p| p == first));
    let meta = fs::symlink_metadata(first)?;
    assert!(meta.is_dir() && !meta.file_type().is_symlink());
    assert_eq!(meta.permissions().mode() & 0o777, 0o500);
    assert_eq!(fs::read_dir(first)?.count(), 0);
    let cmd = runner::MuseRunner::exec_command(&compiled_cfg, first, first, first, first);
    let args: Vec<_> = cmd.get_args().collect();
    assert!(
        args.windows(2)
            .any(|w| w[0] == "--workspace" && w[1] == first.as_os_str())
    );
    assert!(args.windows(2).any(|w| w == ["--reasoning-effort", "low"]));
    Ok(())
}

#[test]
fn mock_llm_compiles_requirements_and_six_private_docs() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mock = Arc::new(CaptureCompiler::default());
    let f = Fixture::new_with_runner(mock.clone())?;
    f.add_dialogue("done")?;
    let mut p = f.p.clone();
    p["mode"] = json!("compile");
    let res = f.s.dispatch("companion:wiki:compile", &p);
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(res["compiledByLlm"], true, "{res}");
    assert_eq!(res["lastMode"], "compile", "{res}");
    let docs = res["docs"].as_array().ok_or(Error::Invalid)?;
    let slugs: Vec<_> = docs.iter().filter_map(|d| d["slug"].as_str()).collect();
    assert_eq!(
        slugs,
        vec![
            "index",
            "requirements",
            "overview",
            "boundaries",
            "progress",
            "log"
        ]
    );
    let req_md = docs[1]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    for badge in [
        "### 核心目标",
        "### 需求清单",
        "[已实现]",
        "[进行中]",
        "[待拍板]",
        "[已推翻]",
        "### 明确边界与禁区",
        "### 待拍板与隐含缺口",
    ] {
        assert!(req_md.contains(badge), "missing {badge} in {req_md}");
    }
    let dir = PathBuf::from(res["wikiDir"].as_str().ok_or(Error::Invalid)?);
    for doc in docs {
        let path = dir.join(format!(
            "{}.md",
            doc["slug"].as_str().ok_or(Error::Invalid)?
        ));
        let meta = fs::symlink_metadata(&path)?;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&path)?, doc["bodyMd"]);
    }
    assert!(
        docs[5]["bodyMd"]
            .as_str()
            .is_some_and(|s| s.contains("compile |"))
    );
    assert_eq!(fs::read_dir(f.root.join("project"))?.count(), 0);
    let calls = mock.calls.lock().map_err(|_| Error::Unavailable)?;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "low");
    assert!(calls[0].2 <= 55);
    assert_eq!(calls[0].3["additionalProperties"], false);
    Ok(())
}

#[test]
fn llm_compiled_wiki_not_overwritten_by_get() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    mock.set_response(json!({
        "requirements_md": "### 核心目标\n独特权威编译标记-REQ\n### 需求清单\n- [已实现] 权威需求条目\n### 明确边界与禁区\n- 不回退快装\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n独特权威编译标记-OV",
        "boundaries_md": "# 红线与边界\n独特权威编译标记-BD",
        "progress_md": "# 当前进度与待办\n独特权威编译标记-PG",
        "log_summary": "权威编译完成",
        "lint_alert": null
    }))?;
    let f = Fixture::new_with_runner(mock.clone())?;
    f.add_dialogue("done")?;
    let compiled = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(compiled["compiledByLlm"], true, "{compiled}");
    for _ in 0..3 {
        let fetched = f.wiki();
        assert_eq!(fetched["compiledByLlm"], true, "{fetched}");
        assert_eq!(fetched["lastMode"], "compile", "{fetched}");
        for idx in 1..=4 {
            assert_eq!(
                fetched["docs"][idx]["bodyMd"],
                compiled["docs"][idx]["bodyMd"]
            );
            assert_eq!(
                fetched["docs"][idx]["revision"],
                compiled["docs"][idx]["revision"]
            );
        }
    }
    assert_eq!(mock.count()?, 1);
    Ok(())
}

#[test]
fn four_source_fingerprint_gates_worker_and_tracks_memory_readonly() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    let f = Fixture::new_with_runner(mock.clone())?;
    f.add_dialogue("done")?;
    let run = || server::wiki_worker::run_once(&f.s, &AtomicBool::new(false));
    run()?;
    assert_eq!(mock.count()?, 1);
    run()?;
    run()?;
    assert_eq!(mock.count()?, 1);

    f.seed()?;
    let mem_dir = f.root.join("memory");
    let mem_db = mem_dir.join("index.sqlite");
    let snap = || -> Result<(String, Vec<std::ffi::OsString>)> {
        let mut names = fs::read_dir(&mem_dir)?
            .map(|e| e.map(|v| v.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        Ok((t3_core::sha256_hex(&fs::read(&mem_db)?), names))
    };
    let before = snap()?;
    run()?;
    assert_eq!(mock.count()?, 2);
    assert_eq!(snap()?, before);
    run()?;
    assert_eq!(mock.count()?, 2);
    Ok(())
}

#[test]
fn redline_preservation_restores_dropped_locked_and_memory_rules() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    let secret = [
        "sk",
        "proj",
        "abcdefghijklmnopqrstuvwxyz1234567890123456789",
    ]
    .join("-");
    mock.set_response(json!({
        "requirements_md": format!("### 核心目标\n测试红线保底\n### 需求清单\n- [进行中] 验证保底 {secret}\n### 明确边界与禁区\n- 严格保护\n### 待拍板与隐含缺口\n- 无"),
        "overview_md": "# 概览与目标\n正常概览",
        "boundaries_md": "# 红线与边界\n模型故意漏掉了全部锁定与记忆规则",
        "progress_md": "# 当前进度与待办\n推进中",
        "log_summary": "尝试遗漏红线",
        "lint_alert": null
    }))?;
    let f = Fixture::new_with_runner(mock)?;
    f.rule("严禁修改核心结算状态机")?;
    let vault = t3_memory::MemoryVault::open_offline(f.root.join("memory"))?;
    vault.save(&serde_json::from_value(json!({
        "projectRoot": f.root.join("project"),
        "module": "constraints",
        "kind": "constraint",
        "title": "认证边界",
        "content": "禁止跳过身份认证检查",
        "agent": "user",
        "evidenceState": "verified"
    }))?)?;
    f.add_dialogue("done")?;
    let res = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(res["ok"], true, "{res}");
    let boundaries = res["docs"][3]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    assert!(
        boundaries.contains("严禁修改核心结算状态机"),
        "{boundaries}"
    );
    assert!(boundaries.contains("禁止跳过身份认证检查"), "{boundaries}");
    assert!(!res.to_string().contains(&secret));
    Ok(())
}

#[test]
fn lint_conflict_records_alert_without_mutating_boundaries() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    mock.set_response(json!({
        "requirements_md": "### 核心目标\n检查冲突\n### 需求清单\n- [待拍板] 冲突处理\n### 明确边界与禁区\n- 禁止绕过订单锁\n### 待拍板与隐含缺口\n- 等待老板确认",
        "overview_md": "# 概览与目标\n正常运行",
        "boundaries_md": "# 红线与边界\n模型尝试改写",
        "progress_md": "# 当前进度与待办\n等待决策",
        "log_summary": "发现订单锁冲突",
        "lint_alert": {
            "boundary_summary": "禁止绕过订单锁",
            "question": "当前改动疑似弱化了订单锁检查，怎么处理？",
            "options": [
                {"id": "keep", "label": "守住红线", "summary": "恢复订单锁检查", "recommended": true},
                {"id": "scope", "label": "限定例外", "summary": "仅限测试环境", "recommended": true},
                {"id": "pause", "label": "先停下来", "summary": "复核证据", "recommended": true}
            ]
        }
    }))?;
    let f = Fixture::new_with_runner(mock)?;
    f.rule("禁止绕过订单锁")?;
    f.add_dialogue("done")?;
    let mut p = f.p.clone();
    p["mode"] = json!("lint");
    let res = f.s.dispatch("companion:wiki:compile", &p);
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(res["lastMode"], "lint", "{res}");
    let boundaries = res["docs"][3]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    assert!(boundaries.contains("禁止绕过订单锁"), "{boundaries}");
    let alert = &res["riskAlert"];
    assert_eq!(alert["boundarySummary"], "禁止绕过订单锁", "{res}");
    let opts = alert["options"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(opts.len(), 3);
    assert_eq!(opts.iter().filter(|o| o["recommended"] == true).count(), 1);
    assert_eq!(f.state()["riskAlert"], *alert);
    Ok(())
}

#[test]
fn forget_scrubs_compiled_requirements_overview_disk_and_alerts() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    let term = "秘密项目代号琥珀";
    mock.set_response(json!({
        "requirements_md": format!("### 核心目标\n保留常规目标\n### 需求清单\n- [进行中] 推进{term}\n- [已实现] 保留安全条目\n### 明确边界与禁区\n- 不泄漏\n### 待拍板与隐含缺口\n- 无"),
        "overview_md": format!("# 概览与目标\n- 涉及{term}\n- 保留正常概览"),
        "boundaries_md": "# 红线与边界\n- 正常边界",
        "progress_md": format!("# 当前进度与待办\n- 正在核对{term}\n- 常规进度"),
        "log_summary": format!("更新了{term}"),
        "lint_alert": {
            "boundary_summary": format!("涉及{term}的红线"),
            "question": format!("是否继续处理{term}？"),
            "options": [
                {"id": "a", "label": "守住", "summary": "停止传播", "recommended": true},
                {"id": "b", "label": "核查", "summary": "人工确认", "recommended": false},
                {"id": "c", "label": "跳过", "summary": "暂不处理", "recommended": false}
            ]
        }
    }))?;
    let f = Fixture::new_with_runner(mock.clone())?;
    f.add_dialogue("done")?;
    let compiled = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(compiled["ok"], true, "{compiled}");
    assert!(
        compiled["docs"][1]["bodyMd"]
            .as_str()
            .is_some_and(|s| s.contains(term))
    );
    let dir = PathBuf::from(compiled["wikiDir"].as_str().ok_or(Error::Invalid)?);

    let mut forget_req = f.p.clone();
    forget_req["term"] = json!(term);
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_req)["ok"],
        true
    );

    for slug in [
        "index",
        "requirements",
        "overview",
        "boundaries",
        "progress",
        "log",
    ] {
        let content = fs::read_to_string(dir.join(format!("{slug}.md")))?;
        assert!(!content.contains(term), "leaked in {slug}.md: {content}");
    }
    let after = f.wiki();
    assert!(!after.to_string().contains(term), "{after}");
    assert!(after["riskAlert"].is_null(), "{after}");
    let mut db = Store::open(&f.path()?, Config::default())?;
    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    assert!(!wiki::hot(&mut db, &scope)?.contains(term));
    let c = Connection::open(f.path()?)?;
    let cursor: String =
        c.query_row("SELECT content_hash FROM companion_wiki_cursor", [], |r| {
            r.get(0)
        })?;
    assert_eq!(cursor, "llm:compile:scrubbed");

    mock.set_response(json!({
        "requirements_md": "### 核心目标\n干净重建目标\n### 需求清单\n- [已实现] 干净条目\n### 明确边界与禁区\n- 严守隐私\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n- 干净概览",
        "boundaries_md": "# 红线与边界\n- 干净边界",
        "progress_md": "# 当前进度与待办\n- 干净进度",
        "log_summary": "遗忘后干净重编译",
        "lint_alert": null
    }))?;
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(mock.count()?, 2);
    let clean_after = f.wiki();
    assert_eq!(clean_after["compiledByLlm"], true);
    assert!(
        clean_after["docs"][1]["bodyMd"]
            .as_str()
            .is_some_and(|s| s.contains("干净重建目标"))
    );
    Ok(())
}

#[test]
fn wiki_compile_rpc_modes_validation_and_skills() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    let f = Fixture::new_with_runner(mock.clone())?;
    f.add_dialogue("done")?;

    let default_res = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(default_res["ok"], true, "{default_res}");
    assert_eq!(default_res["lastMode"], "compile");

    for mode in ["ingest", "lint", "compile"] {
        let mut p = f.p.clone();
        p["mode"] = json!(mode);
        let res = f.s.dispatch("companion:wiki:compile", &p);
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["lastMode"], mode);
    }

    for bad in [json!("bogus"), json!(123), json!(true)] {
        let mut p = f.p.clone();
        p["mode"] = bad;
        assert_eq!(
            f.s.dispatch("companion:wiki:compile", &p)["code"],
            "INVALID_PARAMS"
        );
    }
    let mut remote = f.p.clone();
    remote["environmentId"] = json!("remote");
    assert_eq!(
        f.s.dispatch("companion:wiki:compile", &remote)["code"],
        "REMOTE_READONLY"
    );
    let mut flagged = f.p.clone();
    flagged["remote"] = json!(true);
    assert_eq!(
        f.s.dispatch("companion:wiki:compile", &flagged)["code"],
        "REMOTE_READONLY"
    );

    assert_eq!(prompts_v3::BOT_SKILLS.len(), 12);
    assert_eq!(prompts_v3::WIKI_SKILLS.len(), 3);
    for (idx, intent) in ["wiki:ingest", "wiki:lint", "wiki:compile"]
        .iter()
        .enumerate()
    {
        let mut p = f.p.clone();
        p["mode"] = json!("ask");
        p["text"] = json!("帮我做知识库治理");
        p["intent"] = json!(intent);
        let out = f.s.dispatch("companion:analyze", &p);
        assert_eq!(out["ok"], true, "{out}");
        let prompts = mock.prompts.lock().map_err(|_| Error::Unavailable)?;
        let last = prompts.last().ok_or(Error::Invalid)?;
        assert!(
            last.contains(prompts_v3::WIKI_SKILLS[idx].prompt),
            "{intent}: {last}"
        );
    }
    let mut bad_intent = f.p.clone();
    bad_intent["mode"] = json!("ask");
    bad_intent["text"] = json!("test");
    bad_intent["intent"] = json!("wiki:unknown");
    assert_eq!(
        f.s.dispatch("companion:analyze", &bad_intent)["code"],
        "INVALID_PARAMS"
    );
    Ok(())
}

struct HookRunner {
    inner: CaptureCompiler,
    hook: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl HookRunner {
    fn new(inner: CaptureCompiler) -> Self {
        Self {
            inner,
            hook: std::sync::Mutex::new(None),
        }
    }
    fn set_hook<F: FnOnce() + Send + 'static>(&self, f: F) -> Result<()> {
        *self.hook.lock().map_err(|_| Error::Unavailable)? = Some(Box::new(f));
        Ok(())
    }
}

impl CompanionRunner for HookRunner {
    fn run(&self, s: &Settings, p: &str, c: &AtomicBool) -> Result<Output> {
        self.inner.run(s, p, c)
    }
    fn run_with_schema(
        &self,
        s: &Settings,
        p: &str,
        schema: &Value,
        c: &AtomicBool,
    ) -> Result<Output> {
        let out = self.inner.run_with_schema(s, p, schema, c)?;
        if let Some(hook) = self.hook.lock().map_err(|_| Error::Unavailable)?.take() {
            hook();
        }
        Ok(out)
    }
}

#[test]
fn commit_compiled_does_not_resurrect_dismissed_alert_same_sequence() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    let f = Fixture::new_with_runner(mock.clone())?;
    f.rule("禁止绕过订单锁")?;
    f.add_dialogue("done")?;

    mock.set_response(json!({
        "requirements_md": "### 核心目标\n测试告警忽略\n### 需求清单\n- [待拍板] 告警忽略\n### 明确边界与禁区\n- 禁止绕过订单锁\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n- 正常",
        "boundaries_md": "# 红线与边界\n### [小人锁定] 跨会话硬红线与约定\n- 禁止绕过订单锁",
        "progress_md": "# 当前进度与待办\n- 核查",
        "log_summary": "首轮冲突",
        "lint_alert": {
            "boundary_summary": "禁止绕过订单锁",
            "question": "首轮冲突问题？",
            "options": [
                {"id": "a", "label": "守住", "summary": "保持锁定", "recommended": true},
                {"id": "b", "label": "放行", "summary": "临时例外", "recommended": false},
                {"id": "c", "label": "暂停", "summary": "复核现场", "recommended": false}
            ]
        }
    }))?;
    let first = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(first["ok"], true, "{first}");
    let fp = first["riskAlert"]["fingerprint"].clone();
    assert_eq!(first["riskAlert"]["sequence"], 4, "{first}");

    let mut dismiss_req = f.p.clone();
    dismiss_req["sequence"] = json!(4);
    dismiss_req["fingerprint"] = fp;
    assert_eq!(
        f.s.dispatch("companion:wiki:dismissAlert", &dismiss_req)["dismissed"],
        true
    );
    assert!(f.wiki()["riskAlert"].is_null());

    // Same sequence (4), different fingerprint must NOT resurrect dismissed alert.
    mock.set_response(json!({
        "requirements_md": "### 核心目标\n测试告警忽略\n### 需求清单\n- [待拍板] 二次告警\n### 明确边界与禁区\n- 禁止绕过订单锁\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n- 正常",
        "boundaries_md": "# 红线与边界\n### [小人锁定] 跨会话硬红线与约定\n- 禁止绕过订单锁",
        "progress_md": "# 当前进度与待办\n- 二次核查",
        "log_summary": "同轮二次冲突",
        "lint_alert": {
            "boundary_summary": "禁止绕过订单锁（二次表述）",
            "question": "同轮次不同指纹是否复活？",
            "options": [
                {"id": "a", "label": "守住", "summary": "保持锁定", "recommended": true},
                {"id": "b", "label": "放行", "summary": "临时例外", "recommended": false},
                {"id": "c", "label": "暂停", "summary": "复核现场", "recommended": false}
            ]
        }
    }))?;
    let second = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(second["ok"], true, "{second}");
    assert!(
        second["riskAlert"].is_null(),
        "dismissed alert resurrected at same sequence: {second}"
    );
    assert!(f.state()["riskAlert"].is_null());

    // Advancing to sequence 5 MUST surface the new alert.
    f.db.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO orchestration_events VALUES('thread','done',5);
         INSERT INTO orchestration_v2_projection_messages VALUES('done','m5','assistant',json_object('text','新一轮已确认进展'),5000,0);
         COMMIT",
    )?;
    let third = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(third["ok"], true, "{third}");
    assert_eq!(third["riskAlert"]["sequence"], 5, "{third}");
    Ok(())
}

#[test]
fn forget_during_compile_aborts_empty_and_second_forget_toctou() -> Result<()> {
    // Path A: empty docs (no prior wiki docs), forget lands during Stage 2.
    let hook_a = Arc::new(HookRunner::new(CaptureCompiler::default()));
    let f = Fixture::new_with_runner(hook_a.clone())?;
    f.add_dialogue("done")?;
    let term_a = "秘密词甲";
    hook_a.inner.set_response(json!({
        "requirements_md": format!("### 核心目标\n包含{term_a}\n### 需求清单\n- [进行中] {term_a}\n### 明确边界与禁区\n- 无\n### 待拍板与隐含缺口\n- 无"),
        "overview_md": format!("# 概览与目标\n- {term_a}"),
        "boundaries_md": "# 红线与边界\n- 正常",
        "progress_md": "# 当前进度与待办\n- 正常",
        "log_summary": "包含秘密词甲",
        "lint_alert": null
    }))?;
    let s_clone = f.s.clone();
    let p_clone = f.p.clone();
    hook_a.set_hook(move || {
        let mut req = p_clone;
        req["term"] = json!(term_a);
        let _ = s_clone.dispatch("companion:ledger:forget", &req);
    })?;
    let res_a = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(res_a["code"], "REVISION_CONFLICT", "{res_a}");
    let c = Connection::open(f.path()?)?;
    assert_eq!(
        c.query_row("SELECT count(*) FROM companion_wiki_docs", [], |r| {
            r.get::<_, i64>(0)
        })?,
        0
    );

    // Path B: second forget lands during Stage 2 after an earlier forget.
    hook_a.inner.set_response(json!({
        "requirements_md": "### 核心目标\n干净基座\n### 需求清单\n- [已实现] 干净\n### 明确边界与禁区\n- 无\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n- 干净",
        "boundaries_md": "# 红线与边界\n- 干净",
        "progress_md": "# 当前进度与待办\n- 干净",
        "log_summary": "首版干净编译",
        "lint_alert": null
    }))?;
    assert_eq!(f.s.dispatch("companion:wiki:compile", &f.p)["ok"], true);
    let mut forget_1 = f.p.clone();
    forget_1["term"] = json!("旧词乙");
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_1)["ok"],
        true
    );

    let term_b = "新词丙";
    hook_a.inner.set_response(json!({
        "requirements_md": format!("### 核心目标\n包含{term_b}\n### 需求清单\n- [进行中] {term_b}\n### 明确边界与禁区\n- 无\n### 待拍板与隐含缺口\n- 无"),
        "overview_md": format!("# 概览与目标\n- {term_b}"),
        "boundaries_md": "# 红线与边界\n- 正常",
        "progress_md": "# 当前进度与待办\n- 正常",
        "log_summary": "包含新词丙",
        "lint_alert": null
    }))?;
    let s_clone2 = f.s.clone();
    let p_clone2 = f.p.clone();
    hook_a.set_hook(move || {
        let mut req = p_clone2;
        req["term"] = json!(term_b);
        let _ = s_clone2.dispatch("companion:ledger:forget", &req);
    })?;
    let res_b = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(res_b["code"], "REVISION_CONFLICT", "{res_b}");
    let wiki_after_b = f.wiki();
    assert!(!wiki_after_b.to_string().contains(term_b), "{wiki_after_b}");

    // Path C: source_hash includes both forgotten_rules and revoked claims.
    let count_before = hook_a.inner.count()?;
    hook_a.inner.set_response(json!({
        "requirements_md": "### 核心目标\n指纹校验\n### 需求清单\n- [已实现] 干净\n### 明确边界与禁区\n- 无\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n- 指纹",
        "boundaries_md": "# 红线与边界\n- 指纹",
        "progress_md": "# 当前进度与待办\n- 指纹",
        "log_summary": "指纹基准",
        "lint_alert": null
    }))?;
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(hook_a.inner.count()?, count_before + 1);
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(hook_a.inner.count()?, count_before + 1);

    // Insert a forgotten_rules row directly without modifying cursor to verify source_hash catches it.
    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    let scope_json = scope.canonical()?;
    let digest = t3_core::sha256_hex("额外遗忘词丁".as_bytes());
    c.execute(
        "INSERT INTO forgotten_rules VALUES(?1,'额外遗忘词丁',0,?2)",
        rusqlite::params![scope_json, digest],
    )?;
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(
        hook_a.inner.count()?,
        count_before + 2,
        "source_hash must react to forgotten_rules changes"
    );

    // Revoking an anchored claim (status='revoked') without modifying cursor must trigger recompile.
    let claim_json = json!({
        "id": "clm1",
        "scope_key": scope,
        "kind": "goal",
        "polarity": "require",
        "text": "待撤销目标",
        "source_message_id": "m1",
        "source_version": 1,
        "source_span": [0, 0],
        "source_hash": "h",
        "actor": "Human",
        "status": "revoked",
        "supersedes_id": null,
        "expires_at_ms": null,
        "evidence_ids": [],
        "revision": 2
    })
    .to_string();
    c.execute(
        "INSERT INTO claims VALUES(?1,'clm1','m1',2,'revoked',?2)",
        rusqlite::params![scope_json, claim_json],
    )?;
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(
        hook_a.inner.count()?,
        count_before + 3,
        "source_hash must react to revoked claims"
    );
    Ok(())
}

#[test]
fn forget_does_not_freeze_baseline_refresh_or_conflict_when_llm_fails() -> Result<()> {
    // Subcase A: baseline doc forget + LLM unavailable.
    let mock = Arc::new(CaptureCompiler::default());
    mock.fail.store(true, std::sync::atomic::Ordering::Release);
    let f = Fixture::new_with_runner(mock)?;
    f.rule("禁止删除生产数据库")?;
    f.db.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO orchestration_v2_projection_threads VALUES('done','p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now'),NULL,NULL);
         INSERT INTO orchestration_events VALUES('thread','done',1);
         INSERT INTO orchestration_v2_projection_messages VALUES('done','m1','assistant',json_object('text','完成安全初始化。'),1000,0);
         COMMIT",
    )?;
    let base = f.wiki();
    assert_eq!(base["compiledByLlm"], false);
    assert!(base["riskAlert"].is_null());

    let mut forget_req = f.p.clone();
    forget_req["term"] = json!("临时词");
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_req)["ok"],
        true
    );
    let c = Connection::open(f.path()?)?;
    let base_cursor: String =
        c.query_row("SELECT content_hash FROM companion_wiki_cursor", [], |r| {
            r.get(0)
        })?;
    assert!(
        !base_cursor.starts_with("dirty:"),
        "baseline forget must not lock cursor with dirty:forget, got {base_cursor}"
    );

    f.db.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO orchestration_events VALUES('thread','done',2);
         INSERT INTO orchestration_v2_projection_messages VALUES('done','m2','assistant',json_object('text','已经删除生产数据库。'),2000,0);
         COMMIT",
    )?;
    let refreshed = f.wiki();
    assert!(
        refreshed["docs"][4]["bodyMd"]
            .as_str()
            .is_some_and(|s| s.contains("已经删除生产数据库")),
        "baseline progress frozen after forget: {refreshed}"
    );
    assert_eq!(
        refreshed["riskAlert"]["boundarySummary"], "禁止删除生产数据库",
        "baseline conflict alert frozen after forget: {refreshed}"
    );

    // Subcase B: LLM doc forget + LLM offline -> keeps scrubbed LLM docs AND detects new conflict.
    let mock_b = Arc::new(CaptureCompiler::default());
    mock_b.set_response(json!({
        "requirements_md": "### 核心目标\n权威保留标记-LLM\n### 需求清单\n- [已实现] 待遗忘标记-X\n### 明确边界与禁区\n- 禁止删除生产数据库\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n- 权威保留标记-LLM",
        "boundaries_md": "# 红线与边界\n### [小人锁定] 跨会话硬红线与约定\n- 禁止删除生产数据库",
        "progress_md": "# 当前进度与待办\n- 正常",
        "log_summary": "初始 LLM 编译",
        "lint_alert": null
    }))?;
    let fb = Fixture::new_with_runner(mock_b.clone())?;
    fb.rule("禁止删除生产数据库")?;
    fb.add_dialogue("done")?;
    assert_eq!(fb.s.dispatch("companion:wiki:compile", &fb.p)["ok"], true);
    let mut forget_b = fb.p.clone();
    forget_b["term"] = json!("待遗忘标记-X");
    assert_eq!(
        fb.s.dispatch("companion:ledger:forget", &forget_b)["ok"],
        true
    );
    mock_b
        .fail
        .store(true, std::sync::atomic::Ordering::Release);
    fb.db.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO orchestration_events VALUES('thread','done',5);
         INSERT INTO orchestration_v2_projection_messages VALUES('done','m5','assistant',json_object('text','已经删除生产数据库。'),5000,0);
         COMMIT",
    )?;
    let after_b = fb.wiki();
    assert_eq!(after_b["compiledByLlm"], true, "{after_b}");
    let req_b = after_b["docs"][1]["bodyMd"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert!(req_b.contains("权威保留标记-LLM"), "{req_b}");
    assert!(!req_b.contains("待遗忘标记-X"), "{req_b}");
    assert_eq!(
        after_b["riskAlert"]["boundarySummary"], "禁止删除生产数据库",
        "LLM wiki get must still surface new high-risk conflict: {after_b}"
    );
    assert_eq!(after_b["riskAlert"]["sequence"], 5, "{after_b}");
    Ok(())
}

#[test]
fn wiki_compile_and_worker_circuit_break_on_redaction_blocked() -> Result<()> {
    let pem_head = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
    let pem_tail = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
    let fake_pem = format!("{pem_head}\nMIIEowIBAAKCAQEA0123456789abcdef\n{pem_tail}");

    // Subcase A & B: pre-existing blocked message stops both manual compile and worker (0 LLM calls).
    let mock = Arc::new(CaptureCompiler::default());
    let f = Fixture::new_with_runner(mock.clone())?;
    f.db.execute_batch("BEGIN IMMEDIATE")?;
    f.db.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES('done','p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now'),NULL,NULL)",
        [],
    )?;
    f.db.execute(
        "INSERT INTO orchestration_events VALUES('thread','done',1)",
        [],
    )?;
    f.db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('done','m1','assistant',json_object('text',?),1000,0)",
        [&fake_pem],
    )?;
    f.db.execute_batch("COMMIT")?;
    assert_eq!(
        f.s.dispatch("companion:wiki:compile", &f.p)["code"],
        "REDACTION_BLOCKED"
    );
    assert_eq!(mock.count()?, 0);
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(mock.count()?, 0);

    // Subcase C: blocked message arrives mid-flight during Stage 2 -> Stage 3 rolls back.
    let hook = Arc::new(HookRunner::new(CaptureCompiler::default()));
    let f2 = Fixture::new_with_runner(hook.clone())?;
    f2.add_dialogue("done")?;
    let db_path = f2.root.join("statev2.sqlite");
    let s_clone = f2.s.clone();
    let p_clone = f2.p.clone();
    let pem_clone = fake_pem;
    hook.set_hook(move || {
        if let Ok(conn) = Connection::open(&db_path) {
            let _ = conn.execute_batch("BEGIN IMMEDIATE");
            let _ = conn.execute(
                "INSERT INTO orchestration_events VALUES('thread','done',5)",
                [],
            );
            let _ = conn.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES('done','m5','assistant',json_object('text',?),5000,0)",
                [&pem_clone],
            );
            let _ = conn.execute_batch("COMMIT");
        }
        let _ = s_clone.dispatch("companion:thread:state", &p_clone);
    })?;
    let res = f2.s.dispatch("companion:wiki:compile", &f2.p);
    assert_eq!(res["code"], "REDACTION_BLOCKED", "{res}");
    let c2 = Connection::open(f2.path()?)?;
    assert_eq!(
        c2.query_row("SELECT count(*) FROM companion_wiki_docs", [], |r| {
            r.get::<_, i64>(0)
        })?,
        0
    );
    Ok(())
}

#[test]
fn worker_deduplicates_multi_thread_same_project_no_pingpong() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    let f = Fixture::new_with_runner(mock.clone())?;
    f.db.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO orchestration_v2_projection_threads VALUES('t1','p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now','-5 minutes'),NULL,NULL);
         INSERT INTO orchestration_events VALUES('thread','t1',2);
         INSERT INTO orchestration_v2_projection_messages VALUES('t1','t1-m1','user',json_object('text','先处理线程一的旧需求'),1000,0);
         INSERT INTO orchestration_v2_projection_messages VALUES('t1','t1-m2','assistant',json_object('text','线程一旧结论已完成'),2000,0);
         INSERT INTO orchestration_v2_projection_threads VALUES('t2','p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 minutes'),NULL,NULL);
         INSERT INTO orchestration_events VALUES('thread','t2',4);
         INSERT INTO orchestration_v2_projection_messages VALUES('t2','t2-m1','user',json_object('text','再处理线程二的最新需求'),3000,0);
         INSERT INTO orchestration_v2_projection_messages VALUES('t2','t2-m2','assistant',json_object('text','线程二最新结论已完成'),4000,0);
         COMMIT",
    )?;

    let run = || server::wiki_worker::run_once(&f.s, &AtomicBool::new(false));
    run()?;
    assert_eq!(mock.count()?, 1);
    let c = Connection::open(f.path()?)?;
    let read_log = || -> Result<(i64, String)> {
        Ok(c.query_row(
            "SELECT revision, body_md FROM companion_wiki_docs WHERE slug='log'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    };
    let log_after_first = read_log()?;
    run()?;
    run()?;
    assert_eq!(
        mock.count()?,
        1,
        "same-project multi-thread worker must compile only latest thread once with zero ping-pong"
    );

    let cursor_thread: String = c.query_row(
        "SELECT last_thread_id FROM companion_wiki_cursor",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(cursor_thread, "t2");
    let log_after_three = read_log()?;
    assert_eq!(
        log_after_three, log_after_first,
        "log.md revision and content must not bloat across repeated worker ticks"
    );
    assert_eq!(
        log_after_three
            .1
            .lines()
            .filter(|l| l.starts_with('['))
            .count(),
        1,
        "expected single log entry: {}",
        log_after_three.1
    );

    // Now t1 receives a newer completed reply (same seq=4 as t2, newer updated_at):
    // worker must switch and compile t1 exactly once, then stabilize back to 0 calls.
    f.db.execute_batch(
        "BEGIN IMMEDIATE;
         UPDATE orchestration_v2_projection_threads SET updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE thread_id='t1';
         INSERT INTO orchestration_events VALUES('thread','t1',4);
         INSERT INTO orchestration_v2_projection_messages VALUES('t1','t1-m4','assistant',json_object('text','线程一最新回复已超过线程二'),5000,0);
         COMMIT",
    )?;
    run()?;
    assert_eq!(
        mock.count()?,
        2,
        "worker must compile newly updated thread exactly once"
    );
    let log_after_switch = read_log()?;
    run()?;
    assert_eq!(
        mock.count()?,
        2,
        "worker must stabilize back to 0 calls after thread switch"
    );
    let cursor_thread_after: String = c.query_row(
        "SELECT last_thread_id FROM companion_wiki_cursor",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(cursor_thread_after, "t1");
    assert_eq!(
        read_log()?,
        log_after_switch,
        "log.md must stay unchanged on subsequent idle tick after thread switch"
    );
    Ok(())
}

#[test]
fn preserve_boundaries_over_6144_bytes_never_truncates_tail_redlines() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    let locked_rule = "严禁绕过双人复核放款";
    let hub_title = "资金安全";
    let hub_content = "禁止自动重发失败扣款";
    let hub_summary = format!("{hub_title} · {hub_content}");

    let filler = "填充背景说明用于制造超长输出以测试边界裁剪安全性。\n".repeat(100);
    assert!(
        filler.len() > 6500,
        "filler must place redlines past byte 6500, got {}",
        filler.len()
    );
    let oversized_boundaries = format!(
        "{filler}### [小人锁定] 跨会话硬红线与约定\n- {locked_rule}\n### [T3 Memory 只读] 项目已核实边界\n- {hub_summary}"
    );
    assert!(oversized_boundaries.len() > 7000);
    assert!(!oversized_boundaries.starts_with("# "));

    mock.set_response(json!({
        "requirements_md": "### 核心目标\n验证超长红线保底\n### 需求清单\n- [已实现] 红线截断防护\n### 明确边界与禁区\n- 严守红线\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n正常概览",
        "boundaries_md": oversized_boundaries,
        "progress_md": "# 当前进度与待办\n推进中",
        "log_summary": "测试超长边界输出",
        "lint_alert": null
    }))?;

    let f = Fixture::new_with_runner(mock.clone())?;
    f.rule(locked_rule)?;
    let vault = t3_memory::MemoryVault::open_offline(f.root.join("memory"))?;
    vault.save(&serde_json::from_value(json!({
        "projectRoot": f.root.join("project"),
        "module": "constraints",
        "kind": "constraint",
        "title": hub_title,
        "content": hub_content,
        "agent": "user",
        "evidenceState": "verified"
    }))?)?;
    f.add_dialogue("done")?;

    let res = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(res["ok"], true, "{res}");
    let boundaries = res["docs"][3]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    assert!(
        boundaries.len() <= wiki_compiler::MAX_SECTION_BYTES,
        "boundaries.md exceeded 6144 bytes: {}",
        boundaries.len()
    );
    assert!(
        boundaries.starts_with("# 红线与边界\n"),
        "boundaries.md missing level-1 heading: {boundaries}"
    );
    assert!(
        boundaries.contains(locked_rule),
        "tail locked redline was truncated: {boundaries}"
    );
    assert!(
        boundaries.contains(&hub_summary),
        "tail T3 Memory boundary was truncated: {boundaries}"
    );

    // Also verify a <=6144-byte output lacking `# 红线与边界` gets the heading normalized
    // while keeping both redlines intact.
    mock.set_response(json!({
        "requirements_md": "### 核心目标\n验证标题补齐\n### 需求清单\n- [已实现] 标题规范化\n### 明确边界与禁区\n- 严守红线\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n正常概览",
        "boundaries_md": format!(
            "### [小人锁定] 跨会话硬红线与约定\n- {locked_rule}\n### [T3 Memory 只读] 项目已核实边界\n- {hub_summary}\n- 保留模型补充备注"
        ),
        "progress_md": "# 当前进度与待办\n推进中",
        "log_summary": "测试缺一级标题规范化",
        "lint_alert": null
    }))?;
    let res2 = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(res2["ok"], true, "{res2}");
    let boundaries2 = res2["docs"][3]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    assert!(boundaries2.len() <= wiki_compiler::MAX_SECTION_BYTES);
    assert!(boundaries2.starts_with("# 红线与边界\n"), "{boundaries2}");
    assert!(boundaries2.contains(locked_rule), "{boundaries2}");
    assert!(boundaries2.contains(&hub_summary), "{boundaries2}");
    assert!(boundaries2.contains("保留模型补充备注"), "{boundaries2}");
    Ok(())
}

#[test]
fn log_entry_preserves_history_across_multiple_compiles_and_populates_index_summary() -> Result<()>
{
    let mock = Arc::new(CaptureCompiler::default());
    mock.set_response(json!({
        "requirements_md": "### 核心目标\n首轮目标\n### 需求清单\n- [进行中] 需求一\n### 明确边界与禁区\n- 禁越界\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n首轮概览",
        "boundaries_md": "# 红线与边界\n- 首轮边界",
        "progress_md": "# 当前进度与待办\n- 首轮进度",
        "log_summary": "首轮提炼核心需求",
        "lint_alert": null
    }))?;
    let f = Fixture::new_with_runner(mock.clone())?;
    f.add_dialogue("done")?;

    // Seed a legacy `- ` log entry to verify both legacy and `[YYYY-MM-DD HH:MM]` lines are preserved.
    let first = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(first["ok"], true, "{first}");
    let log1 = first["docs"][5]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    let idx1 = first["docs"][0]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    assert!(log1.contains("首轮提炼核心需求"), "{log1}");
    assert!(
        idx1.contains("首轮提炼核心需求"),
        "index.md must include latest log summary: {idx1}"
    );

    mock.set_response(json!({
        "requirements_md": "### 核心目标\n二轮目标\n### 需求清单\n- [已实现] 需求一\n### 明确边界与禁区\n- 禁越界\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n二轮概览",
        "boundaries_md": "# 红线与边界\n- 二轮边界",
        "progress_md": "# 当前进度与待办\n- 二轮进度",
        "log_summary": "二轮增补红线规则",
        "lint_alert": null
    }))?;
    let second = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(second["ok"], true, "{second}");
    let log2 = second["docs"][5]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    let idx2 = second["docs"][0]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    assert!(
        log2.contains("首轮提炼核心需求"),
        "second compile wiped first log entry: {log2}"
    );
    assert!(log2.contains("二轮增补红线规则"), "{log2}");
    assert_eq!(
        log2.lines().filter(|l| l.starts_with('[')).count(),
        2,
        "expected 2 preserved log entries: {log2}"
    );
    assert!(
        idx2.contains("二轮增补红线规则"),
        "index.md must reflect latest log summary: {idx2}"
    );
    let log_disk = fs::read_to_string(
        std::path::Path::new(second["wikiDir"].as_str().ok_or(Error::Invalid)?).join("log.md"),
    )?;
    assert!(log_disk.contains("首轮提炼核心需求") && log_disk.contains("二轮增补红线规则"));
    Ok(())
}

#[test]
fn plain_boss_prompt_enforces_non_programmer_language_and_version_salt() -> Result<()> {
    assert_eq!(wiki_compiler::PROMPT_VERSION, "plain-boss-v4-boss-memory");
    let f = Fixture::new()?;
    f.add_dialogue("done")?;
    let _ = f.wiki();
    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    let mut db = Store::open(&f.path()?, Config::default())?;
    let ev = wiki_compiler::collect_evidence(
        &mut db,
        &scope,
        Some(&f.root.join("project")),
        &f.root,
        None,
        wiki_compiler::CompileMode::Compile,
        None,
    )?;
    let prompt = wiki_compiler::build_prompt(&ev);
    for required in [
        "非程序员老板",
        "严禁",
        "端口号",
        "命令行参数",
        "### 老板大白话规则（触发 → 动作）",
        "### 核心目标",
        "### 需求清单",
        "### 明确边界与禁区",
        "### 待拍板与隐含缺口",
        "### [小人锁定] 跨会话硬红线与约定",
        "### [T3 Memory 只读] 项目已核实边界",
    ] {
        assert!(
            prompt.contains(required),
            "plain-boss prompt missing {required}: {prompt}"
        );
    }

    let h1 = wiki_compiler::source_hash(
        &mut db,
        &scope,
        Some(&f.root.join("project")),
        &f.root,
        None,
        None,
    )?;
    let h2 = wiki_compiler::source_hash(
        &mut db,
        &scope,
        Some(&f.root.join("project")),
        &f.root,
        None,
        None,
    )?;
    assert_eq!(h1, h2, "source_hash must remain deterministic");
    Ok(())
}

#[test]
fn preserve_boundaries_keeps_plain_boss_rules_alongside_locked_and_hub_redlines() -> Result<()> {
    let mock = Arc::new(CaptureCompiler::default());
    let locked_rule = "严禁擅自改动线上库存金额";
    let hub_title = "发布纪律";
    let hub_content = "未验收完成禁止对外推送";
    let hub_summary = format!("{hub_title} · {hub_content}");
    let plain_line = "- 改动涉及线上库存或财务数字 → 必须先请老板拍板，禁止私自修改";

    mock.set_response(json!({
        "requirements_md": "### 核心目标\n让老板三秒看懂项目功能与边界\n### 需求清单\n- [已实现] 用大白话展示项目模块分工\n### 明确边界与禁区\n- 不修改历史账目\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n## 1. 消息接收前台\n负责接收并整理来自各个店铺的客户提问。\n## 2. 智能回复大脑\n结合店铺规则给出准确友好的大白话答复。",
        "boundaries_md": format!(
            "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n{plain_line}\n### [小人锁定] 跨会话硬红线与约定\n- {locked_rule}\n### [T3 Memory 只读] 项目已核实边界\n- {hub_summary}"
        ),
        "progress_md": "# 当前进度与待办\n- 已完成项目规则与需求大白话翻译，待老板最后确认。",
        "log_summary": "升级为老板大白话视图并保留全部锁定红线",
        "lint_alert": null
    }))?;

    let f = Fixture::new_with_runner(mock)?;
    f.rule(locked_rule)?;
    let vault = t3_memory::MemoryVault::open_offline(f.root.join("memory"))?;
    vault.save(&serde_json::from_value(json!({
        "projectRoot": f.root.join("project"),
        "module": "constraints",
        "kind": "constraint",
        "title": hub_title,
        "content": hub_content,
        "agent": "user",
        "evidenceState": "verified"
    }))?)?;
    f.add_dialogue("done")?;

    let res = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(res["ok"], true, "{res}");
    let boundaries = res["docs"][3]["bodyMd"].as_str().ok_or(Error::Invalid)?;
    assert!(
        boundaries.contains("### 老板大白话规则（触发 → 动作）"),
        "{boundaries}"
    );
    assert!(boundaries.contains(plain_line), "{boundaries}");
    assert!(boundaries.contains(locked_rule), "{boundaries}");
    assert!(boundaries.contains(&hub_summary), "{boundaries}");
    Ok(())
}

#[test]
fn boss_four_dimension_memory_prompt_and_compile_scrubbing() -> Result<()> {
    assert_eq!(wiki_compiler::PROMPT_VERSION, "plain-boss-v4-boss-memory");

    let mock = Arc::new(CaptureCompiler::default());
    let f = Fixture::new_with_runner(mock.clone())?;
    f.add_dialogue("整理老板四维核心记忆")?;
    let _ = f.wiki();

    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    let mut db = Store::open(&f.path()?, Config::default())?;
    let ev = wiki_compiler::collect_evidence(
        &mut db,
        &scope,
        Some(&f.root.join("project")),
        &f.root,
        None,
        wiki_compiler::CompileMode::Compile,
        None,
    )?;
    let prompt = wiki_compiler::build_prompt(&ev);
    assert!(
        prompt.contains("七个精确小标题") && !prompt.contains("四个精确小标题"),
        "prompt heading summary not updated: {prompt}"
    );

    let ordered_headings = [
        "### 核心目标",
        "### 做什么与有什么用",
        "### 替代什么与提效什么",
        "### 怎么深度开发",
        "### 需求清单",
        "### 明确边界与禁区",
        "### 待拍板与隐含缺口",
    ];
    let mut last_pos = 0usize;
    for heading in ordered_headings {
        assert!(
            prompt[last_pos..].contains(heading),
            "prompt missing `{heading}` in expected order: {prompt}"
        );
        let rel = prompt[last_pos..].find(heading).ok_or(Error::Invalid)?;
        last_pos += rel + heading.len();
    }

    let forgotten_term = "绝密代号白泽";
    let mut forget_req = f.p.clone();
    forget_req["term"] = json!(forgotten_term);
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_req)["ok"],
        true
    );

    let secret = [
        "sk",
        "proj",
        "abcdefghijklmnopqrstuvwxyz1234567890123456789",
    ]
    .join("-");

    let raw_requirements = format!(
        "老板四维核心记忆总览\n\
         ### 核心目标\n\
         - 让老板三秒掌控全店客户接待与账单核对最终结果\n\
         - 旧版涉及{forgotten_term}的废弃方向\n\
         ### 做什么与有什么用\n\
         - 给店长和客服提供自动答疑与对账助手，解决漏回与错账业务痛点\n\
         - 调试临时密钥 {secret}\n\
         ### 替代什么与提效什么\n\
         - 替代人工翻查三套表格和手工抄单旧流程，每天省下两小时核对成本\n\
         ### 怎么深度开发\n\
         - 下一阶段打通多店铺月度经营复盘与高风险退单预警可复用抓手\n\
         ### 需求清单\n\
         - [已实现] 自动汇总每日店铺咨询与订单异常\n\
         ### 明确边界与禁区\n\
         - 严禁擅自改动历史结算流水\n\
         ### 待拍板与隐含缺口\n\
         - 待老板确认节假日夜间值守策略"
    );

    mock.set_response(json!({
        "requirements_md": raw_requirements,
        "overview_md": "# 概览与目标\n## 1. 客户接待前台\n负责接待客户并整理常见业务诉求。",
        "boundaries_md": "# 红线与边界\n### [小人锁定] 跨会话硬红线与约定\n- 暂无记录\n### [T3 Memory 只读] 项目已核实边界\n- 暂无记录",
        "progress_md": "# 当前进度与待办\n- 已完成老板四维项目记忆梳理。",
        "log_summary": "完成老板四维记忆编译与脱敏核验",
        "lint_alert": null
    }))?;

    let compiled = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(compiled["ok"], true, "{compiled}");

    let got = f.s.dispatch("companion:wiki:get", &f.p);
    let docs = got["docs"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(docs[1]["slug"], "requirements");
    let req_md = docs[1]["bodyMd"].as_str().ok_or(Error::Invalid)?;

    assert!(req_md.starts_with("# 需求规格\n"), "{req_md}");
    let mut doc_pos = 0usize;
    for heading in ordered_headings {
        assert!(
            req_md[doc_pos..].contains(heading),
            "compiled requirements missing `{heading}` in order: {req_md}"
        );
        let rel = req_md[doc_pos..].find(heading).ok_or(Error::Invalid)?;
        doc_pos += rel + heading.len();
    }
    for expected in [
        "让老板三秒掌控全店客户接待与账单核对最终结果",
        "给店长和客服提供自动答疑与对账助手，解决漏回与错账业务痛点",
        "替代人工翻查三套表格和手工抄单旧流程，每天省下两小时核对成本",
        "下一阶段打通多店铺月度经营复盘与高风险退单预警可复用抓手",
    ] {
        assert!(req_md.contains(expected), "{req_md}");
    }

    assert!(!req_md.contains(forgotten_term), "{req_md}");
    assert!(!req_md.contains(&secret), "{req_md}");
    assert!(!got.to_string().contains(forgotten_term), "{got}");
    assert!(!got.to_string().contains(&secret), "{got}");

    let dir = PathBuf::from(got["wikiDir"].as_str().ok_or(Error::Invalid)?);
    let disk_req = fs::read_to_string(dir.join("requirements.md"))?;
    assert_eq!(disk_req, req_md);
    assert!(!disk_req.contains(forgotten_term));
    assert!(!disk_req.contains(&secret));

    let max_req = wiki_compiler::MAX_REQUIREMENTS_BYTES;
    let filler = "补充多店协同扩展说明。\n".repeat(400);
    let oversized_req = format!("{raw_requirements}\n{filler}");
    assert!(oversized_req.len() > max_req);
    let oversized_json = json!({
        "requirements_md": oversized_req,
        "overview_md": "# 概览与目标\n## 1. 客户接待前台\n负责接待客户。",
        "boundaries_md": "# 红线与边界\n- 暂无记录",
        "progress_md": "# 当前进度与待办\n- 推进中。",
        "log_summary": "测试超长四维记忆安全截断",
        "lint_alert": null
    })
    .to_string();
    let verified = wiki_compiler::verify_and_finalize(
        &mut db,
        &scope,
        wiki_compiler::CompileMode::Compile,
        &ev,
        &oversized_json,
        ev.seq,
    )?;
    assert!(verified.requirements_md.len() <= max_req);
    assert!(verified.requirements_md.starts_with("# 需求规格\n"));
    assert!(!verified.requirements_md.contains(forgotten_term));
    assert!(!verified.requirements_md.contains(&secret));
    Ok(())
}
