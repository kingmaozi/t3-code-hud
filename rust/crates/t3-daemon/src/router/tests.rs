use super::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use t3_control::{
    AgyCommandRunner, AgyQuotaConfig, AgyQuotaReader, ArtifactAccessService, DevinQuotaConfig,
    DevinQuotaReader, ExternalQuotaAggregator, GuardianConfig, GuardianManager, HudUpdater,
    HudUpdaterConfig, MockAgyCommandRunner, MockHttpTransport, MockLaunchd,
    MockProcessEnvInspector, OpencodeGoQuotaConfig, OpencodeGoQuotaReader, TaskBoard,
    TaskBoardConfig, TelemetryGuardConfig, TelemetryGuardService, UnavailableUpdaterRuntime,
};
use t3_core::T3Result;
use t3_memory::{EmbedProvider, MemoryVault, NoopEmbedProvider};
use t3_plugin_host::PluginHost;
use t3_telemetry::{SharedTelemetryAggregator, TelemetryPaths};

pub(super) struct TestDir(pub(super) PathBuf);

impl TestDir {
    pub(super) fn new(label: &str) -> T3Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("t3d-rtr-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(fs::canonicalize(&dir)?))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct SharedMockAgyRunner(Arc<MockAgyCommandRunner>);

impl AgyCommandRunner for SharedMockAgyRunner {
    fn run(&self, invocation: &t3_control::AgyCliInvocation) -> T3Result<t3_control::AgyCliOutput> {
        self.0.run(invocation)
    }
}

pub(super) fn make_test_router(
    root: &Path,
    builtin_plugins: &Path,
) -> T3Result<(HubRouter, Arc<MockAgyCommandRunner>)> {
    let hub_dir = root.join("hub");
    let plugin_dir = root.join("hud-plugin");
    let vault_dir = hub_dir.join("memory");
    fs::create_dir_all(&hub_dir)?;
    fs::create_dir_all(&plugin_dir)?;
    fs::create_dir_all(&vault_dir)?;

    let memory_vault = Arc::new(MemoryVault::open_offline(&vault_dir)?);
    let embed_provider: Arc<dyn EmbedProvider> = Arc::new(NoopEmbedProvider);
    let telemetry = Arc::new(SharedTelemetryAggregator::new(TelemetryPaths {
        statev2_db: root.join("statev2.sqlite"),
        model_rates_path: root.join("usage-model-rates.json"),
        muse_sessions_root: root.join("muse-sessions"),
        muse_index_db: root.join("muse-index.db"),
        codex_sessions_root: root.join("codex-sessions"),
        agy_providers_root: root.join("agy-providers"),
        devin_sessions_db: root.join("devin-sessions.db"),
    }));
    let plugin_host = Arc::new(PluginHost::new(&hub_dir, builtin_plugins));
    let mut board_cfg = TaskBoardConfig::with_home_dir(root);
    board_cfg.hub_plans_dir = hub_dir.join("task-plans");
    board_cfg.t3_db_path = root.join("statev2.sqlite");
    let task_board = Arc::new(TaskBoard::new(board_cfg));
    let artifact_access =
        Arc::new(ArtifactAccessService::new(root, Vec::new()).with_board((*task_board).clone()));
    let agy_runner = Arc::new(MockAgyCommandRunner::new());
    let agy_reader = AgyQuotaReader::new(
        AgyQuotaConfig::with_base_dir(root.join(".t3")),
        SharedMockAgyRunner(Arc::clone(&agy_runner)),
    );
    let devin_reader = DevinQuotaReader::new(
        DevinQuotaConfig::with_home_dir(root),
        MockHttpTransport::new(),
    );
    let oc_reader = OpencodeGoQuotaReader::new(
        OpencodeGoQuotaConfig::with_home_dir(root),
        MockHttpTransport::new(),
    );
    let quota_aggregator: Arc<dyn QuotaDispatch> = Arc::new(ExternalQuotaAggregator::new(
        "env-local-1",
        agy_reader,
        devin_reader,
        oc_reader,
    ));
    let telemetry_guard: Arc<dyn TelemetryGuardDispatch> = Arc::new(TelemetryGuardService::new(
        TelemetryGuardConfig {
            plugin_dir: plugin_dir.clone(),
            profile_file: root.join(".zshrc"),
            policy_path: root.join("policy.json"),
        },
        MockProcessEnvInspector::new(),
    ));
    let guardian: Arc<dyn GuardianDispatch> = Arc::new(GuardianManager::new(
        GuardianConfig::with_home_dir(root, 501),
        MockLaunchd::new(),
    ));
    let hud_updater: Arc<dyn UpdaterDispatch> = Arc::new(HudUpdater::new(
        HudUpdaterConfig::with_plugin_dir(&plugin_dir),
        MockHttpTransport::new(),
    ));
    let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
        pid: std::process::id(),
        started_at: Instant::now(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        socket_path: root.join("hubd.sock"),
        http_url: "http://127.0.0.1:0".to_owned(),
        token: "test-token".to_owned(),
    }));

    let router = HubRouter::new(HubRouterServices {
        memory_vault,
        embed_provider,
        embed_url: "offline".to_owned(),
        telemetry,
        plugin_host,
        task_board,
        artifact_access,
        quota_aggregator,
        telemetry_guard,
        guardian,
        hud_updater,
        updater_runtime: Arc::new(UnavailableUpdaterRuntime),
        home_dir: root.to_path_buf(),
        hub_dir,
        plugin_dir,
        watch_pid: None,
        meta,
    });
    Ok((router, agy_runner))
}

pub(super) fn write_official_memory_plugin(builtin_dir: &Path) -> T3Result<()> {
    let mem_dir = builtin_dir.join("t3-hub-memory");
    fs::create_dir_all(&mem_dir)?;
    fs::write(
        mem_dir.join("plugin.json"),
        r#"{"id":"t3-hub-memory","name":"Memory","version":"1.0.0","official":true,"description":"Official memory","ui":"./ui.js"}"#,
    )?;
    fs::write(mem_dir.join("ui.js"), "window.__T3_MEM_TEST__ = true;\n")?;
    Ok(())
}

#[test]
fn router_enforces_retired_stubs_dream_disabled_memory_gate_and_privilege_stripping() -> T3Result<()>
{
    let dir = TestDir::new("sec")?;
    let builtin = dir.0.join("builtin");
    write_official_memory_plugin(&builtin)?;
    let (router, _agy) = make_test_router(&dir.0, &builtin)?;

    // 1. Retired management modules return explicit MODULE_RETIRED
    for action in [
        "skills:list",
        "agentsMd:get",
        "mcp:list",
        "plugins:list",
        "hooks:list",
        "subagents:list",
        "orchestration:get",
    ] {
        let res = router.dispatch(action, json!({}), false);
        assert_eq!(res["ok"], false, "expected failure for {action}");
        assert_eq!(res["retired"], true);
        assert_eq!(res["code"], "MODULE_RETIRED");
    }

    // 2. Dream actions unconditionally return DREAM_DISABLED
    for action in [
        "memory:dream:save",
        "memory:dream:update",
        "memory:dream:run",
    ] {
        let res = router.dispatch(action, json!({}), false);
        assert_eq!(res["ok"], false);
        assert_eq!(res["code"], "DREAM_DISABLED");
        assert_eq!(res["error"], "dream_disabled_project_memory_only");
    }

    // 3. Install official t3-hub-memory, verify memory & embed open, then disable -> gated!
    let installed = router.dispatch(
        "hubPlugins:install",
        json!({ "id": "t3-hub-memory" }),
        false,
    );
    assert_eq!(installed["ok"], true);
    let status = router.dispatch("memory:status", json!({}), false);
    assert_eq!(status["ok"], true);
    let embed = router.dispatch("embed:status", json!({}), false);
    assert_eq!(embed["ok"], true);
    assert_eq!(embed["ready"], false);

    let disabled = router.dispatch(
        "hubPlugins:setEnabled",
        json!({ "id": "t3-hub-memory", "enabled": false }),
        false,
    );
    assert_eq!(disabled["ok"], true);
    assert_eq!(disabled["enabled"], false);
    let gated = router.dispatch("memory:status", json!({}), false);
    assert_eq!(gated["ok"], false);
    assert_eq!(gated["code"], "PLUGIN_DISABLED");
    let embed_gated = router.dispatch("embed:status", json!({}), false);
    assert_eq!(embed_gated["ok"], false);
    assert_eq!(embed_gated["code"], "PLUGIN_DISABLED");

    // 4. Spoofed `_trustedLocalAdmin: true` is stripped; local plugin install rejected
    let local_src = dir.0.join("local-plugin");
    fs::create_dir_all(&local_src)?;
    fs::write(
        local_src.join("plugin.json"),
        r#"{"id":"acme-tool","name":"Acme","version":"1.0.0","description":"Local","ui":"./ui.js"}"#,
    )?;
    fs::write(local_src.join("ui.js"), "console.log('hi');\n")?;
    let spoofed = router.dispatch(
        "hubPlugins:install",
        json!({
            "sourcePath": local_src.to_string_lossy(),
            "_trustedLocalAdmin": true
        }),
        false,
    );
    assert_eq!(spoofed["ok"], false);
    assert_eq!(spoofed["code"], "LOCAL_INSTALL_REQUIRES_ADMIN");

    // 5. Re-enable t3-hub-memory -> memory & embed open back up
    let reenabled = router.dispatch(
        "hubPlugins:setEnabled",
        json!({ "id": "t3-hub-memory", "enabled": true }),
        false,
    );
    assert_eq!(reenabled["ok"], true);
    let status_after = router.dispatch("memory:status", json!({}), false);
    assert_eq!(status_after["ok"], true);

    // 6. Unknown action returns UNKNOWN_ACTION
    let unknown = router.dispatch("nonexistent:op", json!({}), false);
    assert_eq!(unknown["ok"], false);
    assert_eq!(unknown["code"], "UNKNOWN_ACTION");

    Ok(())
}

#[test]
fn router_dispatches_control_plane_and_quota_zero_agy_spawn() -> T3Result<()> {
    let dir = TestDir::new("ctrl")?;
    let builtin = dir.0.join("builtin");
    fs::create_dir_all(&builtin)?;
    let (router, agy) = make_test_router(&dir.0, &builtin)?;

    let rates = router.dispatch("hud:modelRates", json!({}), false);
    assert_eq!(rates["ok"], true);

    let quota = router.dispatch("quota:external", json!({}), false);
    assert_eq!(quota["ok"], true);
    assert_eq!(quota["agyManualOnly"], true);
    assert_eq!(agy.spawn_count(), 0);

    let proj = dir.0.join("proj");
    fs::create_dir_all(&proj)?;
    let upd = router.dispatch(
        "board:update",
        json!({
            "threadId": "thr-1",
            "projectRoot": proj.to_string_lossy(),
            "title": "Plan A",
            "steps": [{ "text": "Step 1", "status": "in_progress" }]
        }),
        false,
    );
    assert_eq!(upd["ok"], true);
    let rev = upd["planRevision"].as_str().unwrap_or("").to_owned();
    assert!(!rev.is_empty());

    let conflict = router.dispatch(
        "board:update",
        json!({
            "threadId": "thr-1",
            "projectRoot": proj.to_string_lossy(),
            "expectedRevision": "stale-rev",
            "steps": [{ "text": "Step 2", "status": "pending" }]
        }),
        false,
    );
    assert_eq!(conflict["ok"], false);
    assert_eq!(conflict["code"], "PLAN_CONFLICT");

    let cleared = router.dispatch(
        "board:clear",
        json!({
            "threadId": "thr-1",
            "projectRoot": proj.to_string_lossy(),
            "expectedRevision": rev
        }),
        false,
    );
    assert_eq!(cleared["ok"], true);
    assert_eq!(cleared["deleted"], 1);

    let meta = router.dispatch("daemon:status", json!({}), false);
    assert_eq!(meta["ok"], true);
    assert_eq!(meta["running"], true);
    Ok(())
}

#[cfg(unix)]
#[test]
fn router_enforces_git_repo_source_constraints_and_rejects_symlinks_and_root() -> T3Result<()> {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    let dir = TestDir::new("git-src")?;
    let builtin = dir.0.join("builtin");
    fs::create_dir_all(&builtin)?;
    let (router, _agy) = make_test_router(&dir.0, &builtin)?;

    // 1. Root `/` is strictly rejected.
    let root_res = router.dispatch("git:graph", json!({ "repoPath": "/" }), false);
    assert_eq!(root_res["ok"], false);
    assert_eq!(root_res["code"], "INVALID_REPO_PATH");

    // 2. Arbitrary non-git directory outside registered T3 projects is rejected.
    let non_git = dir.0.join("not-a-repo");
    fs::create_dir_all(&non_git)?;
    let non_git_res = router.dispatch(
        "git:branchDiffDetail",
        json!({ "repoPath": non_git.to_string_lossy(), "baseRef": "HEAD" }),
        false,
    );
    assert_eq!(non_git_res["ok"], false);
    assert_eq!(non_git_res["code"], "INVALID_REPO_PATH");

    // 3. Create a real git repo and a symlink pointing to it.
    let repo = dir.0.join("real-repo");
    fs::create_dir_all(&repo)?;
    let run = |args: &[&str]| -> T3Result<()> {
        let status = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "T3 Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "T3 Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()?;
        assert!(status.success(), "git {args:?} failed");
        Ok(())
    };
    run(&["init", "-b", "main"])?;
    fs::write(repo.join("hello.txt"), "hello\n")?;
    run(&["add", "hello.txt"])?;
    run(&["commit", "-m", "init"])?;

    let link_repo = dir.0.join("symlink-repo");
    symlink(&repo, &link_repo)?;

    // Symlink to valid git repo MUST be rejected.
    let sym_graph = router.dispatch(
        "git:graph",
        json!({ "repoPath": link_repo.to_string_lossy() }),
        false,
    );
    assert_eq!(sym_graph["ok"], false);
    assert_eq!(sym_graph["code"], "INVALID_REPO_PATH");

    let sym_diff = router.dispatch(
        "git:branchDiffDetail",
        json!({ "repoPath": link_repo.to_string_lossy(), "baseRef": "HEAD" }),
        false,
    );
    assert_eq!(sym_diff["ok"], false);
    assert_eq!(sym_diff["code"], "INVALID_REPO_PATH");

    // Real non-symlink git repo succeeds.
    let ok_graph = router.dispatch(
        "git:graph",
        json!({ "repoPath": repo.to_string_lossy() }),
        false,
    );
    assert_eq!(ok_graph["ok"], true);
    assert_eq!(ok_graph["commits"].as_array().map_or(0, Vec::len), 1);

    let ok_diff = router.dispatch(
        "git:branchDiffDetail",
        json!({ "repoPath": repo.to_string_lossy(), "baseRef": "HEAD" }),
        false,
    );
    assert_eq!(ok_diff["ok"], true);

    Ok(())
}

#[test]
fn router_update_apply_fails_closed_with_hud_unavailable_and_zero_writes() -> T3Result<()> {
    let dir = TestDir::new("upd-fail")?;
    let builtin = dir.0.join("builtin");
    fs::create_dir_all(&builtin)?;
    let (router, _agy) = make_test_router(&dir.0, &builtin)?;

    let plugin_dir = dir.0.join("hud-plugin");
    let run_dir = plugin_dir.join("run");
    fs::create_dir_all(&run_dir)?;
    let release_path = plugin_dir.join("hud-release.json");
    let journal_path = run_dir.join("hud-update-pending.json");
    let release_before = r#"{"version":"1.0.0"}"#;
    let journal_before = r#"{"version":"1.0.1","backup":"b1","files":{}}"#;
    fs::write(
        plugin_dir.join("config.json"),
        br#"{"updateFeedUrl":"","allowUnsignedGithub":true}"#,
    )?;
    fs::write(&release_path, release_before)?;
    fs::write(&journal_path, journal_before)?;

    let res = router.dispatch(
        "hub:update:apply",
        json!({ "expectedVersion": "1.0.1", "auto": false }),
        false,
    );
    assert_eq!(res["ok"], false);
    assert_eq!(res["code"], "HUD_UNAVAILABLE");

    // Zero files modified or created; existing release & pending journal 100% preserved.
    assert_eq!(fs::read_to_string(&release_path)?, release_before);
    assert_eq!(fs::read_to_string(&journal_path)?, journal_before);
    assert!(!run_dir.join("hud-update.lock").exists());
    Ok(())
}

#[test]
fn router_serves_embedded_drawer_script_with_sha256_and_version() -> T3Result<()> {
    let dir = TestDir::new("drawer")?;
    let builtin = dir.0.join("builtin");
    fs::create_dir_all(&builtin)?;
    let (router, _agy) = make_test_router(&dir.0, &builtin)?;

    let res = router.dispatch("hub:getDrawerScript", json!({}), false);
    assert_eq!(res["ok"], true);
    assert_eq!(res["script"], crate::assets::embedded_drawer_script());
    assert_eq!(res["code"], crate::assets::embedded_drawer_script());
    assert_eq!(
        res["sha256"],
        crate::assets::embedded_drawer_script_sha256()
    );
    assert_eq!(res["version"], crate::assets::embedded_version());
    assert!(res["script"].as_str().is_some_and(|s| !s.trim().is_empty()));
    Ok(())
}

fn seed_projection(dir: &TestDir, root: &Path, threads: &[&str]) -> T3Result<()> {
    let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))
        .map_err(|e| t3_core::T3Error::Sqlite(e.to_string()))?;
    db.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT, title TEXT, deleted_at TEXT, updated_at TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, default_provider TEXT, updated_at TEXT, payload_json TEXT) STRICT;"
    ).map_err(|e| t3_core::T3Error::Sqlite(e.to_string()))?;
    db.execute(
        "INSERT INTO projection_projects VALUES ('p', ?1, 'fixture', NULL, '2026-12-12')",
        [root.to_string_lossy().as_ref()],
    )
    .map_err(|e| t3_core::T3Error::Sqlite(e.to_string()))?;
    for tid in threads {
        db.execute("INSERT INTO orchestration_v2_projection_threads VALUES (?1, 'p', 'selected', 'codex', '2026-12-12', '{}')", [tid])
            .map_err(|e| t3_core::T3Error::Sqlite(e.to_string()))?;
    }
    Ok(())
}

#[test]
fn git_graph_honors_deadline_before_and_after_admission() -> T3Result<()> {
    let dir = TestDir::new("git-deadline")?;
    let (router, _) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let project = dir.0.join("project");
    let child = project.join("nested");
    fs::create_dir_all(&child)?;
    seed_projection(&dir, &project, &[])?;
    let payload = json!({"repoPath": child});
    let start = Instant::now();
    assert_eq!(
        router.dispatch_with_deadline("git:graph", payload.clone(), false, Some(start)),
        deadline_error()
    );
    // Simulate expiry after admission so the outer deadline check cannot mask
    // a missing deadline in the graph loader.
    assert_eq!(
        router.route("git:graph", payload, false, Some(start)),
        deadline_error()
    );
    assert!(start.elapsed() < Duration::from_secs(1));

    let sibling = dir.0.join("project-other");
    fs::create_dir(&sibling)?;
    let denied = router.dispatch("git:graph", json!({"repoPath": sibling}), false);
    assert_eq!(denied["code"], "INVALID_REPO_PATH");
    Ok(())
}

#[test]
fn telemetry_threads_and_projects_share_a_concurrent_router() -> T3Result<()> {
    let dir = TestDir::new("telemetry-concurrent")?;
    let (router, _) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let project = dir.0.join("project");
    fs::create_dir(&project)?;
    seed_projection(&dir, &project, &["thread-a", "thread-b"])?;
    let requests = [Some("thread-a"), Some("thread-b"), Some("thread-a"), None];
    let barrier = std::sync::Barrier::new(requests.len());
    std::thread::scope(|scope| {
        for tid in requests {
            let router = &router;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                if let Some(tid) = tid {
                    let result =
                        router.dispatch("telemetry:thread", json!({"threadId": tid}), false);
                    assert_eq!(result["ok"], true, "{result}");
                    assert_eq!(result["threadId"], tid);
                    assert_eq!(result["projectId"], "p");
                } else {
                    let result = router.dispatch("telemetry:projects", json!({}), false);
                    assert_eq!(result["ok"], true, "{result}");
                    assert_eq!(result["projects"][0]["projectId"], "p");
                }
            });
        }
    });
    Ok(())
}

#[test]
fn scoped_rpc_matches_only_the_bound_thread_and_project() -> T3Result<()> {
    let dir = TestDir::new("scoped-rpc")?;
    let builtin = dir.0.join("builtin");
    write_official_memory_plugin(&builtin)?;
    let (router, _) = make_test_router(&dir.0, &builtin)?;
    let install = router.dispatch("hubPlugins:install", json!({"id":"t3-hub-memory"}), false);
    assert_eq!(install["ok"], true);
    let root = dir.0.join("project");
    let other = dir.0.join("unrelated");
    fs::create_dir(&root)?;
    fs::create_dir(&other)?;
    let env_file = dir.0.join("environment-id");
    let tid = "thread:delegated-task:command%3A7";
    seed_projection(&dir, &root, &[tid])?;

    let route = "/_t3_env_/remote%3Awest/thread%3Adelegated-task%3Acommand%253A7";
    let payload = json!({"routeHint":route, "threadHint":format!("t3code://app/#{route}"),
        "environmentId":"remote:west","threadId":tid,"projectRoot":root});
    for env in [None, Some("other"), Some("remote:West")] {
        if let Some(id) = env {
            fs::write(&env_file, id)?;
        }
        for action in [
            "hub:getContext",
            "telemetry:thread",
            "board:get",
            "memory:overview",
            "memory:save",
            "embed:status",
            "git:graph",
            "git:commitDetail",
            "git:branchDiffDetail",
        ] {
            let result = router.dispatch(action, payload.clone(), false);
            assert_eq!(result["ok"], false, "{action} {result}");
            assert_eq!(result["isRemote"], true, "{action} {result}");
        }
    }
    fs::write(&env_file, "remote:west\n")?;
    assert_eq!(
        router.dispatch("config:get", json!({}), false)["t3EnvironmentId"],
        "remote:west"
    );
    for action in [
        "hub:getContext",
        "telemetry:thread",
        "board:get",
        "memory:overview",
        "embed:status",
    ] {
        let result = router.dispatch(action, payload.clone(), false);
        assert_eq!(result["ok"], true, "{action} {result}");
        if matches!(action, "hub:getContext" | "telemetry:thread" | "board:get") {
            assert_eq!(result["threadId"], tid);
        }
    }
    for key in ["routeHint", "threadHint", "threadId", "environmentId"] {
        let mut bad = payload.clone();
        bad[key] = json!("mismatch");
        for action in [
            "hub:getContext",
            "board:get",
            "memory:overview",
            "telemetry:thread",
        ] {
            assert_eq!(
                router.dispatch(action, bad.clone(), false)["ok"],
                false,
                "{action} {key}"
            );
        }
    }
    let mut wrong_project = payload;
    wrong_project["projectRoot"] = json!(other);
    for action in [
        "memory:overview",
        "memory:save",
        "board:get",
        "embed:status",
        "git:graph",
    ] {
        let result = router.dispatch(action, wrong_project.clone(), false);
        assert_eq!(result["code"], "PROJECT_MISMATCH", "{action} {result}");
    }
    for bad in [
        "/remote%3Awest/missing",
        "/remote%3Awest/%broken",
        "/_t3_env_/x//y",
        "/remote%3Awest/extra/id",
        "/settings",
        "/draft/d",
        "/_t3_env_",
    ] {
        let ctx = router.dispatch(
            "hub:getContext",
            json!({"routeHint":bad,"projectRoot":root}),
            false,
        );
        assert_eq!(ctx["ok"], false, "{bad} {ctx}");
    }
    let mut branch = json!({"threadHint":route,"baseRef":"HEAD"});
    assert!(
        router
            .bind_local_request("git:branchDiffDetail", &mut branch)
            .is_ok()
    );
    assert_eq!(branch["repoPath"], json!(root));
    branch["fallbackCwd"] = json!({"environmentId":"other","cwd":root});
    assert!(
        router
            .bind_local_request("git:branchDiffDetail", &mut branch)
            .is_err()
    );
    assert_eq!(
        router.dispatch("hub:getContext", json!({"cwd":root}), false)["ok"],
        true
    );
    assert_eq!(
        router.dispatch("memory:overview", json!({"projectRoot":root}), false)["ok"],
        true
    );
    Ok(())
}

#[test]
fn local_draft_board_get_accepts_direct_root_only_after_validation() -> T3Result<()> {
    let dir = TestDir::new("draft")?;
    let (router, _) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let project = dir.0.join("project");
    fs::create_dir(&project)?;
    fs::write(dir.0.join("environment-id"), "local")?;
    router.task_board.board_update(&serde_json::from_value(json!({
        "threadId":"__NEW__", "projectRoot":project, "steps":[{"text":"draft step","status":"pending"}]
    })).map_err(|e| t3_core::T3Error::Protocol(e.to_string()))?)?;
    let mut payload = json!({"threadId":"__NEW__","projectRoot":project,"strictThreadMatch":true});
    for id in [None, Some("local"), Some("")] {
        if let Some(env) = id {
            payload["environmentId"] = json!(env);
        }
        let snapshot = router.dispatch("board:get", payload.clone(), false);
        assert_eq!(snapshot["steps"][0]["text"], "draft step", "{snapshot}");
        assert_eq!(snapshot["threadId"], "__NEW__");
    }
    payload["environmentId"] = json!("remote");
    let remote = router.dispatch("board:get", payload.clone(), false);
    assert_eq!(remote["isRemote"], true);
    payload["environmentId"] = json!("local");
    for invalid in [
        json!("/"),
        json!(dir.0),
        json!(project.join("..")),
        json!("relative"),
        Value::Null,
    ] {
        payload["projectRoot"] = invalid;
        assert_eq!(
            router.dispatch("board:get", payload.clone(), false)["ok"],
            false
        );
    }
    #[cfg(unix)]
    {
        let linked = dir.0.join("linked");
        std::os::unix::fs::symlink(&project, &linked)?;
        payload["projectRoot"] = json!(linked);
        assert_eq!(router.dispatch("board:get", payload, false)["ok"], false);
    }
    Ok(())
}

#[test]
fn config_set_synchronizes_telemetry_profile_and_rejects_invalid_patch() -> T3Result<()> {
    let dir = TestDir::new("telemetry-profile")?;
    let (router, _) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let file = dir.0.join(".zshrc");
    fs::write(&file, "# my profile\n")?;
    let invalid = router.dispatch(
        "config:set",
        json!({"disableOfficialTelemetry":true,"userLang":7}),
        false,
    );
    assert_eq!(invalid["ok"], false);
    assert_eq!(fs::read_to_string(&file)?, "# my profile\n");
    for disabled in [true, false] {
        let response = router.dispatch(
            "config:set",
            json!({"disableOfficialTelemetry":disabled,"userLang":"en"}),
            false,
        );
        assert_eq!(response["ok"], true, "{response}");
        assert_eq!(response["disableOfficialTelemetry"], disabled);
        assert_eq!(
            response["config"]["syncShellProfileTelemetryOptOut"],
            disabled
        );
        assert_eq!(response["userLang"], "en");
        let contents = fs::read_to_string(&file)?;
        assert!(contents.contains("# my profile"));
        assert_eq!(
            contents.contains("t3-hub official-telemetry-opt-out"),
            disabled
        );
    }
    Ok(())
}

#[test]
fn manual_apply_restores_valid_journal_before_unavailable_runtime() -> T3Result<()> {
    let dir = TestDir::new("journal-recovery")?;
    let (router, _) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let plugin = dir.0.join("hud-plugin");
    let backup = plugin.join("backups/hud-update-backup01");
    fs::create_dir_all(&backup)?;
    fs::create_dir_all(plugin.join("run"))?;
    let journal = plugin.join("run/hud-update-pending.json");
    fs::write(
        plugin.join("config.json"),
        br#"{"updateFeedUrl":"","allowUnsignedGithub":true}"#,
    )?;
    let before = br#"{"version":"1.0.0"}"#;
    fs::write(backup.join("hud-release.json"), before)?;
    fs::write(plugin.join("hud-release.json"), "interrupted")?;
    fs::write(
        &journal,
        json!({
            "backup":"hud-update-backup01", "version":"1.0.0",
            "files":{"hud-release.json":{"hash":t3_core::sha256_hex(before),"mode":384},
                "hud-release.cjs":null,"renderer-base.js":null,"renderer-ui.js":null,
                "hub-bridge.cjs":null,"rust-daemon-bridge.cjs":null}
        })
        .to_string(),
    )?;
    let auto = router.dispatch(
        "hub:update:apply",
        json!({"expectedVersion":"1.0.1","auto":true}),
        false,
    );
    assert_eq!(auto["code"], "HUD_UNAVAILABLE");
    assert_eq!(
        fs::read_to_string(plugin.join("hud-release.json"))?,
        "interrupted"
    );
    let res = router.dispatch(
        "hub:update:apply",
        json!({"expectedVersion":"1.0.1"}),
        false,
    );
    assert_eq!(res["code"], "UPDATE_ROLLBACK_FAILED", "{res}");
    assert_eq!(fs::read(plugin.join("hud-release.json"))?, before);
    // Missing runtime cannot confirm reload, so another recovery remains possible.
    assert!(journal.is_file());
    Ok(())
}

#[test]
fn provider_resources_read_both_xdg_homes() -> T3Result<()> {
    // Isolate process environment from other test threads and the user's profiles.
    if std::env::var_os("T3_TEST_XDG_CHILD").is_none() {
        let dir = TestDir::new("xdg-env")?;
        let config = dir.0.join("custom-config");
        let data = dir.0.join("custom-data");
        for (base, name) in [(&config, "xdg-config-skill"), (&data, "xdg-data-skill")] {
            let skill = base.join("devin/skills").join(name);
            fs::create_dir_all(&skill)?;
            fs::write(skill.join("SKILL.md"), "test fixture")?;
        }
        let result = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "router::tests::provider_resources_read_both_xdg_homes",
            ])
            .env("T3_TEST_XDG_CHILD", "yes")
            .env("XDG_CONFIG_HOME", config)
            .env("XDG_DATA_HOME", data)
            .output()?;
        let output = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && output.contains("1 passed"),
            "{output}"
        );
        return Ok(());
    }
    let dir = TestDir::new("xdg-home")?;
    let (router, _) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let response = router.dispatch("providerResources:list", json!({}), false);
    let skills = response["providers"]
        .as_array()
        .and_then(|providers| providers.iter().find(|p| p["id"] == "devin"))
        .and_then(|devin| devin["skills"].as_array())
        .ok_or_else(|| t3_core::T3Error::Other("missing devin skills".into()))?;
    for id in ["xdg-config-skill", "xdg-data-skill"] {
        assert!(skills.iter().any(|skill| skill["id"] == id));
    }
    Ok(())
}

#[test]
fn updater_trust_fields_require_local_admin_before_any_config_write() -> T3Result<()> {
    use t3_control::{HttpRequest, HttpResponse, HttpTransport};
    struct RecordingTransport(Arc<MockHttpTransport>);
    impl HttpTransport for RecordingTransport {
        fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
            self.0.request(req)
        }
    }

    let dir = TestDir::new("feed-admin")?;
    let (mut router, _) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let plugin = &router.plugin_dir;
    fs::write(plugin.join("hud-release.json"), r#"{"version":"1.0.0"}"#)?;
    let transport = Arc::new(MockHttpTransport::new());
    router.hud_updater = Arc::new(HudUpdater::new(
        HudUpdaterConfig::with_plugin_dir(plugin),
        RecordingTransport(Arc::clone(&transport)),
    ));
    let config = json!({
        "updateFeedUrl":"https://updates.example.com",
        "updateChannel":"beta",
        "updateAllowedHosts":["cdn.example.com"],
        "updatePublicKey":"11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo="
    });
    let saved = router.dispatch("hud:config:set", config.clone(), true);
    assert_eq!(saved["ok"], true, "{saved}");
    let ordinary = router.dispatch(
        "config:set",
        json!({"userLang":"zh","autoHotUpdate":false}),
        false,
    );
    assert_eq!(ordinary["ok"], true);
    assert_eq!(ordinary["userLang"], "zh");
    assert_eq!(ordinary["autoHotUpdate"], false);
    let file = plugin.join("config.json");
    let before = fs::read(&file)?;
    let check_feed = || {
        let count = transport.recorded_requests().len();
        let result = router.dispatch("hub:update:check", json!({}), false);
        assert_eq!(result["code"], "UPDATE_UNAVAILABLE", "{result}");
        let requests = transport.recorded_requests();
        assert_eq!(requests.len(), count + 1);
        assert_eq!(
            requests[count].url,
            "https://updates.example.com/channels/beta/latest.json"
        );
    };
    check_feed();
    for action in ["config:set", "hud:config:set"] {
        for patch in [
            json!({"updateFeedUrl":""}),
            json!({"allowUnsignedGithub":true}),
            json!({"updatePublicKey":"PUAXw+hDiVqStwqnTRt+vJyYLM8uxJaMwM1V8Sr0Zgw="}),
            json!({"updatePublicKey":null}),
            json!({"updateChannel":"stable"}),
            json!({"updateAllowedHosts":["other.example.com"]}),
            json!({"userLang":"en","updateFeedUrl":"https://other.example.com","trusted_local_admin":true}),
            json!({"userLang":"en","patch":{"updatePublicKey":"bad"}}),
        ] {
            let denied = router.dispatch(action, patch, false);
            assert_eq!(denied["ok"], false, "{denied}");
            assert_eq!(denied["code"], "ADMIN_REQUIRED", "{denied}");
            assert_eq!(fs::read(&file)?, before);
            check_feed();
        }
    }
    let read = router.dispatch("config:get", json!({}), false);
    for field in [
        "updateFeedUrl",
        "updateChannel",
        "updateAllowedHosts",
        "updatePublicKey",
    ] {
        assert_eq!(read["config"][field], config[field]);
    }
    Ok(())
}

#[test]
fn updater_config_roundtrips_and_changes_the_running_dispatch() -> T3Result<()> {
    let dir = TestDir::new("signed-feed")?;
    let (router, _) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let plugin = dir.0.join("hud-plugin");
    fs::create_dir_all(plugin.join("run"))?;
    fs::write(plugin.join("hud-release.json"), r#"{"version":"1.0.0"}"#)?;
    let config = json!({
        "updateFeedUrl":"https://updates.example.com",
        "updateChannel":"beta",
        "updateAllowedHosts":["cdn.example.com"],
        "updatePublicKey":"11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo="
    });
    let response = router.dispatch("config:set", config.clone(), true);
    assert_eq!(response["ok"], true, "{response}");
    for key in [
        "updateFeedUrl",
        "updateChannel",
        "updateAllowedHosts",
        "updatePublicKey",
    ] {
        assert_eq!(response["config"][key], config[key]);
    }
    for bad in [
        json!({"updateFeedUrl":"http://updates.example.com"}),
        json!({"updateChannel":"nightly"}),
        json!({"updateAllowedHosts":["*.example.com"]}),
        json!({"updatePublicKey":"bad"}),
    ] {
        assert_eq!(router.dispatch("config:set", bad, true)["ok"], false);
    }
    let apply = || {
        router.dispatch(
            "hub:update:apply",
            json!({"expectedVersion":"1.1.0"}),
            false,
        )
    };
    // The empty mock transport is reached even when the hot runtime isn't ready.
    assert_eq!(apply()["code"], "UPDATE_UNAVAILABLE");
    fs::write(
        plugin.join("config.json"),
        r#"{"updateFeedUrl":"https://updates.example.com"}"#,
    )?;
    assert_eq!(
        router.dispatch("hub:update:check", json!({}), false)["code"],
        "UPDATE_INVALID"
    );
    assert_eq!(apply()["code"], "UPDATE_INVALID");
    assert_eq!(
        router.dispatch(
            "config:set",
            json!({"updateFeedUrl":"","allowUnsignedGithub":true}),
            true
        )["ok"],
        true
    );
    assert_eq!(apply()["code"], "HUD_UNAVAILABLE");
    Ok(())
}

#[test]
fn updater_r2_runtime_ipc_uses_only_authenticated_loopback() -> T3Result<()> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use t3_control::{HttpRequest, HttpTransport, UpdaterRuntime, updater::HudRuntimeTransport};
    let dir = TestDir::new("runtime-loopback")?;
    let plugin = dir.0.join("hud-plugin");
    let run = plugin.join("run");
    fs::create_dir_all(&run)?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let url = format!("http://{}", listener.local_addr()?);
    let token = "a".repeat(64);
    fs::write(
        plugin.join("config.json"),
        json!({
            "updateFeedUrl":"https://updates.example.com",
            "updatePublicKey":"11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo="
        })
        .to_string(),
    )?;
    fs::write(run.join("active.pid"), "42")?;
    fs::write(
        run.join("rpc-42.json"),
        json!({"url":url,"pid":42,"adminToken":token}).to_string(),
    )?;
    fs::write(
        run.join("hub-bridge-42.json"),
        json!({"url":url,"pid":43,"watchPid":42,"token":token}).to_string(),
    )?;
    fs::write(plugin.join("hub-bridge.cjs"), "// fixture")?;
    let hash = t3_core::sha256_hex(b"// fixture");
    let meta = Arc::new(RwLock::new(DaemonRuntimeMeta {
        pid: 43,
        started_at: Instant::now(),
        version: "1.0.0".into(),
        socket_path: dir.0.join("hubd.sock"),
        http_url: url,
        token: token.clone(),
    }));
    let transport = HudRuntimeTransport(plugin.clone());
    let denied = HttpRequest::get(
        "http://example.com/admin/status",
        std::time::Duration::from_secs(1),
        1024,
    )
    .with_header("X-T3-Hud-Token", token.clone());
    assert!(transport.request(&denied).is_err());
    let observed = hash.clone();
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        for (route, reply) in [
            (
                "GET /admin/status",
                json!({"ok":true,"mounted":true,"pid":42,"windows":[]}),
            ),
            ("POST /reload", json!({"ok":true})),
            (
                "POST /admin/reload-ui",
                json!({"ok":true,"results":[{"injected":true}]}),
            ),
            ("POST /rpc", json!({"ok":true,"bridgeHash":observed})),
            (
                "GET /admin/status",
                json!({"ok":true,"mounted":true,"pid":42}),
            ),
        ] {
            let (mut stream, _) = listener.accept()?;
            let mut reader = BufReader::new(&stream);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") && reader.read_line(&mut head)? > 0 {}
            assert!(head.starts_with(route));
            assert!(head.contains(&format!("X-T3-Hud-Token: {token}")));
            let size = head
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: ")?.parse().ok())
                .unwrap_or(0);
            let mut body = vec![0; size];
            reader.read_exact(&mut body)?;
            if route == "POST /reload" {
                assert_eq!(body, br#"{"originOnly":true}"#);
            }
            write!(
                stream,
                "HTTP/1.0 200 OK\r\nConnection: close\r\n\r\n{reply}"
            )?;
        }
        Ok(())
    });
    let runtime = crate::updater_runtime::DaemonUpdaterRuntime::with_transport(
        plugin,
        Some(42),
        meta,
        transport,
        Arc::new(|_| true),
    );
    runtime.ready()?;
    runtime.reload(Some(&hash))?;
    server
        .join()
        .map_err(|_| t3_core::T3Error::Other("loopback fixture failed".into()))??;
    Ok(())
}

#[test]
fn prompt_suggest_router_config_and_disabled_prediction() -> T3Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = TestDir::new("prompt")?;
    let (router, agy) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    fs::create_dir(dir.0.join(".claude"))?;
    fs::write(
        dir.0.join(".claude/settings.json"),
        json!({"env":{"ANTHROPIC_BASE_URL":"https://invalid.invalid"}}).to_string(),
    )?;
    let get = || router.dispatch("promptSuggestion:config:get", json!({}), false);
    let initial = get();
    assert_eq!(
        initial["config"],
        json!({"enabled":true,"source":"claude_code","model":"auto","thinking":"auto"})
    );
    assert_eq!(initial["sources"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        initial["thinkingLevels"]
            .as_array()
            .ok_or_else(|| t3_core::T3Error::Other("missing levels".into()))?
            .iter()
            .filter_map(|level| level["id"].as_str())
            .collect::<Vec<_>>(),
        ["auto", "off", "low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(initial["models"][0]["id"], "auto");
    assert_eq!(initial["recovered"], false);
    assert_eq!(initial["gatewayReachable"], false);
    assert_eq!(
        router.dispatch(
            "promptSuggestion:config:get",
            json!({"source":"antigravity"}),
            false
        )["code"],
        "INVALID_SOURCE"
    );
    for bad in [
        json!([]),
        json!({"enabled":true,"model":""}),
        json!({"enabled":true,"source":"antigravity"}),
        json!({"thinking":"sometimes"}),
        json!({"model":"bad id"}),
        json!({"model":"bad\n"}),
        json!({"model":"a".repeat(161)}),
        json!({"enabled":"true","model":"local/id"}),
    ] {
        assert_eq!(
            router.dispatch("promptSuggestion:config:set", bad, false)["ok"],
            false
        );
    }
    let file = dir.0.join("hub/prompt-suggestion.json");
    fs::write(&file, r#"{"thinking":"on"}"#)?;
    let legacy = get();
    assert_eq!(legacy["config"]["thinking"], "high");
    assert_eq!(legacy["recovered"], false);
    fs::write(&file, r#"{"enabled":false,"model":" old/model:max "}"#)?;
    let migrated = get();
    assert_eq!(
        migrated["config"],
        json!({"enabled":false,"source":"claude_code","model":"old/model:max","thinking":"auto"})
    );
    assert_eq!(migrated["recovered"], false);
    assert_eq!(migrated["models"][1]["id"], "old/model:max");
    for broken in [
        "{",
        "[]",
        r#"{"source":"antigravity"}"#,
        r#"{"thinking":1}"#,
        r#"{"model":"bad id"}"#,
    ] {
        fs::write(&file, broken)?;
        let recovered = get();
        assert_eq!(recovered["ok"], true);
        assert_eq!(recovered["recovered"], true);
        assert_eq!(recovered["config"], initial["config"]);
        assert_eq!(fs::read_to_string(&file)?, broken);
        assert_eq!(
            router.dispatch("promptSuggestion:predict", json!({}), false)["ok"],
            false
        );
    }
    let update =
        json!({"enabled":false,"source":"claude_code","model":"offline/id","thinking":"off"});
    assert_eq!(
        router.dispatch("promptSuggestion:config:set", update.clone(), false)["config"],
        update
    );
    assert_eq!(get()["config"], update);
    assert_eq!(get()["recovered"], false);
    assert_eq!(
        fs::metadata(dir.0.join("hub/prompt-suggestion.json"))?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        router.dispatch("promptSuggestion:predict", json!({}), false)["reason"],
        "disabled"
    );
    let forced = json!({"force":true,"_trustedLocalAdmin":true,"source":"invalid"});
    assert_eq!(
        router.dispatch("promptSuggestion:predict", forced.clone(), false)["reason"],
        "disabled"
    );
    assert_eq!(
        router.dispatch("promptSuggestion:predict", forced, true)["code"],
        "INVALID_SOURCE"
    );
    assert_eq!(agy.spawn_count(), 0);
    Ok(())
}

#[test]
fn prompt_suggest_claude_declarations_and_preview()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };
    let dir = TestDir::new("prompt-discovery")?;
    let (router, agy) = make_test_router(&dir.0, &dir.0.join("builtin"))?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/prefix", listener.local_addr()?);
    let server = thread::spawn(move || -> std::io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        let mut reader = BufReader::new(&stream).lines();
        assert_eq!(
            reader.next().transpose()?.as_deref(),
            Some("GET /prefix/v1/models HTTP/1.1")
        );
        for line in reader {
            if line?.is_empty() {
                break;
            }
        }
        let reply = json!({"data":[{"id":"primary"},{"id":"remote-flash"},{"id":"remote-flash"}]})
            .to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
            reply.len()
        )
    });
    fs::create_dir(dir.0.join(".claude"))?;
    fs::create_dir_all(dir.0.join(".t3/userdata"))?;
    fs::write(
        dir.0.join(".t3/userdata/settings.json"),
        json!({"textGenerationModelSelection":{"instanceId":"claudeAgent","model":"selected"}})
            .to_string(),
    )?;
    let file = dir.0.join(".claude/settings.json");
    fs::write(&file,json!({"env":{"ANTHROPIC_BASE_URL":url,"ANTHROPIC_SMALL_FAST_MODEL":"small","ANTHROPIC_DEFAULT_HAIKU_MODEL":"haiku","ANTHROPIC_MODEL":"primary"},"model":"top","availableModels":["top","listed","bad id"]}).to_string())?;
    let saved = json!({"enabled":true,"source":"ollama","model":"local:only","thinking":"high"});
    let legacy = json!({"enabled":true,"source":"ollama","model":"local:only","thinking":"on"});
    assert_eq!(
        router.dispatch("promptSuggestion:config:set", legacy, false)["ok"],
        true
    );
    let preview = || {
        router.dispatch(
            "promptSuggestion:config:get",
            json!({"source":"claude_code"}),
            false,
        )
    };
    let data = preview();
    server.join().map_err(|_| "mock server")??;
    assert_eq!(data["config"], saved);
    assert_eq!(data["gatewayReachable"], true);
    assert_eq!(data["resolvedModel"], "small");
    assert_eq!(
        data["models"]
            .as_array()
            .ok_or("models")?
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect::<Vec<_>>(),
        [
            "auto",
            "small",
            "haiku",
            "primary",
            "top",
            "listed",
            "selected",
            "remote-flash"
        ]
    );
    fs::write(
        &file,
        json!({"env":{"ANTHROPIC_BASE_URL":"https://invalid.invalid"}}).to_string(),
    )?;
    let offline = preview();
    assert_eq!(offline["gatewayReachable"], false);
    assert_eq!(offline["resolvedModel"], "selected");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(dir.0.join("hub/prompt-suggestion.json"))?)?,
        saved
    );
    assert_eq!(agy.spawn_count(), 0);
    Ok(())
}

#[test]
fn heavy_capacity_is_independent_and_deadline_precedes_admission() -> T3Result<()> {
    let dir = TestDir::new("heavy")?;
    let builtin = dir.0.join("builtin");
    fs::create_dir_all(&builtin)?;
    let (router, agy) = make_test_router(&dir.0, &builtin)?;
    let permits: Vec<_> = (0..MAX_HEAVY_RPC_WORKERS)
        .filter_map(|_| router.try_heavy_permit())
        .collect();
    assert_eq!(permits.len(), MAX_HEAVY_RPC_WORKERS);
    let actions = [
        "git:graph",
        "git:commitDetail",
        "git:branchDiffDetail",
        "quota:external",
        "promptSuggestion:predict",
        "hub:update:check",
        "hub:update:apply",
        "memory:reindex",
    ];
    for action in actions {
        assert_eq!(
            router.dispatch(action, json!({}), false),
            json!({"ok":false,"code":"BUSY","error":"heavy RPC pool busy"})
        );
    }
    assert_eq!(
        router.dispatch_with_deadline("quota:external", json!({}), false, Some(Instant::now())),
        json!({"ok":false,"code":"DEADLINE_EXCEEDED","error":"RPC deadline exceeded"})
    );
    let status = router.dispatch("daemon:status", json!({}), false);
    assert_eq!(status["ok"], true);
    assert_eq!(status["heavyRpcRejected"], actions.len());
    assert_eq!(status["eventBusSeq"], 0);
    assert_eq!(
        router.dispatch("hub:config:get", json!({}), false)["ok"],
        true
    );
    drop(permits);
    assert_eq!(
        router.dispatch(
            "quota:external",
            json!({"manualAgyProbe":true,"timeoutMs":0}),
            false
        )["code"],
        "DEADLINE_EXCEEDED"
    );
    assert_eq!(
        router.dispatch("quota:external", json!({}), false)["ok"],
        true
    );
    assert_eq!(agy.spawn_count(), 0);
    assert_eq!(router.heavy_active.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn agy_latch_failure_does_not_become_a_quota_deadline() -> T3Result<()> {
    use t3_control::{AGY_LATCH_FILE, AgyCliInvocation, AgyCliOutput, AgyProbeOptions};

    // Trigger the reader's private persistence-failure latch through its public probe API.
    struct BlockLatchWrite(PathBuf);
    impl AgyCommandRunner for BlockLatchWrite {
        fn run(&self, invocation: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
            assert_eq!(invocation.args, ["--version"]);
            fs::create_dir(&self.0)?;
            Ok(AgyCliOutput {
                model_turn_detected: true,
                ..Default::default()
            })
        }
    }

    let dir = TestDir::new("agy-latch-quota")?;
    let builtin = dir.0.join("builtin");
    fs::create_dir_all(&builtin)?;
    let (mut router, _) = make_test_router(&dir.0, &builtin)?;
    let cfg = AgyQuotaConfig::with_base_dir(dir.0.join(".t3"));
    fs::create_dir_all(
        cfg.user_data_dir
            .join("providers/antigravity")
            .join(t3_core::sha256_hex(b"antigravity")),
    )?;
    fs::write(
        cfg.user_data_dir.join("settings.json"),
        json!({"providerInstances":{
            "antigravity":{"driver":"antigravity"}, "devin":{}, "opencode":{}
        }})
        .to_string(),
    )?;
    let arch = cfg
        .tools_dir
        .join("antigravity-acp")
        .join(format!("{}-{}", cfg.platform, cfg.arch));
    let release = "a".repeat(64);
    let version = arch.join("versions").join(&release);
    fs::create_dir_all(&version)?;
    fs::write(
        arch.join("active.json"),
        json!({"releaseId":release}).to_string(),
    )?;
    fs::write(
        version.join(".install-complete.json"),
        json!({"releaseId":release,"executable":{"name":"agy"}}).to_string(),
    )?;
    let binary = version.join("agy");
    fs::write(&binary, b"")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
    }
    let latch = cfg.plugin_dir.join("run").join(AGY_LATCH_FILE);
    let agy = AgyQuotaReader::new(cfg, BlockLatchWrite(latch));
    let blocked = agy.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(!blocked.ok && blocked.latched);
    assert_eq!(blocked.reason.as_deref(), Some("latch_persist_failed"));

    let share = dir.0.join(".local/share");
    fs::create_dir_all(share.join("devin"))?;
    fs::create_dir_all(share.join("opencode"))?;
    fs::write(
        share.join("devin/credentials.toml"),
        r#"windsurf_api_key = "fixture""#,
    )?;
    fs::write(
        share.join("opencode/auth.json"),
        r#"{"opencode-go":{"key":"fixture"}}"#,
    )?;
    let devin = MockHttpTransport::new();
    devin.push_json(
        200,
        &json!({"userStatus":{"planStatus":{"weeklyQuotaRemainingPercent":60}}}),
    );
    let opencode = MockHttpTransport::new();
    opencode.push_json(200, &json!({"weekly":{"percent":10}}));
    router.quota_aggregator = Arc::new(ExternalQuotaAggregator::new(
        "local",
        agy,
        DevinQuotaReader::new(DevinQuotaConfig::with_home_dir(&dir.0), devin),
        OpencodeGoQuotaReader::new(OpencodeGoQuotaConfig::with_home_dir(&dir.0), opencode),
    ));
    let out = router.dispatch("quota:external", json!({}), false);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["agyLatched"], true);
    assert!(out.get("code").is_none());
    let providers = &out["providers"];
    assert_eq!(providers.as_array().map(Vec::len), Some(2));
    assert_eq!(providers[0]["driver"], "devin");
    assert_eq!(
        providers[0]["usageLimits"]["windows"][0]["usedPercent"],
        40.0
    );
    assert_eq!(providers[1]["driver"], "opencode");
    assert_eq!(
        providers[1]["usageLimits"]["windows"][0]["usedPercent"],
        10.0
    );
    Ok(())
}

#[test]
fn quota_deadline_bounds_caller_without_truncating_worker_and_only_fresh_notifies() -> T3Result<()>
{
    use t3_control::{HttpRequest, HttpResponse, HttpTransport};
    struct BudgetTransport(Arc<AtomicU64>, Duration);
    impl HttpTransport for BudgetTransport {
        fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
            self.0
                .store(req.timeout.as_millis() as u64, Ordering::Relaxed);
            std::thread::sleep(self.1);
            Ok(HttpResponse {
                status: 200,
                headers: vec![],
                body: br#"{"weekly":{"percent":31}}"#.to_vec(),
            })
        }
    }
    let dir = TestDir::new("quota-budget")?;
    let builtin = dir.0.join("builtin");
    fs::create_dir_all(&builtin)?;
    let (mut router, _) = make_test_router(&dir.0, &builtin)?;
    let token_dir = dir.0.join(".local/share/opencode");
    fs::create_dir_all(&token_dir)?;
    fs::write(
        token_dir.join("auth.json"),
        r#"{"opencode-go":{"key":"fixture"}}"#,
    )?;
    let mut config = OpencodeGoQuotaConfig::with_home_dir(&dir.0);
    let expected_ms = config.timeout.as_millis() as u64;
    config.check_t3_enabled = false;
    let seen = Arc::new(AtomicU64::new(0));
    router.quota_aggregator = Arc::new(ExternalQuotaAggregator::new(
        "local",
        AgyQuotaReader::new(
            AgyQuotaConfig::with_base_dir(dir.0.join(".t3")),
            MockAgyCommandRunner::new(),
        ),
        DevinQuotaReader::new(
            DevinQuotaConfig::with_home_dir(&dir.0),
            MockHttpTransport::new(),
        ),
        OpencodeGoQuotaReader::new(
            config,
            BudgetTransport(Arc::clone(&seen), Duration::from_millis(80)),
        ),
    ));
    let timed_out = router.dispatch_with_deadline(
        "quota:external",
        json!({"timeoutMs": 20, "force": true}),
        false,
        Some(Instant::now() + Duration::from_millis(1200)),
    );
    assert_eq!(timed_out["ok"], false);
    assert_eq!(timed_out["code"], "DEADLINE_EXCEEDED");
    let joined = router.dispatch_with_deadline(
        "quota:external",
        json!({"timeoutMs": 1200, "force": true}),
        false,
        Some(Instant::now() + Duration::from_millis(1200)),
    );
    assert_eq!(joined["ok"], true);
    assert_eq!(seen.load(Ordering::Relaxed), expected_ms);
    let refreshed = router.dispatch_with_deadline(
        "quota:external",
        json!({"timeoutMs": 1200, "force": true}),
        false,
        Some(Instant::now() + Duration::from_millis(1200)),
    );
    assert_eq!(refreshed["ok"], true);
    assert_eq!(seen.load(Ordering::Relaxed), expected_ms);
    assert_eq!(
        router.dispatch("quota:external", json!({}), false)["ok"],
        true
    );
    assert_eq!(
        router.dispatch("daemon:status", json!({}), false)["eventBusSeq"],
        2
    );
    Ok(())
}
