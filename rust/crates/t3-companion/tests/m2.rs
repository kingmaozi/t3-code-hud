use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use t3_companion::{config::*, protocol::*, runner::*, server::*, *};
type Test = std::result::Result<(), Box<dyn std::error::Error>>;
#[test]
fn billing_guards_and_args() -> Test {
    let cfg = Settings::default();
    let p = Path::new("/synthetic");
    let cmd = MuseRunner::command(&cfg, p, p, p);
    let args: Vec<_> = cmd.get_args().collect();
    assert_eq!(
        args,
        [
            "exec",
            "--json",
            "--model",
            "muse-ember-1.1",
            "--reasoning-effort",
            "max",
            "--contributor-mode",
            "off",
            "--preset",
            "empty",
            "--disable-shell",
            "--disable-write",
            "--disable-web-tools",
            "--disable-reminders",
            "--disable-request-user-input",
            "--no-foreign-personal-context",
            "--output-schema",
            "/synthetic",
            "--workspace",
            "/synthetic"
        ]
    );
    assert!(
        cmd.get_envs()
            .any(|(k, v)| k == "XDG_CONFIG_HOME" && v == Some(p.as_os_str()))
    );
    let cfg = Settings {
        backend: Backend::ClaudeCode,
        model_id: "claude-sonnet-5-5".into(),
        ..cfg
    };
    let cmd = ClaudeRunner::command(&cfg);
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        [
            "-p",
            "--bare",
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "max",
            "--output-format",
            "json",
            "--no-session-persistence",
            "--disable-slash-commands",
            "--allowedTools",
            ""
        ]
    );
    assert!(
        cmd.get_envs()
            .any(|(k, v)| k == "ANTHROPIC_API_KEY" && v.is_none())
    );
    assert_eq!(builtin_model_presets().len(), 8);
    assert!(parse_muse(r#"{"type":"item.started","item":{"type":"command_execution"}}"#).is_err());
    let out = parse_muse(
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ok\"}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":4,\"cached_tokens\":3,\"output_tokens\":2}}",
    )?;
    assert_eq!(out.usage.cached_tokens, 3);
    Ok(())
}
struct MockRunner(Mutex<Vec<String>>);
impl CompanionRunner for MockRunner {
    fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
        assert!(!prompt.contains("HiddenPass987"));
        let text = self
            .0
            .lock()
            .map_err(|_| Error::Invalid)?
            .pop()
            .ok_or(Error::Invalid)?;
        Ok(Output {
            text,
            usage: Usage::default(),
        })
    }
}
fn analyze(values: Vec<String>, mode: AnalyzeMode) -> Result<Value> {
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    store.upsert_redacted_message(&scope, &Incoming::human("id1", 1, "hello"))?;
    let mem = ProjectMemory {
        memory_enabled: false,
        project_root: Path::new("/missing"),
        vault_dir: Path::new("/missing"),
    };
    let mut ctx = Analysis {
        store: &mut store,
        scope: &scope,
        memory: mem,
        diffs: &Value::Null,
        workspace: None,
        project_root: None,
    };
    ctx.run(
        &MockRunner(Mutex::new(values)),
        &Settings::default(),
        mode,
        "password=HiddenPass987",
        &AtomicBool::new(false),
    )
}
#[test]
fn two_hops_and_seven_invalid_replies() -> Test {
    let need = json!({"type":"NeedRead","requests":[{"op":"read_message","id":"id1"}]}).to_string();
    let good=json!({"type":"Final","verdict":"missing_items","text":"fix","refs":["id1"],"primary_action":{"draft_prompt":"repair"}}).to_string();
    assert_eq!(
        analyze(vec![good, need.clone()], AnalyzeMode::Verdict)?["verdict"],
        "missing_items"
    );
    for bad in [
        "{",
        r#"{"type":"Final","verdict":"bad","text":"x"}"#,
        r#"{"type":"Final","verdict":"complete","text":"x","refs":["not-found"]}"#,
        r#"{"type":"NeedRead","requests":[]}"#,
        r#"{"type":"NeedRead","requests":[{"op":"read_git_diff","path":"../secret"}]}"#,
        r#"{"type":"Final","verdict":"missing_items","text":"x","primary_action":{"draft_prompt":" "}}"#,
        r#"{"type":"Final","verdict":"complete","text":"ok","hop":3}"#,
    ] {
        assert_eq!(
            analyze(vec![bad.into()], AnalyzeMode::Verdict)?["verdict"],
            "insufficient_evidence",
            "{bad}"
        );
    }
    assert_eq!(
        analyze(vec![need.clone(), need], AnalyzeMode::Verdict)?["verdict"],
        "insufficient_evidence"
    );
    assert_eq!(
        analyze(
            vec![r#"{"type":"Final","verdict":"complete","text":"ok"}"#.into()],
            AnalyzeMode::RewritePrompt
        )?["verdict"],
        "insufficient_evidence"
    );
    Ok(())
}
#[test]
fn config_private_and_selective_restore() -> Test {
    let dir = std::env::temp_dir().join(format!("m2config-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let dir = dir.canonicalize()?;
    let mut cfg = Settings::default();
    cfg.redaction.custom_words.push("MoonCo".into());
    cfg.save(&dir)?;
    let mut vault = SessionVault::new(Settings::load(&dir)?.policy()?)?;
    let RedactionOutcome::Masked { text, .. } = vault.redact("MoonCo password=HiddenPass987")
    else {
        return Err(Error::Invalid.into());
    };
    assert!(!text.contains("MoonCo"));
    let restored = vault.restore_for_ui(&text);
    assert!(restored.contains("MoonCo") && !restored.contains("HiddenPass987"));
    assert_eq!(
        dir.join("companion/config.json")
            .metadata()?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    cfg.redaction
        .custom_words
        .push("password=HiddenPass987".into());
    assert!(cfg.save(&dir).is_err());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
struct Waiting(AtomicBool);
impl CompanionRunner for Waiting {
    fn run(&self, _: &Settings, _: &str, c: &AtomicBool) -> Result<Output> {
        self.0.store(true, Ordering::Release);
        for _ in 0..200 {
            if c.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(Output {
            text: r#"{"type":"Final","verdict":"complete","text":"late"}"#.into(),
            usage: Usage::default(),
        })
    }
}
#[test]
fn socket_roundtrip_and_late_result_cancelled() -> Test {
    let dir = std::env::temp_dir().join(format!("m2uds-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let dir = dir.canonicalize()?;
    let socket = dir.join("s");
    let runner = Arc::new(Waiting(AtomicBool::new(false)));
    let service = Arc::new(Service::new(&dir, runner.clone())?);
    let stop = Arc::new(AtomicBool::new(false));
    let listener = bind(&socket)?;
    assert_eq!(socket.metadata()?.permissions().mode() & 0o777, 0o600);
    let task = {
        let stop = stop.clone();
        std::thread::spawn(move || serve(listener, service, stop, None))
    };
    let send = |action: &str| -> Result<Value> {
        let mut s = UnixStream::connect(&socket)?;
        s.set_read_timeout(Some(Duration::from_secs(4)))?;
        writeln!(
            s,
            "{}",
            json!({"action":action,"payload":{"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","text":"hello"}})
        )?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    };
    assert_eq!(send("companion:models:list")?["ok"], true);
    std::thread::scope(|scope| -> Test {
        let work = scope.spawn(|| send("companion:rewrite"));
        for _ in 0..200 {
            if runner.0.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(runner.0.load(Ordering::Acquire));
        assert_eq!(send("companion:cancel")?["ok"], true);
        assert_eq!(
            work.join().map_err(|_| Error::Invalid)??["code"],
            "CANCELLED"
        );
        Ok(())
    })?;
    stop.store(true, Ordering::Release);
    task.join().map_err(|_| Error::Invalid)??;
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn overflow_skips_runner_and_blank_input_is_rejected() -> Test {
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let long = "禁止".repeat(4001);
    store.upsert_redacted_message(&scope, &Incoming::human("id1", 1, &long))?;
    let claim = Claim::anchor(
        &scope,
        &store.message(&scope, "id1")?.ok_or(Error::Invalid)?,
        "c1",
        Kind::Prohibition,
        Polarity::Forbid,
        &long,
    )?;
    store.append_ledger_delta_cas(&scope, 0, &[claim])?;
    let mem = ProjectMemory {
        memory_enabled: false,
        project_root: Path::new("/missing"),
        vault_dir: Path::new("/missing"),
    };
    let mut ctx = Analysis {
        store: &mut store,
        scope: &scope,
        memory: mem,
        diffs: &Value::Null,
        workspace: None,
        project_root: None,
    };
    let runner = MockRunner(Mutex::new(vec![]));
    let cancel = AtomicBool::new(false);
    assert_eq!(
        ctx.run(
            &runner,
            &Settings::default(),
            AnalyzeMode::Verdict,
            "",
            &cancel
        )?["verdict"],
        "insufficient_evidence"
    );
    assert!(
        ctx.run(
            &runner,
            &Settings::default(),
            AnalyzeMode::RewritePrompt,
            "   ",
            &cancel
        )
        .is_err()
    );
    Ok(())
}
#[test]
fn remote_ledger_evidence_and_memory_denial() -> Test {
    let dir = std::env::temp_dir().join(format!("m2remote-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let dir = dir.canonicalize()?;
    let runner=Arc::new(MockRunner(Mutex::new(vec![
 json!({"type":"NeedRead","requests":[{"op":"search_project_memory","query":"anything"}]}).to_string(),
 json!({"type":"Final","verdict":"complete","text":"done","claims":[{"source_message_id":"id1","kind":"goal","polarity":"require","quote":"ship"}]}).to_string()
 ])));
    let service = Service::new(&dir, runner)?;
    let mut p = json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","memoryEnabled":true,"projection":{"sequence":1,"threadId":"t","messages":[{"messageId":"id1","role":"user","createdAt":1,"text":"ship password=HiddenPass987"}]}});
    let report = service.dispatch("companion:thread:reportRemoteProjection", &p);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(service.dispatch("companion:analyze", &p)["revision"], 1);
    let list = service.dispatch("companion:ledger:list", &p);
    p["baseRevision"] = 1.into();
    p["id"] = list["claims"][0]["id"].clone();
    assert_eq!(
        service.dispatch("companion:ledger:confirm", &p)["revision"],
        2
    );
    assert_eq!(
        service.dispatch("companion:ledger:confirm", &p)["code"],
        "REVISION_CONFLICT"
    );
    assert_eq!(
        service.dispatch("companion:analyze", &p)["analysis"]["verdict"],
        "insufficient_evidence"
    );
    p["messageId"] = "id1".into();
    let evidence = service.dispatch("companion:evidence:read", &p);
    assert!(
        evidence["messages"][0]["redactedText"]
            .as_str()
            .is_some_and(|s| !s.contains("HiddenPass987"))
    );
    p["term"] = "ship".into();
    assert_eq!(service.dispatch("companion:ledger:forget", &p)["ok"], true);
    assert_eq!(
        service.dispatch("companion:ledger:list", &p)["claims"],
        json!([])
    );
    drop(service);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn long_thread_materializes_expandable_roots() -> Test {
    struct Roots;
    impl CompanionRunner for Roots {
        fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
            assert!(prompt.contains("l0-1-16-"), "missing LCM root");
            Ok(Output {
                text: json!({"type":"Final","verdict":"complete","text":"ok"}).to_string(),
                usage: Usage::default(),
            })
        }
    }
    let mut db = Store::in_memory(Config::default())?;
    let s = ScopeKey::new("local", "p", "w", "t")?;
    for n in 1..=16 {
        db.upsert_redacted_message(&s, &Incoming::human(&format!("m{n}"), n, "sample"))?;
    }
    let mut ctx = Analysis {
        store: &mut db,
        scope: &s,
        memory: ProjectMemory {
            memory_enabled: false,
            project_root: Path::new("/absent"),
            vault_dir: Path::new("/absent"),
        },
        diffs: &Value::Null,
        workspace: None,
        project_root: None,
    };
    ctx.run(
        &Roots,
        &Settings::default(),
        AnalyzeMode::Verdict,
        "",
        &AtomicBool::new(false),
    )?;
    let roots = db.summary_roots(&s)?;
    assert_eq!(roots.len(), 1);
    assert_eq!(db.expand_node(&s, &roots[0].node_id)?.len(), 16);
    Ok(())
}
#[test]
fn ask_mode_redacts_history_truncates_and_enforces_invariants() -> Test {
    struct CaptureRunner {
        replies: Mutex<Vec<String>>,
        prompts: Mutex<Vec<String>>,
    }
    impl CompanionRunner for CaptureRunner {
        fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
            let secret = ["Hidden", "Pass", "987"].concat();
            assert!(!prompt.contains(&secret));
            self.prompts
                .lock()
                .map_err(|_| Error::Invalid)?
                .push(prompt.to_owned());
            let text = self
                .replies
                .lock()
                .map_err(|_| Error::Invalid)?
                .pop()
                .ok_or(Error::Invalid)?;
            Ok(Output {
                text,
                usage: Usage::default(),
            })
        }
    }
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    store.upsert_redacted_message(&scope, &Incoming::human("id1", 1, "hello"))?;
    let mut ctx = Analysis {
        store: &mut store,
        scope: &scope,
        memory: ProjectMemory {
            memory_enabled: false,
            project_root: Path::new("/missing"),
            vault_dir: Path::new("/missing"),
        },
        diffs: &Value::Null,
        workspace: None,
        project_root: None,
    };
    let cancel = AtomicBool::new(false);
    let cfg = Settings::default();
    let runner = CaptureRunner {
        replies: Mutex::new(vec![
            json!({"type":"Final","verdict":"complete","text":"ok"}).to_string(),
            json!({"type":"Final","verdict":"missing_items","text":"gap","primary_action":null}).to_string(),
            json!({"type":"Final","verdict":"complete","text":"建议下一步","primary_action":{"draft_prompt":"继续修单测"}}).to_string(),
            json!({"type":"Final","verdict":"complete","text":"大白话结论","primary_action":null}).to_string(),
        ]),
        prompts: Mutex::new(vec![]),
    };
    assert!(
        ctx.run_with_history(&runner, &cfg, AnalyzeMode::Ask, "   ", &[], &cancel)
            .is_err()
    );
    assert!(
        ctx.run_with_history(
            &runner,
            &cfg,
            AnalyzeMode::Ask,
            "问题",
            &[("system".into(), "bad".into())],
            &cancel
        )
        .is_err()
    );
    let secret = ["Hidden", "Pass", "987"].concat();
    let long_zh = "中".repeat(500);
    let history = vec![
        ("user".into(), "dropped-0".into()),
        ("assistant".into(), "dropped-1".into()),
        ("user".into(), format!("secret password={secret}")),
        ("assistant".into(), long_zh),
        ("user".into(), "turn-4".into()),
        ("assistant".into(), "turn-5".into()),
        ("user".into(), "turn-6".into()),
        ("assistant".into(), "turn-7".into()),
    ];
    let first = ctx.run_with_history(
        &runner,
        &cfg,
        AnalyzeMode::Ask,
        "现在怎么样",
        &history,
        &cancel,
    )?;
    assert_eq!(first["verdict"], "complete");
    assert!(first["primary_action"].is_null());
    let second = ctx.run_with_history(
        &runner,
        &cfg,
        AnalyzeMode::Ask,
        "下一步呢",
        &history,
        &cancel,
    )?;
    assert_eq!(second["verdict"], "complete");
    assert_eq!(second["primary_action"]["draft_prompt"], "继续修单测");
    let missing = ctx.run_with_history(&runner, &cfg, AnalyzeMode::Ask, "缺啥", &[], &cancel)?;
    assert_eq!(missing["verdict"], "insufficient_evidence");
    let rewrite = ctx.run(
        &runner,
        &cfg,
        AnalyzeMode::RewritePrompt,
        "改写一下",
        &cancel,
    )?;
    assert_eq!(rewrite["verdict"], "insufficient_evidence");
    let prompts = runner.prompts.lock().map_err(|_| Error::Invalid)?;
    let p0 = prompts.first().ok_or(Error::Invalid)?;
    assert!(p0.contains("\"mode\":\"ask\"") && p0.contains("\"chatHistory\""));
    assert!(p0.contains("{{PASSWORD_") && !p0.contains(&secret));
    assert!(!p0.contains("dropped-0") && !p0.contains("dropped-1"));
    assert!(p0.contains("turn-7") && p0.contains("中中中") && !p0.contains(&"中".repeat(400)));
    Ok(())
}
#[test]
fn ask_service_validates_history_preserves_watermark_and_allows_remote_text() -> Test {
    let dir = std::env::temp_dir().join(format!("m2ask-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let dir = dir.canonicalize()?;
    let runner = Arc::new(MockRunner(Mutex::new(vec![
        json!({"type":"Final","verdict":"complete","text":"ask-2","primary_action":null}).to_string(),
        json!({"type":"Final","verdict":"complete","text":"verdict-1"}).to_string(),
        json!({"type":"Final","verdict":"complete","text":"ask-1","primary_action":null,"claims":[{"source_message_id":"id1","kind":"goal","polarity":"require","quote":"ship"}]}).to_string(),
        json!({"type":"Final","verdict":"complete","text":"remote-text-only","primary_action":null}).to_string(),
    ])));
    let service = Service::new(&dir, runner)?;
    let base = json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t"});
    for bad in [
        json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"ask","text":"   "}),
        json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"ask","text":"hi","history":"bad"}),
        json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"ask","text":"hi","history":[{"role":"system","text":"x"}]}),
        json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"ask","text":"hi","history":[{"role":"user","text":"  "}]}),
    ] {
        assert_eq!(
            service.dispatch("companion:analyze", &bad)["code"],
            "INVALID_PARAMS",
            "{bad}"
        );
    }
    let remote_ask = service.dispatch(
        "companion:analyze",
        &json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"ask","text":"纯文字提问"}),
    );
    assert_eq!(remote_ask["ok"], true, "{remote_ask}");
    assert_eq!(remote_ask["analysis"]["verdict"], "complete");
    assert!(remote_ask["analysis"]["primary_action"].is_null());
    assert_eq!(
        service.dispatch("companion:analyze", &base)["code"],
        "COMPANION_UNAVAILABLE"
    );
    let mut p = json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","projection":{"sequence":1,"threadId":"t","messages":[{"messageId":"id1","role":"user","createdAt":1,"text":"ship"}]}});
    assert_eq!(
        service.dispatch("companion:thread:reportRemoteProjection", &p)["ok"],
        true
    );
    let history_secret = format!("password={}", ["Hidden", "Pass", "987"].concat());
    let ask1 = service.dispatch(
        "companion:analyze",
        &json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"ask","text":"现在进度如何","history":[{"role":"user","text":history_secret}]}),
    );
    assert_eq!(ask1["ok"], true, "{ask1}");
    assert_eq!(
        service.dispatch("companion:thread:state", &base)["analyzedThrough"],
        0
    );
    assert_eq!(
        service.dispatch("companion:ledger:list", &base)["claims"],
        json!([])
    );
    assert_eq!(
        service.dispatch("companion:analyze", &base)["analysis"]["verdict"],
        "complete"
    );
    assert_eq!(
        service.dispatch("companion:thread:state", &base)["analyzedThrough"],
        1
    );
    p["projection"]["sequence"] = 2.into();
    p["projection"]["messages"] = json!([]);
    assert_eq!(
        service.dispatch("companion:thread:reportRemoteProjection", &p)["ok"],
        true
    );
    let ask2 = service.dispatch(
        "companion:analyze",
        &json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"ask","text":"再问一句"}),
    );
    assert_eq!(ask2["ok"], true, "{ask2}");
    assert_eq!(
        service.dispatch("companion:thread:state", &base)["analyzedThrough"],
        1
    );
    drop(service);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
