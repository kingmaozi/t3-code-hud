use super::tests::{TestDir, make_test_router, write_official_memory_plugin};
use super::*;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, RwLock};
use std::time::Instant;
use t3_control::{
    AgyQuotaConfig, AgyQuotaReader, ArtifactAccessService, ArtifactAppInfo, DevinQuotaConfig,
    DevinQuotaReader, ExternalQuotaAggregator, GuardianConfig, GuardianManager, HudUpdater,
    HudUpdaterConfig, MockAgyCommandRunner, MockArtifactOpener, MockHttpTransport, MockLaunchd,
    MockMuseCommandRunner, MockProcessEnvInspector, MuseQuotaConfig, MuseQuotaReader,
    OpencodeGoQuotaConfig, OpencodeGoQuotaReader, TaskBoard, TaskBoardConfig, TelemetryGuardConfig,
    TelemetryGuardService, UnavailableUpdaterRuntime,
};
use t3_core::T3Result;
use t3_memory::{MemoryVault, NoopEmbedProvider};
use t3_plugin_host::PluginHost;
use t3_telemetry::{SharedTelemetryAggregator, TelemetryPaths};

#[test]
fn router_dispatches_phase2_context_memory_setup_config_git_and_artifact_rpcs() -> T3Result<()> {
    let dir = TestDir::new("phase2")?;
    let builtin = dir.0.join("builtin");
    write_official_memory_plugin(&builtin)?;

    let hub_dir = dir.0.join("hub");
    let plugin_dir = dir.0.join("hud-plugin");
    let vault_dir = hub_dir.join("memory");
    let proj = dir.0.join("proj-repo");
    fs::create_dir_all(&hub_dir)?;
    fs::create_dir_all(&plugin_dir)?;
    fs::create_dir_all(&vault_dir)?;
    fs::create_dir_all(&proj)?;
    fs::create_dir_all(dir.0.join(".codex"))?;
    let local_env = "11111111-2222-4333-8444-555555555555";
    fs::write(dir.0.join("environment-id"), format!("{local_env}\n"))?;
    fs::write(
        dir.0.join("settings.json"),
        r#"{"providerInstances":{"codex":{"enabled":true,"driver":"codex","displayName":"Codex"}}}"#,
    )?;

    // Seed statev2.sqlite for hub:getContext and artifact ownership checks.
    let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
    db.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT, title TEXT, deleted_at TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, default_provider TEXT, updated_at TEXT, payload_json TEXT);",
    )
    .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
    db.execute(
        "INSERT INTO projection_projects VALUES ('p1', ?1, 'Proj Repo', NULL)",
        [proj.to_string_lossy().as_ref()],
    )
    .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES ('t1', 'p1', 'Chat', 'codex', '2026-12-10T00:00:00Z', '{}')",
        [],
    )
    .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
    drop(db);

    // Seed a real git commit for git:commitDetail.
    let run_git_test = |args: &[&str]| {
        let _ = Command::new("git")
            .args(args)
            .current_dir(&proj)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output();
    };
    run_git_test(&["init"]);
    fs::write(proj.join("hello.rs"), "fn hi() {}\n")?;
    run_git_test(&["add", "."]);
    run_git_test(&["commit", "-m", "feat: add hi"]);
    let sha_out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&proj)
        .output()?;
    let sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_owned();

    // Seed an AGY brain artifact for thread `t1` + mock opener (zero OS popups).
    let brain_dir = dir
        .0
        .join(".gemini")
        .join("antigravity")
        .join("brain")
        .join("t1");
    fs::create_dir_all(&brain_dir)?;
    let md_art = brain_dir.join("implementation_plan.md");
    fs::write(&md_art, "# Hello Artifact\n")?;
    let app_dir = dir.0.join("Applications").join("FakeEditor.app");
    fs::create_dir_all(&app_dir)?;
    let mock_opener = Arc::new(MockArtifactOpener::new());
    mock_opener.set_apps(vec![ArtifactAppInfo {
        name: "FakeEditor".to_owned(),
        path: app_dir.to_string_lossy().into_owned(),
        is_default: true,
    }]);

    let memory_vault = Arc::new(MemoryVault::open_offline(&vault_dir)?);
    let plugin_host = Arc::new(PluginHost::new(&hub_dir, &builtin));
    let mut board_cfg = TaskBoardConfig::with_home_dir(&dir.0);
    board_cfg.hub_plans_dir = hub_dir.join("task-plans");
    board_cfg.t3_db_path = dir.0.join("statev2.sqlite");
    let task_board = Arc::new(TaskBoard::new(board_cfg));
    let artifact_access = Arc::new(
        ArtifactAccessService::new(&dir.0, Vec::new())
            .with_board((*task_board).clone())
            .with_opener(mock_opener.clone()),
    );
    let router = HubRouter::new(HubRouterServices {
        memory_vault,
        embed_provider: Arc::new(NoopEmbedProvider),
        embed_url: "offline".to_owned(),
        telemetry: Arc::new(SharedTelemetryAggregator::new(TelemetryPaths {
            statev2_db: dir.0.join("statev2.sqlite"),
            model_rates_path: dir.0.join("usage-model-rates.json"),
            muse_sessions_root: dir.0.join("muse-sessions"),
            muse_index_db: dir.0.join("muse-index.db"),
            codex_sessions_root: dir.0.join("codex-sessions"),
            agy_providers_root: dir.0.join("agy-providers"),
            devin_sessions_db: dir.0.join("devin-sessions.db"),
        })),
        plugin_host,
        task_board,
        artifact_access,
        quota_aggregator: Arc::new(ExternalQuotaAggregator::new(
            "env-p2-local",
            AgyQuotaReader::new(
                AgyQuotaConfig::with_base_dir(dir.0.join(".t3")),
                MockAgyCommandRunner::new(),
            ),
            DevinQuotaReader::new(
                DevinQuotaConfig::with_home_dir(&dir.0),
                MockHttpTransport::new(),
            ),
            OpencodeGoQuotaReader::new(
                OpencodeGoQuotaConfig::with_home_dir(&dir.0),
                MockHttpTransport::new(),
            ),
            MuseQuotaReader::new(
                MuseQuotaConfig {
                    bin_path_override: Some(dir.0.join("__no_muse_bin__")),
                    ..MuseQuotaConfig::with_home_dir(&dir.0)
                },
                MockMuseCommandRunner::default(),
            ),
        )),
        telemetry_guard: Arc::new(TelemetryGuardService::new(
            TelemetryGuardConfig {
                plugin_dir: plugin_dir.clone(),
                profile_file: dir.0.join(".zshrc"),
                policy_path: dir.0.join("policy.json"),
            },
            MockProcessEnvInspector::new(),
        )),
        guardian: Arc::new(GuardianManager::new(
            GuardianConfig::with_home_dir(&dir.0, 501),
            MockLaunchd::new(),
        )),
        hud_updater: Arc::new(HudUpdater::new(
            HudUpdaterConfig::with_plugin_dir(&plugin_dir),
            MockHttpTransport::new(),
        )),
        updater_runtime: Arc::new(UnavailableUpdaterRuntime),
        home_dir: dir.0.clone(),
        hub_dir,
        plugin_dir,
        watch_pid: None,
        meta: Arc::new(RwLock::new(DaemonRuntimeMeta {
            pid: std::process::id(),
            started_at: Instant::now(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            socket_path: dir.0.join("hubd.sock"),
            http_url: "http://127.0.0.1:0".to_owned(),
            token: "test-token".to_owned(),
            http_socket_path: None,
        })),
    });

    // Install official memory plugin to open memory:* gate.
    assert_eq!(
        router.dispatch(
            "hubPlugins:install",
            json!({ "id": "t3-hub-memory" }),
            false
        )["ok"],
        true
    );

    // 1. hub:getContext
    let ctx = router.dispatch(
        "hub:getContext",
        json!({ "threadHint": format!("t3code://app/#/{local_env}/t1") }),
        false,
    );
    assert_eq!(ctx["ok"], true);
    assert_eq!(ctx["projectRoot"], proj.to_string_lossy().as_ref());
    assert_eq!(ctx["isRemote"], false);

    // 2. memory:setup + memory:agentAccess:get/set + memory:connections
    let setup = router.dispatch("memory:setup", json!({}), false);
    assert_eq!(setup["ok"], true);
    assert_eq!(setup["setupSummary"]["configured"], 1);
    let access_off = router.dispatch("memory:agentAccess:set", json!({ "enabled": false }), false);
    assert_eq!(access_off["ok"], true);
    assert_eq!(access_off["enabled"], false);
    let access_get = router.dispatch("memory:agentAccess:get", json!({}), false);
    assert_eq!(access_get["enabled"], false);
    let conns = router.dispatch("memory:connections", json!({}), false);
    assert_eq!(conns["ok"], true);
    assert_eq!(conns["agents"].as_array().map(Vec::len), Some(6));

    // 3. config:get / config:set
    let cfg_set = router.dispatch(
        "config:set",
        json!({ "userLang": "en", "autoHotUpdate": false }),
        false,
    );
    assert_eq!(cfg_set["ok"], true);
    assert_eq!(cfg_set["userLang"], "en");
    assert_eq!(cfg_set["autoHotUpdate"], false);
    let cfg_get = router.dispatch("hud:config:get", json!({}), false);
    assert_eq!(cfg_get["userLang"], "en");

    // 4. git:commitDetail + git:remoteGraph + git:remoteCommitDetail
    let detail = router.dispatch(
        "git:commitDetail",
        json!({ "repoPath": proj.to_string_lossy(), "commitSha": sha }),
        false,
    );
    assert_eq!(detail["ok"], true);
    assert_eq!(detail["subject"], "feat: add hi");

    let rgraph = router.dispatch(
        "git:remoteGraph",
        json!({
            "cwd": "/srv/app",
            "nativeCommits": [{ "hash": sha, "parents": [], "subject": "remote tip" }]
        }),
        false,
    );
    assert_eq!(rgraph["ok"], true);
    let rdetail = router.dispatch(
        "git:remoteCommitDetail",
        json!({ "hash": sha, "commitMeta": { "subject": "remote tip" } }),
        false,
    );
    assert_eq!(rdetail["ok"], true);

    // 5. Artifact dock actions (board:openArtifact, artifact:listApps, openDefault, openWith)
    let base_art = json!({
        "path": md_art.to_string_lossy(),
        "projectRoot": proj.to_string_lossy(),
        "threadId": "t1"
    });
    let preview = router.dispatch(
        "board:openArtifact",
        json!({
            "path": md_art.to_string_lossy(),
            "projectRoot": proj.to_string_lossy(),
            "threadId": "t1",
            "operation": "preview"
        }),
        false,
    );
    assert_eq!(preview["ok"], true);
    assert_eq!(preview["kind"], "markdown");

    let apps = router.dispatch("artifact:listApps", base_art.clone(), false);
    assert_eq!(apps["ok"], true);
    assert_eq!(apps["apps"].as_array().map(Vec::len), Some(1));

    let opened = router.dispatch("artifact:openDefault", base_art, false);
    assert_eq!(opened["ok"], true);
    assert_eq!(opened["kind"], "opened");

    let open_with = router.dispatch(
        "artifact:openWith",
        json!({
            "path": md_art.to_string_lossy(),
            "projectRoot": proj.to_string_lossy(),
            "threadId": "t1",
            "appPath": app_dir.to_string_lossy()
        }),
        false,
    );
    assert_eq!(open_with["ok"], true);
    assert_eq!(open_with["kind"], "opened-with");
    assert_eq!(open_with["appName"], "FakeEditor");
    assert_eq!(mock_opener.calls().len(), 3);
    Ok(())
}

#[test]
fn router_dispatches_all_11_active_frontend_rpcs_with_strict_guards() -> T3Result<()> {
    let dir = TestDir::new("active11")?;
    let builtin = dir.0.join("builtin");
    write_official_memory_plugin(&builtin)?;
    let mock_folder = Arc::new(MockFolderOpener::new());
    let (router, _agy) = make_test_router(&dir.0, &builtin)?;
    let router = router.with_folder_opener(Arc::clone(&mock_folder) as Arc<dyn FolderOpener>);

    // Enable t3-hub-memory plugin so memory:* / embed:* gate is open.
    assert_eq!(
        router.dispatch(
            "hubPlugins:install",
            json!({ "id": "t3-hub-memory" }),
            false
        )["ok"],
        true
    );

    // 1. providerResources:list & providerResources:toggle
    let codex_dir = dir.0.join(".codex");
    fs::create_dir_all(&codex_dir)?;
    let codex_toml = codex_dir.join("config.toml");
    fs::write(
        &codex_toml,
        "model = \"gpt-6.2-sol\"\n[mcp_servers.sample]\ncommand = \"node\"\nenabled = true\n",
    )?;
    let listed = router.dispatch("providerResources:list", json!({}), false);
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["providers"].as_array().map(Vec::len), Some(6));
    let toggled = router.dispatch(
        "providerResources:toggle",
        json!({
            "provider": "codex",
            "kind": "mcp",
            "id": "sample",
            "enabled": false
        }),
        false,
    );
    assert_eq!(toggled["ok"], true);
    assert_eq!(toggled["enabled"], false);
    let toml_after = fs::read_to_string(&codex_toml)?;
    assert!(toml_after.contains("model = \"gpt-6.2-sol\""));
    assert!(toml_after.contains("enabled = false"));

    // 2. memory:runtimeHints:get & memory:runtimeHints:set
    let hints_get = router.dispatch("memory:runtimeHints:get", json!({}), false);
    assert_eq!(hints_get["ok"], true);
    assert_eq!(hints_get["trusted"], true);
    assert_eq!(hints_get["isDefault"], true);
    let hints_set = router.dispatch(
        "memory:runtimeHints:set",
        json!({ "planUpdateHint": "Custom router hint", "enabled": false }),
        false,
    );
    assert_eq!(hints_set["ok"], true);
    assert_eq!(hints_set["enabled"], false);
    assert_eq!(hints_set["planUpdateHint"], "Custom router hint");

    // 3. embed:test, embed:trim, embed:switch
    let test_res = router.dispatch("embed:test", json!({}), false);
    assert_eq!(test_res["ok"], false);
    assert_eq!(test_res["error"], "fts_unavailable");
    let trim_res = router.dispatch("embed:trim", json!({}), false);
    assert_eq!(trim_res["ok"], false);
    let bad_switch = router.dispatch(
        "embed:switch",
        json!({
            "mode": "mlx",
            "modelId": "mlx-community/Octen-Embedding-4B-MLX-4bit",
            "embedUrl": "http://example.com/v1/embeddings"
        }),
        false,
    );
    assert_eq!(bad_switch["ok"], false);
    assert_eq!(bad_switch["code"], "INVALID_EMBED_URL");
    let ok_switch = router.dispatch(
        "embed:switch",
        json!({
            "mode": "mlx",
            "modelId": "mlx-community/Octen-Embedding-4B-MLX-4bit"
        }),
        false,
    );
    assert_eq!(ok_switch["ok"], true);
    assert_eq!(ok_switch["persisted"], true);
    assert_eq!(ok_switch["serviceStatus"], "unavailable");

    // 4. memory:worktreeInfo, memory:promote, memory:openFolder, memory:pinToAgentsMd
    // Fail-closed without projectRoot or with global scope:
    for action in [
        "memory:worktreeInfo",
        "memory:promote",
        "memory:openFolder",
        "memory:pinToAgentsMd",
    ] {
        let missing = router.dispatch(action, json!({}), false);
        assert_eq!(
            missing["ok"], false,
            "{action} must fail without projectRoot"
        );
        let global = router.dispatch(
            action,
            json!({ "projectRoot": "/tmp", "projectSlug": "_global", "id": "m1" }),
            false,
        );
        assert_eq!(global["ok"], false, "{action} must reject _global");
    }

    // Seed real git repo + linked worktree
    let main_repo = dir.0.join("git-main");
    let wt_repo = dir.0.join("git-wt");
    fs::create_dir_all(&main_repo)?;
    let run_git = |cwd: &Path, args: &[&str]| -> T3Result<()> {
        let status = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .status()?;
        assert!(status.success(), "git {args:?} failed");
        Ok(())
    };
    run_git(&main_repo, &["init", "-b", "main"])?;
    fs::write(main_repo.join("AGENTS.md"), "# Existing User Rules\n")?;
    run_git(&main_repo, &["add", "."])?;
    run_git(&main_repo, &["commit", "-m", "init"])?;
    run_git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            &wt_repo.to_string_lossy(),
        ],
    )?;

    let wt_info = router.dispatch(
        "memory:worktreeInfo",
        json!({ "projectRoot": wt_repo.to_string_lossy() }),
        false,
    );
    assert_eq!(wt_info["ok"], true);
    assert_eq!(wt_info["isLinkedWorktree"], true);
    assert_eq!(wt_info["branchName"], "wt-branch");

    let saved = router.dispatch(
        "memory:save",
        json!({
            "projectRoot": wt_repo.to_string_lossy(),
            "title": "Router WT Note",
            "content": "Verify promote and pin via HubRouter",
            "module": "constraints",
            "scope": "worktree"
        }),
        false,
    );
    assert_eq!(saved["ok"], true);
    let mem_id = saved["item"]["id"].as_str().unwrap_or("").to_owned();
    assert!(!mem_id.is_empty());

    let promoted = router.dispatch(
        "memory:promote",
        json!({
            "projectRoot": wt_repo.to_string_lossy(),
            "id": mem_id,
            "scope": "project"
        }),
        false,
    );
    assert_eq!(promoted["ok"], true);
    assert_eq!(promoted["promoted"], true);
    assert_eq!(promoted["item"]["scope"], "shared");

    let opened = router.dispatch(
        "memory:openFolder",
        json!({ "projectRoot": main_repo.to_string_lossy() }),
        false,
    );
    assert_eq!(opened["ok"], true);
    assert_eq!(opened["opened"], true);
    assert_eq!(mock_folder.calls().len(), 1);

    let pinned = router.dispatch(
        "memory:pinToAgentsMd",
        json!({
            "projectRoot": main_repo.to_string_lossy(),
            "id": mem_id
        }),
        false,
    );
    assert_eq!(pinned["ok"], true);
    let agents_after = fs::read_to_string(main_repo.join("AGENTS.md"))?;
    assert!(agents_after.contains("# Existing User Rules"));
    assert!(agents_after.contains(&format!("<!-- pinned:{mem_id} -->")));

    // Verify memory plugin gate blocks all new memory/embed actions when disabled.
    assert_eq!(
        router.dispatch(
            "hubPlugins:setEnabled",
            json!({ "id": "t3-hub-memory", "enabled": false }),
            false
        )["ok"],
        true
    );
    for action in [
        "memory:runtimeHints:get",
        "memory:runtimeHints:set",
        "embed:test",
        "embed:trim",
        "embed:switch",
        "memory:worktreeInfo",
        "memory:promote",
        "memory:openFolder",
        "memory:pinToAgentsMd",
    ] {
        let blocked = router.dispatch(action, json!({}), false);
        assert_eq!(blocked["ok"], false);
        assert_eq!(blocked["code"], "PLUGIN_DISABLED");
    }
    Ok(())
}
