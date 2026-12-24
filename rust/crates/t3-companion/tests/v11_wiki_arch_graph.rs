use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use t3_companion::{
    Config, Error, Result, ScopeKey, Store, brief,
    config::Settings,
    runner::{self, CompanionRunner, Output},
    server::Service,
    wiki_compiler::{self, CompileMode},
};

#[derive(Default)]
struct MockRunner {
    compile_response: Mutex<Option<Value>>,
}

impl MockRunner {
    fn set_compile_response(&self, v: Value) -> Result<()> {
        *self
            .compile_response
            .lock()
            .map_err(|_| Error::Unavailable)? = Some(v);
        Ok(())
    }
}

impl CompanionRunner for MockRunner {
    fn run(&self, _: &Settings, _: &str, _: &AtomicBool) -> Result<Output> {
        Err(Error::Unavailable)
    }

    fn run_with_schema(&self, _: &Settings, _: &str, _: &Value, _: &AtomicBool) -> Result<Output> {
        let body = self
            .compile_response
            .lock()
            .map_err(|_| Error::Unavailable)?
            .clone()
            .ok_or(Error::Unavailable)?;
        Ok(Output {
            text: body.to_string(),
            usage: runner::Usage::default(),
        })
    }
}

struct Fixture {
    root: PathBuf,
    project: PathBuf,
    db: Connection,
    s: Arc<Service>,
    runner: Arc<MockRunner>,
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
    fn new(tag: &str) -> Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().canonicalize()?.join(format!(
            "v11-wiki-graph-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let project = root.join("project");
        fs::create_dir_all(project.join("hud-ui/src"))?;
        fs::create_dir_all(project.join("core/service"))?;
        fs::create_dir_all(project.join("store/sqlite"))?;
        fs::write(
            project.join("hud-ui/src/app.tsx"),
            "export const App = 1;\n",
        )?;
        fs::write(project.join("core/service/engine.rs"), "pub fn run() {}\n")?;
        fs::write(project.join("store/sqlite/repo.rs"), "pub fn save() {}\n")?;

        let path = root.join("statev2.sqlite");
        let db = Connection::open(&path)?;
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
            "INSERT INTO projection_projects VALUES('p-v11',?)",
            [project.to_string_lossy()],
        )?;
        db.execute_batch("COMMIT")?;

        let runner = Arc::new(MockRunner::default());
        let s = Arc::new(Service::new(&root, runner.clone())?);
        s.set_userdata_dir(&root);
        let id = t3_core::ProjectBinding::bind(&project)?.resolve_identity()?;
        let p = json!({
            "threadId": "t-v11",
            "projectId": "p-v11",
            "environmentId": "local",
            "worktreeId": id.worktree().worktree_id,
            "projectRoot": project,
            "statePath": path,
        });
        Ok(Self {
            root,
            project,
            db,
            s,
            runner,
            p,
        })
    }

    fn add_thread(&self, thread_id: &str, text: &str) -> Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES(?,'p-v11','{}',strftime('%Y-%m-%dT%H:%M:%fZ','now'),NULL,NULL)",
            [thread_id],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_events VALUES('thread',?,1)",
            [thread_id],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?,'m1','assistant',json_object('text',?),1000,0)",
            [thread_id, text],
        )?;
        self.db.execute_batch("COMMIT")?;
        Ok(())
    }

    fn wiki_get(&self) -> Value {
        self.s.dispatch("companion:wiki:get", &self.p)
    }

    fn wiki_compile(&self) -> Value {
        self.s.dispatch("companion:wiki:compile", &self.p)
    }

    fn companion_db_path(&self) -> Result<PathBuf> {
        Ok(self
            .root
            .join("companion")
            .join(brief::project_brief_key("p-v11")?)
            .join("companion.sqlite"))
    }
}

fn assert_graph_invariants(graph: &Value) -> Result<()> {
    let layers = graph["layers"].as_array().ok_or(Error::Invalid)?;
    assert!((1..=4).contains(&layers.len()), "layers len: {graph}");
    let layer_ids: HashSet<&str> = layers.iter().filter_map(|l| l["id"].as_str()).collect();

    let nodes = graph["nodes"].as_array().ok_or(Error::Invalid)?;
    assert!((1..=9).contains(&nodes.len()), "nodes len: {graph}");
    let mut node_ids = HashSet::new();
    for node in nodes {
        let id = node["id"].as_str().ok_or(Error::Invalid)?;
        assert!(node_ids.insert(id), "duplicate node id {id}");
        let lid = node["layerId"].as_str().ok_or(Error::Invalid)?;
        assert!(layer_ids.contains(lid), "invalid layerId {lid}");
        let col = node["column"].as_u64().ok_or(Error::Invalid)?;
        assert!(col <= 2, "column out of range: {col}");
        let pct = node["completionPct"].as_u64().ok_or(Error::Invalid)?;
        assert!(pct <= 100, "completionPct out of range: {pct}");
        let status = node["status"].as_str().ok_or(Error::Invalid)?;
        assert!(
            matches!(status, "done" | "wip" | "risk"),
            "invalid status: {status}"
        );
        for anchor in node["anchors"].as_array().ok_or(Error::Invalid)? {
            let p = anchor["path"].as_str().ok_or(Error::Invalid)?;
            assert!(!p.starts_with('/') && !p.starts_with('\\'), "abs path: {p}");
            assert!(!p.contains(".."), "traversal path: {p}");
            assert!(!p.contains(':'), "drive/scheme path: {p}");
        }
    }

    let flows = graph["flows"].as_array().ok_or(Error::Invalid)?;
    assert!(flows.len() <= 3, "flows len: {graph}");
    let flow_ids: HashSet<&str> = flows.iter().filter_map(|f| f["id"].as_str()).collect();

    let edges = graph["edges"].as_array().ok_or(Error::Invalid)?;
    assert!(edges.len() <= 16, "edges len: {graph}");
    for edge in edges {
        let from = edge["from"].as_str().ok_or(Error::Invalid)?;
        let to = edge["to"].as_str().ok_or(Error::Invalid)?;
        assert_ne!(from, to, "self-loop edge: {edge}");
        assert!(node_ids.contains(from), "dangling from: {edge}");
        assert!(node_ids.contains(to), "dangling to: {edge}");
        for fid in edge["flowIds"].as_array().ok_or(Error::Invalid)? {
            let fid_s = fid.as_str().ok_or(Error::Invalid)?;
            assert!(flow_ids.contains(fid_s), "dangling flowId: {edge}");
        }
    }
    Ok(())
}

#[test]
fn cold_start_derives_graph_and_handoff_without_polluting_docs_or_disk() -> Result<()> {
    let f = Fixture::new("cold")?;
    f.add_thread("t-v11", "已完成前端入口与核心服务骨架搭建。")?;

    let status = f.s.dispatch("companion:status", &json!({}));
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["features"]["wikiGraph"], true, "{status}");

    let res = f.wiki_get();
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(res["docs"].as_array().map(Vec::len), Some(6), "{res}");

    // Deterministic across consecutive reads
    assert_eq!(res, f.wiki_get());

    // Disk export contains strictly the 6 markdown files
    let wiki_dir = PathBuf::from(res["wikiDir"].as_str().ok_or(Error::Invalid)?);
    let mut disk_files: Vec<String> = fs::read_dir(&wiki_dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    disk_files.sort();
    assert_eq!(
        disk_files,
        vec![
            "boundaries.md",
            "index.md",
            "log.md",
            "overview.md",
            "progress.md",
            "requirements.md",
        ]
    );

    let graph = &res["architectureGraph"];
    assert_eq!(graph["source"], "derived", "{graph}");
    assert_graph_invariants(graph)?;
    assert!(
        !graph["edges"].as_array().ok_or(Error::Invalid)?.is_empty(),
        "expected derived edges: {graph}"
    );
    assert!(
        !graph["flows"].as_array().ok_or(Error::Invalid)?.is_empty(),
        "expected derived flows: {graph}"
    );

    let handoff = &res["handoffBrief"];
    assert_eq!(handoff["source"], "derived", "{handoff}");
    assert!(
        !handoff["oneLiner"].as_str().unwrap_or_default().is_empty(),
        "{handoff}"
    );
    assert!(handoff["redlines"].is_array(), "{handoff}");
    assert!(
        !handoff["aiHandoffMd"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{handoff}"
    );
    Ok(())
}

#[test]
fn llm_compile_persists_graph_and_handoff_and_strips_dangling_and_unsafe_paths() -> Result<()> {
    let f = Fixture::new("llm-roundtrip")?;
    f.add_thread("t-v11", "请整理完整架构动线图谱与项目交接说明。")?;

    f.runner.set_compile_response(json!({
        "requirements_md": "# 需求规格\n### 核心目标\n打造三层清晰、可快速接手的订单协作平台。\n### 需求清单\n- [已实现] 交互面板提交任务\n- [进行中] 引擎自动回流状态\n### 明确边界与禁区\n- 严禁清空历史流水\n### 待拍板与隐含缺口\n- 待确认发布时间",
        "overview_md": "# 概览与目标\n## 1. 交互入口\n承接用户操作。\n## 2. 核心编排\n处理核心状态机。\n## 3. 私有存储\n落盘持久化。",
        "boundaries_md": "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n- 清理订单时 → 严禁清空历史流水",
        "progress_md": "# 当前进度与待办\n- 已打通核心主链路与回流闭环。",
        "log_summary": "完成架构图谱与交接包编译",
        "lint_alert": null,
        "architecture_graph": {
            "summary": "三层分层架构，支持主链路分叉与状态回流闭环。",
            "layers": [
                { "id": "L1", "label": "交互与入口", "order": 0 },
                { "id": "L2", "label": "核心业务与编排", "order": 1 },
                { "id": "L3", "label": "数据存储与外部依赖", "order": 2 }
            ],
            "nodes": [
                {
                    "id": "n1",
                    "title": "交互入口面板",
                    "subtitle": "承接指令与状态展示",
                    "layerId": "L1",
                    "column": 0,
                    "status": "done",
                    "completionPct": 100,
                    "idea": "统一收敛前端用户动作并实时展示进度。",
                    "redlines": ["严禁绕过校验直接改库"],
                    "anchors": [
                        { "path": "hud-ui/src/app.tsx", "role": "主界面入口" },
                        { "path": "../etc/passwd", "role": "越界穿越应被丢弃" },
                        { "path": "/etc/hosts", "role": "绝对路径应被丢弃" },
                        { "path": "C:\\Windows\\system.ini", "role": "盘符路径应被丢弃" }
                    ]
                },
                {
                    "id": "n2",
                    "title": "核心编排引擎",
                    "subtitle": "业务调度与规则校验",
                    "layerId": "L2",
                    "column": 0,
                    "status": "wip",
                    "completionPct": 75,
                    "idea": "编排请求分叉到存储与审计分支。",
                    "redlines": ["严禁清空历史流水"],
                    "anchors": [
                        { "path": "core/service/engine.rs", "role": "核心调度器" }
                    ]
                },
                {
                    "id": "n3",
                    "title": "私有状态库",
                    "subtitle": "SQLite 持久化",
                    "layerId": "L3",
                    "column": 0,
                    "status": "done",
                    "completionPct": 90,
                    "idea": "单事务落盘并回流最新状态。",
                    "redlines": [],
                    "anchors": [
                        { "path": "store/sqlite/repo.rs", "role": "存储层实现" }
                    ]
                },
                {
                    "id": "n4",
                    "title": "审计通知分支",
                    "subtitle": "异步记录与告警",
                    "layerId": "L3",
                    "column": 1,
                    "status": "wip",
                    "completionPct": 50,
                    "idea": "分叉记录关键边界审计事件。",
                    "redlines": [],
                    "anchors": []
                }
            ],
            "edges": [
                { "id": "e1", "from": "n1", "to": "n2", "verb": "派发任务", "flowIds": ["f1"], "feedback": false },
                { "id": "e2", "from": "n2", "to": "n3", "verb": "事务落盘", "flowIds": ["f1"], "feedback": false },
                { "id": "e3", "from": "n2", "to": "n4", "verb": "分叉审计", "flowIds": ["f1"], "feedback": false },
                { "id": "e4", "from": "n3", "to": "n2", "verb": "状态回流", "flowIds": ["f1"], "feedback": true },
                { "id": "e_self", "from": "n2", "to": "n2", "verb": "自环应丢弃", "flowIds": ["f1"], "feedback": false },
                { "id": "e_dangling", "from": "n2", "to": "n999", "verb": "悬空边应丢弃", "flowIds": ["f1"], "feedback": false }
            ],
            "flows": [
                { "id": "f1", "label": "订单处理主链路", "summary": "入口派发→核心编排→分叉落盘与审计→状态回流" }
            ]
        },
        "handoff_brief": {
            "oneLiner": "三层清晰、可快速接手的订单协作平台，当前已完成核心链路。",
            "branch": "main",
            "overallCompletionPct": 80,
            "mainFlows": ["订单处理主链路：入口派发到核心编排并分叉落盘与审计"],
            "doneSummary": ["交互面板提交任务", "私有状态库落盘"],
            "nextSteps": ["补齐审计通知分支单测"],
            "redlines": ["严禁清空历史流水"],
            "aiHandoffMd": "# 项目交接包\n请严守历史流水不可清空红线，继续推进审计分支。"
        }
    }))?;

    let compiled_res = f.wiki_compile();
    assert_eq!(compiled_res["ok"], true, "{compiled_res}");
    assert_eq!(compiled_res["compiledByLlm"], true, "{compiled_res}");
    assert_eq!(compiled_res["docs"].as_array().map(Vec::len), Some(6));

    // Read back via wiki::refresh (companion:wiki:get)
    let refreshed = f.wiki_get();
    assert_eq!(refreshed["ok"], true, "{refreshed}");
    assert_eq!(refreshed["docs"].as_array().map(Vec::len), Some(6));

    let graph = &refreshed["architectureGraph"];
    assert_eq!(graph["source"], "llm", "{graph}");
    assert_graph_invariants(graph)?;

    let edges = graph["edges"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(
        edges.len(),
        4,
        "dangling & self-loop must be stripped: {graph}"
    );
    assert!(
        edges
            .iter()
            .any(|e| e["feedback"] == true && e["from"] == "n3" && e["to"] == "n2"),
        "feedback edge must be preserved: {graph}"
    );
    let n1_anchors = graph["nodes"][0]["anchors"]
        .as_array()
        .ok_or(Error::Invalid)?;
    assert_eq!(
        n1_anchors.len(),
        1,
        "unsafe paths must be stripped: {graph}"
    );
    assert_eq!(n1_anchors[0]["path"], "hud-ui/src/app.tsx");

    let handoff = &refreshed["handoffBrief"];
    assert_eq!(handoff["source"], "llm", "{handoff}");
    assert_eq!(handoff["overallCompletionPct"], 80);
    assert!(
        handoff["aiHandoffMd"]
            .as_str()
            .unwrap_or_default()
            .contains("项目交接包")
    );

    // Ensure disk only has the original 6 .md files
    let wiki_dir = PathBuf::from(refreshed["wikiDir"].as_str().ok_or(Error::Invalid)?);
    let md_count = fs::read_dir(&wiki_dir)?.count();
    assert_eq!(md_count, 6, "private slugs must never export .md files");
    Ok(())
}

#[test]
fn legacy_six_field_llm_output_is_fully_compatible_and_degrades_to_derived() -> Result<()> {
    let f = Fixture::new("legacy6")?;
    f.add_thread("t-v11", "兼容旧版六字段输出。")?;

    let legacy_json = json!({
        "requirements_md": "# 需求规格\n### 核心目标\n验证旧六字段兼容性。\n### 需求清单\n- [已实现] 基础同步\n### 明确边界与禁区\n- 不破坏历史表\n### 待拍板与隐含缺口\n- 无",
        "overview_md": "# 概览与目标\n## 1. 基础服务\n负责核心逻辑。",
        "boundaries_md": "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n- 变更结构时 → 不破坏历史表",
        "progress_md": "# 当前进度与待办\n- 已完成基础同步。",
        "log_summary": "旧版六字段输出测试",
        "lint_alert": null
    });

    // Direct verify_and_finalize unit check
    let mut mem_store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p-v11", "w-v11", "t-v11")?;
    let evidence = wiki_compiler::collect_evidence(
        &mut mem_store,
        &scope,
        Some(&f.project),
        &f.root,
        None,
        CompileMode::Compile,
        Some(1),
    )?;
    let compiled = wiki_compiler::verify_and_finalize(
        &mut mem_store,
        &scope,
        CompileMode::Compile,
        &evidence,
        &legacy_json.to_string(),
        1,
    )?;
    assert!(compiled.architecture_graph_json.is_none());
    assert!(compiled.handoff_brief_json.is_none());

    // End-to-end compile via Service degrades cleanly to derived
    f.runner.set_compile_response(legacy_json)?;
    let res = f.wiki_compile();
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(res["compiledByLlm"], true, "{res}");
    assert_eq!(res["architectureGraph"]["source"], "derived", "{res}");
    assert_eq!(res["handoffBrief"]["source"], "derived", "{res}");
    assert_graph_invariants(&res["architectureGraph"])?;
    Ok(())
}

#[test]
fn secrets_and_forgotten_terms_are_scrubbed_from_graph_handoff_and_sqlite() -> Result<()> {
    let f = Fixture::new("scrub")?;
    f.add_thread("t-v11", "整理核心服务与交接包。")?;

    let fake_secret = ["sk", "proj", "1234567890abcdef1234567890abcdef1234"].join("-");
    let codeword = "星辰绝密代号";

    // Pre-add a forgotten term before verify_and_finalize
    let mut pre_forget = f.p.clone();
    pre_forget["term"] = json!("预先遗忘暗语");
    assert_eq!(
        f.s.dispatch("companion:ledger:forget", &pre_forget)["ok"],
        true
    );

    f.runner.set_compile_response(json!({
        "requirements_md": format!("# 需求规格\n### 核心目标\n守护核心业务并记录 {codeword}。\n### 需求清单\n- [已实现] 核心服务\n### 明确边界与禁区\n- 不泄露密钥\n### 待拍板与隐含缺口\n- 无"),
        "overview_md": "# 概览与目标\n## 1. 核心服务\n执行主流程。",
        "boundaries_md": "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n- 输出日志时 → 严禁泄露密钥",
        "progress_md": "# 当前进度与待办\n- 核心服务正常运行。",
        "log_summary": "完成图谱编译",
        "lint_alert": null,
        "architecture_graph": {
            "summary": "核心服务架构图谱",
            "layers": [
                { "id": "L1", "label": "交互与入口", "order": 0 },
                { "id": "L2", "label": "核心业务与编排", "order": 1 }
            ],
            "nodes": [
                {
                    "id": "n_safe",
                    "title": "稳定网关",
                    "subtitle": "对外入口",
                    "layerId": "L1",
                    "column": 0,
                    "status": "done",
                    "completionPct": 100,
                    "idea": "承接请求并转交编排。",
                    "redlines": [format!("禁止暴露 {fake_secret}"), format!("保护 {codeword} 模块")],
                    "anchors": [{ "path": "hud-ui/src/app.tsx", "role": "入口" }]
                },
                {
                    "id": "n_secret",
                    "title": format!("含密钥节点 {fake_secret}"),
                    "subtitle": "应被整节点剔除",
                    "layerId": "L2",
                    "column": 0,
                    "status": "risk",
                    "completionPct": 10,
                    "idea": "含密钥",
                    "redlines": [],
                    "anchors": []
                },
                {
                    "id": "n_preforget",
                    "title": "预先遗忘暗语节点",
                    "subtitle": "应被整节点剔除",
                    "layerId": "L2",
                    "column": 1,
                    "status": "wip",
                    "completionPct": 20,
                    "idea": "预先遗忘暗语",
                    "redlines": [],
                    "anchors": []
                },
                {
                    "id": "n_codeword",
                    "title": format!("{codeword} 调度器"),
                    "subtitle": "事后遗忘应被剥离",
                    "layerId": "L2",
                    "column": 2,
                    "status": "wip",
                    "completionPct": 60,
                    "idea": format!("处理 {codeword} 相关业务"),
                    "redlines": [],
                    "anchors": [{ "path": "core/service/engine.rs", "role": "核心" }]
                }
            ],
            "edges": [
                { "id": "e1", "from": "n_safe", "to": "n_codeword", "verb": "派发", "flowIds": ["f1"], "feedback": false },
                { "id": "e2", "from": "n_safe", "to": "n_secret", "verb": "级联清理", "flowIds": ["f1"], "feedback": false }
            ],
            "flows": [
                { "id": "f1", "label": "主链路", "summary": "入口到核心" }
            ]
        },
        "handoff_brief": {
            "oneLiner": format!("交付 {codeword} 核心调度系统"),
            "branch": "main",
            "overallCompletionPct": 70,
            "mainFlows": ["入口到核心调度"],
            "doneSummary": ["稳定网关上线"],
            "nextSteps": [format!("排查 {fake_secret} 配置")],
            "redlines": ["严禁泄露密钥"],
            "aiHandoffMd": format!("# 交接\n- 保留行：稳定网关\n- 密钥行：{fake_secret}\n- 暗语行：预先遗忘暗语\n- 密语行：{codeword}")
        }
    }))?;

    let compiled = f.wiki_compile();
    assert_eq!(compiled["ok"], true, "{compiled}");
    let compiled_str = compiled.to_string();
    assert!(
        !compiled_str.contains(&fake_secret),
        "secret leaked: {compiled}"
    );
    assert!(
        !compiled_str.contains("预先遗忘暗语"),
        "pre-forgotten term leaked: {compiled}"
    );
    assert_graph_invariants(&compiled["architectureGraph"])?;

    // Now forget codeword AFTER persistence -> scrub_forgotten must purge it from SQLite and refresh
    let mut forget_req = f.p.clone();
    forget_req["term"] = json!(codeword);
    let forget_res = f.s.dispatch("companion:ledger:forget", &forget_req);
    assert_eq!(forget_res["ok"], true, "{forget_res}");

    // Verify SQLite companion_wiki_docs has zero rows containing codeword
    let conn = Connection::open(f.companion_db_path()?)?;
    let leaked_rows: i64 = conn.query_row(
        "SELECT count(*) FROM companion_wiki_docs WHERE instr(body_md, ?1) > 0",
        [codeword],
        |r| r.get(0),
    )?;
    assert_eq!(
        leaked_rows, 0,
        "codeword remained in companion_wiki_docs after scrub_forgotten"
    );

    // Refresh must also never leak codeword
    let after = f.wiki_get();
    assert_eq!(after["ok"], true, "{after}");
    assert!(
        !after["architectureGraph"].to_string().contains(codeword),
        "graph leaked codeword: {after}"
    );
    assert!(
        !after["handoffBrief"].to_string().contains(codeword),
        "handoff leaked codeword: {after}"
    );
    assert_graph_invariants(&after["architectureGraph"])?;
    Ok(())
}

#[test]
fn remote_session_wiki_get_returns_null_graph_and_handoff() -> Result<()> {
    let f = Fixture::new("remote")?;
    let remote_env_req = json!({
        "threadId": "t-remote",
        "projectId": "p-v11",
        "environmentId": "ssh-remote-box",
        "worktreeId": "wt-remote",
    });
    let res1 = f.s.dispatch("companion:wiki:get", &remote_env_req);
    assert_eq!(res1["ok"], true, "{res1}");
    assert_eq!(res1["docs"], json!([]));
    assert_eq!(res1["architectureGraph"], Value::Null, "{res1}");
    assert_eq!(res1["handoffBrief"], Value::Null, "{res1}");

    let mut remote_flag_req = f.p.clone();
    remote_flag_req["remote"] = json!(true);
    let res2 = f.s.dispatch("companion:wiki:get", &remote_flag_req);
    assert_eq!(res2["ok"], true, "{res2}");
    assert_eq!(res2["docs"], json!([]));
    assert_eq!(res2["architectureGraph"], Value::Null, "{res2}");
    assert_eq!(res2["handoffBrief"], Value::Null, "{res2}");
    assert!(
        !f.companion_db_path()?.exists(),
        "remote request must not create local shard DB"
    );
    Ok(())
}

#[test]
fn version_invariants_remain_at_three() -> Result<()> {
    let f = Fixture::new("versions")?;
    f.add_thread("t-v11", "检查版本不变量。")?;
    let res = f.wiki_get();
    assert_eq!(res["ok"], true, "{res}");

    let status = f.s.dispatch("companion:status", &json!({}));
    assert_eq!(status["protocolVersion"], 3, "{status}");
    assert_eq!(status["schemaVersion"], 3, "{status}");

    let conn = Connection::open(f.companion_db_path()?)?;
    let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(user_version, 3);
    Ok(())
}

fn assert_strict_runner_schema(schema: &Value, path: &str) -> Result<()> {
    match schema {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("object") {
                assert_eq!(
                    map.get("additionalProperties"),
                    Some(&Value::Bool(false)),
                    "object at {path} must set `additionalProperties: false`"
                );
                let props = map
                    .get("properties")
                    .and_then(Value::as_object)
                    .ok_or(Error::Invalid)?;
                let req = map
                    .get("required")
                    .and_then(Value::as_array)
                    .ok_or(Error::Invalid)?;
                let prop_keys: HashSet<&str> = props.keys().map(String::as_str).collect();
                let mut req_keys = HashSet::with_capacity(req.len());
                for entry in req {
                    req_keys.insert(entry.as_str().ok_or(Error::Invalid)?);
                }
                assert_eq!(
                    req_keys.len(),
                    req.len(),
                    "duplicate required keys at {path}"
                );
                assert_eq!(
                    prop_keys, req_keys,
                    "object at {path} must list every property in `required`"
                );
            }
            for (k, child) in map {
                assert_strict_runner_schema(child, &format!("{path}.{k}"))?;
            }
        }
        Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                assert_strict_runner_schema(child, &format!("{path}[{idx}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[test]
fn wiki_compile_schema_is_strict_recursively_for_output_schema_runners() -> Result<()> {
    let schema = wiki_compiler::wiki_compile_schema();
    assert_strict_runner_schema(&schema, "$")?;

    // LLM input schema must not expose server-owned `source` field on graph/handoff.
    let graph_obj = &schema["properties"]["architecture_graph"]["anyOf"][1];
    assert!(
        graph_obj["properties"].get("source").is_none(),
        "architecture_graph schema must not ask LLM for `source`: {graph_obj}"
    );
    let handoff_obj = &schema["properties"]["handoff_brief"]["anyOf"][1];
    assert!(
        handoff_obj["properties"].get("source").is_none(),
        "handoff_brief schema must not ask LLM for `source`: {handoff_obj}"
    );
    Ok(())
}

#[test]
fn build_prompt_spells_out_nested_graph_and_handoff_field_contract() -> Result<()> {
    let f = Fixture::new("prompt-contract")?;
    let mut mem_store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p-v11", "w-v11", "t-v11")?;
    let evidence = wiki_compiler::collect_evidence(
        &mut mem_store,
        &scope,
        Some(&f.project),
        &f.root,
        None,
        CompileMode::Compile,
        Some(1),
    )?;
    let prompt = wiki_compiler::build_prompt(&evidence);
    for needle in [
        "architecture_graph",
        "layers",
        "order",
        "layerId",
        "column",
        "completionPct",
        "anchors",
        "path",
        "role",
        "edges",
        "from",
        "to",
        "verb",
        "flowIds",
        "feedback",
        "flows",
        "handoff_brief",
        "oneLiner",
        "overallCompletionPct",
        "mainFlows",
        "doneSummary",
        "nextSteps",
        "redlines",
        "aiHandoffMd",
    ] {
        assert!(
            prompt.contains(needle),
            "build_prompt missing required nested contract token `{needle}`"
        );
    }
    Ok(())
}

#[test]
fn anchor_paths_reject_denied_secret_files_tilde_backslash_and_dot_segments() -> Result<()> {
    let f = Fixture::new("anchor-hardening")?;
    let mut mem_store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p-v11", "w-v11", "t-v11")?;
    let evidence = wiki_compiler::collect_evidence(
        &mut mem_store,
        &scope,
        Some(&f.project),
        &f.root,
        None,
        CompileMode::Compile,
        Some(1),
    )?;
    let payload = json!({
        "requirements_md": "# 需求规格\n### 核心目标\n加固锚点路径校验。",
        "overview_md": "# 概览与目标\n## 1. 核心模块\n安全锚点。",
        "boundaries_md": "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n- 导出路径时 → 严禁暴露敏感文件",
        "progress_md": "# 当前进度与待办\n- 进行中。",
        "log_summary": "测试锚点安全校验",
        "lint_alert": null,
        "architecture_graph": {
            "summary": "安全锚点测试",
            "layers": [{ "id": "L1", "label": "核心", "order": 0 }],
            "nodes": [
                {
                    "id": "n1",
                    "title": "核心节点",
                    "subtitle": "安全路径校验",
                    "layerId": "L1",
                    "column": 0,
                    "status": "wip",
                    "completionPct": 50,
                    "idea": "只保留合法相对代码路径。",
                    "redlines": [],
                    "anchors": [
                        { "path": "~/.ssh/id_rsa", "role": "tilde secret" },
                        { "path": "foo\\bar", "role": "backslash" },
                        { "path": ".env", "role": "dotenv" },
                        { "path": ".env.production", "role": "dotenv prod" },
                        { "path": ".git/config", "role": "git config" },
                        { "path": "src/./a.rs", "role": "dot segment" },
                        { "path": "src//a.rs", "role": "empty segment" },
                        { "path": "certs/server.pem", "role": "pem key" },
                        { "path": "rust/crates/t3-companion/src/wiki.rs", "role": "合法源码锚点" }
                    ]
                },
                {
                    "id": "n2",
                    "title": "下游节点",
                    "subtitle": "测试 source/target 别名",
                    "layerId": "L1",
                    "column": 1,
                    "status": "done",
                    "completionPct": 100,
                    "idea": "兼容边别名。",
                    "redlines": [],
                    "anchors": []
                }
            ],
            "edges": [
                { "id": "e_alias", "source": "n1", "target": "n2", "verb": "调用", "flowIds": [], "feedback": false }
            ],
            "flows": []
        },
        "handoff_brief": null
    });
    let compiled = wiki_compiler::verify_and_finalize(
        &mut mem_store,
        &scope,
        CompileMode::Compile,
        &evidence,
        &payload.to_string(),
        1,
    )?;
    let graph_str = compiled.architecture_graph_json.ok_or(Error::Invalid)?;
    let graph: Value = serde_json::from_str(&graph_str)?;
    let anchors = graph["nodes"][0]["anchors"]
        .as_array()
        .ok_or(Error::Invalid)?;
    assert_eq!(anchors.len(), 1, "denied anchor paths leaked: {graph}");
    assert_eq!(anchors[0]["path"], "rust/crates/t3-companion/src/wiki.rs");

    // Verify source/target alias on RawGraphEdge normalized to canonical from/to
    let edges = graph["edges"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(edges.len(), 1, "edge alias failed: {graph}");
    assert_eq!(edges[0]["from"], "n1");
    assert_eq!(edges[0]["to"], "n2");
    Ok(())
}

#[test]
fn connect_mirror_project_json_preserves_sanitized_graph_and_handoff_and_scrubs_forgotten()
-> Result<()> {
    let f = Fixture::new("mirror-sync")?;
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "mirror@t3.local"],
        &["config", "user.name", "T3MirrorTest"],
        &["add", "hud-ui/src/app.tsx"],
        &["commit", "-qm", "init"],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&f.project)
            .env("HOME", &f.root)
            .status()?;
        assert!(status.success(), "git {args:?} failed");
    }
    f.add_thread("t-v11", "同步镜像架构图谱与交接包。")?;

    let codeword = "玄冰镜像密词";
    f.runner.set_compile_response(json!({
        "requirements_md": format!("# 需求规格\n### 核心目标\n镜像同步 {codeword} 架构视图。"),
        "overview_md": "# 概览与目标\n## 1. 镜像服务\n同步图谱。",
        "boundaries_md": "# 红线与边界\n### 老板大白话规则（触发 → 动作）\n- 同步镜像时 → 严禁泄露密词",
        "progress_md": "# 当前进度与待办\n- 已完成。",
        "log_summary": "镜像编译",
        "lint_alert": null,
        "architecture_graph": {
            "summary": "镜像图谱概览",
            "layers": [{ "id": "L1", "label": "入口", "order": 0 }, { "id": "L2", "label": "编排", "order": 1 }],
            "nodes": [
                {
                    "id": "n1",
                    "title": "稳定镜像入口",
                    "subtitle": "安全节点",
                    "layerId": "L1",
                    "column": 0,
                    "status": "done",
                    "completionPct": 100,
                    "idea": "镜像安全保留。",
                    "redlines": [],
                    "anchors": [{ "path": "hud-ui/src/app.tsx", "role": "入口" }]
                },
                {
                    "id": "n2",
                    "title": format!("{codeword} 节点"),
                    "subtitle": "遗忘后应剥离",
                    "layerId": "L2",
                    "column": 0,
                    "status": "wip",
                    "completionPct": 50,
                    "idea": format!("含 {codeword}"),
                    "redlines": [],
                    "anchors": []
                }
            ],
            "edges": [
                { "id": "e1", "from": "n1", "to": "n2", "verb": "触发", "flowIds": ["f1"], "feedback": false }
            ],
            "flows": [
                { "id": "f1", "label": "镜像主链路", "summary": "同步到远端只读视图" }
            ]
        },
        "handoff_brief": {
            "oneLiner": format!("镜像交接一页纸（{codeword}）"),
            "branch": "main",
            "overallCompletionPct": 85,
            "mainFlows": ["镜像主链路"],
            "doneSummary": ["稳定镜像入口"],
            "nextSteps": ["推进远端展示"],
            "redlines": ["严禁泄露密词"],
            "aiHandoffMd": format!("# 镜像交接\n- 安全保留行\n- 含 {codeword} 应被剥离")
        }
    }))?;

    let compiled = f.wiki_compile();
    assert_eq!(compiled["ok"], true, "{compiled}");
    f.s.wait_for_connect_mirrors();

    let proj_file = f.project.join(".t3-hub/companion/project.json");
    assert!(proj_file.is_file(), "project.json must be materialized");
    let proj: Value = serde_json::from_str(&fs::read_to_string(&proj_file)?)?;
    assert_eq!(
        proj["wiki"]["architectureGraph"]["source"], "llm",
        "project.json wiki missing architectureGraph: {proj}"
    );
    assert_eq!(
        proj["wiki"]["handoffBrief"]["source"], "llm",
        "project.json wiki missing handoffBrief: {proj}"
    );
    assert_graph_invariants(&proj["wiki"]["architectureGraph"])?;

    // Forget codeword and verify project.json mirror is immediately scrubbed
    let mut forget = f.p.clone();
    forget["term"] = json!(codeword);
    assert_eq!(f.s.dispatch("companion:ledger:forget", &forget)["ok"], true);
    f.s.wait_for_connect_mirrors();

    let after_raw = fs::read_to_string(&proj_file)?;
    assert!(
        !after_raw.contains(codeword),
        "project.json leaked forgotten codeword: {after_raw}"
    );
    let after: Value = serde_json::from_str(&after_raw)?;
    assert!(
        after["wiki"].get("architectureGraph").is_some(),
        "project.json wiki must retain architectureGraph key: {after}"
    );
    assert!(
        after["wiki"].get("handoffBrief").is_some(),
        "project.json wiki must retain handoffBrief key: {after}"
    );
    Ok(())
}
