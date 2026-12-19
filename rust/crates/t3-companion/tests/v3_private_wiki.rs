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
    assert_eq!(a["docs"].as_array().map(Vec::len), Some(5), "{a}");
    assert_eq!(a, f.wiki());
    for (d, n) in a["docs"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .zip([2048, 6144, 6144, 6144, 16384])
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
    assert_eq!(before["docs"][2], a["docs"][2]);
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
    let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz1234567890123456789";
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
    for needle in ["蓝色河流", secret] {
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
    assert_eq!(old.1.len(), 64);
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
        ["index", "overview", "boundaries", "progress", "log"]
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
            if (1..=3).contains(&i) {
                assert!(body.contains(own), "{body}");
            }
        }
    }
    assert!(before[3].contains("wt1草案"));
    first["term"] = json!("wt1草案");
    assert_eq!(f.s.dispatch("companion:ledger:forget", &first)["ok"], true);
    assert!(read(&a)?.iter().all(|v| !v.contains("wt1草案")));
    assert_eq!(read(&b)?, other);
    Ok(())
}
