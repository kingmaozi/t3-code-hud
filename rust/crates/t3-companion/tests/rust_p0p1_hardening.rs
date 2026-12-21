use serde_json::json;
use std::{
    ffi::OsString,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use t3_companion::{
    Error, Result,
    config::{Backend, Settings},
    github_scout::gh_command_env,
    runner::{
        ClaudeRunner, CodexRunner, CompanionRunner, MuseRunner, Output, augmented_path,
        augmented_path_with, detect_available_backends_in, format_cli_not_found_detail,
        resolve_cli_binary, resolve_cli_binary_in, route_with_home,
    },
    server::{Service, bind, wiki_worker::CombinedCancel},
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let idx = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("t3cp-{tag}-{}-{idx}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        Ok(Self(fs::canonicalize(&dir)?))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn socket_bind_rejects_over_103_bytes_with_length_diagnostic_and_accepts_short_path() -> Result<()>
{
    let short = TempDir::new("sock-ok")?;
    let short_sock = short.0.join("c.sock");
    assert!(short_sock.as_os_str().as_bytes().len() <= 103);
    let listener = bind(&short_sock)?;
    drop(listener);

    let base = std::env::temp_dir().join(format!(
        "t3c-p0p1-sock-{}-{}",
        std::process::id(),
        "x".repeat(80)
    ));
    let _ = fs::remove_dir_all(&base);
    let _ = fs::create_dir_all(&base);
    let long_sock = base.join("companiond-extra-long-leaf.sock");
    let actual_len = long_sock.as_os_str().as_bytes().len();
    assert!(actual_len > 103);
    let err = match bind(&long_sock) {
        Ok(_) => return Err(Error::Invalid),
        Err(e) => e,
    };
    let _ = fs::remove_dir_all(&base);
    let msg = err.to_string();
    assert!(
        msg.contains("103") && msg.contains(&actual_len.to_string()),
        "expected error message to include actual byte count ({actual_len}) and 103 limit, got: {msg}"
    );
    Ok(())
}

#[test]
fn augmented_path_scans_nvm_fnm_dedupes_and_filters_missing_dirs() -> Result<()> {
    let fake_home = TempDir::new("aug-home")?;
    let custom_first = fake_home.0.join("custom-first-bin");
    let local_bin = fake_home.0.join(".local/bin");
    let cargo_bin = fake_home.0.join(".cargo/bin");
    let nvm_old = fake_home.0.join(".nvm/versions/node/v20.11.0/bin");
    let nvm_new = fake_home.0.join(".nvm/versions/node/v22.4.1/bin");
    let fnm_bin = fake_home
        .0
        .join(".fnm/node-versions/v21.7.3/installation/bin");
    for d in [
        &custom_first,
        &local_bin,
        &cargo_bin,
        &nvm_old,
        &nvm_new,
        &fnm_bin,
    ] {
        fs::create_dir_all(d)?;
    }
    let missing_dir = fake_home.0.join("does-not-exist-bin");
    let seed_path = std::env::join_paths([
        custom_first.as_path(),
        missing_dir.as_path(),
        local_bin.as_path(),
    ])
    .map_err(|_| Error::Invalid)?;

    let merged = augmented_path_with(Some(&seed_path), Some(&fake_home.0));
    let entries: Vec<PathBuf> = std::env::split_paths(&merged).collect();

    assert_eq!(entries.first(), Some(&custom_first));
    assert!(!entries.contains(&missing_dir));
    assert_eq!(entries.iter().filter(|p| *p == &local_bin).count(), 1);
    assert!(entries.contains(&cargo_bin));
    assert!(entries.contains(&fnm_bin));
    assert!(entries.contains(&PathBuf::from("/usr/bin")));

    let pos_new = entries
        .iter()
        .position(|p| p == &nvm_new)
        .ok_or(Error::Invalid)?;
    let pos_old = entries
        .iter()
        .position(|p| p == &nvm_old)
        .ok_or(Error::Invalid)?;
    assert!(pos_new < pos_old);

    // Runner commands explicitly attach augmented PATH.
    let p = Path::new("/synthetic");
    let muse_cmd = MuseRunner::command(&Settings::default(), p, p, p, p);
    assert!(muse_cmd.get_envs().any(|(k, v)| k == "PATH" && v.is_some()));
    let claude_cmd = ClaudeRunner::command(&Settings {
        backend: Backend::ClaudeCode,
        model_id: "claude-sonnet-5-5".into(),
        ..Settings::default()
    });
    assert!(
        claude_cmd
            .get_envs()
            .any(|(k, v)| k == "PATH" && v.is_some())
    );
    let codex_cmd = CodexRunner::resolved_command(
        &Settings {
            backend: Backend::Codex,
            model_id: "gpt-6.3-astra".into(),
            ..Settings::default()
        },
        p,
        p,
    );
    assert!(
        codex_cmd
            .get_envs()
            .any(|(k, v)| k == "PATH" && v.is_some())
    );
    assert_eq!(
        Path::new(codex_cmd.get_program()).file_name(),
        Some(std::ffi::OsStr::new("codex"))
    );
    Ok(())
}

#[test]
fn resolve_cli_binary_and_detect_backends_check_exec_bit_and_slash_guard() -> Result<()> {
    let dir = TempDir::new("resolve-cli")?;
    let bin_a = dir.0.join("bin-a");
    let bin_b = dir.0.join("bin-b");
    fs::create_dir_all(&bin_a)?;
    fs::create_dir_all(&bin_b)?;

    let non_exec_claude = bin_a.join("claude");
    fs::write(&non_exec_claude, b"#!/bin/sh\n")?;
    fs::set_permissions(&non_exec_claude, fs::Permissions::from_mode(0o600))?;

    let exec_claude = bin_b.join("claude");
    fs::write(&exec_claude, b"#!/bin/sh\n")?;
    fs::set_permissions(&exec_claude, fs::Permissions::from_mode(0o755))?;

    let exec_codex = bin_a.join("codex");
    fs::write(&exec_codex, b"#!/bin/sh\n")?;
    fs::set_permissions(&exec_codex, fs::Permissions::from_mode(0o755))?;

    fs::create_dir_all(bin_a.join("muse"))?;

    let search = std::env::join_paths([&bin_a, &bin_b]).map_err(|_| Error::Invalid)?;
    assert_eq!(resolve_cli_binary_in("", &search), None);
    assert_eq!(resolve_cli_binary_in("muse", &search), None);
    assert_eq!(
        resolve_cli_binary_in("claude", &search),
        Some(exec_claude.clone())
    );
    assert_eq!(resolve_cli_binary_in("codex", &search), Some(exec_codex));

    assert_eq!(resolve_cli_binary_in("sub/codex", &search), None);
    assert_eq!(
        resolve_cli_binary_in(&exec_claude.to_string_lossy(), &OsString::new()),
        Some(exec_claude)
    );
    assert!(resolve_cli_binary("__t3_definitely_missing_cli_bin__").is_none());

    assert_eq!(
        detect_available_backends_in(&search),
        vec![Backend::ClaudeCode, Backend::Codex]
    );
    Ok(())
}

struct MissingCliRunner;

impl CompanionRunner for MissingCliRunner {
    fn run(&self, settings: &Settings, _prompt: &str, _cancel: &AtomicBool) -> Result<Output> {
        Err(Error::CliNotFound(format_cli_not_found_detail(
            settings.backend.cli_binary_name(),
            &[Backend::ClaudeCode, Backend::Codex],
        )))
    }
}

#[test]
fn cli_not_found_maps_to_rpc_error_code_without_leaking_paths_or_home() -> Result<()> {
    let hub = TempDir::new("cli-not-found")?;
    let saved = Settings::default();
    saved.save(&hub.0)?;

    let service = Service::new(&hub.0, Arc::new(MissingCliRunner))?;
    let probe = service.dispatch(
        "companion:probe",
        &json!({
            "environmentId": "remote",
            "projectId": "p",
            "worktreeId": "w",
            "threadId": "t"
        }),
    );
    assert_eq!(probe["ok"], false);
    assert_eq!(probe["code"], "CLI_NOT_FOUND");
    let err_text = probe["error"].as_str().ok_or(Error::Invalid)?;
    assert!(
        err_text.contains("muse; available: claude-code,codex"),
        "unexpected error detail: {err_text}"
    );
    assert!(
        !err_text.contains('/'),
        "must not leak filesystem paths: {err_text}"
    );
    Ok(())
}

#[test]
fn route_degrades_non_fatally_on_corrupt_json_bad_proxy_and_missing_home_and_status_lists_backends()
-> Result<()> {
    let fake_home = TempDir::new("route-degrade")?;
    let claude_dir = fake_home.0.join(".claude");
    fs::create_dir_all(&claude_dir)?;
    let claude_settings_path = claude_dir.join("settings.json");

    let claude_cfg = Settings {
        backend: Backend::ClaudeCode,
        model_id: "claude-sonnet-5-5".into(),
        effort: "max".into(),
        ..Settings::default()
    };

    let no_home_route = route_with_home(&claude_cfg, None)?;
    assert_eq!(no_home_route["routeKind"], "custom_proxy");
    assert!(no_home_route["baseUrl"].is_null());

    fs::write(
        &claude_settings_path,
        b"{ broken json with secret_host_fragment_xyz ",
    )?;
    let bad_json_route = route_with_home(&claude_cfg, Some(&fake_home.0))?;
    assert_eq!(bad_json_route["routeKind"], "custom_proxy");
    assert!(bad_json_route["baseUrl"].is_null());
    assert!(
        !bad_json_route
            .to_string()
            .contains("secret_host_fragment_xyz")
    );

    for raw_url in [
        "http://private_proxy_host.internal:8080/v1",
        "https://alice:top_secret_pw@gateway.example.com/v1",
        "socks5://127.0.0.1:1080",
    ] {
        fs::write(
            &claude_settings_path,
            json!({ "env": { "ANTHROPIC_BASE_URL": raw_url } }).to_string(),
        )?;
        let degraded = route_with_home(&claude_cfg, Some(&fake_home.0))?;
        assert_eq!(degraded["routeKind"], "custom_proxy");
        assert!(degraded["baseUrl"].is_null());
        let serialized = degraded.to_string();
        assert!(!serialized.contains("private_proxy_host"));
        assert!(!serialized.contains("top_secret_pw"));
        assert!(!serialized.contains("alice"));
    }

    let hub = TempDir::new("status-backends")?;
    claude_cfg.save(&hub.0)?;
    let service = Service::new(&hub.0, Arc::new(MissingCliRunner))?;
    let status = service.dispatch("companion:status", &json!({}));
    assert_eq!(status["ok"], true, "status failed: {status}");
    assert_eq!(status["backend"], "claude-code");
    let avail = status["availableBackends"]
        .as_array()
        .ok_or(Error::Invalid)?;
    for item in avail {
        let s = item.as_str().ok_or(Error::Invalid)?;
        assert!(
            matches!(s, "muse-code" | "claude-code" | "codex"),
            "unexpected backend token in availableBackends: {s}"
        );
    }
    Ok(())
}

#[test]
fn smart_default_selects_claude_then_codex_when_muse_absent_and_respects_env_gate() -> Result<()> {
    let d_claude = Settings::smart_default(&[Backend::ClaudeCode, Backend::Codex]);
    assert_eq!(d_claude.backend, Backend::ClaudeCode);
    assert_eq!(d_claude.model_id, "claude-sonnet-5-5");
    assert_eq!(d_claude.effort, "max");
    d_claude.validate()?;

    let d_codex = Settings::smart_default(&[Backend::Codex]);
    assert_eq!(d_codex.backend, Backend::Codex);
    assert_eq!(d_codex.model_id, "gpt-6.3-astra");
    assert_eq!(d_codex.effort, "max");
    d_codex.validate()?;

    let d_muse_present = Settings::smart_default(&[Backend::MuseCode, Backend::ClaudeCode]);
    assert_eq!(d_muse_present.backend, Backend::MuseCode);
    assert_eq!(d_muse_present.model_id, "muse-ember-1.1");
    assert_eq!(d_muse_present.effort, "max");

    let d_none = Settings::smart_default(&[]);
    assert_eq!(d_none.backend, Backend::MuseCode);
    assert_eq!(d_none.model_id, "muse-ember-1.1");

    for disabled in ["0", "false", "FALSE", "off", "Off", "no", "NO", " 0 "] {
        assert!(!Settings::auto_detect_backend_enabled_for(Some(disabled)));
    }
    for enabled in ["1", "true", "on", "yes", ""] {
        assert!(Settings::auto_detect_backend_enabled_for(Some(enabled)));
    }
    assert!(Settings::auto_detect_backend_enabled_for(None));

    let hub = TempDir::new("saved-wins")?;
    let explicit = Settings {
        backend: Backend::Codex,
        model_id: "gpt-6.2-sol".into(),
        effort: "high".into(),
        ..Settings::default()
    };
    explicit.save(&hub.0)?;
    let loaded = Settings::load(&hub.0)?;
    assert_eq!(loaded.backend, Backend::Codex);
    assert_eq!(loaded.model_id, "gpt-6.2-sol");
    assert_eq!(loaded.effort, "high");
    Ok(())
}

#[test]
fn github_scout_reuses_augmented_path_while_preserving_strict_env_whitelist() -> Result<()> {
    let env_pairs = gh_command_env();
    let path_val = env_pairs
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .ok_or(Error::Invalid)?;
    assert_eq!(path_val, augmented_path());
    assert!(env_pairs.iter().any(|(k, v)| k == "LC_ALL" && v == "C"));
    assert!(
        env_pairs
            .iter()
            .any(|(k, v)| k == "GH_PROMPT_DISABLED" && v == "1")
    );
    assert!(env_pairs.iter().any(|(k, v)| k == "NO_COLOR" && v == "1"));
    Ok(())
}

struct BlockingCancelObserverRunner {
    entered: Arc<AtomicBool>,
    observed_cancel: Arc<AtomicBool>,
}

impl CompanionRunner for BlockingCancelObserverRunner {
    fn run(&self, _settings: &Settings, _prompt: &str, cancel: &AtomicBool) -> Result<Output> {
        self.entered.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if cancel.load(Ordering::Acquire) {
                self.observed_cancel.store(true, Ordering::Release);
                return Err(Error::Unavailable);
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(Error::Deadline)
    }
}

#[test]
fn combined_cancel_and_wiki_compile_manual_abort_promptly_on_shutdown_or_rpc_cancel() -> Result<()>
{
    for trigger_first in [true, false] {
        let src_a = Arc::new(AtomicBool::new(false));
        let src_b = Arc::new(AtomicBool::new(false));
        let combined = CombinedCancel::new(Arc::clone(&src_a), Arc::clone(&src_b));
        assert!(!combined.token().load(Ordering::Acquire));
        if trigger_first {
            src_a.store(true, Ordering::Release);
        } else {
            src_b.store(true, Ordering::Release);
        }
        let start = Instant::now();
        while !combined.token().load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(1)
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(combined.token().load(Ordering::Acquire));
    }

    let dir = TempDir::new("wiki-shutdown")?;
    let project = dir.0.join("project");
    fs::create_dir_all(&project)?;
    let state_db_path = dir.0.join("statev2.sqlite");
    let conn = rusqlite::Connection::open(&state_db_path)?;
    conn.execute_batch(
        "CREATE TABLE projection_projects(project_id TEXT,workspace_root TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT,payload_json TEXT,updated_at TEXT,deleted_at TEXT,archived_at TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER,streaming INTEGER) STRICT;
         CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
         CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;",
    )?;
    conn.execute(
        "INSERT INTO projection_projects VALUES('p',?)",
        [project.to_string_lossy()],
    )?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES('t1','p','{}','2026-12-21T00:00:00Z',NULL,NULL)",
        [],
    )?;
    conn.execute(
        "INSERT INTO orchestration_events VALUES('thread','t1',1)",
        [],
    )?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('t1','m1','user','{\"text\":\"梳理架构目标\"}',1000,0)",
        [],
    )?;
    drop(conn);

    let identity = t3_core::ProjectBinding::bind(&project)?.resolve_identity()?;
    let payload = json!({
        "environmentId": "local",
        "projectId": "p",
        "worktreeId": identity.worktree().worktree_id,
        "threadId": "t1",
        "projectRoot": project,
        "statePath": state_db_path,
        "mode": "compile"
    });

    // Case A: RPC-scoped `companion:cancel` aborts in-flight `companion:wiki:compile` with CANCELLED.
    {
        let entered = Arc::new(AtomicBool::new(false));
        let observed_cancel = Arc::new(AtomicBool::new(false));
        let runner = Arc::new(BlockingCancelObserverRunner {
            entered: Arc::clone(&entered),
            observed_cancel: Arc::clone(&observed_cancel),
        });
        let service = Arc::new(Service::new(&dir.0, runner)?);
        service.set_userdata_dir(&dir.0);

        let svc_cancel = Arc::clone(&service);
        let cancel_payload = payload.clone();
        let entered_wait = Arc::clone(&entered);
        let canceller = thread::spawn(move || {
            let wait_start = Instant::now();
            while !entered_wait.load(Ordering::Acquire)
                && wait_start.elapsed() < Duration::from_secs(2)
            {
                thread::sleep(Duration::from_millis(10));
            }
            let _ = svc_cancel.dispatch("companion:cancel", &cancel_payload);
        });

        let t0 = Instant::now();
        let res = service.dispatch("companion:wiki:compile", &payload);
        let elapsed = t0.elapsed();
        let _ = canceller.join();
        assert_eq!(res["ok"], false);
        assert_eq!(res["code"], "CANCELLED", "expected CANCELLED, got {res}");
        assert!(observed_cancel.load(Ordering::Acquire));
        assert!(elapsed < Duration::from_secs(2));
    }

    // Case B: Process shutdown token (`set_shutdown`) aborts in-flight `companion:wiki:compile` promptly.
    {
        let entered = Arc::new(AtomicBool::new(false));
        let observed_cancel = Arc::new(AtomicBool::new(false));
        let runner = Arc::new(BlockingCancelObserverRunner {
            entered: Arc::clone(&entered),
            observed_cancel: Arc::clone(&observed_cancel),
        });
        let service = Arc::new(Service::new(&dir.0, runner)?);
        let stop = Arc::new(AtomicBool::new(false));
        service.set_shutdown(Arc::clone(&stop));
        service.set_userdata_dir(&dir.0);

        let entered_wait = Arc::clone(&entered);
        let stop_trigger = Arc::clone(&stop);
        let killer = thread::spawn(move || {
            let wait_start = Instant::now();
            while !entered_wait.load(Ordering::Acquire)
                && wait_start.elapsed() < Duration::from_secs(2)
            {
                thread::sleep(Duration::from_millis(10));
            }
            stop_trigger.store(true, Ordering::Release);
        });

        let t0 = Instant::now();
        let res = service.dispatch("companion:wiki:compile", &payload);
        let elapsed = t0.elapsed();
        let _ = killer.join();

        assert_eq!(res["ok"], false, "expected aborted compile to fail: {res}");
        assert!(observed_cancel.load(Ordering::Acquire));
        assert!(
            elapsed < Duration::from_secs(2),
            "compile_manual did not abort promptly on shutdown: {elapsed:?}"
        );
    }
    Ok(())
}
