use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use t3_companion::{
    Config, Error, Result, ScopeKey, SessionVault, Store, Word, brief,
    config::Settings,
    github_scout::{
        GhCliScoutFetcher, ScoutFetcher, ScoutRepo, build_safe_github_query, gh_command_env_from,
        scout_github,
    },
    runner::{self, CompanionRunner, Output},
    server::{self, Service},
    wiki, wiki_compiler, workspace,
};

#[derive(Default)]
struct MockRunner {
    analyze_prompts: Mutex<Vec<String>>,
    compile_prompts: Mutex<Vec<String>>,
    compile_response: Mutex<Option<Value>>,
    analyze_response: Mutex<Option<Value>>,
}

impl MockRunner {
    fn set_compile_response(&self, v: Value) -> Result<()> {
        *self
            .compile_response
            .lock()
            .map_err(|_| Error::Unavailable)? = Some(v);
        Ok(())
    }

    fn compile_count(&self) -> Result<usize> {
        Ok(self
            .compile_prompts
            .lock()
            .map_err(|_| Error::Unavailable)?
            .len())
    }

    fn last_analyze_prompt(&self) -> Result<String> {
        self.analyze_prompts
            .lock()
            .map_err(|_| Error::Unavailable)?
            .last()
            .cloned()
            .ok_or(Error::Invalid)
    }
}

impl CompanionRunner for MockRunner {
    fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
        self.analyze_prompts
            .lock()
            .map_err(|_| Error::Unavailable)?
            .push(prompt.to_owned());
        let body = self
            .analyze_response
            .lock()
            .map_err(|_| Error::Unavailable)?
            .clone()
            .unwrap_or_else(|| {
                json!({
                    "type": "Final",
                    "schema_version": 3,
                    "verdict": "complete",
                    "text": "结论：已对比当前项目做法与外部方案，建议分步推进并严守现有业务红线。",
                    "suggested_reply": "请先按大白话方案梳理两个低成本改进点，确认不触碰核心账本红线后再动手。",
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
        _: &Settings,
        prompt: &str,
        _: &Value,
        _: &AtomicBool,
    ) -> Result<Output> {
        self.compile_prompts
            .lock()
            .map_err(|_| Error::Unavailable)?
            .push(prompt.to_owned());
        let body = self
            .compile_response
            .lock()
            .map_err(|_| Error::Unavailable)?
            .clone()
            .unwrap_or_else(|| {
                json!({
                    "requirements_md": "### 核心目标\n让老板三秒看清全项目开发进度与业务禁区。\n### 需求清单\n- [已实现] 全仓模块完成度总览\n- [进行中] 大白话边界逐条确认\n- [待拍板] 外部高星方案吸收范围\n### 明确边界与禁区\n- 不改动历史账目\n### 待拍板与隐含缺口\n- 待老板确认下周上线窗口",
                    "overview_md": "# 概览与目标\n## 1. 客户接待前台\n负责把客户的自然提问整理清楚交给后台。\n## 2. 订单账本管家\n负责核对每笔流水并守住财务红线。",
                    "boundaries_md": "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n- 清理后台订单数据时 → 严禁清空订单流水表，必须保留历史账单\n- 每日日结出报表前 → 账务核对 · 禁止跳过每日对账校验\n### [小人锁定] 跨会话硬红线与约定\n- 严禁清空订单流水表\n### [T3 Memory 只读] 项目已核实边界\n- 账务核对 · 禁止跳过每日对账校验",
                    "progress_md": "# 当前进度与待办\n- 已完成项目骨架扫描与红线翻译，下一步等待老板确认边界。",
                    "log_summary": "完成全仓概览与大白话边界同步",
                    "lint_alert": null
                })
            });
        Ok(Output {
            text: body.to_string(),
            usage: runner::Usage::default(),
        })
    }
}

struct MockScout {
    queries: Mutex<Vec<String>>,
    outcome: Mutex<std::result::Result<Vec<ScoutRepo>, ()>>,
}

impl MockScout {
    fn ok(repos: Vec<ScoutRepo>) -> Self {
        Self {
            queries: Mutex::new(Vec::new()),
            outcome: Mutex::new(Ok(repos)),
        }
    }

    fn err() -> Self {
        Self {
            queries: Mutex::new(Vec::new()),
            outcome: Mutex::new(Err(())),
        }
    }

    fn recorded_queries(&self) -> Result<Vec<String>> {
        Ok(self.queries.lock().map_err(|_| Error::Unavailable)?.clone())
    }
}

impl ScoutFetcher for MockScout {
    fn search_repos(&self, query: &str, cancel: &AtomicBool) -> Result<Vec<ScoutRepo>> {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        self.queries
            .lock()
            .map_err(|_| Error::Unavailable)?
            .push(query.to_owned());
        match &*self.outcome.lock().map_err(|_| Error::Unavailable)? {
            Ok(repos) => Ok(repos.clone()),
            Err(()) => Err(Error::Unavailable),
        }
    }
}

struct Fixture {
    root: PathBuf,
    project: PathBuf,
    state_path: PathBuf,
    db: Connection,
    s: Arc<Service>,
    p: Value,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn next_temp_root(tag: &str) -> Result<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().canonicalize()?.join(format!(
        "v6-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root)?;
    Ok(root)
}

impl Fixture {
    fn new_with_runner_and_scout(
        tag: &str,
        runner: Arc<dyn CompanionRunner>,
        scout: Option<Arc<dyn ScoutFetcher>>,
    ) -> Result<Self> {
        let root = next_temp_root(tag)?;
        let project = root.join("project");
        fs::create_dir_all(&project)?;
        let state_path = root.join("statev2.sqlite");
        let db = Connection::open(&state_path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; PRAGMA cache_size=-64000;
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
             CREATE INDEX stream_sequence ON orchestration_events(aggregate_kind,stream_id,sequence);",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES('p',?)",
            [project.to_string_lossy()],
        )?;
        db.execute_batch("COMMIT")?;

        let service = match scout {
            Some(sc) => Service::with_scout(&root, runner, sc)?,
            None => Service::new(&root, runner)?,
        };
        let s = Arc::new(service);
        s.set_userdata_dir(&root);
        let id = t3_core::ProjectBinding::bind(&project)?.resolve_identity()?;
        let p = json!({
            "threadId": "done",
            "projectId": "p",
            "environmentId": "local",
            "worktreeId": id.worktree().worktree_id,
            "projectRoot": project,
            "statePath": state_path,
        });
        Ok(Self {
            root,
            project,
            state_path,
            db,
            s,
            p,
        })
    }

    fn new_with_runner(tag: &str, runner: Arc<dyn CompanionRunner>) -> Result<Self> {
        Self::new_with_runner_and_scout(tag, runner, None)
    }

    fn add_dialogue(&self, id: &str) -> Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES(?,'p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now'),NULL,NULL)",
            [id],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_events VALUES('thread',?,2)",
            [id],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?,'m1','user',json_object('text','请帮我梳理整个项目的业务模块进度与安全红线。'),1000,0)",
            [id],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?,'m2','assistant',json_object('text','好的，已梳理模块进度并锁定核心订单流水红线。'),2000,0)",
            [id],
        )?;
        self.db.execute_batch("COMMIT")?;
        Ok(())
    }

    fn add_locked_rule(&self, text: &str) -> Result<()> {
        let mut p = self.p.clone();
        p["op"] = json!("add");
        p["item"] = json!({"kind": "redline", "text": text});
        p["baseRevision"] = json!(0);
        let res = self.s.dispatch("companion:strategy:apply", &p);
        assert_eq!(res["ok"], true, "{res}");
        Ok(())
    }

    fn seed_hub_boundary(&self, title: &str, content: &str) -> Result<()> {
        let vault = t3_memory::MemoryVault::open_offline(self.root.join("memory"))?;
        let req = serde_json::from_value(json!({
            "projectRoot": self.project,
            "module": "constraints",
            "kind": "constraint",
            "title": title,
            "content": content,
            "agent": "user",
            "evidenceState": "verified"
        }))?;
        assert!(vault.save(&req)?.item.is_some());
        Ok(())
    }

    fn wiki_get(&self) -> Value {
        self.s.dispatch("companion:wiki:get", &self.p)
    }
}

fn write_rel(base: &Path, rel: &str, content: &[u8]) -> Result<()> {
    let full = base.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(full, content)?;
    Ok(())
}

fn populate_scan_fixture(project: &Path) -> Result<()> {
    write_rel(project, "src/main.rs", b"fn main() {}\n")?;
    write_rel(project, "src/lib.rs", b"pub fn run() {}\n")?;
    write_rel(project, "docs/guide.md", b"# Guide\n## Usage\nDetails\n")?;
    write_rel(
        project,
        "README.md",
        "# 标题\n正文介绍\n## 功能\n模块说明\n".as_bytes(),
    )?;
    write_rel(project, "img.png", &[0x89, 0x50, 0x4E, 0x47])?;
    write_rel(project, ".git/HEAD", b"ref: refs/heads/main\n")?;
    write_rel(project, ".env", b"APP_PORT=3000\n")?;
    write_rel(project, ".hidden/x.txt", b"hidden note\n")?;
    write_rel(project, "a/b/c/d/deep.txt", b"too deep\n")?;
    Ok(())
}

#[test]
fn t1_fullscan_is_bounded_and_renders_project_scan() -> Result<()> {
    assert_eq!(wiki_compiler::PROMPT_VERSION, "plain-boss-v4-boss-memory");
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("scan", runner)?;
    populate_scan_fixture(&f.project)?;
    f.add_dialogue("done")?;

    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    let ws = workspace::Workspace::local(&scope, &f.project, &f.root, &f.state_path)
        .ok_or(Error::Invalid)?;
    let snap = ws.project_scan_snapshot(1, 2);

    // Only README.md, src/main.rs, src/lib.rs, docs/guide.md are compliant within depth<=3.
    assert_eq!(snap.scanned_files_count, 4, "{snap:?}");
    assert_eq!(snap.overall_completion_pct(), 50);
    assert!(
        snap.dirs
            .iter()
            .all(|d| !d.contains(".git") && !d.contains(".env") && !d.contains(".hidden")),
        "hidden/denied leaked into dirs: {:?}",
        snap.dirs
    );
    assert!(
        snap.dirs.iter().all(|d| !d.starts_with("a/b/c/d")),
        "over-depth path leaked into dirs: {:?}",
        snap.dirs
    );
    assert!(
        snap.doc_headings.iter().any(|h| h == "# 标题")
            && snap.doc_headings.iter().any(|h| h == "## 功能"),
        "missing README headings: {:?}",
        snap.doc_headings
    );
    let src_mod = snap
        .modules
        .iter()
        .find(|m| m.path == "src")
        .ok_or(Error::Invalid)?;
    assert_eq!(src_mod.file_count, 2);
    assert!(src_mod.extensions.iter().any(|e| e == "rs"));
    assert!(serde_json::to_vec(&snap)?.len() <= 32768);

    // Also verify wiki:get & wiki:compile expose projectScan cleanly.
    let base_view = f.wiki_get();
    assert_eq!(base_view["ok"], true, "{base_view}");
    assert_eq!(base_view["projectScan"]["scannedFilesCount"], 4);
    assert!(
        base_view["projectScan"]["modules"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "{base_view}"
    );

    let compiled_view = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(compiled_view["ok"], true, "{compiled_view}");
    assert_eq!(
        compiled_view["projectScan"]["modules"][0]["name"], "客户接待前台",
        "{compiled_view}"
    );
    Ok(())
}

#[test]
fn t2_source_hash_and_worker_react_to_directory_skeleton_changes() -> Result<()> {
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("hash", runner.clone())?;
    populate_scan_fixture(&f.project)?;
    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;

    let mut mem_db = Store::in_memory(Config::default())?;
    let h1 = wiki_compiler::source_hash(
        &mut mem_db,
        &scope,
        Some(&f.project),
        &f.root,
        Some(&f.state_path),
        Some(0),
    )?;
    let h2 = wiki_compiler::source_hash(
        &mut mem_db,
        &scope,
        Some(&f.project),
        &f.root,
        Some(&f.state_path),
        Some(0),
    )?;
    assert_eq!(h1, h2);

    write_rel(&f.project, "billing/invoice.rs", b"pub struct Invoice;\n")?;
    let h3 = wiki_compiler::source_hash(
        &mut mem_db,
        &scope,
        Some(&f.project),
        &f.root,
        Some(&f.state_path),
        Some(0),
    )?;
    assert_ne!(h1, h3, "directory skeleton change must alter source_hash");

    // End-to-end worker cursor gating on directory skeleton change.
    f.add_dialogue("done")?;
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(runner.compile_count()?, 1);
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(runner.compile_count()?, 1);

    write_rel(&f.project, "shipping/dispatch.rs", b"pub struct Parcel;\n")?;
    server::wiki_worker::run_once(&f.s, &AtomicBool::new(false))?;
    assert_eq!(runner.compile_count()?, 2);
    Ok(())
}

#[test]
fn t3_boundary_rpc_lifecycle_and_parameter_validation() -> Result<()> {
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("bset", runner)?;
    f.add_dialogue("done")?;
    f.add_locked_rule("严禁清空订单流水表")?;

    let initial = f.wiki_get();
    assert_eq!(initial["ok"], true, "{initial}");
    let list = initial["boundaries"].as_array().ok_or(Error::Invalid)?;
    assert!(!list.is_empty(), "{initial}");
    let locked_id = list[0]["boundaryId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    assert_eq!(list[0]["sourceKind"], "locked");
    assert_eq!(list[0]["level"], "red");
    assert_eq!(list[0]["status"], "pending");

    // confirm -> confirmed
    let mut confirm_req = f.p.clone();
    confirm_req["op"] = json!("confirm");
    confirm_req["boundaryId"] = json!(locked_id);
    let confirmed = f.s.dispatch("companion:wiki:boundarySet", &confirm_req);
    assert_eq!(confirmed["ok"], true, "{confirmed}");
    assert_eq!(confirmed["boundary"]["status"], "confirmed");

    // obsolete -> obsolete, second toggle -> pending
    let mut obs_req = f.p.clone();
    obs_req["op"] = json!("obsolete");
    obs_req["boundaryId"] = json!(locked_id);
    let obsoleted = f.s.dispatch("companion:wiki:boundarySet", &obs_req);
    assert_eq!(obsoleted["ok"], true, "{obsoleted}");
    assert_eq!(obsoleted["boundary"]["status"], "obsolete");

    let restored = f.s.dispatch("companion:wiki:boundarySet", &obs_req);
    assert_eq!(restored["ok"], true, "{restored}");
    assert_eq!(restored["boundary"]["status"], "pending");

    // customAdd -> sourceKind custom, status confirmed (and idempotent on duplicate)
    let mut add_req = f.p.clone();
    add_req["op"] = json!("customAdd");
    add_req["plainText"] = json!("修改商品售价前必须先请老板签字确认");
    add_req["triggerText"] = json!("改动商品价格");
    add_req["level"] = json!("amber");
    let added = f.s.dispatch("companion:wiki:boundarySet", &add_req);
    assert_eq!(added["ok"], true, "{added}");
    assert_eq!(added["boundary"]["sourceKind"], "custom");
    assert_eq!(added["boundary"]["status"], "confirmed");
    assert_eq!(added["boundary"]["level"], "amber");
    let added_again = f.s.dispatch("companion:wiki:boundarySet", &add_req);
    assert_eq!(added_again["ok"], true, "{added_again}");
    assert_eq!(
        added_again["boundary"]["boundaryId"],
        added["boundary"]["boundaryId"]
    );

    // Parameter validations: empty plain, 241-char plain, level="green", unknown id, missing boundaryId
    let long_plain = "甲".repeat(241);
    for invalid_patch in [
        json!({"op": "customAdd", "plainText": "   "}),
        json!({"op": "customAdd", "plainText": long_plain}),
        json!({"op": "customAdd", "plainText": "合法边界内容", "level": "green"}),
        json!({"op": "confirm", "boundaryId": "nonexistent_boundary_0000"}),
        json!({"op": "confirm"}),
        json!({"op": "unknownOp"}),
    ] {
        let mut req = f.p.clone();
        if let Some(obj) = invalid_patch.as_object() {
            for (k, v) in obj {
                req[k] = v.clone();
            }
        }
        let bad = f.s.dispatch("companion:wiki:boundarySet", &req);
        assert_eq!(
            bad["ok"], false,
            "expected failure for {invalid_patch}: {bad}"
        );
    }
    Ok(())
}

#[test]
fn t4_recompile_preserves_confirmed_obsolete_and_custom_boundaries() -> Result<()> {
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("preserve", runner.clone())?;
    f.add_dialogue("done")?;
    f.add_locked_rule("严禁清空订单流水表")?;
    f.seed_hub_boundary("账务核对", "禁止跳过每日对账校验")?;

    let first_compile = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(first_compile["ok"], true, "{first_compile}");
    let items = first_compile["boundaries"]
        .as_array()
        .ok_or(Error::Invalid)?;
    let locked_id = items
        .iter()
        .find(|b| b["sourceKind"] == "locked")
        .and_then(|b| b["boundaryId"].as_str())
        .ok_or(Error::Invalid)?
        .to_owned();
    let hub_id = items
        .iter()
        .find(|b| b["sourceKind"] == "hub")
        .and_then(|b| b["boundaryId"].as_str())
        .ok_or(Error::Invalid)?
        .to_owned();

    let mut confirm_req = f.p.clone();
    confirm_req["op"] = json!("confirm");
    confirm_req["boundaryId"] = json!(locked_id);
    assert_eq!(
        f.s.dispatch("companion:wiki:boundarySet", &confirm_req)["ok"],
        true
    );

    let mut obs_req = f.p.clone();
    obs_req["op"] = json!("obsolete");
    obs_req["boundaryId"] = json!(hub_id);
    assert_eq!(
        f.s.dispatch("companion:wiki:boundarySet", &obs_req)["ok"],
        true
    );

    let mut custom_req = f.p.clone();
    custom_req["op"] = json!("customAdd");
    custom_req["plainText"] = json!("大促优惠券规则调整必须提前一天给老板过目");
    let custom_res = f.s.dispatch("companion:wiki:boundarySet", &custom_req);
    assert_eq!(custom_res["ok"], true, "{custom_res}");
    let custom_id = custom_res["boundary"]["boundaryId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    // Update MockRunner with completely rewritten plain translations and recompile.
    runner.set_compile_response(json!({
        "requirements_md": "### 核心目标\n二轮编译更新表达。\n### 需求清单\n- [已实现] 订单保护\n### 明确边界与禁区\n- 严守账目\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n## 1. 订单中心\n负责保存每一笔客户订单。",
        "boundaries_md": "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n- 遇到历史订单归档 → 严禁清空订单流水表（第二版全新大白话译文）\n- 每天关账结算之前 → 账务核对 · 禁止跳过每日对账校验（第二版全新大白话译文）\n### [小人锁定] 跨会话硬红线与约定\n- 严禁清空订单流水表\n### [T3 Memory 只读] 项目已核实边界\n- 账务核对 · 禁止跳过每日对账校验",
        "progress_md": "# 当前进度与待办\n- 二轮重编译完成",
        "log_summary": "二轮重编译验证状态保护",
        "lint_alert": null
    }))?;
    let second_compile = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(second_compile["ok"], true, "{second_compile}");

    let after_get = f.wiki_get();
    let after_list = after_get["boundaries"].as_array().ok_or(Error::Invalid)?;
    let find_by_id = |target: &str| -> Result<&Value> {
        after_list
            .iter()
            .find(|b| b["boundaryId"].as_str() == Some(target))
            .ok_or(Error::Invalid)
    };
    assert_eq!(find_by_id(&locked_id)?["status"], "confirmed");
    assert_eq!(find_by_id(&hub_id)?["status"], "obsolete");
    let custom_after = find_by_id(&custom_id)?;
    assert_eq!(custom_after["sourceKind"], "custom");
    assert_eq!(custom_after["status"], "confirmed");
    Ok(())
}

#[test]
fn t5_remote_scope_rejects_boundary_set() -> Result<()> {
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("remote", runner)?;

    let mut remote_confirm = f.p.clone();
    remote_confirm["environmentId"] = json!("remote");
    remote_confirm["op"] = json!("confirm");
    remote_confirm["boundaryId"] = json!("abcd1234abcd1234");
    let r1 = f.s.dispatch("companion:wiki:boundarySet", &remote_confirm);
    assert_eq!(r1["ok"], false, "{r1}");
    assert_eq!(r1["code"], "REMOTE_READONLY", "{r1}");

    let mut remote_add = f.p.clone();
    remote_add["environmentId"] = json!("remote");
    remote_add["op"] = json!("customAdd");
    remote_add["plainText"] = json!("远端尝试写入边界");
    let r2 = f.s.dispatch("companion:wiki:boundarySet", &remote_add);
    assert_eq!(r2["ok"], false, "{r2}");
    assert_eq!(r2["code"], "REMOTE_READONLY", "{r2}");

    let remote_get = f.s.dispatch("companion:wiki:get", &remote_add);
    assert_eq!(remote_get["ok"], true, "{remote_get}");
    assert!(remote_get["projectScan"].is_null());
    assert_eq!(remote_get["boundaries"], json!([]));
    Ok(())
}

#[test]
fn t6_multi_worktree_isolates_boundaries() -> Result<()> {
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("wt", runner)?;

    let wt1_root = f.root.join("wt_one");
    let wt2_root = f.root.join("wt_two");
    fs::create_dir_all(&wt1_root)?;
    fs::create_dir_all(&wt2_root)?;

    let mut p_w1 = f.p.clone();
    p_w1["worktreeId"] = json!("wt-one-id");
    p_w1["threadId"] = json!("t-w1");
    p_w1["projectRoot"] = json!(wt1_root);

    let mut p_w2 = f.p.clone();
    p_w2["worktreeId"] = json!("wt-two-id");
    p_w2["threadId"] = json!("t-w2");
    p_w2["projectRoot"] = json!(wt2_root);

    let mut add_w1 = p_w1.clone();
    add_w1["op"] = json!("customAdd");
    add_w1["plainText"] = json!("仅一号工作树生效的专属边界条款");
    let added = f.s.dispatch("companion:wiki:boundarySet", &add_w1);
    assert_eq!(added["ok"], true, "{added}");

    let get_w1 = f.s.dispatch("companion:wiki:get", &p_w1);
    let get_w2 = f.s.dispatch("companion:wiki:get", &p_w2);
    assert!(
        get_w1["boundaries"]
            .to_string()
            .contains("仅一号工作树生效的专属边界条款"),
        "{get_w1}"
    );
    assert!(
        !get_w2["boundaries"]
            .to_string()
            .contains("仅一号工作树生效的专属边界条款"),
        "{get_w2}"
    );
    Ok(())
}

#[test]
fn t7_ledger_forget_immediately_scrubs_boundaries_and_disk() -> Result<()> {
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("forget", runner)?;
    f.add_dialogue("done")?;

    let term = "遗忘词甲xyz";
    let mut add_req = f.p.clone();
    add_req["op"] = json!("customAdd");
    add_req["plainText"] = json!(format!("涉及{term}的专项业务规则不得外传"));
    let added = f.s.dispatch("companion:wiki:boundarySet", &add_req);
    assert_eq!(added["ok"], true, "{added}");

    let before = f.wiki_get();
    assert!(before["boundaries"].to_string().contains(term), "{before}");
    let wiki_dir = PathBuf::from(before["wikiDir"].as_str().ok_or(Error::Invalid)?);
    let md_path = wiki_dir.join("boundaries.md");
    assert!(fs::read_to_string(&md_path)?.contains(term));

    let mut forget_req = f.p.clone();
    forget_req["term"] = json!(term);
    let forgot = f.s.dispatch("companion:ledger:forget", &forget_req);
    assert_eq!(forgot["ok"], true, "{forgot}");

    assert!(
        !fs::read_to_string(&md_path)?.contains(term),
        "boundaries.md still contained forgotten term immediately after forget"
    );

    let after_1 = f.wiki_get();
    assert!(
        !after_1["boundaries"].to_string().contains(term),
        "{after_1}"
    );
    assert!(!fs::read_to_string(&md_path)?.contains(term));

    let after_2 = f.wiki_get();
    assert!(
        !after_2["boundaries"].to_string().contains(term),
        "{after_2}"
    );
    assert!(!fs::read_to_string(&md_path)?.contains(term));
    Ok(())
}

#[test]
fn t8_query_firewall_strips_sensitive_words_internal_names_and_paths() -> Result<()> {
    let cfg = Config {
        words: vec![
            Word {
                text: "内部店铺代号丙".into(),
                any_case: false,
                whole_word: false,
            },
            Word {
                text: " lotusvaultx".trim().into(),
                any_case: true,
                whole_word: false,
            },
        ],
        ..Config::default()
    };
    let mut vault = SessionVault::new(cfg)?;
    let local_abs_path = "/Users/founder/meridian_private_erp/core_ledger";
    let hints = vec![
        "rust".to_owned(),
        "meridian_private_erp".to_owned(),
        local_abs_path.to_owned(),
    ];
    let user_hint =
        format!("请参考 内部店铺代号丙 lotusvaultx desktop workflow {local_abs_path} 优化方案");
    let query = build_safe_github_query(&hints, &user_hint, &mut vault);

    assert!(
        query.split_whitespace().any(|w| w == "rust"),
        "query={query}"
    );
    assert!(
        query.split_whitespace().any(|w| w == "desktop"),
        "query={query}"
    );
    assert!(
        query.split_whitespace().any(|w| w == "workflow"),
        "query={query}"
    );
    assert!(query.split_whitespace().count() <= 6, "query={query}");
    assert!(query.len() <= 80, "query={query}");
    assert!(!query.contains('/'), "query={query}");
    for forbidden in [
        "内部店铺代号丙",
        "lotusvaultx",
        "meridian",
        "private",
        "erp",
        "founder",
        "users",
        "core",
        "ledger",
        "biz",
        "term",
    ] {
        assert!(
            !query
                .to_ascii_lowercase()
                .contains(&forbidden.to_ascii_lowercase()),
            "leaked '{forbidden}' into query: {query}"
        );
    }
    Ok(())
}

#[test]
fn t9_analyze_scout_gating_prompt_injection_and_degraded_fallback() -> Result<()> {
    let sample_repo = ScoutRepo {
        full_name: "open-craft/desktop-flow".into(),
        description: "Lightweight Rust desktop workflow orchestrator".into(),
        stargazers_count: 4200,
        updated_at: "2026-10-01T00:00:00Z".into(),
        url: "https://github.com/open-craft/desktop-flow".into(),
        language: "Rust".into(),
        license: "MIT".into(),
    };
    let scout = Arc::new(MockScout::ok(vec![sample_repo]));
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner_and_scout("scout-ok", runner.clone(), Some(scout.clone()))?;
    write_rel(&f.project, "src/lib.rs", b"pub fn flow() {}\n")?;
    f.add_dialogue("done")?;

    // (a) Manual analyze starting with "/scout"
    let mut req_a = f.p.clone();
    req_a["protocolVersion"] = json!(3);
    req_a["mode"] = json!("ask");
    req_a["requestId"] = json!("req-scout-a");
    req_a["stackHints"] = json!(["rust", "/Users/founder/internal_box"]);
    req_a["text"] = json!("/scout desktop workflow /Users/founder/internal_box");
    let res_a = f.s.dispatch("companion:analyze", &req_a);
    assert_eq!(res_a["ok"], true, "{res_a}");
    let queries_a = scout.recorded_queries()?;
    assert_eq!(queries_a.len(), 1);
    assert!(!queries_a[0].is_empty());
    assert!(!queries_a[0].contains('/'));
    assert!(!queries_a[0].to_ascii_lowercase().contains("founder"));
    assert!(!queries_a[0].to_ascii_lowercase().contains("internal"));
    assert_eq!(res_a["githubScout"]["degraded"], false);
    assert_eq!(res_a["githubScout"]["repoCount"], 1);
    assert_eq!(res_a["githubScout"]["query"], queries_a[0]);
    let prompt_a = runner.last_analyze_prompt()?;
    assert!(
        prompt_a.contains("open-craft/desktop-flow"),
        "prompt missing repo full_name: {prompt_a}"
    );

    // (b) Manual analyze with scoutGithub = true
    let mut req_b = f.p.clone();
    req_b["protocolVersion"] = json!(3);
    req_b["mode"] = json!("ask");
    req_b["requestId"] = json!("req-scout-b");
    req_b["scoutGithub"] = json!(true);
    req_b["text"] = json!("对比 sqlite sync 开源做法");
    let res_b = f.s.dispatch("companion:analyze", &req_b);
    assert_eq!(res_b["ok"], true, "{res_b}");
    assert_eq!(scout.recorded_queries()?.len(), 2);
    assert_eq!(res_b["githubScout"]["degraded"], false);
    assert_eq!(res_b["githubScout"]["repoCount"], 1);

    // (c) automatic = true with "/scout" must NOT invoke scout
    let start_sup = f.s.dispatch("companion:supervise:start", &f.p);
    assert_eq!(start_sup["ok"], true, "{start_sup}");
    let mut req_c = f.p.clone();
    req_c["protocolVersion"] = json!(3);
    req_c["mode"] = json!("verdict");
    req_c["automatic"] = json!(true);
    req_c["requestId"] = json!("req-scout-c");
    req_c["text"] = json!("/scout desktop workflow");
    let res_c = f.s.dispatch("companion:analyze", &req_c);
    assert_eq!(res_c["ok"], true, "{res_c}");
    assert_eq!(scout.recorded_queries()?.len(), 2);
    assert!(res_c["githubScout"].is_null(), "{res_c}");

    // (d) remote scope with scoutGithub = true must NOT invoke scout
    let mut req_d = f.p.clone();
    req_d["environmentId"] = json!("remote");
    req_d["protocolVersion"] = json!(3);
    req_d["mode"] = json!("ask");
    req_d["requestId"] = json!("req-scout-d");
    req_d["scoutGithub"] = json!(true);
    req_d["text"] = json!("/scout rust cli");
    let res_d = f.s.dispatch("companion:analyze", &req_d);
    assert_eq!(res_d["ok"], true, "{res_d}");
    assert_eq!(scout.recorded_queries()?.len(), 2);
    assert!(res_d["githubScout"].is_null(), "{res_d}");

    // (e) Failing MockScout degrades gracefully without breaking analyze
    let failing_scout = Arc::new(MockScout::err());
    let runner_e = Arc::new(MockRunner::default());
    let f_err =
        Fixture::new_with_runner_and_scout("scout-err", runner_e.clone(), Some(failing_scout))?;
    f_err.add_dialogue("done")?;
    let mut req_e = f_err.p.clone();
    req_e["protocolVersion"] = json!(3);
    req_e["mode"] = json!("ask");
    req_e["requestId"] = json!("req-scout-e");
    req_e["text"] = json!("/scout rust desktop");
    let res_e = f_err.s.dispatch("companion:analyze", &req_e);
    assert_eq!(res_e["ok"], true, "{res_e}");
    assert_eq!(res_e["githubScout"]["degraded"], true);
    assert_eq!(res_e["githubScout"]["repoCount"], 0);
    assert!(
        runner_e
            .last_analyze_prompt()?
            .contains("GitHub 方案检索暂时不可用")
    );
    Ok(())
}

#[test]
fn t10_scout_intent_frontend_payload() -> Result<()> {
    let sample_repo = ScoutRepo {
        full_name: "open-craft/desktop-flow".into(),
        description: "Lightweight Rust desktop workflow orchestrator".into(),
        stargazers_count: 4200,
        updated_at: "2026-10-01T00:00:00Z".into(),
        url: "https://github.com/open-craft/desktop-flow".into(),
        language: "Rust".into(),
        license: "MIT".into(),
    };
    let scout = Arc::new(MockScout::ok(vec![sample_repo]));
    let runner = Arc::new(MockRunner::default());
    let f =
        Fixture::new_with_runner_and_scout("scout-intent", runner.clone(), Some(scout.clone()))?;
    write_rel(&f.project, "src/lib.rs", b"pub fn flow() {}\n")?;
    write_rel(
        &f.project,
        "README.md",
        b"# Desktop Workflow\nBuilt with Rust and SQLite.\n",
    )?;
    f.add_dialogue("done")?;

    // (1) Frontend exact payload: mode="ask", intent="scout", scoutGithub=true, text="/scout ..."
    let mut req_frontend = f.p.clone();
    req_frontend["protocolVersion"] = json!(3);
    req_frontend["mode"] = json!("ask");
    req_frontend["intent"] = json!("scout");
    req_frontend["scoutGithub"] = json!(true);
    req_frontend["requestId"] = json!("req-t10-frontend");
    req_frontend["text"] = json!("/scout 帮我找更先进的开源方案");
    let res_frontend = f.s.dispatch("companion:analyze", &req_frontend);
    assert_eq!(res_frontend["ok"], true, "{res_frontend}");
    assert_eq!(scout.recorded_queries()?.len(), 1);
    assert!(res_frontend["githubScout"].is_object(), "{res_frontend}");
    assert_eq!(res_frontend["githubScout"]["degraded"], false);
    assert_eq!(res_frontend["githubScout"]["repoCount"], 1);
    assert!(
        runner
            .last_analyze_prompt()?
            .contains("open-craft/desktop-flow")
    );

    // (2) intent="scout" alone without scoutGithub or "/scout" prefix still triggers scout once
    let mut req_intent_only = f.p.clone();
    req_intent_only["protocolVersion"] = json!(3);
    req_intent_only["mode"] = json!("ask");
    req_intent_only["intent"] = json!("scout");
    req_intent_only["requestId"] = json!("req-t10-intent-only");
    req_intent_only["text"] = json!("对比开源桌面方案");
    let res_intent_only = f.s.dispatch("companion:analyze", &req_intent_only);
    assert_eq!(res_intent_only["ok"], true, "{res_intent_only}");
    assert_eq!(scout.recorded_queries()?.len(), 2);
    assert!(
        res_intent_only["githubScout"].is_object(),
        "{res_intent_only}"
    );
    assert_eq!(res_intent_only["githubScout"]["degraded"], false);
    assert_eq!(res_intent_only["githubScout"]["repoCount"], 1);

    // (3) automatic=true + intent="scout" + scoutGithub=true strictly rejects with INVALID_PARAMS and 0 scout calls
    let start_sup = f.s.dispatch("companion:supervise:start", &f.p);
    assert_eq!(start_sup["ok"], true, "{start_sup}");
    let mut req_auto = f.p.clone();
    req_auto["protocolVersion"] = json!(3);
    req_auto["mode"] = json!("verdict");
    req_auto["automatic"] = json!(true);
    req_auto["intent"] = json!("scout");
    req_auto["scoutGithub"] = json!(true);
    req_auto["requestId"] = json!("req-t10-auto");
    req_auto["text"] = json!("/scout 帮我找更先进的开源方案");
    let res_auto = f.s.dispatch("companion:analyze", &req_auto);
    assert_eq!(res_auto["ok"], false, "{res_auto}");
    assert_eq!(res_auto["code"], "INVALID_PARAMS", "{res_auto}");
    assert_eq!(scout.recorded_queries()?.len(), 2);

    // (4) remote scope + intent="scout" + scoutGithub=true succeeds with 0 scout calls and githubScout=null
    let mut req_remote = f.p.clone();
    req_remote["environmentId"] = json!("remote");
    req_remote["protocolVersion"] = json!(3);
    req_remote["mode"] = json!("ask");
    req_remote["intent"] = json!("scout");
    req_remote["scoutGithub"] = json!(true);
    req_remote["requestId"] = json!("req-t10-remote");
    req_remote["text"] = json!("/scout 帮我找更先进的开源方案");
    let res_remote = f.s.dispatch("companion:analyze", &req_remote);
    assert_eq!(res_remote["ok"], true, "{res_remote}");
    assert_eq!(scout.recorded_queries()?.len(), 2);
    assert!(res_remote["githubScout"].is_null(), "{res_remote}");

    Ok(())
}

#[test]
fn t11_scout_query_firewall_strict_whitelist_and_zh_mapping() -> Result<()> {
    let mut vault = SessionVault::new(Config::default())?;

    // Internal identifier must never escape via user_hint.
    let q1 = build_safe_github_query(&[], "/scout 优化 acme_pay_core", &mut vault);
    assert!(
        !q1.to_ascii_lowercase().contains("acme")
            && !q1.to_ascii_lowercase().contains("pay")
            && !q1.to_ascii_lowercase().contains("core"),
        "internal identifier leaked into outbound query: {q1}"
    );
    assert!(q1.is_empty(), "expected empty query, got: {q1}");

    // CamelCase & snake_case internal names blocked; Chinese generic intent maps to public tech terms.
    let q2 = build_safe_github_query(
        &[],
        "/scout 优化 acmePayCore secretModule acme_pay_core 缓存 队列",
        &mut vault,
    );
    for leaked in ["acme", "pay", "core", "secret", "module"] {
        assert!(
            !q2.to_ascii_lowercase().contains(leaked),
            "leaked '{leaked}' in query: {q2}"
        );
    }
    assert!(q2.split_whitespace().any(|w| w == "cache"), "q2={q2}");
    assert!(q2.split_whitespace().any(|w| w == "queue"), "q2={q2}");

    // Compound snake_case in stack_hints must not leak; whitelisted terms + zh mappings pass.
    let q3 = build_safe_github_query(
        &["acme_rust_core".to_owned(), "tauri".to_owned()],
        "/scout 客服 工作流",
        &mut vault,
    );
    assert!(!q3.to_ascii_lowercase().contains("acme"), "q3={q3}");
    assert!(!q3.split_whitespace().any(|w| w == "rust"), "q3={q3}");
    assert!(q3.split_whitespace().any(|w| w == "tauri"), "q3={q3}");
    assert!(q3.split_whitespace().any(|w| w == "chatbot"), "q3={q3}");
    assert!(q3.split_whitespace().any(|w| w == "workflow"), "q3={q3}");
    Ok(())
}

#[test]
fn t12_analyze_scout_respects_blocked_replay_cas_and_forgotten_gates() -> Result<()> {
    let sample_repo = ScoutRepo {
        full_name: "open-craft/cache-kit".into(),
        description: "Fast Rust cache library".into(),
        stargazers_count: 3100,
        updated_at: "2026-10-01T00:00:00Z".into(),
        url: "https://github.com/open-craft/cache-kit".into(),
        language: "Rust".into(),
        license: "MIT".into(),
    };

    // (a) blocked_count > 0 must short-circuit with REDACTION_BLOCKED and 0 scout calls.
    let scout_blocked = Arc::new(MockScout::ok(vec![sample_repo.clone()]));
    let runner_blocked = Arc::new(MockRunner::default());
    let f_blocked = Fixture::new_with_runner_and_scout(
        "scout-blocked",
        runner_blocked,
        Some(scout_blocked.clone()),
    )?;
    let cfg_res = f_blocked.s.dispatch(
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [{"Prefix": {"prefix": "FORBID_TOKEN_", "action": "Block"}}]
                }
            }
        }),
    );
    assert_eq!(cfg_res["ok"], true, "{cfg_res}");
    f_blocked.db.execute_batch("BEGIN IMMEDIATE")?;
    f_blocked.db.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES('done','p','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now'),NULL,NULL)",
        [],
    )?;
    f_blocked.db.execute(
        "INSERT INTO orchestration_events VALUES('thread','done',1)",
        [],
    )?;
    f_blocked.db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('done','m1','user',json_object('text','包含拦截串 FORBID_TOKEN_998811 的消息'),1000,0)",
        [],
    )?;
    f_blocked.db.execute_batch("COMMIT")?;

    let mut req_blocked = f_blocked.p.clone();
    req_blocked["protocolVersion"] = json!(3);
    req_blocked["mode"] = json!("ask");
    req_blocked["requestId"] = json!("req-scout-blocked");
    req_blocked["text"] = json!("/scout rust cache");
    let res_blocked = f_blocked.s.dispatch("companion:analyze", &req_blocked);
    assert_eq!(res_blocked["ok"], false, "{res_blocked}");
    assert_eq!(res_blocked["code"], "REDACTION_BLOCKED", "{res_blocked}");
    assert_eq!(
        scout_blocked.recorded_queries()?.len(),
        0,
        "REDACTION_BLOCKED must make 0 outbound scout calls"
    );

    // (b) Idempotent replay, (c) CAS conflict, (d) forgotten_rules scrubbing.
    let scout = Arc::new(MockScout::ok(vec![sample_repo]));
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner_and_scout("scout-gates", runner, Some(scout.clone()))?;
    f.add_dialogue("done")?;

    let mut req_first = f.p.clone();
    req_first["protocolVersion"] = json!(3);
    req_first["mode"] = json!("ask");
    req_first["requestId"] = json!("req-scout-idem");
    req_first["text"] = json!("/scout rust desktop");
    let res_first = f.s.dispatch("companion:analyze", &req_first);
    assert_eq!(res_first["ok"], true, "{res_first}");
    assert_eq!(scout.recorded_queries()?.len(), 1);

    // Replay same requestId -> 0 new outbound scout calls.
    let res_replay = f.s.dispatch("companion:analyze", &req_first);
    assert_eq!(res_replay["ok"], true, "{res_replay}");
    assert_eq!(res_replay["replayed"], true, "{res_replay}");
    assert_eq!(
        scout.recorded_queries()?.len(),
        1,
        "idempotent replay must make 0 outbound scout calls"
    );

    // Stale baseRevision -> CAS conflict and 0 new outbound scout calls.
    let mut req_cas = f.p.clone();
    req_cas["protocolVersion"] = json!(3);
    req_cas["mode"] = json!("ask");
    req_cas["requestId"] = json!("req-scout-cas");
    req_cas["baseRevision"] = json!(999);
    req_cas["text"] = json!("/scout rust desktop");
    let res_cas = f.s.dispatch("companion:analyze", &req_cas);
    assert_eq!(res_cas["ok"], false, "{res_cas}");
    assert_eq!(res_cas["code"], "REVISION_CONFLICT", "{res_cas}");
    assert_eq!(
        scout.recorded_queries()?.len(),
        1,
        "CAS conflict must make 0 outbound scout calls"
    );

    // Forget "desktop" -> forgotten term must never reach outbound scout query.
    let mut forget_req = f.p.clone();
    forget_req["term"] = json!("desktop");
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_req)["ok"],
        true
    );

    let mut req_forgot_only = f.p.clone();
    req_forgot_only["protocolVersion"] = json!(3);
    req_forgot_only["mode"] = json!("ask");
    req_forgot_only["requestId"] = json!("req-scout-forgot-only");
    req_forgot_only["text"] = json!("/scout desktop");
    let res_forgot_only = f.s.dispatch("companion:analyze", &req_forgot_only);
    assert_eq!(res_forgot_only["ok"], true, "{res_forgot_only}");
    assert_eq!(res_forgot_only["githubScout"]["degraded"], true);
    assert_eq!(
        scout.recorded_queries()?.len(),
        1,
        "query consisting only of forgotten term must make 0 outbound scout calls"
    );

    let mut req_forgot_mixed = f.p.clone();
    req_forgot_mixed["protocolVersion"] = json!(3);
    req_forgot_mixed["mode"] = json!("ask");
    req_forgot_mixed["requestId"] = json!("req-scout-forgot-mixed");
    req_forgot_mixed["text"] = json!("/scout desktop rust");
    let res_forgot_mixed = f.s.dispatch("companion:analyze", &req_forgot_mixed);
    assert_eq!(res_forgot_mixed["ok"], true, "{res_forgot_mixed}");
    let queries = scout.recorded_queries()?;
    assert_eq!(queries.len(), 2, "{queries:?}");
    assert!(
        queries[1].split_whitespace().any(|w| w == "rust"),
        "expected rust in query: {}",
        queries[1]
    );
    assert!(
        !queries[1].to_ascii_lowercase().contains("desktop"),
        "forgotten term leaked into query: {}",
        queries[1]
    );
    Ok(())
}

#[test]
fn t13_custom_boundary_state_machine_under_llm_cursor() -> Result<()> {
    let runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("custom-fsm", runner.clone())?;
    f.add_dialogue("done")?;
    f.add_locked_rule("严禁清空订单流水表")?;
    f.seed_hub_boundary("账务核对", "禁止跳过每日对账校验")?;

    let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
    let shard = brief::project_brief_key(&scope.project_id)?;
    let db_path = f
        .root
        .join("companion")
        .join(shard)
        .join("companion.sqlite");
    let read_hot = || -> Result<String> {
        let mut store = Store::open(&db_path, Config::default())?;
        wiki::hot(&mut store, &scope)
    };

    // 1. Compile first so cursor is `llm:compile:*`.
    let compiled_1 = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(compiled_1["ok"], true, "{compiled_1}");
    assert_eq!(compiled_1["compiledByLlm"], true, "{compiled_1}");
    let wiki_dir = PathBuf::from(compiled_1["wikiDir"].as_str().ok_or(Error::Invalid)?);
    let md_path = wiki_dir.join("boundaries.md");

    // 2. customAdd rule A and rule B under `llm:compile` cursor.
    let rule_a = "夜间禁止批量修改商品售价";
    let rule_a_trigger = "夜间批量改价";
    let rule_b = "大促期间禁止开启自动无条件退款";

    let mut add_a = f.p.clone();
    add_a["op"] = json!("customAdd");
    add_a["plainText"] = json!(rule_a);
    add_a["triggerText"] = json!(rule_a_trigger);
    add_a["level"] = json!("amber");
    let res_a = f.s.dispatch("companion:wiki:boundarySet", &add_a);
    assert_eq!(res_a["ok"], true, "{res_a}");
    let id_a = res_a["boundary"]["boundaryId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    assert_eq!(res_a["boundary"]["status"], "confirmed");

    let mut add_b = f.p.clone();
    add_b["op"] = json!("customAdd");
    add_b["plainText"] = json!(rule_b);
    add_b["level"] = json!("red");
    let res_b = f.s.dispatch("companion:wiki:boundarySet", &add_b);
    assert_eq!(res_b["ok"], true, "{res_b}");
    let id_b = res_b["boundary"]["boundaryId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    let md_after_add = fs::read_to_string(&md_path)?;
    assert!(md_after_add.contains(rule_a), "{md_after_add}");
    assert!(md_after_add.contains(rule_b), "{md_after_add}");
    let hot_after_add = read_hot()?;
    assert!(hot_after_add.contains(rule_a), "{hot_after_add}");
    assert!(hot_after_add.contains(rule_b), "{hot_after_add}");

    // 3. Obsolete both rule A and rule B -> must disappear immediately from boundaries.md, docs & wiki::hot!
    for bid in [&id_a, &id_b] {
        let mut obs = f.p.clone();
        obs["op"] = json!("obsolete");
        obs["boundaryId"] = json!(bid);
        let obs_res = f.s.dispatch("companion:wiki:boundarySet", &obs);
        assert_eq!(obs_res["ok"], true, "{obs_res}");
        assert_eq!(obs_res["boundary"]["status"], "obsolete");
    }

    let md_after_obs = fs::read_to_string(&md_path)?;
    assert!(
        !md_after_obs.contains(rule_a) && !md_after_obs.contains(rule_b),
        "obsoleted custom rules must be removed from boundaries.md: {md_after_obs}"
    );
    assert!(
        md_after_obs.contains("严禁清空订单流水表"),
        "{md_after_obs}"
    );
    let hot_after_obs = read_hot()?;
    assert!(
        !hot_after_obs.contains(rule_a) && !hot_after_obs.contains(rule_b),
        "obsoleted custom rules must be removed from wiki::hot: {hot_after_obs}"
    );

    // 4. Re-add rule A with same text & trigger (upgraded level="red") -> resurrects as confirmed!
    let mut readd_a = add_a.clone();
    readd_a["level"] = json!("red");
    let res_readd = f.s.dispatch("companion:wiki:boundarySet", &readd_a);
    assert_eq!(res_readd["ok"], true, "{res_readd}");
    assert_eq!(res_readd["boundary"]["boundaryId"], id_a);
    assert_eq!(
        res_readd["boundary"]["status"], "confirmed",
        "re-adding obsoleted custom rule must resurrect to confirmed: {res_readd}"
    );
    assert_eq!(res_readd["boundary"]["level"], "red");

    let md_after_readd = fs::read_to_string(&md_path)?;
    assert!(md_after_readd.contains(rule_a), "{md_after_readd}");
    assert!(!md_after_readd.contains(rule_b), "{md_after_readd}");
    let hot_after_readd = read_hot()?;
    assert!(hot_after_readd.contains(rule_a), "{hot_after_readd}");
    assert!(!hot_after_readd.contains(rule_b), "{hot_after_readd}");

    // 5. LLM recompile that omits rule A AND attempts to echo obsolete rule B:
    //    active rule A must survive, obsolete rule B must NOT resurrect!
    runner.set_compile_response(json!({
        "requirements_md": "### 核心目标\n三轮编译。\n### 需求清单\n- [已实现] 价格风控\n### 明确边界与禁区\n- 严守红线\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n## 1. 价格与订单守护\n负责守住价格和流水红线。",
        "boundaries_md": format!(
            "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n- 清理后台订单数据时 → 严禁清空订单流水表\n- 每日日结前 → 账务核对 · 禁止跳过每日对账校验\n### [小人锁定] 跨会话硬红线与约定\n- 严禁清空订单流水表\n### [T3 Memory 只读] 项目已核实边界\n- 账务核对 · 禁止跳过每日对账校验\n- 老板自定：{rule_b}"
        ),
        "progress_md": "# 当前进度与待办\n- 三轮编译完成",
        "log_summary": "三轮重编译验证自定义边界保全",
        "lint_alert": null
    }))?;

    let compiled_2 = f.s.dispatch("companion:wiki:compile", &f.p);
    assert_eq!(compiled_2["ok"], true, "{compiled_2}");
    let compiled_md = compiled_2["docs"][3]["bodyMd"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert!(
        compiled_md.contains(rule_a),
        "LLM recompile wiped active custom boundary: {compiled_md}"
    );
    assert!(
        !compiled_md.contains(rule_b),
        "LLM recompile resurrected obsolete custom boundary: {compiled_md}"
    );
    let md_after_compile = fs::read_to_string(&md_path)?;
    assert!(md_after_compile.contains(rule_a), "{md_after_compile}");
    assert!(!md_after_compile.contains(rule_b), "{md_after_compile}");
    let hot_after_compile = read_hot()?;
    assert!(hot_after_compile.contains(rule_a), "{hot_after_compile}");
    assert!(!hot_after_compile.contains(rule_b), "{hot_after_compile}");

    let list_after = compiled_2["boundaries"].as_array().ok_or(Error::Invalid)?;
    let row_a = list_after
        .iter()
        .find(|b| b["boundaryId"].as_str() == Some(id_a.as_str()))
        .ok_or(Error::Invalid)?;
    let row_b = list_after
        .iter()
        .find(|b| b["boundaryId"].as_str() == Some(id_b.as_str()))
        .ok_or(Error::Invalid)?;
    assert_eq!(row_a["status"], "confirmed");
    assert_eq!(row_b["status"], "obsolete");
    Ok(())
}

struct BlockingCancelScout {
    entered: Arc<AtomicBool>,
    saw_cancel: Arc<AtomicBool>,
}

impl ScoutFetcher for BlockingCancelScout {
    fn search_repos(&self, _query: &str, cancel: &AtomicBool) -> Result<Vec<ScoutRepo>> {
        self.entered.store(true, Ordering::Release);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if cancel.load(Ordering::Acquire) {
                self.saw_cancel.store(true, Ordering::Release);
                return Err(Error::Unavailable);
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(Vec::new())
    }
}

#[test]
fn t14_gh_command_env_and_cancel_short_circuit() -> Result<()> {
    // 1. gh_command_env_from preserves minimal auth/runtime vars and excludes unrelated secrets.
    let mut host = HashMap::<&str, OsString>::new();
    host.insert("PATH", OsString::from("/custom/bin:/usr/bin"));
    host.insert("HOME", OsString::from("/Users/tester"));
    host.insert("USER", OsString::from("tester"));
    host.insert("LOGNAME", OsString::from("tester"));
    host.insert("GH_CONFIG_DIR", OsString::from("/Users/tester/.config/gh"));
    host.insert("XDG_CONFIG_HOME", OsString::from("/Users/tester/.config"));
    host.insert("GH_TOKEN", OsString::from("placeholder-gh-auth"));
    host.insert("GITHUB_TOKEN", OsString::from("placeholder-github-auth"));
    host.insert("TMPDIR", OsString::from("/tmp"));
    host.insert("AWS_SECRET_ACCESS_KEY", OsString::from("must-not-pass"));
    host.insert("OPENAI_API_KEY", OsString::from("must-not-pass"));
    host.insert("ANTHROPIC_API_KEY", OsString::from("must-not-pass"));
    host.insert("DATABASE_URL", OsString::from("must-not-pass"));

    let env_map: HashMap<String, OsString> = gh_command_env_from(|k| host.get(k).cloned())
        .into_iter()
        .collect();
    assert_eq!(
        env_map.get("HOME").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("/Users/tester"))
    );
    assert_eq!(
        env_map.get("USER").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("tester"))
    );
    assert_eq!(
        env_map.get("LOGNAME").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("tester"))
    );
    assert_eq!(
        env_map.get("GH_CONFIG_DIR").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("/Users/tester/.config/gh"))
    );
    assert_eq!(
        env_map.get("XDG_CONFIG_HOME").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("/Users/tester/.config"))
    );
    assert_eq!(
        env_map.get("GH_TOKEN").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("placeholder-gh-auth"))
    );
    assert_eq!(
        env_map.get("GITHUB_TOKEN").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("placeholder-github-auth"))
    );
    assert_eq!(
        env_map.get("TMPDIR").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("/tmp"))
    );
    assert_eq!(
        env_map.get("LC_ALL").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("C"))
    );
    assert_eq!(
        env_map.get("GH_PROMPT_DISABLED").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("1"))
    );
    assert_eq!(
        env_map.get("NO_COLOR").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("1"))
    );
    let path_str = env_map
        .get("PATH")
        .and_then(|v| v.to_str())
        .ok_or(Error::Invalid)?;
    assert!(path_str.starts_with("/custom/bin"), "PATH={path_str}");
    assert!(path_str.contains("/opt/homebrew/bin"), "PATH={path_str}");
    for secret_key in [
        "AWS_SECRET_ACCESS_KEY",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "DATABASE_URL",
    ] {
        assert!(
            !env_map.contains_key(secret_key),
            "unrelated env var '{secret_key}' must not pass through"
        );
    }

    // Empty host env only injects default PATH and fixed flags, never empty HOME/tokens.
    let minimal: HashMap<String, OsString> = gh_command_env_from(|_| None).into_iter().collect();
    assert!(minimal.contains_key("PATH"));
    assert_eq!(
        minimal.get("LC_ALL").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("C"))
    );
    assert_eq!(
        minimal.get("GH_PROMPT_DISABLED").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("1"))
    );
    assert_eq!(
        minimal.get("NO_COLOR").map(OsString::as_os_str),
        Some(std::ffi::OsStr::new("1"))
    );
    assert!(!minimal.contains_key("HOME"));
    assert!(!minimal.contains_key("GH_TOKEN"));

    // 2. Pre-set cancel=true short-circuits scout_github and GhCliScoutFetcher immediately.
    let cancelled = AtomicBool::new(true);
    let mock = MockScout::ok(Vec::new());
    let mut vault = SessionVault::new(Config::default())?;
    let scout_res = scout_github(
        &mock,
        &["rust".to_owned()],
        "desktop",
        &mut vault,
        &cancelled,
    );
    assert!(scout_res.degraded);
    assert_eq!(scout_res.reason.as_deref(), Some("cancelled"));
    assert_eq!(mock.recorded_queries()?.len(), 0);

    let start = Instant::now();
    let gh_res = GhCliScoutFetcher.search_repos("rust desktop", &cancelled);
    assert!(gh_res.is_err());
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "pre-cancelled GhCliScoutFetcher must abort without spawning gh"
    );

    // 3. In-flight companion:cancel aborts lock-free scout_github immediately without running inference.
    let entered = Arc::new(AtomicBool::new(false));
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let blocking_scout = Arc::new(BlockingCancelScout {
        entered: Arc::clone(&entered),
        saw_cancel: Arc::clone(&saw_cancel),
    });
    let runner = Arc::new(MockRunner::default());
    let f =
        Fixture::new_with_runner_and_scout("scout-cancel", runner.clone(), Some(blocking_scout))?;
    f.add_dialogue("done")?;

    let svc = Arc::clone(&f.s);
    let mut req = f.p.clone();
    req["protocolVersion"] = json!(3);
    req["mode"] = json!("ask");
    req["requestId"] = json!("req-scout-cancel");
    req["text"] = json!("/scout rust desktop");
    let cancel_payload = f.p.clone();

    let t = thread::spawn(move || svc.dispatch("companion:analyze", &req));
    let wait_start = Instant::now();
    while !entered.load(Ordering::Acquire) && wait_start.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(entered.load(Ordering::Acquire), "scout never started");

    let cancel_res = f.s.dispatch("companion:cancel", &cancel_payload);
    assert_eq!(cancel_res["ok"], true, "{cancel_res}");

    let analyze_res = t.join().map_err(|_| Error::Unavailable)?;
    assert_eq!(analyze_res["ok"], false, "{analyze_res}");
    assert_eq!(analyze_res["code"], "CANCELLED", "{analyze_res}");
    assert!(
        saw_cancel.load(Ordering::Acquire),
        "cancel token did not propagate into ScoutFetcher"
    );
    assert!(
        runner.last_analyze_prompt().is_err(),
        "cancelled scout must never proceed to LLM inference"
    );
    Ok(())
}

struct HookRunner {
    inner: MockRunner,
    on_run: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl HookRunner {
    fn new() -> Self {
        Self {
            inner: MockRunner::default(),
            on_run: Mutex::new(None),
        }
    }

    fn set_compile_response(&self, v: Value) -> Result<()> {
        self.inner.set_compile_response(v)
    }

    fn set_analyze_response(&self, v: Option<Value>) -> Result<()> {
        *self
            .inner
            .analyze_response
            .lock()
            .map_err(|_| Error::Unavailable)? = v;
        Ok(())
    }

    fn set_on_run<F: FnOnce() + Send + 'static>(&self, hook: F) -> Result<()> {
        *self.on_run.lock().map_err(|_| Error::Unavailable)? = Some(Box::new(hook));
        Ok(())
    }

    fn last_analyze_prompt(&self) -> Result<String> {
        self.inner.last_analyze_prompt()
    }
}

impl CompanionRunner for HookRunner {
    fn run(&self, cfg: &Settings, prompt: &str, cancel: &AtomicBool) -> Result<Output> {
        if let Some(hook) = self.on_run.lock().map_err(|_| Error::Unavailable)?.take() {
            hook();
        }
        self.inner.run(cfg, prompt, cancel)
    }

    fn run_with_schema(
        &self,
        cfg: &Settings,
        prompt: &str,
        schema: &Value,
        cancel: &AtomicBool,
    ) -> Result<Output> {
        self.inner.run_with_schema(cfg, prompt, schema, cancel)
    }
}

#[test]
fn t15_manual_analyze_survives_concurrent_sequence_card_and_session_advances() -> Result<()> {
    let runner = Arc::new(HookRunner::new());
    let f = Fixture::new_with_runner("v61-manual-survive", runner.clone())?;
    f.add_dialogue("done")?;

    let init_state = f.s.dispatch("companion:thread:state", &f.p);
    assert_eq!(init_state["ok"], true, "{init_state}");
    let base_session_rev = init_state["sessionRevision"]
        .as_i64()
        .ok_or(Error::Invalid)?;

    // Seed a tab_suggestion before launching manual ask so we can concurrently mutate it.
    let mut pred_req = f.p.clone();
    pred_req["protocolVersion"] = json!(3);
    pred_req["mode"] = json!("predict_next");
    pred_req["requestId"] = json!("req-seed-tab");
    pred_req["text"] = json!("预测下一步");
    let pred_res = f.s.dispatch("companion:analyze", &pred_req);
    assert_eq!(pred_res["ok"], true, "{pred_res}");
    let after_pred_rev = pred_res["sessionRevision"].as_i64().ok_or(Error::Invalid)?;
    assert!(after_pred_rev > base_session_rev);

    let svc = Arc::clone(&f.s);
    let state_path = f.state_path.clone();
    let p_hook = f.p.clone();
    runner.set_on_run(move || {
        // 1) Advance main session sequence (2 -> 3) and sync via thread:state.
        if let Ok(conn) = Connection::open(&state_path) {
            let _ = conn.execute_batch(
                "BEGIN IMMEDIATE;
                 INSERT INTO orchestration_events VALUES('thread','done',3);
                 INSERT INTO orchestration_v2_projection_messages VALUES('done','m3','assistant',json_object('text','主会话在侧聊等待期间继续推进了新消息。'),3000,0);
                 COMMIT;",
            );
        }
        let _ = svc.dispatch("companion:thread:state", &p_hook);

        // 2) Mutate strategy card (card_revision 0 -> 1).
        let mut card_req = p_hook.clone();
        card_req["op"] = json!("add");
        card_req["baseRevision"] = json!(0);
        card_req["item"] = json!({"kind": "goal", "text": "保持结算链路稳定可回放"});
        let card_res = svc.dispatch("companion:strategy:apply", &card_req);
        assert_eq!(card_res["ok"], true, "{card_res}");

        // 3) Mutate same-session tab_suggestion / metadata (session.revision + 1).
        let mut sess_req = p_hook;
        sess_req["op"] = json!("dismissTabSuggestion");
        sess_req["baseRevision"] = json!(after_pred_rev);
        let sess_res = svc.dispatch("companion:session:apply", &sess_req);
        assert_eq!(sess_res["ok"], true, "{sess_res}");
    })?;

    runner.set_analyze_response(Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "手动侧聊结论：主会话推进不影响本轮侧聊落地。",
        "suggested_reply": "继续按既定节奏核对模块边界。",
        "working_delta": {"nextStep": "核对收尾清单"},
        "refs": []
    })))?;

    let mut ask_req = f.p.clone();
    ask_req["protocolVersion"] = json!(3);
    ask_req["mode"] = json!("ask");
    ask_req["automatic"] = json!(false);
    ask_req["requestId"] = json!("req-manual-survive");
    ask_req["text"] = json!("现在主会话还在跑，帮我看下下一步重点是什么？");
    let res = f.s.dispatch("companion:analyze", &ask_req);
    assert_eq!(
        res["ok"], true,
        "manual ask must not REVISION_CONFLICT: {res}"
    );
    assert_eq!(
        res["analysis"]["text"],
        "手动侧聊结论：主会话推进不影响本轮侧聊落地。"
    );

    let history = f.s.dispatch("companion:chat:history", &f.p);
    assert_eq!(history["ok"], true, "{history}");
    let turns = history["turns"].as_array().ok_or(Error::Invalid)?;
    assert!(
        turns.iter().any(|t| t["role"] == "assistant"
            && t["text"] == "手动侧聊结论：主会话推进不影响本轮侧聊落地。"),
        "manual ask reply must persist in companion_exchanges: {history}"
    );

    let state_after = f.s.dispatch("companion:thread:state", &f.p);
    assert_eq!(state_after["workingState"]["nextStep"], "核对收尾清单");
    assert_eq!(state_after["tabSuggestion"], Value::Null);
    Ok(())
}

#[test]
fn t16_analyze_preserves_clear_forget_blocked_explicit_cas_and_auto_guards() -> Result<()> {
    // (a) Concurrent project chat:clear (generation increments without cancelling Thread A's local token) -> REVISION_CONFLICT.
    {
        let runner = Arc::new(HookRunner::new());
        let f = Fixture::new_with_runner("v61-guard-clear", runner.clone())?;
        f.add_dialogue("done")?;
        f.add_dialogue("sibling")?;
        assert_eq!(f.s.dispatch("companion:thread:state", &f.p)["ok"], true);

        let svc = Arc::clone(&f.s);
        let mut clear_sibling = f.p.clone();
        clear_sibling["threadId"] = json!("sibling");
        clear_sibling["allThreads"] = json!(true);
        runner.set_on_run(move || {
            let cleared = svc.dispatch("companion:chat:clear", &clear_sibling);
            assert_eq!(cleared["ok"], true, "{cleared}");
        })?;

        let mut req = f.p.clone();
        req["protocolVersion"] = json!(3);
        req["mode"] = json!("ask");
        req["requestId"] = json!("req-guard-clear");
        req["text"] = json!("清屏期间的在途提问");
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(res["ok"], false, "{res}");
        assert_eq!(res["code"], "REVISION_CONFLICT", "{res}");
        assert_eq!(f.s.dispatch("companion:chat:history", &f.p)["total"], 0);
    }

    // (b) Concurrent ledger:forget (forgotten_digest changes) -> REVISION_CONFLICT.
    {
        let runner = Arc::new(HookRunner::new());
        let f = Fixture::new_with_runner("v61-guard-forget", runner.clone())?;
        f.add_dialogue("done")?;

        let svc = Arc::clone(&f.s);
        let mut forget_req = f.p.clone();
        forget_req["term"] = json!("中途遗忘词戊");
        runner.set_on_run(move || {
            let forgot = svc.dispatch("companion:ledger:forget", &forget_req);
            assert_eq!(forgot["ok"], true, "{forgot}");
        })?;

        let mut req = f.p.clone();
        req["protocolVersion"] = json!(3);
        req["mode"] = json!("ask");
        req["requestId"] = json!("req-guard-forget");
        req["text"] = json!("请总结当前进度");
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(res["ok"], false, "{res}");
        assert_eq!(res["code"], "REVISION_CONFLICT", "{res}");
        assert_eq!(f.s.dispatch("companion:chat:history", &f.p)["total"], 0);
    }

    // (c) Concurrent blocked_count > 0 during manual ask -> REDACTION_BLOCKED.
    {
        let runner = Arc::new(HookRunner::new());
        let f = Fixture::new_with_runner("v61-guard-blocked", runner.clone())?;
        let cfg_res = f.s.dispatch(
            "companion:config:set",
            &json!({
                "config": {
                    "redaction": {
                        "customRules": [{"Prefix": {"prefix": "FORBID_TOKEN_", "action": "Block"}}]
                    }
                }
            }),
        );
        assert_eq!(cfg_res["ok"], true, "{cfg_res}");
        f.add_dialogue("done")?;

        let svc = Arc::clone(&f.s);
        let state_path = f.state_path.clone();
        let p_hook = f.p.clone();
        runner.set_on_run(move || {
            if let Ok(conn) = Connection::open(&state_path) {
                let _ = conn.execute_batch(
                    "BEGIN IMMEDIATE;
                     INSERT INTO orchestration_events VALUES('thread','done',3);
                     INSERT INTO orchestration_v2_projection_messages VALUES('done','m3','user',json_object('text','中途出现拦截串 FORBID_TOKEN_667788'),3000,0);
                     COMMIT;",
                );
            }
            let _ = svc.dispatch("companion:thread:state", &p_hook);
        })?;

        let mut req = f.p.clone();
        req["protocolVersion"] = json!(3);
        req["mode"] = json!("ask");
        req["requestId"] = json!("req-guard-blocked");
        req["text"] = json!("正常侧聊提问");
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(res["ok"], false, "{res}");
        assert_eq!(res["code"], "REDACTION_BLOCKED", "{res}");
    }

    // (d) Explicit baseRevision with concurrent revision change -> REVISION_CONFLICT.
    {
        let runner = Arc::new(HookRunner::new());
        let f = Fixture::new_with_runner("v61-guard-baserev", runner.clone())?;
        f.add_dialogue("done")?;
        let st = f.s.dispatch("companion:thread:state", &f.p);
        let rev = st["sessionRevision"].as_i64().ok_or(Error::Invalid)?;

        let svc = Arc::clone(&f.s);
        let p_hook = f.p.clone();
        runner.set_on_run(move || {
            let mut sess_req = p_hook;
            sess_req["op"] = json!("dismissTabSuggestion");
            sess_req["baseRevision"] = json!(rev);
            let sres = svc.dispatch("companion:session:apply", &sess_req);
            assert_eq!(sres["ok"], true, "{sres}");
        })?;

        let mut req = f.p.clone();
        req["protocolVersion"] = json!(3);
        req["mode"] = json!("ask");
        req["baseRevision"] = json!(rev);
        req["requestId"] = json!("req-guard-baserev");
        req["text"] = json!("显式传了 baseRevision 的提问");
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(res["ok"], false, "{res}");
        assert_eq!(res["code"], "REVISION_CONFLICT", "{res}");
    }

    // (e) automatic: true with concurrent sequence advance -> REVISION_CONFLICT.
    {
        let runner = Arc::new(HookRunner::new());
        let f = Fixture::new_with_runner("v61-guard-auto", runner.clone())?;
        f.add_dialogue("done")?;
        assert_eq!(f.s.dispatch("companion:supervise:start", &f.p)["ok"], true);

        let svc = Arc::clone(&f.s);
        let state_path = f.state_path.clone();
        let p_hook = f.p.clone();
        runner.set_on_run(move || {
            if let Ok(conn) = Connection::open(&state_path) {
                let _ = conn.execute_batch(
                    "BEGIN IMMEDIATE;
                     INSERT INTO orchestration_events VALUES('thread','done',3);
                     INSERT INTO orchestration_v2_projection_messages VALUES('done','m3','assistant',json_object('text','自动监工期间主会话继续输出'),3000,0);
                     COMMIT;",
                );
            }
            let _ = svc.dispatch("companion:thread:state", &p_hook);
        })?;

        let mut req = f.p.clone();
        req["protocolVersion"] = json!(3);
        req["automatic"] = json!(true);
        req["mode"] = json!("verdict");
        req["requestId"] = json!("req-guard-auto");
        req["text"] = json!("");
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(res["ok"], false, "{res}");
        assert_eq!(res["code"], "REVISION_CONFLICT", "{res}");
    }

    Ok(())
}

#[test]
fn t17_project_continuous_chat_context_and_clear_all_threads() -> Result<()> {
    let runner = Arc::new(HookRunner::new());
    let f = Fixture::new_with_runner("v61-project-chat", runner.clone())?;
    f.add_dialogue("thread-a")?;
    f.add_dialogue("thread-b")?;

    let mut p_a = f.p.clone();
    p_a["threadId"] = json!("thread-a");
    let mut p_b = f.p.clone();
    p_b["threadId"] = json!("thread-b");

    // 1. Chat on Thread A.
    runner.set_analyze_response(Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "会话A答复：已锁定首批灰度范围标记AlphaReply。",
        "refs": []
    })))?;
    let mut ask_a = p_a.clone();
    ask_a["protocolVersion"] = json!(3);
    ask_a["mode"] = json!("ask");
    ask_a["requestId"] = json!("req-proj-a");
    ask_a["text"] = json!("会话A提问：首批灰度范围标记AlphaAsk怎么定？");
    let res_a = f.s.dispatch("companion:analyze", &ask_a);
    assert_eq!(res_a["ok"], true, "{res_a}");

    // 2. Switch to Thread B in the same local project -> prompt MUST include Thread A's chat context.
    runner.set_analyze_response(Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "会话B答复：延续会话A灰度结论继续推进标记BetaReply。",
        "refs": []
    })))?;
    let mut ask_b = p_b.clone();
    ask_b["protocolVersion"] = json!(3);
    ask_b["mode"] = json!("ask");
    ask_b["requestId"] = json!("req-proj-b");
    ask_b["text"] = json!("会话B追问：刚才定的范围下一步做什么？");
    let res_b = f.s.dispatch("companion:analyze", &ask_b);
    assert_eq!(res_b["ok"], true, "{res_b}");

    let prompt_b = runner.last_analyze_prompt()?;
    assert!(
        prompt_b.contains("AlphaAsk") && prompt_b.contains("AlphaReply"),
        "Thread B prompt must carry Thread A side-chat history: {prompt_b}"
    );

    // Remote sessions must stay strictly isolated to single thread scope.
    let mut remote_a = p_a.clone();
    remote_a["environmentId"] = json!("remote");
    remote_a["protocolVersion"] = json!(3);
    remote_a["mode"] = json!("ask");
    remote_a["requestId"] = json!("req-remote-a");
    remote_a["text"] = json!("远端A独立提问RemoteOnlyAsk");
    assert_eq!(f.s.dispatch("companion:analyze", &remote_a)["ok"], true);
    let prompt_remote_a = runner.last_analyze_prompt()?;
    assert!(
        !prompt_remote_a.contains("AlphaAsk") && !prompt_remote_a.contains("BetaReply"),
        "remote prompt must not read local project history: {prompt_remote_a}"
    );

    // 3. companion:chat:history { allThreads: true } returns A + B continuous turns.
    let mut hist_all_req = p_b.clone();
    hist_all_req["allThreads"] = json!(true);
    let hist_all = f.s.dispatch("companion:chat:history", &hist_all_req);
    assert_eq!(hist_all["ok"], true, "{hist_all}");
    assert_eq!(hist_all["total"], 4, "{hist_all}");
    let turns = hist_all["turns"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(turns[0]["threadId"], "thread-a");
    assert_eq!(turns[1]["threadId"], "thread-a");
    assert_eq!(turns[2]["threadId"], "thread-b");
    assert_eq!(turns[3]["threadId"], "thread-b");

    // 4. Remote companion:chat:clear { allThreads: true } and invalid non-bool allThreads are rejected.
    let mut remote_clear = p_b.clone();
    remote_clear["environmentId"] = json!("remote");
    remote_clear["allThreads"] = json!(true);
    let remote_clear_res = f.s.dispatch("companion:chat:clear", &remote_clear);
    assert_eq!(remote_clear_res["ok"], false, "{remote_clear_res}");
    assert_eq!(
        remote_clear_res["code"], "INVALID_PARAMS",
        "{remote_clear_res}"
    );

    let mut bad_clear = p_b.clone();
    bad_clear["allThreads"] = json!("yes");
    let bad_clear_res = f.s.dispatch("companion:chat:clear", &bad_clear);
    assert_eq!(bad_clear_res["ok"], false, "{bad_clear_res}");
    assert_eq!(bad_clear_res["code"], "INVALID_PARAMS", "{bad_clear_res}");

    // 5. Local companion:chat:clear { allThreads: true } clears both Thread A and Thread B and bumps generation.
    let gen_a_before = f.s.dispatch("companion:thread:state", &p_a)["generation"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let gen_b_before = f.s.dispatch("companion:thread:state", &p_b)["generation"]
        .as_i64()
        .ok_or(Error::Invalid)?;

    let mut clear_all = p_b.clone();
    clear_all["allThreads"] = json!(true);
    let cleared = f.s.dispatch("companion:chat:clear", &clear_all);
    assert_eq!(cleared["ok"], true, "{cleared}");
    assert_eq!(cleared["cleared"], 4, "{cleared}");

    assert_eq!(f.s.dispatch("companion:chat:history", &p_a)["total"], 0);
    assert_eq!(f.s.dispatch("companion:chat:history", &p_b)["total"], 0);
    assert_eq!(
        f.s.dispatch("companion:chat:history", &hist_all_req)["total"],
        0
    );

    let gen_a_after = f.s.dispatch("companion:thread:state", &p_a)["generation"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let gen_b_after = f.s.dispatch("companion:thread:state", &p_b)["generation"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    assert_eq!(gen_a_after, gen_a_before + 1);
    assert_eq!(gen_b_after, gen_b_before + 1);
    Ok(())
}

#[test]
fn t18_all_threads_history_restores_live_l2_biz_terms_across_sibling_queues_without_leaking_privacy()
-> Result<()> {
    let runner = Arc::new(HookRunner::new());
    let f = Fixture::new_with_runner("v61-allthreads-l2-restore", runner.clone())?;
    f.add_dialogue("thread-a")?;
    f.add_dialogue("thread-b")?;

    let cfg_res = f.s.dispatch(
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customWords": ["星辰业务线"]
                }
            }
        }),
    );
    assert_eq!(cfg_res["ok"], true, "{cfg_res}");

    let mut p_a = f.p.clone();
    p_a["threadId"] = json!("thread-a");
    let mut p_b = f.p.clone();
    p_b["threadId"] = json!("thread-b");

    runner.set_analyze_response(Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "结论：星辰业务线巡检通过，告警通知邮箱 ops-alert@example.com 已按规则脱敏。",
        "suggested_reply": "请继续推进星辰业务线首批灰度核对清单。",
        "refs": []
    })))?;

    let mut ask_a = p_a.clone();
    ask_a["protocolVersion"] = json!(3);
    ask_a["mode"] = json!("ask");
    ask_a["requestId"] = json!("req-t18-a");
    ask_a["text"] = json!("请检查星辰业务线灰度状态，联系邮箱 ops-alert@example.com 勿外泄。");
    let res_a = f.s.dispatch("companion:analyze", &ask_a);
    assert_eq!(res_a["ok"], true, "{res_a}");

    // Verify SQLite persists only placeholders, never raw business term or raw email.
    let companion_db_path = f
        .root
        .join("companion")
        .join(brief::project_brief_key("p")?)
        .join("companion.sqlite");
    let companion_conn = Connection::open(&companion_db_path)?;
    let persisted: String = companion_conn.query_row(
        "SELECT group_concat(user_text || '|' || assistant_text || '|' || coalesce(suggested_reply, '')) FROM companion_exchanges",
        [],
        |r| r.get(0),
    )?;
    assert!(
        persisted.contains("{{BIZ_TERM_") && persisted.contains("{{EMAIL_"),
        "expected placeholders in SQLite: {persisted}"
    );
    assert!(
        !persisted.contains("星辰业务线") && !persisted.contains("ops-alert@example.com"),
        "raw business term or email must never persist in SQLite: {persisted}"
    );

    // 1) Thread A calling companion:chat:history { allThreads: true } restores L2 BIZ_TERM in text and draftPrompt.
    let mut hist_req_a = p_a.clone();
    hist_req_a["allThreads"] = json!(true);
    let hist_a = f.s.dispatch("companion:chat:history", &hist_req_a);
    assert_eq!(hist_a["ok"], true, "{hist_a}");
    assert_eq!(hist_a["total"], 2, "{hist_a}");
    let turns_a = hist_a["turns"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(turns_a.len(), 2);
    let user_text_a = turns_a[0]["text"].as_str().ok_or(Error::Invalid)?;
    let reply_text_a = turns_a[1]["text"].as_str().ok_or(Error::Invalid)?;
    let draft_a = turns_a[1]["draftPrompt"].as_str().ok_or(Error::Invalid)?;
    assert!(
        user_text_a.contains("星辰业务线") && !user_text_a.contains("{{BIZ_TERM_"),
        "Thread A user text must restore BIZ_TERM: {user_text_a}"
    );
    assert!(
        reply_text_a.contains("星辰业务线") && !reply_text_a.contains("{{BIZ_TERM_"),
        "Thread A assistant text must restore BIZ_TERM: {reply_text_a}"
    );
    assert_eq!(draft_a, "请继续推进星辰业务线首批灰度核对清单。");
    assert!(
        !draft_a.contains("{{BIZ_TERM_"),
        "Thread A draftPrompt must not contain BIZ_TERM placeholder: {draft_a}"
    );
    assert!(
        !hist_a.to_string().contains("ops-alert@example.com")
            && user_text_a.contains("{{EMAIL_")
            && reply_text_a.contains("{{EMAIL_"),
        "non-restore_l2 email must stay masked in Thread A history: {hist_a}"
    );

    // 2) Same-project Thread B (independent Queue, different threadId) calling companion:chat:history { allThreads: true }
    //    must also restore Thread A's live L2 BIZ_TERM across sibling Queues.
    let mut hist_req_b = p_b.clone();
    hist_req_b["allThreads"] = json!(true);
    let hist_b = f.s.dispatch("companion:chat:history", &hist_req_b);
    assert_eq!(hist_b["ok"], true, "{hist_b}");
    assert_eq!(hist_b["total"], 2, "{hist_b}");
    let turns_b = hist_b["turns"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(turns_b.len(), 2);
    assert_eq!(turns_b[0]["threadId"], "thread-a");
    assert_eq!(turns_b[1]["threadId"], "thread-a");
    let user_text_b = turns_b[0]["text"].as_str().ok_or(Error::Invalid)?;
    let reply_text_b = turns_b[1]["text"].as_str().ok_or(Error::Invalid)?;
    let draft_b = turns_b[1]["draftPrompt"].as_str().ok_or(Error::Invalid)?;
    assert!(
        user_text_b.contains("星辰业务线") && !user_text_b.contains("{{BIZ_TERM_"),
        "Thread B cross-queue user text must restore Thread A BIZ_TERM: {user_text_b}"
    );
    assert!(
        reply_text_b.contains("星辰业务线") && !reply_text_b.contains("{{BIZ_TERM_"),
        "Thread B cross-queue assistant text must restore Thread A BIZ_TERM: {reply_text_b}"
    );
    assert_eq!(draft_b, "请继续推进星辰业务线首批灰度核对清单。");
    assert!(
        !hist_b.to_string().contains("{{BIZ_TERM_"),
        "Thread B cross-queue history must contain zero BIZ_TERM placeholders: {hist_b}"
    );
    assert!(
        !hist_b.to_string().contains("ops-alert@example.com")
            && user_text_b.contains("{{EMAIL_")
            && reply_text_b.contains("{{EMAIL_"),
        "non-restore_l2 email must stay masked in Thread B history: {hist_b}"
    );

    // 3) Cross-project params (different projectId / worktreeId, even with identical threadId) cannot read or restore Thread A's business term.
    let mut other_proj = p_a.clone();
    other_proj["projectId"] = json!("p-other");
    other_proj["worktreeId"] = json!("w-other");
    other_proj["allThreads"] = json!(true);
    let hist_other = f.s.dispatch("companion:chat:history", &other_proj);
    assert_eq!(hist_other["ok"], true, "{hist_other}");
    assert_eq!(
        hist_other["turns"].as_array().map(Vec::len),
        Some(0),
        "{hist_other}"
    );
    assert!(
        !hist_other.to_string().contains("星辰业务线"),
        "another project must never access Thread A business terms: {hist_other}"
    );

    // 4) Cross-queue sibling restoration enforces MAX_HISTORY_RESPONSE_BYTES (512 KiB) by trimming oldest turns without mutating total.
    {
        let runner_big = Arc::new(HookRunner::new());
        let f_big = Fixture::new_with_runner("v61-allthreads-budget", runner_big)?;
        f_big.add_dialogue("thread-a")?;
        f_big.add_dialogue("thread-b")?;
        let long_biz = "星辰业务线长词样本".repeat(16);
        let cfg_big = f_big.s.dispatch(
            "companion:config:set",
            &json!({"config": {"redaction": {"customWords": [long_biz]}}}),
        );
        assert_eq!(cfg_big["ok"], true, "{cfg_big}");

        let mut pa_big = f_big.p.clone();
        pa_big["threadId"] = json!("thread-a");
        pa_big["protocolVersion"] = json!(3);
        pa_big["mode"] = json!("ask");
        pa_big["requestId"] = json!("req-t18-budget-seed");
        pa_big["text"] = json!(long_biz);
        assert_eq!(f_big.s.dispatch("companion:analyze", &pa_big)["ok"], true);

        let db_big_path = f_big
            .root
            .join("companion")
            .join(brief::project_brief_key("p")?)
            .join("companion.sqlite");
        let conn_big = Connection::open(&db_big_path)?;
        let (scope_a_key, biz_token): (String, String) = conn_big.query_row(
            "SELECT scope_key, user_text FROM companion_exchanges LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert!(biz_token.starts_with("{{BIZ_TERM_"));
        let repeated_draft = biz_token.repeat(100);
        for i in 1..=25_i64 {
            conn_big.execute(
                "INSERT INTO companion_exchanges(scope_key,request_id,kind,user_text,assistant_text,suggested_reply,refs_json,model_id,created_at_ms) \
                 VALUES(?1,?2,'complete:','','巡检答复',?3,'[]','mock',?4)",
                rusqlite::params![scope_a_key, format!("seed-{i}"), repeated_draft, 10_000 + i],
            )?;
        }

        let mut pb_big = f_big.p.clone();
        pb_big["threadId"] = json!("thread-b");
        pb_big["allThreads"] = json!(true);
        pb_big["limit"] = json!(100);
        let hist_big = f_big.s.dispatch("companion:chat:history", &pb_big);
        assert_eq!(hist_big["ok"], true, "{hist_big}");
        let encoded_len = serde_json::to_vec(&hist_big)?.len();
        assert!(
            encoded_len <= 512 * 1024,
            "cross-queue restored history exceeded 512 KiB budget: {encoded_len}"
        );
        assert_eq!(hist_big["total"], 27);
        let big_turns = hist_big["turns"].as_array().ok_or(Error::Invalid)?;
        assert!(!big_turns.is_empty() && big_turns.len() < 27);
        let newest = big_turns.last().ok_or(Error::Invalid)?;
        assert_eq!(newest["id"], 26 * 2);
        let newest_draft = newest["draftPrompt"].as_str().ok_or(Error::Invalid)?;
        assert!(
            newest_draft.starts_with(&long_biz) && !newest_draft.contains("{{BIZ_TERM_"),
            "newest turn after budget trim must stay restored"
        );
    }

    Ok(())
}

#[test]
fn t19_forgotten_terms_never_leak_across_threads_or_predict_rewrite() -> Result<()> {
    let runner = Arc::new(HookRunner::new());
    let f = Fixture::new_with_runner("v61-forget-cross-thread", runner.clone())?;
    f.add_dialogue("thread-a")?;
    f.add_dialogue("thread-b")?;

    let mut p_a = f.p.clone();
    p_a["threadId"] = json!("thread-a");
    let mut p_b = f.p.clone();
    p_b["threadId"] = json!("thread-b");

    // Seed Thread A side-chat history and workingState containing the secret term.
    let term = "禁提密语Z";
    runner.set_analyze_response(Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": format!("结论：关于{term}的旧讨论已记录。"),
        "suggested_reply": "按正常主线继续推进当前任务。",
        "working_delta": {
            "goal": format!("围绕{term}核对旧需求")
        },
        "refs": []
    })))?;
    let mut ask_a = p_a.clone();
    ask_a["protocolVersion"] = json!(3);
    ask_a["mode"] = json!("ask");
    ask_a["requestId"] = json!("req-t19-seed-a");
    ask_a["text"] = json!(format!("先私聊讨论一下{term}的处理方式"));
    assert_eq!(f.s.dispatch("companion:analyze", &ask_a)["ok"], true);

    // Thread A forgets the term.
    let mut forget_a = p_a.clone();
    forget_a["term"] = json!(term);
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_a)["ok"],
        true
    );

    runner.set_analyze_response(Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "结论：当前进度正常。",
        "suggested_reply": "请继续推进剩余验收项并回报结果。",
        "refs": []
    })))?;

    // (a) Sibling Thread B: ask, director, predict_next, rewrite must NEVER send forgotten term to Runner.
    for (mode, req_id, text) in [
        ("ask", "req-t19-b-ask", "看看当前进度"),
        ("director", "req-t19-b-dir", "梳理下一步重点"),
        ("predict_next", "req-t19-b-pred", "预测下一步"),
    ] {
        let mut req = p_b.clone();
        req["protocolVersion"] = json!(3);
        req["mode"] = json!(mode);
        req["requestId"] = json!(req_id);
        req["text"] = json!(text);
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(res["ok"], true, "thread-b {mode} failed: {res}");
        let prompt = runner.last_analyze_prompt()?;
        assert!(
            !prompt.contains(term),
            "thread-b {mode} leaked forgotten term into outbound prompt: {prompt}"
        );
    }

    let mut rw_b = p_b.clone();
    rw_b["protocolVersion"] = json!(3);
    rw_b["requestId"] = json!("req-t19-b-rw");
    rw_b["text"] = json!("帮我把验收清单说清楚");
    let res_rw_b = f.s.dispatch("companion:rewrite", &rw_b);
    assert_eq!(res_rw_b["ok"], true, "thread-b rewrite failed: {res_rw_b}");
    let prompt_rw_b = runner.last_analyze_prompt()?;
    assert!(
        !prompt_rw_b.contains(term),
        "thread-b rewrite leaked forgotten term into outbound prompt: {prompt_rw_b}"
    );

    // (b) Thread A itself: predict_next and rewrite must NEVER send forgotten term to Runner.
    let mut pred_a = p_a.clone();
    pred_a["protocolVersion"] = json!(3);
    pred_a["mode"] = json!("predict_next");
    pred_a["requestId"] = json!("req-t19-a-pred");
    pred_a["text"] = json!("预测下一步");
    let res_pred_a = f.s.dispatch("companion:analyze", &pred_a);
    assert_eq!(
        res_pred_a["ok"], true,
        "thread-a predict_next failed: {res_pred_a}"
    );
    let prompt_pred_a = runner.last_analyze_prompt()?;
    assert!(
        !prompt_pred_a.contains(term),
        "thread-a predict_next leaked forgotten term into outbound prompt: {prompt_pred_a}"
    );

    let mut rw_a = p_a.clone();
    rw_a["protocolVersion"] = json!(3);
    rw_a["requestId"] = json!("req-t19-a-rw");
    rw_a["text"] = json!("帮我润色一下验收要求");
    let res_rw_a = f.s.dispatch("companion:rewrite", &rw_a);
    assert_eq!(res_rw_a["ok"], true, "thread-a rewrite failed: {res_rw_a}");
    let prompt_rw_a = runner.last_analyze_prompt()?;
    assert!(
        !prompt_rw_a.contains(term),
        "thread-a rewrite leaked forgotten term into outbound prompt: {prompt_rw_a}"
    );

    // (c) Masked custom business term (raw_len > 0) forgotten in Thread A must also be filtered out for Thread B.
    let biz_term = "绝密代号Q";
    assert_eq!(
        f.s.dispatch(
            "companion:config:set",
            &json!({"config": {"redaction": {"customWords": [biz_term]}}}),
        )["ok"],
        true
    );
    runner.set_analyze_response(Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": format!("结论：关于{biz_term}的记录BIZ_MARK_99已保存。"),
        "suggested_reply": "继续推进主线。",
        "refs": []
    })))?;
    let mut ask_biz = p_a.clone();
    ask_biz["protocolVersion"] = json!(3);
    ask_biz["mode"] = json!("ask");
    ask_biz["requestId"] = json!("req-t19-biz-seed");
    ask_biz["text"] = json!(format!("私聊核对{biz_term}的BIZ_ASK_99细节"));
    assert_eq!(f.s.dispatch("companion:analyze", &ask_biz)["ok"], true);

    let mut forget_biz = p_a.clone();
    forget_biz["term"] = json!(biz_term);
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_biz)["ok"],
        true
    );

    let mut pred_b_biz = p_b.clone();
    pred_b_biz["protocolVersion"] = json!(3);
    pred_b_biz["mode"] = json!("predict_next");
    pred_b_biz["requestId"] = json!("req-t19-b-biz-pred");
    pred_b_biz["text"] = json!("预测下一步");
    assert_eq!(f.s.dispatch("companion:analyze", &pred_b_biz)["ok"], true);
    let prompt_b_biz = runner.last_analyze_prompt()?;
    assert!(
        !prompt_b_biz.contains(biz_term)
            && !prompt_b_biz.contains("BIZ_ASK_99")
            && !prompt_b_biz.contains("BIZ_MARK_99"),
        "thread-b predict_next leaked masked forgotten exchange: {prompt_b_biz}"
    );

    Ok(())
}

#[test]
fn t20_manual_predict_next_does_not_overwrite_newer_tab_suggestion() -> Result<()> {
    // (a) Stale manual PredictNext returning Set(seq=2) must NOT overwrite newer seq=3 tab_suggestion.
    {
        let runner = Arc::new(HookRunner::new());
        let f = Fixture::new_with_runner("v61-stale-predict-set", runner.clone())?;
        f.add_dialogue("done")?;
        runner.set_compile_response(json!({"suggested_reply": "序列3最新Tab建议NEW_SEQ3"}))?;
        runner.set_analyze_response(Some(json!({
            "type": "Final",
            "schema_version": 3,
            "verdict": "complete",
            "text": "结论：旧序号2预测已生成。",
            "suggested_reply": "陈旧序列2建议OLD_SEQ2",
            "refs": []
        })))?;

        let svc = Arc::clone(&f.s);
        let state_path = f.state_path.clone();
        let p_hook = f.p.clone();
        runner.set_on_run(move || {
            if let Ok(conn) = Connection::open(&state_path) {
                let _ = conn.execute_batch(
                    "BEGIN IMMEDIATE;
                     INSERT INTO orchestration_events VALUES('thread','done',3);
                     INSERT INTO orchestration_v2_projection_messages VALUES('done','m3','assistant',json_object('text','主会话推进至序号3并已准备好新建议。'),3000,0);
                     COMMIT;",
                );
            }
            let tab_res = svc.dispatch("companion:tab:predict", &p_hook);
            assert_eq!(tab_res["ok"], true, "{tab_res}");
            assert_eq!(tab_res["tabSuggestion"]["sequence"], 3, "{tab_res}");
            assert_eq!(
                tab_res["tabSuggestion"]["text"], "序列3最新Tab建议NEW_SEQ3",
                "{tab_res}"
            );
        })?;

        let mut req = f.p.clone();
        req["protocolVersion"] = json!(3);
        req["mode"] = json!("predict_next");
        req["automatic"] = json!(false);
        req["requestId"] = json!("req-t20-stale-set");
        req["text"] = json!("预测下一步");
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(
            res["ok"], true,
            "stale manual PredictNext must not fail: {res}"
        );

        let state_after = f.s.dispatch("companion:thread:state", &f.p);
        assert_eq!(state_after["ok"], true, "{state_after}");
        assert_eq!(
            state_after["tabSuggestion"]["sequence"], 3,
            "seq=3 tabSuggestion must not be downgraded to seq=2: {state_after}"
        );
        assert_eq!(
            state_after["tabSuggestion"]["text"], "序列3最新Tab建议NEW_SEQ3",
            "seq=3 tabSuggestion text must remain intact: {state_after}"
        );
    }

    // (b) Stale manual PredictNext returning Clear (insufficient_evidence) must NOT wipe newer seq=3 tab_suggestion.
    {
        let runner = Arc::new(HookRunner::new());
        let f = Fixture::new_with_runner("v61-stale-predict-clear", runner.clone())?;
        f.add_dialogue("done")?;
        runner.set_compile_response(json!({"suggested_reply": "序列3保留Tab建议KEEP_SEQ3"}))?;
        runner.set_analyze_response(Some(json!({
            "type": "Final",
            "schema_version": 3,
            "verdict": "insufficient_evidence",
            "text": "证据不足，暂不给出旧序号2建议。",
            "suggested_reply": null,
            "refs": []
        })))?;

        let svc = Arc::clone(&f.s);
        let state_path = f.state_path.clone();
        let p_hook = f.p.clone();
        runner.set_on_run(move || {
            if let Ok(conn) = Connection::open(&state_path) {
                let _ = conn.execute_batch(
                    "BEGIN IMMEDIATE;
                     INSERT INTO orchestration_events VALUES('thread','done',3);
                     INSERT INTO orchestration_v2_projection_messages VALUES('done','m3','assistant',json_object('text','主会话推进至序号3并落盘有效Tab建议。'),3000,0);
                     COMMIT;",
                );
            }
            let tab_res = svc.dispatch("companion:tab:predict", &p_hook);
            assert_eq!(tab_res["ok"], true, "{tab_res}");
            assert_eq!(tab_res["tabSuggestion"]["sequence"], 3, "{tab_res}");
        })?;

        let mut req = f.p.clone();
        req["protocolVersion"] = json!(3);
        req["mode"] = json!("predict_next");
        req["automatic"] = json!(false);
        req["requestId"] = json!("req-t20-stale-clear");
        req["text"] = json!("预测下一步");
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(
            res["ok"], true,
            "stale manual PredictNext clear must not fail: {res}"
        );

        let state_after = f.s.dispatch("companion:thread:state", &f.p);
        assert_eq!(state_after["ok"], true, "{state_after}");
        assert_eq!(
            state_after["tabSuggestion"]["sequence"], 3,
            "seq=3 tabSuggestion must not be cleared by stale seq=2 PredictNext: {state_after}"
        );
        assert_eq!(
            state_after["tabSuggestion"]["text"], "序列3保留Tab建议KEEP_SEQ3",
            "{state_after}"
        );
    }

    // (c) Transaction-layer guard inside store::chat::commit_analysis preserves existing_tab_seq > s even when sync_cursors is unchanged.
    {
        let runner = Arc::new(HookRunner::new());
        let f = Fixture::new_with_runner("v61-stale-predict-tx-guard", runner.clone())?;
        f.add_dialogue("done")?;
        runner.set_analyze_response(Some(json!({
            "type": "Final",
            "schema_version": 3,
            "verdict": "complete",
            "text": "结论：旧序号2预测已生成。",
            "suggested_reply": "事务层陈旧序列2建议TX_OLD_SEQ2",
            "refs": []
        })))?;

        let scope: ScopeKey = serde_json::from_value(f.p.clone())?;
        let scope_key = scope.canonical()?;
        let companion_db_path = f
            .root
            .join("companion")
            .join(brief::project_brief_key("p")?)
            .join("companion.sqlite");
        runner.set_on_run(move || {
            if let Ok(conn) = Connection::open(&companion_db_path) {
                let payload = json!({"text": "事务层新序号3建议TX_NEW_SEQ3"}).to_string();
                let _ = conn.execute(
                    "INSERT INTO companion_observations(\
                        scope_key,kind,fingerprint,hit_count,first_sequence,last_sequence,\
                        evidence_ids_json,shown_at_ms,suppressed_until_ms,status\
                     ) VALUES(?1,'tab_suggestion','latest',1,3,3,?2,1000,0,'internal') \
                     ON CONFLICT(scope_key,kind,fingerprint) DO UPDATE SET \
                        first_sequence=3,last_sequence=3,evidence_ids_json=excluded.evidence_ids_json",
                    rusqlite::params![scope_key, payload],
                );
            }
        })?;

        let mut req = f.p.clone();
        req["protocolVersion"] = json!(3);
        req["mode"] = json!("predict_next");
        req["automatic"] = json!(false);
        req["requestId"] = json!("req-t20-tx-guard");
        req["text"] = json!("预测下一步");
        let res = f.s.dispatch("companion:analyze", &req);
        assert_eq!(res["ok"], true, "{res}");

        let companion_db_path_after = f
            .root
            .join("companion")
            .join(brief::project_brief_key("p")?)
            .join("companion.sqlite");
        let conn_after = Connection::open(&companion_db_path_after)?;
        let (stored_seq, stored_json): (i64, String) = conn_after.query_row(
            "SELECT last_sequence, evidence_ids_json FROM companion_observations \
             WHERE scope_key=?1 AND kind='tab_suggestion' AND fingerprint='latest'",
            [scope.canonical()?],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(stored_seq, 3, "commit_analysis tx guard must keep seq=3");
        assert!(
            stored_json.contains("TX_NEW_SEQ3") && !stored_json.contains("TX_OLD_SEQ2"),
            "commit_analysis tx guard must preserve seq=3 text: {stored_json}"
        );
    }

    Ok(())
}

#[test]
fn t21_cross_session_and_reinit_forget_blocks_masked_biz_term_in_prompts_and_history() -> Result<()>
{
    let runner = Arc::new(HookRunner::new());
    let f = Fixture::new_with_runner("t21-cross-forget", runner.clone())?;
    let secret_word = "绝密代号Q";
    let safe_word = "正常业务线K";
    let cfg_res = f.s.dispatch(
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customWords": [secret_word, safe_word]
                }
            }
        }),
    );
    assert_eq!(cfg_res["ok"], true, "{cfg_res}");

    // Thread A records exchanges containing both secret_word and safe_word + shared strategy item.
    let mut p_a = f.p.clone();
    p_a["threadId"] = json!("t21-a");
    f.add_dialogue("t21-a")?;

    let mut strat = p_a.clone();
    strat["op"] = json!("add");
    strat["baseRevision"] = json!(0);
    strat["item"] = json!({"kind": "goal", "text": format!("推进{secret_word}核心里程碑")});
    assert_eq!(f.s.dispatch("companion:strategy:apply", &strat)["ok"], true);

    runner.set_analyze_response(Some(json!({
        "schema_version": 3,
        "type": "Final",
        "verdict": "complete",
        "text": format!("已核对{secret_word}与{safe_word}进度"),
        "suggested_reply": format!("继续核查{secret_word}与{safe_word}"),
        "refs": []
    })))?;
    let mut ask_a = p_a.clone();
    ask_a["protocolVersion"] = json!(3);
    ask_a["mode"] = json!("ask");
    ask_a["automatic"] = json!(false);
    ask_a["requestId"] = json!("req-t21-a1");
    ask_a["text"] = json!(format!("检查{secret_word}状态"));
    assert_eq!(f.s.dispatch("companion:analyze", &ask_a)["ok"], true);

    // Also add a clean turn containing only safe_word so we prove safe_word survives live forget.
    runner.set_analyze_response(Some(json!({
        "schema_version": 3,
        "type": "Final",
        "verdict": "complete",
        "text": format!("单独确认{safe_word}运行稳定"),
        "suggested_reply": format!("保持{safe_word}监控"),
        "refs": []
    })))?;
    let mut ask_a2 = p_a.clone();
    ask_a2["protocolVersion"] = json!(3);
    ask_a2["mode"] = json!("ask");
    ask_a2["automatic"] = json!(false);
    ask_a2["requestId"] = json!("req-t21-a2");
    ask_a2["text"] = json!(format!("看看{safe_word}情况"));
    assert_eq!(f.s.dispatch("companion:analyze", &ask_a2)["ok"], true);

    // Part A: Switch to Thread B and forget secret_word (different live SessionVault key!).
    let mut p_b = f.p.clone();
    p_b["threadId"] = json!("t21-b");
    f.add_dialogue("t21-b")?;

    let mut forget_b = p_b.clone();
    forget_b["term"] = json!(secret_word);
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_b)["ok"],
        true
    );

    // 1) Cross-queue chat:history { allThreads: true } from Thread B must NOT expose secret_word
    //    in plaintext OR raw placeholder, while preserving safe_word turn!
    let mut hist_b = p_b.clone();
    hist_b["allThreads"] = json!(true);
    let hist_res = f.s.dispatch("companion:chat:history", &hist_b);
    assert_eq!(hist_res["ok"], true, "{hist_res}");
    let hist_str = hist_res.to_string();
    assert!(
        !hist_str.contains(secret_word) && !hist_str.contains("{{BIZ_TERM_"),
        "cross-thread allThreads history must not leak forgotten biz term or raw token: {hist_str}"
    );
    assert!(
        hist_str.contains(safe_word),
        "non-forgotten live biz term should still be restored cleanly: {hist_str}"
    );

    // 2) Outbound LLM prompt from Thread B (ask) must NOT leak Thread A's secret_word
    //    placeholder in chatHistory OR strategy!
    let mut ask_b = p_b.clone();
    ask_b["protocolVersion"] = json!(3);
    ask_b["mode"] = json!("ask");
    ask_b["automatic"] = json!(false);
    ask_b["requestId"] = json!("req-t21-b-ask");
    ask_b["text"] = json!("继续总结当前状态");
    assert_eq!(f.s.dispatch("companion:analyze", &ask_b)["ok"], true);
    let last_prompt = runner.last_analyze_prompt()?;
    assert!(
        !last_prompt.contains(secret_word) && !last_prompt.contains("核心里程碑"),
        "Thread B outbound prompt must filter Thread A's forgotten masked biz term in chatHistory & strategy: {last_prompt}"
    );

    // Part B: Post-restart / new Service (old Thread A random key permanently gone!).
    let secret_word2 = "重启密词W";
    let cfg2 = f.s.dispatch(
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customWords": [secret_word, safe_word, secret_word2]
                }
            }
        }),
    );
    assert_eq!(cfg2["ok"], true, "{cfg2}");
    let mut strat2 = p_a.clone();
    strat2["op"] = json!("add");
    strat2["baseRevision"] = json!(1);
    strat2["item"] = json!({"kind": "goal", "text": format!("部署{secret_word2}独立集群")});
    assert_eq!(
        f.s.dispatch("companion:strategy:apply", &strat2)["ok"],
        true
    );

    // Fresh Service simulates process restart (ephemeral SessionVault keys discarded).
    let runner_restarted = Arc::new(HookRunner::new());
    runner_restarted.set_analyze_response(Some(json!({
        "schema_version": 3,
        "type": "Final",
        "verdict": "complete",
        "text": "重启后回答",
        "suggested_reply": null,
        "refs": []
    })))?;
    let s_restarted = Service::with_scout(
        &f.root,
        runner_restarted.clone(),
        Arc::new(MockScout::ok(vec![])),
    )?;
    let mut forget_restarted = p_b.clone();
    forget_restarted["term"] = json!(secret_word2);
    assert_eq!(
        s_restarted.dispatch("companion:ledger:forget", &forget_restarted)["ok"],
        true
    );

    let mut ask_restarted = p_b.clone();
    ask_restarted["protocolVersion"] = json!(3);
    ask_restarted["mode"] = json!("ask");
    ask_restarted["automatic"] = json!(false);
    ask_restarted["requestId"] = json!("req-t21-restarted");
    ask_restarted["text"] = json!("检查重启后目标");
    assert_eq!(
        s_restarted.dispatch("companion:analyze", &ask_restarted)["ok"],
        true
    );
    let restarted_prompt = runner_restarted.last_analyze_prompt()?;
    assert!(
        !restarted_prompt.contains(secret_word2) && !restarted_prompt.contains("独立集群"),
        "post-restart forget must fail-closed on orphaned BIZ_TERM placeholder in strategy/chatHistory: {restarted_prompt}"
    );
    Ok(())
}

#[test]
fn t22_sibling_paths_enforce_project_level_forgotten_rules() -> Result<()> {
    let tab_runner = Arc::new(MockRunner::default());
    let f = Fixture::new_with_runner("t22-sibling-forget", tab_runner.clone())?;
    let secret = "禁提密语TAB9";
    let mut p_a = f.p.clone();
    p_a["threadId"] = json!("t22-a");
    let mut p_b = f.p.clone();
    p_b["threadId"] = json!("t22-b");
    f.add_dialogue("t22-a")?;
    f.add_dialogue("t22-b")?;

    // Shared strategy item contains secret.
    let mut strat = p_a.clone();
    strat["op"] = json!("add");
    strat["baseRevision"] = json!(0);
    strat["item"] = json!({"kind": "redline", "text": format!("不要泄露{secret}规则")});
    assert_eq!(f.s.dispatch("companion:strategy:apply", &strat)["ok"], true);

    // Seed a cached tab_suggestion on Thread B containing secret at current sequence.
    let st_b = f.s.dispatch("companion:thread:state", &p_b);
    let seq_b = st_b["sync"]["sequence"].as_i64().unwrap_or(1);
    let scope_b: ScopeKey = serde_json::from_value(p_b.clone())?;
    let db_path = f
        .root
        .join("companion")
        .join(brief::project_brief_key("p")?)
        .join("companion.sqlite");
    {
        let conn = Connection::open(&db_path)?;
        let payload = json!({"text": format!("下一步验证{secret}")}).to_string();
        conn.execute(
            "INSERT INTO companion_observations(\
                scope_key,kind,fingerprint,hit_count,first_sequence,last_sequence,\
                evidence_ids_json,shown_at_ms,suppressed_until_ms,status\
             ) VALUES(?1,'tab_suggestion','latest',1,?2,?2,?3,1000,0,'internal') \
             ON CONFLICT(scope_key,kind,fingerprint) DO UPDATE SET \
                first_sequence=excluded.first_sequence,last_sequence=excluded.last_sequence,evidence_ids_json=excluded.evidence_ids_json",
            rusqlite::params![scope_b.canonical()?, seq_b, payload],
        )?;
    }

    // Forget secret on Thread A!
    let mut forget_a = p_a.clone();
    forget_a["term"] = json!(secret);
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &forget_a)["ok"],
        true
    );

    // 1) companion:thread:state on Thread B must NOT return the cached tabSuggestion containing secret.
    let st_b_after = f.s.dispatch("companion:thread:state", &p_b);
    assert_eq!(st_b_after["ok"], true, "{st_b_after}");
    assert!(
        st_b_after["tabSuggestion"].is_null(),
        "thread:state on sibling Thread B must filter tabSuggestion forgotten on Thread A: {st_b_after}"
    );

    // 2) companion:tab:predict on Thread B must NOT include forgotten shared strategy item in prompt,
    //    and must drop model output if it echoes secret!
    tab_runner.set_compile_response(json!({"suggested_reply": format!("继续处理{secret}")}))?;
    let before_tab = tab_runner.compile_count()?;
    let tab_res = f.s.dispatch("companion:tab:predict", &p_b);
    assert_eq!(tab_res["ok"], true, "{tab_res}");
    assert!(
        tab_res["tabSuggestion"].is_null(),
        "tab:predict must suppress output echoing sibling-forgotten term: {tab_res}"
    );
    let tab_prompts = tab_runner
        .compile_prompts
        .lock()
        .map_err(|_| Error::Unavailable)?;
    assert!(tab_prompts.len() > before_tab);
    let tab_prompt = &tab_prompts[before_tab];
    assert!(
        !tab_prompt.contains(secret),
        "tab:predict outbound prompt on Thread B must omit strategy item forgotten on Thread A: {tab_prompt}"
    );
    Ok(())
}
