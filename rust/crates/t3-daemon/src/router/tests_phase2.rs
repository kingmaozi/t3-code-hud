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

fn phase1_router(dir: &TestDir) -> T3Result<HubRouter> {
    let builtin = dir.0.join("builtin");
    write_official_memory_plugin(&builtin)?;
    let (router, _) = make_test_router(&dir.0, &builtin)?;
    Ok(router)
}

fn phase1_enable_memory(router: &HubRouter) {
    let installed = router.dispatch("hubPlugins:install", json!({"id":"t3-hub-memory"}), false);
    assert_eq!(installed["ok"], true, "{installed}");
    let enabled = router.dispatch(
        "hubPlugins:setEnabled",
        json!({"id": "t3-hub-memory", "enabled": true}),
        false,
    );
    assert_eq!(enabled["ok"], true, "{enabled}");
}

#[test]
fn codegraph_health_refresh_and_remote_readonly() -> T3Result<()> {
    let dir = TestDir::new("cg-health")?;
    let router = phase1_router(&dir)?;
    let proj = dir.0.join("cgproj");
    fs::create_dir_all(proj.join("src"))?;
    fs::write(proj.join("src/lib.rs"), "pub fn alive() -> u32 { 42 }\n")?;

    // Unindexed project: zero-write health reports the empty snapshot.
    let health = router.dispatch("codegraph:health", json!({"projectRoot": proj}), false);
    assert_eq!(health["ok"], true, "{health}");
    assert_eq!(health["indexed"], false);
    assert!(health["status"].is_null(), "{health}");
    assert!(health["bloat"].is_null(), "{health}");
    assert_eq!(health["topModules"], json!([]));

    // Remote markers are rejected before any store access.
    let remote = router.dispatch(
        "codegraph:health",
        json!({"projectRoot": proj, "remote": true}),
        false,
    );
    assert_eq!(remote["code"], "REMOTE_READONLY", "{remote}");
    let remote_env = router.dispatch(
        "codegraph:refresh",
        json!({"projectRoot": proj, "environmentId": "remote-env-xyz", "threadId": "t1"}),
        false,
    );
    assert_eq!(remote_env["code"], "REMOTE_READONLY", "{remote_env}");

    // Refresh performs the incremental sync and returns the same snapshot + stats.
    let refreshed = router.dispatch("codegraph:refresh", json!({"projectRoot": proj}), false);
    assert_eq!(refreshed["ok"], true, "{refreshed}");
    assert_eq!(refreshed["indexed"], true);
    assert!(
        refreshed["syncStats"]["indexedFiles"]
            .as_u64()
            .is_some_and(|n| n >= 1),
        "{refreshed}"
    );
    assert!(
        refreshed["status"]["fileCount"]
            .as_u64()
            .is_some_and(|n| n >= 1),
        "{refreshed}"
    );
    assert!(
        refreshed["bloat"]["oversizedFiles"].is_array(),
        "{refreshed}"
    );
    assert!(refreshed["bloat"]["moduleCycles"].is_array(), "{refreshed}");
    assert!(
        refreshed["topModules"]
            .as_array()
            .is_some_and(|m| !m.is_empty()),
        "{refreshed}"
    );

    // Health now observes the index read-only.
    let health2 = router.dispatch("codegraph:health", json!({"projectRoot": proj}), false);
    assert_eq!(health2["ok"], true, "{health2}");
    assert_eq!(health2["indexed"], true);
    assert!(
        health2["status"]["fileCount"]
            .as_u64()
            .is_some_and(|n| n >= 1),
        "{health2}"
    );
    Ok(())
}

#[test]
fn memory_defects_and_drift_scan_local_and_remote() -> T3Result<()> {
    let dir = TestDir::new("mem-defects")?;
    let router = phase1_router(&dir)?;
    let proj = dir.0.join("memproj");
    fs::create_dir_all(proj.join("src"))?;
    fs::write(proj.join("src/live.rs"), "pub fn alive() {}\n")?;

    // Memory plugin gate applies to the new actions while disabled
    // (a fresh official plugin may start enabled, so disable explicitly).
    phase1_enable_memory(&router);
    let disabled = router.dispatch(
        "hubPlugins:setEnabled",
        json!({"id": "t3-hub-memory", "enabled": false}),
        false,
    );
    assert_eq!(disabled["ok"], true, "{disabled}");
    let gated = router.dispatch("memory:defects", json!({"projectRoot": proj}), false);
    assert_eq!(gated["code"], "PLUGIN_DISABLED", "{gated}");
    phase1_enable_memory(&router);

    let saved = router.dispatch(
        "memory:save",
        json!({
            "projectRoot": proj,
            "title": "关键缺陷：回调幂等缺失",
            "content": "重复回调可能重复扣款，必须先补唯一约束。",
            "module": "pitfalls",
            "defectState": "deferred",
            "severity": "critical",
            "releaseBlocker": true,
            "evidenceRef": "src/pay.rs:42"
        }),
        false,
    );
    assert_eq!(saved["ok"], true, "{saved}");
    let defect_id = saved["item"]["id"].as_str().unwrap_or_default().to_owned();
    assert!(!defect_id.is_empty(), "{saved}");

    let listed = router.dispatch("memory:defects", json!({"projectRoot": proj}), false);
    assert_eq!(listed["ok"], true, "{listed}");
    assert_eq!(listed["defects"].as_array().map_or(0, Vec::len), 1);
    assert_eq!(listed["openCount"], 1);
    assert_eq!(listed["blockerCount"], 1);

    // Remote mark is a write: rejected. The defect stays open.
    let remote_mark = router.dispatch(
        "memory:defects",
        json!({
            "projectRoot": proj, "action": "mark", "id": defect_id,
            "defectState": "fixed", "remote": true
        }),
        false,
    );
    assert_eq!(remote_mark["code"], "REMOTE_READONLY", "{remote_mark}");

    let marked = router.dispatch(
        "memory:defects",
        json!({
            "projectRoot": proj, "action": "mark", "id": defect_id,
            "defectState": "fixed", "severity": "critical",
            "releaseBlocker": false, "evidenceRef": "commit:defectfix1"
        }),
        false,
    );
    assert_eq!(marked["ok"], true, "{marked}");
    assert_eq!(marked["item"]["defectState"], "fixed");

    let relisted = router.dispatch("memory:defects", json!({"projectRoot": proj}), false);
    assert_eq!(
        relisted["defects"].as_array().map_or(0, Vec::len),
        0,
        "{relisted}"
    );
    let all = router.dispatch(
        "memory:defects",
        json!({"projectRoot": proj, "includeResolved": true}),
        false,
    );
    assert_eq!(all["defects"].as_array().map_or(0, Vec::len), 1, "{all}");

    // Drift scan: a record referencing a missing source path is reported
    // without its body; remote callers are rejected in both marker forms.
    let drift_saved = router.dispatch(
        "memory:save",
        json!({
            "projectRoot": proj,
            "title": "锚点漂移记录",
            "content": "核心逻辑位于 src/nope_missing_abc.rs 中，务必核对。",
            "module": "topics"
        }),
        false,
    );
    assert_eq!(drift_saved["ok"], true, "{drift_saved}");

    let scan = router.dispatch("memory:driftScan", json!({"projectRoot": proj}), false);
    assert_eq!(scan["ok"], true, "{scan}");
    assert!(
        scan["driftedCount"].as_u64().is_some_and(|n| n >= 1),
        "{scan}"
    );
    let found_missing = scan["items"]
        .as_array()
        .map(|items| {
            items.iter().any(|item| {
                item["missingPaths"]
                    .as_array()
                    .is_some_and(|paths| paths.iter().any(|p| p == "src/nope_missing_abc.rs"))
            })
        })
        .unwrap_or(false);
    assert!(found_missing, "{scan}");

    let remote_scan = router.dispatch(
        "memory:driftScan",
        json!({"projectRoot": proj, "remote": true}),
        false,
    );
    assert_eq!(remote_scan["code"], "REMOTE_READONLY", "{remote_scan}");
    let remote_env_scan = router.dispatch(
        "memory:driftScan",
        json!({
            "projectRoot": proj,
            "environmentId": "remote-env-xyz",
            "threadId": "t1"
        }),
        false,
    );
    assert_eq!(
        remote_env_scan["code"], "REMOTE_READONLY",
        "{remote_env_scan}"
    );
    Ok(())
}

#[test]
fn memory_plugin_gate_blocks_companion_vault_actions_when_disabled() -> T3Result<()> {
    use t3_plugin_host::InstallRequest;
    let dir = TestDir::new("vault-gate")?;
    let router = phase1_router(&dir)?;

    // Companion enabled, memory explicitly disabled.
    phase1_enable_memory(&router);
    let disabled = router.dispatch(
        "hubPlugins:setEnabled",
        json!({"id": "t3-hub-memory", "enabled": false}),
        false,
    );
    assert_eq!(disabled["ok"], true, "{disabled}");
    router
        .plugin_host
        .install(InstallRequest {
            id: Some("t3-hub-companion".into()),
            ..Default::default()
        })
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
    router
        .plugin_host
        .set_enabled("t3-hub-companion", true)
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;

    for action in ["companion:memory:promoteRule", "companion:dream:run"] {
        let res = router.dispatch(action, json!({}), false);
        assert_eq!(res["code"], "PLUGIN_DISABLED", "{action}: {res}");
    }
    Ok(())
}

#[test]
fn memory_pass_a_rpcs_succeed_without_companion_plugin() -> T3Result<()> {
    let dir = TestDir::new("passa-governance")?;
    let router = phase1_router(&dir)?;
    phase1_enable_memory(&router);
    // t3-hub-companion stays disabled in this fixture (never installed/enabled).
    assert_eq!(
        router.dispatch("companion:status", json!({}), false)["code"],
        "PLUGIN_DISABLED"
    );

    let proj = dir.0.join("passaproj");
    fs::create_dir_all(&proj)?;

    // Legacy dream actions remain hard-rejected.
    let legacy = router.dispatch("memory:dream:run", json!({"projectRoot": proj}), false);
    assert_eq!(legacy["code"], "DREAM_DISABLED", "{legacy}");

    // Seed a polarity-flip conflict pair via memory:save.
    let saved_old = router.dispatch(
        "memory:save",
        json!({
            "projectRoot": proj,
            "title": "SQLite WAL 约束",
            "content": "永远不要关闭 SQLite WAL 模式，必须开启以保障并发读取。",
            "module": "constraints",
            "tags": ["pinned", "core"],
            "sourceOrigin": "companion_boss"
        }),
        false,
    );
    assert_eq!(saved_old["ok"], true, "{saved_old}");
    let saved_new = router.dispatch(
        "memory:save",
        json!({
            "projectRoot": proj,
            "title": "SQLite WAL 约束",
            "content": "建议允许关闭 SQLite WAL 模式，可以使用普通 journal 替代。",
            "module": "constraints",
            "autoEvolve": false
        }),
        false,
    );
    assert_eq!(saved_new["ok"], true, "{saved_new}");

    let status = router.dispatch("memory:passA:status", json!({"projectRoot": proj}), false);
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["available"], true, "{status}");
    assert_eq!(status["state"]["autoEnabled"], true, "{status}");

    let toggled = router.dispatch(
        "memory:passA:toggle",
        json!({"projectRoot": proj, "autoEnabled": true, "cooldownSecs": 600}),
        false,
    );
    assert_eq!(toggled["ok"], true, "{toggled}");
    assert_eq!(toggled["state"]["cooldownSecs"], 600, "{toggled}");

    let remote_toggle = router.dispatch(
        "memory:passA:toggle",
        json!({"projectRoot": proj, "autoEnabled": false, "remote": true}),
        false,
    );
    assert_eq!(remote_toggle["code"], "REMOTE_READONLY", "{remote_toggle}");

    let remote_run = router.dispatch(
        "memory:passA:run",
        json!({"projectRoot": proj, "force": true, "remote": true}),
        false,
    );
    assert_eq!(remote_run["code"], "REMOTE_READONLY", "{remote_run}");

    let ran = router.dispatch(
        "memory:passA:run",
        json!({"projectRoot": proj, "force": true}),
        false,
    );
    assert_eq!(ran["ok"], true, "{ran}");
    assert_eq!(ran["ran"], true, "{ran}");
    assert_eq!(ran["conflictsQueued"], 1, "{ran}");
    assert_eq!(ran["state"]["lastOutcome"], "ran", "{ran}");

    let conflicts = router.dispatch(
        "memory:passA:conflicts",
        json!({"projectRoot": proj, "openOnly": true}),
        false,
    );
    assert_eq!(conflicts["ok"], true, "{conflicts}");
    assert_eq!(
        conflicts["conflicts"].as_array().map_or(0, Vec::len),
        1,
        "{conflicts}"
    );
    let conflict_id = conflicts["conflicts"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(!conflict_id.is_empty(), "{conflicts}");

    let remote_resolve = router.dispatch(
        "memory:passA:resolve",
        json!({
            "projectRoot": proj, "conflictId": conflict_id,
            "resolution": "keep_old", "remote": true
        }),
        false,
    );
    assert_eq!(
        remote_resolve["code"], "REMOTE_READONLY",
        "{remote_resolve}"
    );

    let resolved = router.dispatch(
        "memory:passA:resolve",
        json!({"projectRoot": proj, "conflictId": conflict_id, "resolution": "keep_old"}),
        false,
    );
    assert_eq!(resolved["ok"], true, "{resolved}");
    assert_eq!(
        resolved["conflict"]["status"], "resolved_keep_old",
        "{resolved}"
    );

    let after = router.dispatch(
        "memory:passA:conflicts",
        json!({"projectRoot": proj, "openOnly": true}),
        false,
    );
    assert_eq!(
        after["conflicts"].as_array().map_or(0, Vec::len),
        0,
        "{after}"
    );
    Ok(())
}

#[test]
fn memory_candidate_review_strips_companion_scope_fields_and_blocks_remote_writes() -> T3Result<()>
{
    let dir = TestDir::new("cand-scope")?;
    let router = phase1_router(&dir)?;
    phase1_enable_memory(&router);
    let proj = dir.0.join("candproj");
    fs::create_dir_all(&proj)?;

    // Companion health-client attaches projectId/worktreeId; engineering_params must strip them
    // so CandidateReviewRequest's #[serde(deny_unknown_fields)] succeeds.
    let listed = router.dispatch(
        "memory:candidateReview",
        json!({
            "projectRoot": proj,
            "projectId": "proj-1",
            "worktreeId": "wt-1",
            "action": "list"
        }),
        false,
    );
    assert_eq!(listed["ok"], true, "{listed}");

    // Remote write actions must map to REMOTE_READONLY.
    for op in ["approve", "reject", "audit"] {
        let remote = router.dispatch(
            "memory:candidateReview",
            json!({
                "projectRoot": proj,
                "action": op,
                "id": "cand-1",
                "remote": true
            }),
            false,
        );
        assert_eq!(remote["code"], "REMOTE_READONLY", "{op} {remote}");
    }
    Ok(())
}

#[test]
fn remote_fleet_evaluate_and_set_mode_stay_readonly() -> T3Result<()> {
    use t3_plugin_host::InstallRequest;
    let dir = TestDir::new("fleet-remote")?;
    let router = phase1_router(&dir)?;
    router
        .plugin_host
        .install(InstallRequest {
            id: Some("t3-hub-companion".into()),
            ..Default::default()
        })
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
    router
        .plugin_host
        .set_enabled("t3-hub-companion", true)
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;

    for op in ["companion:fleet:evaluate", "companion:fleet:setMode"] {
        let remote = router.dispatch(op, json!({"remote": true}), false);
        assert_eq!(remote["code"], "REMOTE_READONLY", "{op} {remote}");
    }
    Ok(())
}

#[test]
fn pass_b_routes_remote_readonly_and_memory_plugin_gate() -> T3Result<()> {
    use t3_plugin_host::InstallRequest;
    let dir = TestDir::new("passb-routes")?;
    let router = phase1_router(&dir)?;
    router
        .plugin_host
        .install(InstallRequest {
            id: Some("t3-hub-companion".into()),
            ..Default::default()
        })
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;
    router
        .plugin_host
        .set_enabled("t3-hub-companion", true)
        .map_err(|e| t3_core::T3Error::Other(e.to_string()))?;

    let actions = [
        "companion:dream:passBPreview",
        "companion:dream:passBApply",
        "companion:memory:reconcile",
    ];
    // Remote callers are refused before any Vault A or LLM access, including
    // the read-only-looking preview route.
    for action in actions {
        let remote = router.dispatch(action, json!({"remote": true}), false);
        assert_eq!(remote["code"], "REMOTE_READONLY", "{action} {remote}");
    }
    // With the memory plugin disabled, local Vault A routes fail closed at
    // the daemon memory-plugin gate.
    phase1_enable_memory(&router);
    let disabled = router.dispatch(
        "hubPlugins:setEnabled",
        json!({"id": "t3-hub-memory", "enabled": false}),
        false,
    );
    assert_eq!(disabled["ok"], true, "{disabled}");
    for action in actions {
        let local = router.dispatch(action, json!({}), false);
        assert_eq!(local["code"], "PLUGIN_DISABLED", "{action} {local}");
    }

    phase1_enable_memory(&router);
    for action in actions {
        let remote = router.dispatch(action, json!({"remote": true}), false);
        assert_eq!(remote["code"], "REMOTE_READONLY", "{action} {remote}");
    }
    Ok(())
}
