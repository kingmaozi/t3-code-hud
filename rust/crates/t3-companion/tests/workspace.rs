use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, atomic::AtomicBool},
};
use t3_companion::{
    config::Settings,
    protocol::{Analysis, AnalyzeMode},
    runner::{CompanionRunner, Output, Usage},
    workspace::*,
    *,
};

struct Fixture(PathBuf);
impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let path = std::env::temp_dir()
            .canonicalize()?
            .join(format!("m5-{name}-{}", std::process::id()));
        fs::create_dir(&path)?;
        fs::create_dir(path.join("project"))?;
        Ok(Self(path))
    }
    fn root(&self) -> PathBuf {
        self.0.join("project")
    }
    fn git(&self, args: &[&str]) -> Result<()> {
        let out = Command::new("git")
            .current_dir(self.root())
            .env_clear()
            .env("HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn local() -> Result<ScopeKey> {
    ScopeKey::new("local", "p", "w", "t")
}

#[test]
fn safe_tree_and_bounded_utf8_reads() -> Result<()> {
    let f = Fixture::new("tree")?;
    let root = f.root();
    for name in [
        ".git",
        "node_modules",
        "target",
        "src/deeper",
        "Dist",
        "BUILD",
        ".next",
        ".nuxt",
        ".venv",
        "venv",
        "__pycache__",
        ".cache",
        ".turbo",
    ] {
        fs::create_dir_all(root.join(name))?;
    }
    fs::write(root.join("src/deeper/hidden"), "hidden")?;
    fs::write(root.join("src/read"), "甲乙丙")?;
    fs::write(root.join("a"), "")?;
    fs::write(f.0.join("outside"), "hidden")?;
    symlink(f.0.join("outside"), root.join("link"))?;
    symlink(&f.0, root.join("alias"))?;
    for path in [
        ".env",
        ".ENV.local",
        "a.pem",
        "foo.KEY",
        "a.p12",
        "file.pfx",
        "a.jks",
        "test.keystore",
        "id_rsa.pub",
        "myID_ED25519",
        ".npmrc",
        ".netrc",
        ".pypirc",
        "credentials.json",
        "Secrets.md",
        "xSecretx.YaMl",
        "mysecret.toml",
        "db.sqlite",
        "db.sqlite-wal",
        "a.db",
        "a.db-shm",
    ] {
        fs::write(root.join(path), "hidden")?;
        assert!(read_project_file(&root, path, 0, 20).is_err(), "{path}");
    }
    for path in [
        "../outside",
        "/etc/hosts",
        "src/../a",
        "a//b",
        "~",
        "a:b",
        "a\\b",
        "a\n",
        "link",
        "alias/outside",
        "src",
        "target/file",
    ] {
        assert!(read_project_file(&root, path, 0, 20).is_err(), "{path}");
    }
    for path in ["alias", "../", "target", "/", "src/.."] {
        assert!(list_project_dir(&root, path, 50).is_err());
    }
    assert_eq!(list_project_dir(&root, "", 1)?, ["a"]);
    let scope = local()?;
    let ws = Workspace::local(&scope, &root, &f.0, &f.0).ok_or(Error::Invalid)?;
    let ctx = ws.context()?;
    assert_eq!(ctx.tree, ["a", "src/", "src/deeper/", "src/read"]);
    assert!(ctx.git.is_none());
    assert_eq!(
        read_project_file(&root, "src/read", 0, 4)?,
        ("甲".into(), true)
    );
    assert_eq!(
        read_project_file(&root, "src/read", 3, 6)?,
        ("乙丙".into(), false)
    );
    for bytes in [vec![0], vec![255], vec![b'x'; (2 << 20) + 1]] {
        fs::write(root.join("bad"), bytes)?;
        assert!(read_project_file(&root, "bad", 0, 1).is_err());
    }
    for n in 0..100 {
        fs::write(root.join(format!("x{n}")), "")?;
    }
    assert_eq!(ws.context()?.tree.len(), 80);
    Ok(())
}

#[test]
fn plan_priority_and_siblings_without_message_table() -> Result<()> {
    let f = Fixture::new("plan")?;
    let root = f.root();
    let plans = f.0.join("task-plans");
    fs::create_dir(&plans)?;
    for (id, thread, project, date) in [
        ("first", "t", &root, 1),
        ("second", "u", &root, 2),
        ("last", "v", &root, 3),
        ("other", "t", &f.0, 4),
    ] {
        let mut steps = vec![json!({"text":"one","status":"completed","private":"excluded"}); 21];
        steps.push(json!({"text":"two","status":"pending"}));
        fs::write(plans.join(format!("{id}.json")),json!({"threadId":thread,"projectRoot":project,"title":id,"updatedAt":format!("2026-01-0{date}T00:00:00Z"),"steps":steps}).to_string())?;
    }
    symlink(plans.join("last.json"), plans.join("link.json"))?;
    let path = f.0.join("statev2.sqlite");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,title TEXT,project_id TEXT,updated_at TEXT,deleted_at TEXT,archived_at TEXT) STRICT;
    CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT,requested_at TEXT,ordinal INTEGER) STRICT;
    INSERT INTO orchestration_v2_projection_threads VALUES ('t','self','p','1',NULL,NULL),('s','sibling','p','2',NULL,NULL),('z','private','other','3',NULL,NULL),('d','deleted','p','4','4',NULL),('a','archived','p','5',NULL,'5');
    INSERT INTO orchestration_v2_projection_runs VALUES ('s','completed','1',1),('s','running','1',2);")?;
    drop(db);
    let scope = local()?;
    let ws = Workspace::local(&scope, &root, &f.0, &path).ok_or(Error::Invalid)?;
    let ctx = ws.context()?;
    let plan = ctx.plan.ok_or(Error::Invalid)?;
    assert_eq!(plan.title, "first");
    assert_eq!((plan.completed, plan.total, plan.steps.len()), (21, 22, 20));
    assert!(!serde_json::to_string(&plan)?.contains("excluded"));
    assert_eq!(
        json!(ctx.sibling_threads),
        json!([{"threadId":"s","title":"sibling","updatedAt":"2","status":"running"}])
    );
    fs::remove_file(plans.join("first.json"))?;
    let summary = ws.summary();
    // 同一项目的其他线程不能替当前线程提供计划。
    assert!(summary.plan_title.is_none());
    assert_eq!(summary.sibling_threads, 1);
    Ok(())
}

#[derive(Default)]
struct Script {
    prompts: Mutex<Vec<String>>,
    requests: Value,
}
impl CompanionRunner for Script {
    fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
        let mut prompts = self.prompts.lock().map_err(|_| Error::Invalid)?;
        prompts.push(prompt.to_owned());
        let text = if prompts.len() == 1 && !self.requests.is_null() {
            json!({"type":"NeedRead","requests":self.requests})
        } else {
            json!({"type":"Final","verdict":"complete","text":"ok"})
        };
        Ok(Output {
            text: text.to_string(),
            usage: Usage::default(),
        })
    }
}
fn analyze(
    root: &Path,
    ctx: &WorkspaceContext,
    runner: &Script,
    scope: &ScopeKey,
    diffs: &Value,
) -> Result<Value> {
    let mut store = Store::in_memory(Config::default())?;
    Analysis {
        brief: None,
        store: &mut store,
        scope,
        project_root: Some(root),
        workspace: Some(ctx),
        memory: ProjectMemory {
            memory_enabled: false,
            project_root: root,
            vault_dir: root,
        },
        diffs,
    }
    .run(
        runner,
        &Settings::default(),
        AnalyzeMode::Verdict,
        "check",
        &AtomicBool::new(false),
    )
}

#[test]
fn real_git_two_pass_and_remote_denial() -> Result<()> {
    let f = Fixture::new("git")?;
    let root = f.root();
    f.git(&["init", "-b", "example"])?;
    fs::write(root.join("file name"), "initial\n")?;
    fs::write(root.join(".env"), "excluded")?;
    f.git(&["add", "."])?;
    let scope = local()?;
    let ws = Workspace::local(&scope, &root, &f.0, &f.0).ok_or(Error::Invalid)?;
    fs::write(root.join("file name"), "unstaged\n")?;
    let unborn = ws.context()?;
    let diff = unborn.auto_diffs["file name"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert!(diff.contains("+initial") && diff.contains("+unstaged"));
    f.git(&["commit", "-m", "initial subject"])?;
    fs::write(root.join(".env"), "excluded change")?;
    fs::write(root.join("README.md"), "overview")?;
    fs::write(
        root.join("file name"),
        format!("{}\nendmarker\n", "x".repeat(512)),
    )?;
    let summary = ws.summary();
    assert_eq!(summary.branch.as_deref(), Some("example"));
    assert_eq!(summary.dirty_files, 2);
    assert!(summary.head_short.is_some());
    let ctx = ws.context()?;
    let git = ctx.git.as_ref().ok_or(Error::Invalid)?;
    assert!(git.recent_commits[0].contains("initial subject"));
    assert!(git.diff_stat.contains("file name"));
    assert!(!serde_json::to_string(&ctx)?.contains(".env"));
    assert_eq!(ctx.auto_diffs.len(), 1);
    assert_eq!(json!(ctx)["bloatSignals"]["diffChurnLines"], 3);
    let runner = Script {
        requests: json!([{"op":"read_git_diff","path":"file name"},{"op":"read_project_file","path":"file name","offset":512},{"op":"list_project_dir"}]),
        ..Default::default()
    };
    assert_eq!(
        analyze(&root, &ctx, &runner, &scope, &Value::Null)?["hop"],
        2
    );
    let prompts = runner.prompts.lock().map_err(|_| Error::Invalid)?;
    assert!(
        prompts[0].contains("overview")
            && prompts[0].contains("-initial")
            && !prompts[0].contains("endmarker")
    );
    let result: Value =
        serde_json::from_str(prompts[1].rsplit_once('：').ok_or(Error::Invalid)?.1)?;
    assert!(
        result[0]["data"]
            .as_str()
            .is_some_and(|s| s.contains("+endmarker"))
    );
    assert_eq!(result[1]["data"], "\nendmarker\n");
    assert_eq!(result[2]["data"], r#"["README.md","file name"]"#);
    let override_runner = Script {
        requests: json!([{"op":"read_git_diff","path":"file name"}]),
        ..Default::default()
    };
    analyze(
        &root,
        &ctx,
        &override_runner,
        &scope,
        &json!({"file name":"host wins"}),
    )?;
    assert!(
        override_runner.prompts.lock().map_err(|_| Error::Invalid)?[1]
            .contains(r#""data":"host wins""#)
    );
    let remote = ScopeKey::new("remote", "p", "w", "t")?;
    assert!(Workspace::local(&remote, &root, &f.0, &f.0).is_none());
    for op in ["read_project_file", "list_project_dir"] {
        let path = if op == "read_project_file" {
            "README.md"
        } else {
            ""
        };
        let runner = Script {
            requests: json!([{"op":op,"path":path}]),
            ..Default::default()
        };
        assert_eq!(
            analyze(&root, &ctx, &runner, &remote, &Value::Null)?["verdict"],
            "insufficient_evidence"
        );
        let prompts = runner.prompts.lock().map_err(|_| Error::Invalid)?;
        assert_eq!(prompts.len(), 1);
        assert!(!prompts[0].contains("overview"));
    }
    Ok(())
}

#[test]
fn docs_and_reads_mask_or_block_before_runner() -> Result<()> {
    let f = Fixture::new("firewall")?;
    let root = f.root();
    let scope = local()?;
    let ws = Workspace::local(&scope, &root, &f.0, &f.0).ok_or(Error::Invalid)?;
    let raw = ["sk", "-example", "123456789"].concat();
    fs::write(root.join("AGENTS.md"), &raw)?;
    fs::write(
        root.join("package.json"),
        r#"{"name":"demo","version":"1","scripts":{"test":"ok"},"other":"excluded"}"#,
    )?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"pkg\"\n[dependencies]\nother = \"excluded\"",
    )?;
    fs::write(root.join("file"), &raw)?;
    let ctx = ws.context()?;
    assert_eq!(ctx.docs.len(), 3);
    assert!(!json!(ctx.docs).to_string().contains("excluded"));
    let runner = Script {
        requests: json!([{"op":"read_project_file","path":"file","offset":3}]),
        ..Default::default()
    };
    analyze(&root, &ctx, &runner, &scope, &Value::Null)?;
    let prompts = runner.prompts.lock().map_err(|_| Error::Invalid)?;
    assert!(prompts[0].contains("{{API_KEY_"));
    assert!(!prompts[1].contains(&raw[3..]));
    let blocked = ["PROD", "_ROOT_", "PASSWORD", "=synthetic"].concat();
    fs::write(root.join("file"), &blocked)?;
    let runner = Script {
        requests: json!([{"op":"read_project_file","path":"file"}]),
        ..Default::default()
    };
    assert!(matches!(
        analyze(&root, &ctx, &runner, &scope, &Value::Null),
        Err(Error::Blocked)
    ));
    assert_eq!(runner.prompts.lock().map_err(|_| Error::Invalid)?.len(), 1);
    fs::write(root.join("AGENTS.md"), blocked)?;
    let runner = Script::default();
    assert!(matches!(
        analyze(&root, &ws.context()?, &runner, &scope, &Value::Null),
        Err(Error::Blocked)
    ));
    assert!(
        runner
            .prompts
            .lock()
            .map_err(|_| Error::Invalid)?
            .is_empty()
    );
    Ok(())
}

#[test]
fn read_budgets_and_validation() -> Result<()> {
    let f = Fixture::new("budget")?;
    let root = f.root();
    let scope = local()?;
    let ws = Workspace::local(&scope, &root, &f.0, &f.0).ok_or(Error::Invalid)?;
    fs::write(root.join("long"), "\n\t\"中文".repeat(3000))?;
    let ctx = ws.context()?;
    let read = json!({"op":"read_project_file","path":"long"});
    let runner = Script {
        requests: json!(vec![&read; 4]),
        ..Default::default()
    };
    analyze(&root, &ctx, &runner, &scope, &Value::Null)?;
    let prompts = runner.prompts.lock().map_err(|_| Error::Invalid)?;
    let array = prompts[1].rsplit_once('：').ok_or(Error::Invalid)?.1;
    assert!(array.len() <= 12288);
    let rows: Vec<Value> = serde_json::from_str(array)?;
    assert_eq!(rows.len(), 4);
    for row in rows {
        assert!(row.to_string().len() <= 4096);
        assert_eq!(row["truncated"], true);
    }
    for requests in [
        json!(vec![&read; 5]),
        json!([{"op":"read_project_file","path":"long","offset":1048577}]),
        json!([{"op":"list_project_dir","path":"../"}]),
        json!([{"op":"read_project_file","path":".env"}]),
    ] {
        let runner = Script {
            requests,
            ..Default::default()
        };
        assert_eq!(
            analyze(&root, &ctx, &runner, &scope, &Value::Null)?["verdict"],
            "insufficient_evidence"
        );
        assert_eq!(runner.prompts.lock().map_err(|_| Error::Invalid)?.len(), 1);
    }
    Ok(())
}

#[test]
fn git_binary_limits_and_literal_paths() -> Result<()> {
    let f = Fixture::new("binary")?;
    let root = f.root();
    f.git(&["init", "-b", "fixture"])?;
    for path in ["*", "binary", "invalid", "long", "removed", "link", "other"] {
        fs::write(root.join(path), "initial\n")?;
    }
    f.git(&["add", "."])?;
    f.git(&["commit", "-m", "baseline"])?;
    fs::write(root.join("*"), "literal\n")?;
    fs::write(root.join("binary"), [0, 1, 2])?;
    fs::write(root.join("invalid"), [0xff])?;
    fs::write(root.join("long"), "证据".repeat(10000))?;
    fs::remove_file(root.join("removed"))?;
    fs::remove_file(root.join("link"))?;
    symlink(&f.0, root.join("link"))?;
    fs::write(root.join("other"), "not included by wildcard")?;
    let scope = local()?;
    let ws = Workspace::local(&scope, &root, &f.0, &f.0).ok_or(Error::Invalid)?;
    let ctx = ws.context()?;
    for name in ["binary", "invalid"] {
        assert!(
            ctx.auto_diffs[name]
                .as_str()
                .is_some_and(|s| s.starts_with("[skipped:"))
        );
    }
    let literal = ctx.auto_diffs["*"].as_str().ok_or(Error::Invalid)?;
    assert!(literal.contains("+literal") && !literal.contains("wildcard"));
    assert!(!ctx.auto_diffs.contains_key("link"));
    assert!(
        ctx.auto_diffs["removed"]
            .as_str()
            .is_some_and(|s| s.contains("-initial"))
    );
    let long = ctx.auto_diffs["long"].as_str().ok_or(Error::Invalid)?;
    assert!((16381..=16384).contains(&long.len()));
    Ok(())
}

#[test]
fn replaced_project_root_cannot_redirect_git() -> Result<()> {
    let f = Fixture::new("replaced")?;
    let root = f.root();
    f.git(&["init", "-b", "original"])?;
    let scope = local()?;
    let ws = Workspace::local(&scope, &root, &f.0, &f.0).ok_or(Error::Invalid)?;
    fs::rename(&root, f.0.join("original"))?;
    let outside = f.0.join("other");
    fs::create_dir(&outside)?;
    symlink(&outside, &root)?;
    f.git(&["init", "-b", "redirected"])?;
    assert!(ws.summary().branch.is_none());
    assert!(ws.context().is_err());
    Ok(())
}

#[test]
fn live_metadata_and_bloat_are_local_and_bounded() -> Result<()> {
    let f = Fixture::new("live")?;
    let root = f.root();
    f.git(&["init", "-b", "example"])?;
    fs::write(root.join("large file"), "row\n".repeat(501))?;
    fs::write(root.join("changes"), "++ actual content\n")?;
    f.git(&["add", "changes"])?;
    fs::write(root.join(".env"), "secret\n".repeat(600))?;
    fs::write(root.join("binary"), "\0\n".repeat(600))?;
    fs::create_dir_all(root.join("docs/architecture-wiki"))?;
    fs::write(root.join("docs/architecture-wiki/INDEX.md"), "ok")?;
    let path = f.0.join("state.sqlite");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT,ordinal INTEGER) STRICT;
    CREATE INDEX runs ON orchestration_v2_projection_runs(thread_id,ordinal);
    INSERT INTO orchestration_v2_projection_runs VALUES ('t','running',1),('other','failed',2);
    CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,status TEXT,provider TEXT,started_at INTEGER,subagent_id TEXT,payload_json TEXT) STRICT;
    CREATE INDEX subs ON orchestration_v2_projection_subagents(thread_id,started_at,subagent_id);
    CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT,type TEXT,ordinal INTEGER,turn_item_id TEXT,payload_json TEXT) STRICT;
    CREATE INDEX items ON orchestration_v2_projection_turn_items(thread_id,ordinal,turn_item_id);")?;
    for i in 1..=12 {
        db.execute("INSERT INTO orchestration_v2_projection_subagents VALUES('t','running','provider',?1,?1,?2)",rusqlite::params![i,json!({"title":format!("{i}{}","中".repeat(80))}).to_string()])?;
        db.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES('t','running','command_execution',?1,?1,?2)",rusqlite::params![i,json!({"command":format!("cmd {i}\nprivate-line"),"output":"private-output"}).to_string()])?;
    }
    let scope = local()?;
    let ws = Workspace::local(&scope, &root, &f.0, &path).ok_or(Error::Invalid)?;
    let ctx = json!(ws.context()?);
    let live = &ctx["liveActivity"];
    assert_eq!(live["activeRunStatus"], "running");
    assert_eq!(live["subagents"].as_array().map(Vec::len), Some(8));
    assert!(
        live["subagents"][0]["title"]
            .as_str()
            .is_some_and(|s| s.starts_with("12") && s.len() <= 160)
    );
    assert_eq!(live["recentItems"].as_array().map(Vec::len), Some(10));
    assert_eq!(live["recentItems"][0]["label"], "cmd 12");
    assert!(!live.to_string().contains("private"));
    assert_eq!(
        ctx["bloatSignals"]["oversizedDirtyFiles"],
        json!([["large file", 501]])
    );
    assert_eq!(ctx["bloatSignals"]["wikiDocs"], json!(["INDEX.md"]));
    assert_eq!(ctx["bloatSignals"]["diffChurnLines"], 1);
    Ok(())
}
