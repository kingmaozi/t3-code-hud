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
    assert_eq!(wiki_compiler::PROMPT_VERSION, "plain-boss-v3-fullscan");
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
