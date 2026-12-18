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
    let cmd = MuseRunner::command(&cfg, p, p, p, p);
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
            "--prompt-file",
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
    assert_eq!(builtin_model_presets().len(), 11);
    assert!(parse_muse(r#"{"type":"item.started","item":{"type":"command_execution"}}"#).is_err());
    let out = parse_muse(
        "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ok\"}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":4,\"cached_tokens\":3,\"output_tokens\":2}}",
    )?;
    assert_eq!(out.usage.cached_tokens, 3);
    Ok(())
}
#[test]
fn codex_command_uses_stdin_and_controls_key_inheritance() {
    for block in [true, false] {
        let cfg = Settings {
            backend: Backend::Codex,
            model_id: "gpt-6.2-sol".into(),
            effort: "high".into(),
            block_api_key_fallback: block,
            ..Settings::default()
        };
        let cmd = CodexRunner::command(&cfg, Path::new("/schema.json"), Path::new("/work"));
        assert_eq!(cmd.get_program(), "codex");
        // Exact argv leaves no prompt argument. The final dash selects stdin.
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "exec",
                "--json",
                "--model",
                "gpt-6.2-sol",
                "-c",
                "model_reasoning_effort=high",
                "-c",
                r#"web_search="disabled""#,
                "--sandbox",
                "read-only",
                "--ephemeral",
                "--skip-git-repo-check",
                "--ignore-user-config",
                "--ignore-rules",
                "--disable",
                "shell_tool",
                "--disable",
                "apps",
                "--disable",
                "browser_use",
                "--color",
                "never",
                "--output-schema",
                "/schema.json",
                "-C",
                "/work",
                "-"
            ]
        );
        for key in ["OPENAI_API_KEY", "CODEX_API_KEY"] {
            let change = cmd.get_envs().find(|(k, _)| *k == key);
            assert_eq!(change.map(|(_, value)| value), block.then_some(None));
        }
    }
}

#[test]
fn codex_stream_extracts_only_completed_messages_and_usage() -> Test {
    let out = parse_codex(
        r#"{"type":"thread.started","thread_id":"t"}
{"type":"turn.started"}

{"type":"item.completed","item":{"id":"0","type":"reasoning","text":"first"}}
{"type":"item.completed","item":{"id":"1","type":"agent_message","text":"answer"}}
{"type":"item.completed","item":{"id":"2","type":"reasoning","text":"last"}}
{"type":"turn.completed","usage":{"input_tokens":73,"cached_input_tokens":61,"output_tokens":12}}"#,
    )?;
    assert_eq!(out.text, "answer");
    assert_eq!(out.usage.input_tokens, 73);
    assert_eq!(out.usage.cached_tokens, 61);
    assert_eq!(out.usage.output_tokens, 12);
    for line in [
        r#"{"type":"item.completed","item":{"type":"reasoning","text":"hidden"}}"#,
        r#"{"type":"item.updated","item":{"type":"agent_message","text":"partial"}}"#,
    ] {
        assert!(matches!(parse_codex(line), Err(Error::Invalid)));
    }
    Ok(())
}

#[test]
fn codex_stream_rejects_tools_unknown_items_and_failures() {
    let answer = r#"{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}"#;
    for event in [
        "item.started",
        "item.updated",
        "item.completed",
        "item.other",
    ] {
        for item in [
            json!({"type":"command_execution"}),
            json!({"type":"mcp_tool_call"}),
            json!({"type":"file_change"}),
            json!({"type":"web_search"}),
            json!({"type":"computer_call"}),
            json!({"type":"apply_patch"}),
            json!({"type":"future_tool"}),
            json!({"type":"unknown"}),
            json!({}),
            json!({"type":"agent_message","tool_calls":[{}]}),
        ] {
            let line = json!({"type":event,"item":item});
            assert!(
                matches!(
                    parse_codex(&format!("{answer}\n{line}")),
                    Err(Error::Blocked)
                ),
                "{line}"
            );
        }
    }
    for event in ["turn.failed", "error"] {
        let line = json!({"type":event});
        assert!(matches!(
            parse_codex(&format!("{answer}\n{line}")),
            Err(Error::Unavailable)
        ));
    }
    assert!(parse_codex(&format!("{answer}\ninvalid")).is_err());
}

#[test]
fn codex_settings_and_model_routes() -> Test {
    use Backend::*;
    assert_eq!(json!(CompanionBackend::Codex), "codex");
    let mut cfg: Settings =
        serde_json::from_value(json!({"backend":"codex","modelId":"gpt-6.3-astra"}))?;
    assert_eq!(cfg.backend, Codex);
    assert_eq!(json!(cfg)["backend"], "codex");
    for block in [true, false] {
        cfg.block_api_key_fallback = block;
        let info = route(&cfg)?;
        assert_eq!(info["routeKind"], "codex_cli");
        assert_eq!(info["blockApiKeyFallback"], block);
        let fields = info.as_object().ok_or(Error::Invalid)?;
        assert_eq!(fields.len(), 3);
        assert!(
            fields
                .values()
                .any(|v| v == "走本机 Codex CLI（已忽略用户 config/rules，遵循 Codex 登录态计费）")
        );
    }
    for (preset, (backend, model, effort)) in builtin_model_presets().into_iter().zip([
        (MuseCode, "muse-ember-1.1", "max"),
        (MuseCode, "muse-ember-1.0", "max"),
        (MuseCode, "muse-wonder-1.0", "max"),
        (MuseCode, "muse-spark-1.3", "max"),
        (ClaudeCode, "muse/muse-ember-1.1[1m]", "max"),
        (ClaudeCode, "claude-sonnet-5-5", "max"),
        (ClaudeCode, "claude-opus-5-5", "max"),
        (ClaudeCode, "claude-haiku-5-5", "high"),
        (Codex, "gpt-6.3-astra", "max"),
        (Codex, "gpt-6.2-astra", "max"),
        (Codex, "gpt-6.2-sol", "high"),
    ]) {
        assert_eq!(
            (preset.backend, preset.model_id, preset.effort),
            (backend, model, effort)
        );
        assert_eq!(preset.default, model == "muse-ember-1.1");
        cfg.backend = backend;
        cfg.model_id = model.into();
        cfg.effort = effort.into();
        cfg.validate()?;
        cfg.backend = if backend == Codex { MuseCode } else { Codex };
        assert!(matches!(cfg.validate(), Err(Error::Invalid)));
    }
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
        brief: None,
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
fn four_hops_and_seven_invalid_replies() -> Test {
    let need = json!({"type":"NeedRead","requests":[{"op":"read_message","id":"id1"}]}).to_string();
    let good=json!({"type":"Final","verdict":"missing_items","text":"fix","refs":["id1"],"primary_action":{"draft_prompt":"repair"}}).to_string();
    assert_eq!(
        analyze(vec![good, need.clone()], AnalyzeMode::Verdict)?["verdict"],
        "missing_items"
    );
    let fourth = analyze(
        vec![
            json!({"type":"Final","verdict":"complete","text":"ok"}).to_string(),
            need.clone(),
            need.clone(),
            need.clone(),
        ],
        AnalyzeMode::Verdict,
    )?;
    assert_eq!(fourth["hop"], 4);
    assert_eq!(fourth["decision_kind"], "ready_to_close");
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
        analyze(vec![need; 4], AnalyzeMode::Verdict)?["verdict"],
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
        brief: None,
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
    p.as_object_mut().ok_or(Error::Invalid)?.remove("id");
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
fn remote_forget_by_id_keeps_evidence_in_memory_only() -> Test {
    let dir = std::env::temp_dir()
        .canonicalize()?
        .join(format!("m2-forget-id-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let answer = json!({"type":"Final","verdict":"complete","text":"done","claims":[
        {"source_message_id":"m1","kind":"goal","polarity":"require","quote":"ship"}
    ]});
    let runner = Arc::new(MockRunner(Mutex::new(vec![answer.to_string()])));
    let service = Service::new(&dir, runner)?;
    let mut p = json!({
        "environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t",
        "projection":{"sequence":1,"threadId":"t","messages":[
            {"messageId":"m1","role":"user","createdAt":1,"text":"ship"}
        ]}
    });
    assert_eq!(
        service.dispatch("companion:thread:reportRemoteProjection", &p)["ok"],
        true
    );
    assert_eq!(service.dispatch("companion:analyze", &p)["revision"], 1);
    p["id"] = service.dispatch("companion:ledger:list", &p)["claims"][0]["id"].clone();
    assert_eq!(
        service.dispatch("companion:ledger:forget", &p),
        json!({"ok":true, "revision":2})
    );
    assert_eq!(
        service.dispatch("companion:ledger:list", &p)["claims"],
        json!([])
    );
    p["messageId"] = json!("m1");
    assert_eq!(
        service.dispatch("companion:evidence:read", &p)["messages"][0]["redactedText"],
        "ship"
    );
    assert!(std::fs::read_dir(dir.join("companion"))?.next().is_none());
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
        brief: None,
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
        brief: None,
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
    assert!(p0.contains("非空草稿只写一段") && p0.contains("大白话指令"));
    assert!(p0.contains("不出现双段标题"));
    assert!(!p0.contains("【大白话目标（可直接改）】"));
    assert!(!p0.contains("【给主 AI 的工程细节】"));
    assert!(!p0.contains("【给执行 AI 的技术明细】"));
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
#[test]
fn real_muse_stream_terminal_precedence_usage_and_delta_fallback() -> Test {
    let event = |payload_type: &str, payload: Value| {
        json!({"schema_version":1,"payload_type":payload_type,"payload":payload}).to_string()
    };
    let head = vec![
        event(
            "runtime.command.accepted",
            json!({"client_id":null,"command_id":"c1","command_kind":"turn.submit","kind":"command_accepted"}),
        ),
        event(
            "session.run.linked",
            json!({"command_id":"c1","kind":"session_run_linked"}),
        ),
        event(
            "run.model.configured",
            json!({"command_id":"c1","kind":"run_model_configured","model_id":"muse-ember-1.1"}),
        ),
        event(
            "turn.input.user",
            json!({"command_id":"c1","kind":"turn_input_user","prompt":"synthetic"}),
        ),
        event(
            "run.lifecycle.started",
            json!({"command_id":"c1","kind":"run_started","prompt":"synthetic"}),
        ),
        event(
            "task.stream.linked",
            json!({"command_id":"c1","kind":"task_stream_linked","task_id":"t1"}),
        ),
        event(
            "task.lifecycle.proposed",
            json!({"command_id":"c1","kind":"task_lifecycle","event":{"kind":"proposed","task_id":"t1","task_kind":"model.meta.response"}}),
        ),
        event(
            "task.lifecycle.accepted",
            json!({"command_id":"c1","kind":"task_lifecycle","event":{"kind":"accepted","task_id":"t1"}}),
        ),
        event(
            "task.lifecycle.side_effect_intent",
            json!({"command_id":"c1","kind":"task_lifecycle","event":{"kind":"side_effect_intent","operation":"model.meta.response","task_id":"t1"}}),
        ),
        event(
            "task.lifecycle.started",
            json!({"command_id":"c1","kind":"task_lifecycle","event":{"kind":"started","task_id":"t1"}}),
        ),
        event(
            "task.lifecycle.status",
            json!({"command_id":"c1","kind":"task_lifecycle","event":{"kind":"status","task_id":"t1","message":"opening"}}),
        ),
        event(
            "run.output.delta",
            json!({"command_id":"c1","kind":"run_output_delta","text":"partial-"}),
        ),
        event(
            "run.output.delta",
            json!({"command_id":"c1","kind":"run_output_delta","text":"junk"}),
        ),
        event(
            "task.lifecycle.completed",
            json!({"command_id":"c1","kind":"task_lifecycle","event":{"kind":"completed","task_id":"t1"}}),
        ),
        event(
            "run.usage",
            json!({"command_id":"c1","kind":"run_usage","models":[{"cached_tokens":13300,"calls":1,"input_tokens":24069,"model":"muse-ember-1.1","output_tokens":87,"reasoning_tokens":55},{"cached_tokens":10,"calls":1,"input_tokens":20,"model":"muse-ember-1.1","output_tokens":3,"reasoning_tokens":1}]}),
        ),
    ];
    let terminal_text = r#"{"type":"Final","verdict":"complete","text":"ok","refs":[],"primary_action":null,"claims":[],"requests":[]}"#;
    let mut full = head.clone();
    full.push(event(
        "run.terminal.completed",
        json!({"command_id":"c1","kind":"run_terminal","terminal":"completed","text":terminal_text}),
    ));
    let out = parse_muse(&full.join("\n"))?;
    assert_eq!(out.text, terminal_text);
    assert_eq!(out.usage.input_tokens, 24089);
    assert_eq!(out.usage.cached_tokens, 13310);
    assert_eq!(out.usage.output_tokens, 90);
    let fallback_out = parse_muse(&head.join("\n"))?;
    assert_eq!(fallback_out.text, "partial-junk");
    assert_eq!(fallback_out.usage.input_tokens, 24089);
    Ok(())
}
#[test]
fn real_muse_stream_blocks_tools_and_terminal_failures() -> Test {
    let blocked = [
        json!({"payload_type":"task.lifecycle.proposed","payload":{"kind":"task_lifecycle","event":{"kind":"proposed","task_id":"t1","task_kind":"tool.shell"}}}).to_string(),
        json!({"payload_type":"runtime.command.accepted","payload":{"command_kind":"shell.run","kind":"command_accepted"}}).to_string(),
        json!({"payload_type":"runtime.command.accepted","payload":{"kind":"command_accepted"}}).to_string(),
        json!({"payload_type":"runtime.command.accepted","payload":{"command_kind":null,"kind":"command_accepted"}}).to_string(),
        r#"{"kind":"command_started"}"#.to_string(),
        r#"{"kind":"command.run"}"#.to_string(),
        r#"{"kind":"command_accepted"}"#.to_string(),
        r#"{"event":{"kind":"tool_call"}}"#.to_string(),
        json!({"payload_type":"tool_call","payload":{"kind":"tool_call"}}).to_string(),
    ];
    for raw in &blocked {
        assert!(matches!(parse_muse(raw), Err(Error::Blocked)), "{raw}");
    }
    let failed = [
        json!({"payload_type":"run.terminal.failed","payload":{"kind":"run_terminal","terminal":"failed","text":""}}).to_string(),
        json!({"payload_type":"run.terminal.cancelled","payload":{"kind":"run_terminal","terminal":"cancelled","text":""}}).to_string(),
        json!({"payload":{"kind":"run_terminal","terminal":"failed","text":""}}).to_string(),
    ];
    for raw in &failed {
        assert!(matches!(parse_muse(raw), Err(Error::Unavailable)), "{raw}");
    }
    Ok(())
}
#[test]
fn strict_schema_uses_typed_enums_and_runtime_read_limit() -> Test {
    fn check(node: &Value) {
        match node {
            Value::Object(obj) => {
                assert!(!obj.contains_key("maxItems"));
                if obj.contains_key("enum") {
                    assert_eq!(node["type"], "string", "{node}");
                }
                obj.values().for_each(check);
            }
            Value::Array(items) => items.iter().for_each(check),
            _ => {}
        }
    }
    check(&schema());
    let good = json!({"type":"Final","verdict":"complete","text":"ok"}).to_string();
    for (count, verdict) in [(4, "complete"), (5, "insufficient_evidence")] {
        let need = json!({"type":"NeedRead","requests":vec![json!({"op":"read_message","id":"id1"});count]});
        let result = analyze(vec![good.clone(), need.to_string()], AnalyzeMode::Verdict)?;
        assert_eq!(result["verdict"], verdict, "{count} requests");
    }
    Ok(())
}
#[test]
fn meta_strict_schema_and_reply_tolerance() -> Test {
    let s = schema();
    let props = s["properties"].as_object().ok_or(Error::Invalid)?;
    let required = s["required"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(required.len(), props.len());
    for key in props.keys() {
        assert!(
            required.iter().any(|r| r.as_str() == Some(key.as_str())),
            "required missing {key}"
        );
    }
    let pa = &s["properties"]["primary_action"];
    assert!(
        pa["anyOf"]
            .as_array()
            .is_some_and(|a| a.iter().any(|b| b["type"] == "null")),
        "{pa}"
    );
    assert!(
        pa["anyOf"].as_array().is_some_and(|a| a
            .iter()
            .any(|b| b["type"] == "object" && b["additionalProperties"] == false)),
        "{pa}"
    );
    assert_eq!(
        s["properties"]["claims"]["items"]["additionalProperties"],
        false
    );
    let req_items = &s["properties"]["requests"]["items"];
    assert_eq!(req_items["additionalProperties"], false);
    let req_required = req_items["required"].as_array().ok_or(Error::Invalid)?;
    let req_props = req_items["properties"].as_object().ok_or(Error::Invalid)?;
    assert_eq!(req_required.len(), req_props.len());
    let v2_final = json!({"type":"Final","verdict":"complete","text":"ok","refs":[],"primary_action":null,"claims":[],"requests":[]}).to_string();
    assert_eq!(
        analyze(vec![v2_final], AnalyzeMode::Verdict)?["verdict"],
        "complete"
    );
    let v2_need = json!({"type":"NeedRead","verdict":null,"text":null,"refs":[],"primary_action":null,"claims":[],"requests":[{"op":"read_message","query":null,"id":"id1","path":null,"around":null,"offset":null}]}).to_string();
    let good = json!({"type":"Final","verdict":"missing_items","text":"fix","refs":["id1"],"primary_action":{"draft_prompt":"repair"}}).to_string();
    assert_eq!(
        analyze(vec![good.clone(), v2_need], AnalyzeMode::Verdict)?["verdict"],
        "missing_items"
    );
    // Mutual exclusion: Final with non-empty requests and NeedRead with populated Final fields degrade.
    let bad_final = json!({"type":"Final","verdict":"complete","text":"ok","refs":[],"primary_action":null,"claims":[],"requests":[{"op":"read_message","id":"id1"}]}).to_string();
    assert_eq!(
        analyze(vec![bad_final], AnalyzeMode::Verdict)?["verdict"],
        "insufficient_evidence"
    );
    for bad_need in [
        json!({"type":"NeedRead","decision_kind":"verify_risk","requests":[{"op":"read_message","id":"id1"}]}),
        json!({"type":"NeedRead","verdict":"complete","text":null,"refs":[],"primary_action":null,"claims":[],"requests":[{"op":"read_message","query":null,"id":"id1","path":null,"around":null,"offset":null}]}),
        json!({"type":"NeedRead","verdict":null,"text":"leaked","refs":[],"primary_action":null,"claims":[],"requests":[{"op":"read_message","query":null,"id":"id1","path":null,"around":null,"offset":null}]}),
        json!({"type":"NeedRead","verdict":null,"text":null,"refs":["id1"],"primary_action":null,"claims":[],"requests":[{"op":"read_message","query":null,"id":"id1","path":null,"around":null,"offset":null}]}),
        json!({"type":"NeedRead","verdict":null,"text":null,"refs":[],"primary_action":{"draft_prompt":"x"},"claims":[],"requests":[{"op":"read_message","query":null,"id":"id1","path":null,"around":null,"offset":null}]}),
        json!({"type":"NeedRead","verdict":null,"text":null,"refs":[],"primary_action":null,"claims":[{"source_message_id":"id1","kind":"goal","polarity":"require","quote":"q"}],"requests":[{"op":"read_message","query":null,"id":"id1","path":null,"around":null,"offset":null}]}),
    ] {
        assert_eq!(
            analyze(
                vec![good.clone(), bad_need.to_string()],
                AnalyzeMode::Verdict
            )?["verdict"],
            "insufficient_evidence",
            "{bad_need}"
        );
    }
    Ok(())
}
#[test]
#[ignore = "real muse exec (meta quota); run explicitly with --ignored"]
fn real_muse_runner_short_synthetic() -> Test {
    let cfg = Settings {
        effort: "low".into(),
        ..Settings::default()
    };
    let start = std::time::Instant::now();
    let out = MuseRunner.run(
        &cfg,
        "Return only JSON conforming to the schema: type Final, verdict complete, text ok, refs empty, primary_action null, claims empty, requests empty.",
        &AtomicBool::new(false),
    )?;
    eprintln!(
        "real_muse_runner elapsed={:?} usage={:?} text={}",
        start.elapsed(),
        out.usage,
        out.text
    );
    assert!(out.text.contains("\"Final\""), "{}", out.text);
    assert!(out.text.contains("ok"), "{}", out.text);
    assert!(out.usage.input_tokens > 0, "{:?}", out.usage);
    Ok(())
}
#[test]
fn verdict_proposals_best_effort_filters_invalid_claims() -> Test {
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    store.upsert_redacted_message(&scope, &Incoming::human("id1", 1, "ship must pass tests"))?;
    store.upsert_redacted_message(
        &scope,
        &Incoming {
            role: "assistant".into(),
            actor: Actor::AgentCallback,
            ..Incoming::human("id2", 2, "assistant quote")
        },
    )?;
    let many_tokens: Vec<String> = (0..18).map(|i| format!("tok{i:02}")).collect();
    store.upsert_redacted_message(&scope, &Incoming::human("id3", 3, &many_tokens.join(" ")))?;
    let mut many_claims = Vec::with_capacity(18);
    for tok in &many_tokens {
        many_claims.push(json!({
            "source_message_id": "id3",
            "kind": "goal",
            "polarity": "require",
            "quote": tok
        }));
    }
    let second_reply = json!({
        "type": "Final",
        "verdict": "complete",
        "text": "capped",
        "refs": ["id3"],
        "primary_action": null,
        "claims": many_claims,
        "requests": []
    })
    .to_string();
    let first_reply = json!({
        "type": "Final",
        "verdict": "complete",
        "text": "done",
        "refs": ["id1"],
        "primary_action": null,
        "claims": [
            {"source_message_id": "id1", "kind": "goal", "polarity": "require", "quote": "ship must pass tests"},
            {"source_message_id": "id1", "kind": "goal", "polarity": "forbid", "quote": "ship"},
            {"source_message_id": "id1", "kind": "goal", "polarity": "require", "quote": "rewritten quote not verbatim"},
            {"source_message_id": "unknown-id", "kind": "goal", "polarity": "require", "quote": "ship"},
            {"source_message_id": "id2", "kind": "goal", "polarity": "require", "quote": "assistant quote"}
        ],
        "requests": []
    })
    .to_string();
    let third_reply = json!({
        "type": "Final",
        "verdict": "complete",
        "text": "after-revoke",
        "refs": ["id1"],
        "primary_action": null,
        "claims": [
            {"source_message_id": "id1", "kind": "goal", "polarity": "require", "quote": "ship must pass tests"},
            {"source_message_id": "id1", "kind": "done_when", "polarity": "require", "quote": "pass tests"}
        ],
        "requests": []
    })
    .to_string();
    let runner = MockRunner(Mutex::new(vec![third_reply, second_reply, first_reply]));
    let cancel = AtomicBool::new(false);
    let cfg = Settings::default();
    let mut ctx = Analysis {
        brief: None,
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
    let out = ctx.run(&runner, &cfg, AnalyzeMode::Verdict, "", &cancel)?;
    assert_eq!(out["verdict"], "complete");
    let claims = ctx.store.claims(&scope)?;
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].text, "ship must pass tests");
    let out2 = ctx.run(&runner, &cfg, AnalyzeMode::Verdict, "", &cancel)?;
    assert_eq!(out2["verdict"], "complete");
    assert_eq!(ctx.store.claims(&scope)?.len(), 17);
    let src = ctx.store.message(&scope, "id1")?.ok_or("missing id1")?;
    let mut replacement =
        Claim::anchor(&scope, &src, "sup1", Kind::Goal, Polarity::Require, "ship")?;
    replacement.supersedes_id = Some(claims[0].id.clone());
    let rev = ctx.store.revision(&scope)?;
    let rev = ctx
        .store
        .append_ledger_delta_cas(&scope, rev, &[replacement])?;
    ctx.store.confirm_claim_cas(&scope, rev, "sup1")?;
    assert!(
        !ctx.store
            .claims(&scope)?
            .iter()
            .any(|c| c.id == claims[0].id)
    );
    let out3 = ctx.run(&runner, &cfg, AnalyzeMode::Verdict, "", &cancel)?;
    assert_eq!(out3["verdict"], "complete");
    let after = ctx.store.claims(&scope)?;
    assert!(after.iter().any(|c| c.text == "pass tests"));
    assert!(!after.iter().any(|c| c.id == claims[0].id));
    Ok(())
}
#[test]
fn predict_next_preserves_watermark_skips_claims_and_checks_remote_guard() -> Test {
    let dir = std::env::temp_dir().join(format!("m2predict-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let dir = dir.canonicalize()?;
    let runner = Arc::new(MockRunner(Mutex::new(vec![
        json!({"type":"Final","verdict":"complete","text":"after-seq2","refs":[],"primary_action":{"draft_prompt":"继续收尾"},"claims":[],"requests":[]}).to_string(),
        json!({"type":"Final","verdict":"complete","text":"verdict-1","refs":[],"primary_action":null,"claims":[],"requests":[]}).to_string(),
        json!({"type":"Final","verdict":"complete","text":"all-done","refs":[],"primary_action":null,"claims":[{"source_message_id":"id1","kind":"goal","polarity":"require","quote":"ship"}],"requests":[]}).to_string(),
        json!({"type":"Final","verdict":"complete","text":"remote-predict","refs":[],"primary_action":{"draft_prompt":"先跑单测"},"claims":[],"requests":[]}).to_string(),
    ])));
    let service = Service::new(&dir, runner)?;
    let base = json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t"});
    let remote_empty = service.dispatch(
        "companion:analyze",
        &json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"predict_next","text":"   "}),
    );
    assert_eq!(remote_empty["code"], "COMPANION_UNAVAILABLE");
    let remote_text = service.dispatch(
        "companion:analyze",
        &json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"predict_next","text":"接下来做什么"}),
    );
    assert_eq!(remote_text["ok"], true, "{remote_text}");
    assert_eq!(remote_text["analysis"]["verdict"], "complete");
    assert_eq!(
        remote_text["analysis"]["primary_action"]["draft_prompt"],
        "先跑单测"
    );
    let mut p = json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","projection":{"sequence":1,"threadId":"t","messages":[{"messageId":"id1","role":"user","createdAt":1,"text":"ship"}]}});
    assert_eq!(
        service.dispatch("companion:thread:reportRemoteProjection", &p)["ok"],
        true
    );
    let pred1 = service.dispatch(
        "companion:analyze",
        &json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"predict_next"}),
    );
    assert_eq!(pred1["ok"], true, "{pred1}");
    assert_eq!(pred1["analysis"]["verdict"], "complete");
    assert!(pred1["analysis"]["primary_action"].is_null());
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
    let pred2 = service.dispatch(
        "companion:analyze",
        &json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","mode":"predict_next","text":""}),
    );
    assert_eq!(pred2["ok"], true, "{pred2}");
    assert_eq!(
        pred2["analysis"]["primary_action"]["draft_prompt"],
        "继续收尾"
    );
    assert_eq!(
        service.dispatch("companion:thread:state", &base)["analyzedThrough"],
        1
    );
    drop(service);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn config_load_caps_legacy_supervision_rounds_only() -> Test {
    let dir = std::env::temp_dir().join(format!("m2rounds-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let dir = dir.canonicalize()?;
    let mut cfg = Settings::default();
    cfg.save(&dir)?;
    let path = dir.join("companion/config.json");
    let legacy = r#"{"effort":"medium","supervision":{"maxRounds":25}}"#;
    std::fs::write(&path, legacy)?;
    let loaded = Settings::load(&dir);
    let saved = std::fs::read_to_string(&path)?;
    std::fs::write(&path, r#"{"supervision":{"maxRounds":0}}"#)?;
    let zero = Settings::load(&dir);
    cfg.supervision.max_rounds = 21;
    let save = cfg.save(&dir);
    std::fs::remove_dir_all(dir)?;

    let loaded = loaded?;
    assert_eq!(loaded.supervision.max_rounds, 20);
    assert_eq!(loaded.effort, "medium");
    assert_eq!(saved, legacy);
    assert!(matches!(zero, Err(Error::Invalid)));
    assert!(matches!(save, Err(Error::Invalid)));
    Ok(())
}
#[test]
fn config_defaults_and_supervision_max_rounds_bounds() -> Test {
    let mut cfg = Settings::default();
    assert_eq!(cfg.effort, "max");
    assert_eq!(cfg.timeout_secs, 60);
    assert_eq!(cfg.supervision.max_rounds, 5);
    assert!(cfg.validate().is_ok());
    assert!(
        builtin_model_presets()
            .iter()
            .any(|p| p.backend == Backend::MuseCode
                && p.model_id == "muse-ember-1.1"
                && p.effort == "max"
                && p.default)
    );
    for invalid in [0, 21] {
        cfg.supervision.max_rounds = invalid;
        assert!(cfg.validate().is_err(), "max_rounds={invalid}");
    }
    for valid in [1, 20] {
        cfg.supervision.max_rounds = valid;
        assert!(cfg.validate().is_ok(), "max_rounds={valid}");
    }
    Ok(())
}

#[test]
fn four_hop_serialized_evidence_budget() -> Test {
    struct Reads(Mutex<usize>);
    impl CompanionRunner for Reads {
        fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
            let mut round = self.0.lock().map_err(|_| Error::Invalid)?;
            *round += 1;
            let text = if *round < 4 {
                json!({"type":"NeedRead","requests":vec![json!({"op":"read_git_diff","path":"big"});4]})
            } else {
                let arrays: Vec<_> = prompt
                    .lines()
                    .filter_map(|l| l.strip_prefix("回读结果")?.rsplit_once('：').map(|p| p.1))
                    .collect();
                assert_eq!(arrays.len(), 3);
                for a in &arrays {
                    assert!(a.len() <= 12288);
                    assert_eq!(serde_json::from_str::<Vec<Value>>(a)?.len(), 4);
                }
                let bytes = arrays.iter().map(|a| a.len()).sum::<usize>();
                assert!((35000..=36 * 1024).contains(&bytes), "{bytes}");
                json!({"type":"Final","verdict":"complete","text":"ok","decision_kind":"correct_drift"})
            };
            Ok(Output {
                text: text.to_string(),
                usage: Usage::default(),
            })
        }
    }
    let mut db = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let out = Analysis {
        brief: None,
        store: &mut db,
        scope: &scope,
        memory: ProjectMemory {
            memory_enabled: false,
            project_root: Path::new("/missing"),
            vault_dir: Path::new("/missing"),
        },
        diffs: &json!({"big":"x".repeat(20000)}),
        project_root: None,
        workspace: None,
    }
    .run(
        &Reads(Mutex::new(0)),
        &Settings::default(),
        AnalyzeMode::Verdict,
        "",
        &AtomicBool::new(false),
    )?;
    assert_eq!(out["hop"], 4);
    assert_eq!(out["decision_kind"], "correct_drift");
    Ok(())
}

#[test]
fn independent_timeline_tail_and_stream_visibility() -> Test {
    struct Tracks;
    impl CompanionRunner for Tracks {
        fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
            let data: Value =
                serde_json::from_str(prompt.rsplit_once("证据=").ok_or(Error::Invalid)?.1)?;
            for (field, n) in [
                ("humanTimeline", 10),
                ("mainReplies", 6),
                ("subagentSummaries", 6),
            ] {
                assert_eq!(data[field].as_array().map(Vec::len), Some(n), "{field}");
            }
            assert!(data["humanTimeline"].to_string().contains("human1\""));
            assert!(!data["humanTimeline"].to_string().contains("human0\""));
            assert!(data["mainReplies"].to_string().contains("endmarker"));
            let preview = data["liveStreamingPreview"]
                .as_str()
                .ok_or(Error::Invalid)?;
            assert!(preview.ends_with("live-end") && preview.len() <= 1024);
            assert!(!prompt.contains("stream-id"));
            Ok(Output{text:json!({"type":"Final","verdict":"complete","text":"ok","refs":["human1","main6","agent19"]}).to_string(),usage:Usage::default()})
        }
    }
    let mut db = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("remote", "p", "w", "t")?;
    let mut rows = vec![];
    for i in 0..11 {
        rows.push(
            json!({"messageId":format!("human{i}"),"role":"user","createdAt":1,"text":"goal"}),
        );
    }
    for i in 0..7 {
        rows.push(json!({"messageId":format!("main{i}"),"role":"assistant","createdAt":2,"text":format!("start{}endmarker","中".repeat(3200))}));
    }
    for i in 0..20 {
        rows.push(json!({"messageId":format!("agent{i}"),"role":"user","createdBy":"agent","createdAt":3,"text":"callback"}));
    }
    rows.push(json!({"messageId":"stream-id","role":"assistant","createdAt":4,"streaming":true,"text":format!("{}live-end","中".repeat(600))}));
    db.ingest_remote_projection(
        &scope,
        &json!({"threadId":"t","sequence":1,"messages":rows}),
    )?;
    let mut ctx = Analysis {
        brief: None,
        store: &mut db,
        scope: &scope,
        memory: ProjectMemory {
            memory_enabled: false,
            project_root: Path::new("/missing"),
            vault_dir: Path::new("/missing"),
        },
        diffs: &Value::Null,
        project_root: None,
        workspace: None,
    };
    let cancel = AtomicBool::new(false);
    let cfg = Settings::default();
    assert_eq!(
        ctx.run(&Tracks, &cfg, AnalyzeMode::Verdict, "", &cancel)?["verdict"],
        "complete"
    );
    let bad = MockRunner(Mutex::new(vec![
        json!({"type":"Final","verdict":"complete","text":"ok","refs":["stream-id"]}).to_string(),
    ]));
    assert_eq!(
        ctx.run(&bad, &cfg, AnalyzeMode::Verdict, "", &cancel)?["verdict"],
        "insufficient_evidence"
    );
    Ok(())
}

#[test]
fn director_infers_legacy_decisions() -> Test {
    for (verdict, draft, expected) in [
        ("missing_items", true, "fix_gap"),
        ("waiting_user", false, "ask_decision"),
        ("insufficient_evidence", false, "verify_risk"),
        ("complete", true, "propose_next_scope"),
        ("complete", false, "ready_to_close"),
    ] {
        let reply = json!({"type":"Final","text":"ok","verdict":verdict,"primary_action":draft.then(||json!({"draft_prompt":"test"}))});
        let out = analyze(vec![reply.to_string()], AnalyzeMode::Director)?;
        assert_eq!(out["decision_kind"], expected);
        assert_eq!(out["hop"], 1);
    }
    Ok(())
}

#[test]
fn codex_parse_ignores_nonfatal_error_item_without_blocking() -> Test {
    let raw = [
        r#"{"type":"item.completed","item":{"id":"i0","type":"error","message":"skipped broken agent"}}"#,
        r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"{\"type\":\"Final\",\"verdict\":\"complete\",\"text\":\"ok\"}"}}"#,
        r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":4,"output_tokens":5}}"#,
    ]
    .join("\n");
    let out = parse_codex(&raw)?;
    assert_eq!(
        out.text,
        r#"{"type":"Final","verdict":"complete","text":"ok"}"#
    );
    assert_eq!(out.usage.cached_tokens, 4);
    let err_only =
        r#"{"type":"item.completed","item":{"id":"i0","type":"error","message":"warn"}}"#;
    assert!(matches!(parse_codex(err_only), Err(Error::Invalid)));
    assert!(matches!(
        parse_codex(r#"{"type":"error","message":"fatal"}"#),
        Err(Error::Unavailable)
    ));
    Ok(())
}

#[test]
fn wave11a_visit_recorded_events_do_not_advance_sync_sequence() -> Test {
    let dir = std::env::temp_dir().join(format!("wave11a-sync-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("source.sqlite");
    let src = rusqlite::Connection::open(&path)?;
    src.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER,event_type TEXT,payload_json TEXT) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1,'message.updated','{\"messageId\":\"m1\"}');
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER,streaming INTEGER) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES('t','m1','user','{\"text\":\"ship\"}',1,0);",
    )?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        src.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    let mut db = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    let first = db.sync_local(&scope, &path)?;
    assert_eq!(first.sequence, 1);
    assert_eq!(first.changed, 1);
    // seq2 has NULL event_type (must not be filtered out), seq3 is a visit
    // event (must be skipped without blocking later events), seq4 carries m3.
    src.execute_batch(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m2','user','{\"text\":\"null-typed\"}',2,0),('t','m3','user','{\"text\":\"next\"}',3,0);
        INSERT INTO orchestration_events VALUES('thread','t',2,NULL,'{\"messageId\":\"m2\"}'),('thread','t',3,'thread.visit-recorded','{\"messageId\":\"m2\"}'),('thread','t',4,'message.updated','{\"messageId\":\"m3\"}');",
    )?;
    let mixed = db.sync_local(&scope, &path)?;
    assert_eq!(
        mixed.sequence, 4,
        "visit-recorded must not block later events"
    );
    assert_eq!(mixed.changed, 2, "NULL event_type m2 and m3 must both sync");
    src.execute_batch(
        "INSERT INTO orchestration_events VALUES('thread','t',5,'thread.visit-recorded','{\"messageId\":\"m3\"}');",
    )?;
    let visit = db.sync_local(&scope, &path)?;
    assert_eq!(
        visit.sequence, 4,
        "visit-recorded must not advance sequence"
    );
    assert_eq!(visit.changed, 0);
    drop(src);
    drop(db);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn wave11a_l1_passive_unbounded_and_l2_autopilot_capped_under_human_echo() -> Test {
    let dir = std::env::temp_dir().join(format!("wave11a-rounds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let hub = dir.join("hub");
    std::fs::create_dir_all(&hub)?;
    let path = dir.join("source.sqlite");
    let src = rusqlite::Connection::open(&path)?;
    src.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1);
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES('t','m1','user','{\"text\":\"ship\"}',1);",
    )?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        src.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    let reply = json!({"type":"Final","verdict":"complete","text":"done"}).to_string();
    let runner = Arc::new(MockRunner(Mutex::new(vec![reply; 8])));
    let service = Service::new(&hub, runner)?;
    let p = json!({"environmentId":"local","projectId":"p","worktreeId":"w","threadId":"t","statePath":path});
    let mut auto = p.clone();
    auto["automatic"] = true.into();
    // L1 passive: automatic analyzes never consume max_rounds.
    let set_l1 = service.dispatch(
        "companion:config:set",
        &json!({"config":{"supervision":{"maxRounds":2,"l2AutoSendExperimental":false}}}),
    );
    assert_eq!(set_l1["ok"], true, "{set_l1}");
    assert_eq!(
        service.dispatch("companion:supervise:start", &p)["supervising"],
        true
    );
    for _ in 0..4 {
        let out = service.dispatch("companion:analyze", &auto);
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(
            out["rounds"], 0,
            "L1 passive must not consume rounds: {out}"
        );
    }
    // L2 autopilot: the rounds cap holds even when each auto-sent message
    // echoes back through sync as a human user message.
    let set_l2 = service.dispatch(
        "companion:config:set",
        &json!({"config":{"supervision":{"maxRounds":2,"l2AutoSendExperimental":true}}}),
    );
    assert_eq!(set_l2["ok"], true, "{set_l2}");
    assert_eq!(
        service.dispatch("companion:supervise:start", &p)["supervising"],
        true
    );
    let first = service.dispatch("companion:analyze", &auto);
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["rounds"], 1, "{first}");
    src.execute_batch(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m2','user','{\"text\":\"echo-1\"}',2);
        INSERT INTO orchestration_events VALUES('thread','t',2);",
    )?;
    let echo_state = service.dispatch("companion:thread:state", &p);
    assert_eq!(
        echo_state["rounds"], 1,
        "human echo must not reset L2 rounds: {echo_state}"
    );
    let second = service.dispatch("companion:analyze", &auto);
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["rounds"], 2, "{second}");
    src.execute_batch(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t','m3','user','{\"text\":\"echo-2\"}',3);
        INSERT INTO orchestration_events VALUES('thread','t',3);",
    )?;
    let echo_state = service.dispatch("companion:thread:state", &p);
    assert_eq!(
        echo_state["rounds"], 2,
        "human echo must not reset L2 rounds: {echo_state}"
    );
    let blocked = service.dispatch("companion:analyze", &auto);
    assert_eq!(blocked["ok"], false, "{blocked}");
    assert_eq!(blocked["code"], "INVALID_PARAMS", "{blocked}");
    drop(src);
    drop(service);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn wave11a_director_ready_to_close_may_carry_short_draft() -> Test {
    struct Capturing(Mutex<String>);
    impl CompanionRunner for Capturing {
        fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
            *self.0.lock().map_err(|_| Error::Invalid)? = prompt.to_owned();
            Ok(Output {
                text: json!({"type":"Final","verdict":"complete","decision_kind":"ready_to_close","text":"完成","primary_action":{"draft_prompt":"我先验收一下，没问题再推送"}})
                    .to_string(),
                usage: Usage::default(),
            })
        }
    }
    let captured = Arc::new(Capturing(Mutex::new(String::new())));
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t")?;
    store.upsert_redacted_message(&scope, &Incoming::human("id1", 1, "hello"))?;
    let mut ctx = Analysis {
        brief: None,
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
    let out = ctx.run(
        captured.as_ref(),
        &Settings::default(),
        AnalyzeMode::Director,
        "",
        &AtomicBool::new(false),
    )?;
    let prompt = captured.0.lock().map_err(|_| Error::Invalid)?.clone();
    assert!(prompt.contains("ready_to_close"));
    assert!(prompt.contains("供主输入框 Tab 一键补全"));
    assert!(prompt.contains("10～40字"));
    assert!(prompt.contains("确实无合适后续回复时才填 null"));
    assert!(prompt.contains("primary_action.draft_prompt"));
    assert!(!prompt.contains("decision_kind=ready_to_close、primary_action=null"));
    assert!(!prompt.contains("ready_to_close、primary_action=null"));
    assert_eq!(out["verdict"], "complete");
    assert_eq!(out["decision_kind"], "ready_to_close");
    assert_eq!(
        out["primary_action"]["draft_prompt"],
        "我先验收一下，没问题再推送"
    );
    Ok(())
}
