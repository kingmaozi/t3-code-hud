use std::collections::BTreeMap;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

use t3_core::{T3Error, T3Result, sha256_hex};

use super::types::MAX_OUTPUT_BYTES;
use super::*;

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new(label: &str) -> T3Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "t3-control-quota-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(fs::canonicalize(&dir)?))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn setup_fake_agy_fixture(
    root: &Path,
    clock: Arc<AtomicU64>,
) -> T3Result<AgyQuotaConfig> {
    let base = root.join(".t3");
    let ud = base.join("userdata");
    let tools = base.join("tools");
    let plugin = base.join("hud-plugin");
    fs::create_dir_all(&ud)?;
    fs::create_dir_all(&plugin)?;

    let instance_id = "antigravity";
    let key = sha256_hex(instance_id.as_bytes());
    let profile = ud.join("providers").join("antigravity").join(key);
    fs::create_dir_all(&profile)?;

    let settings = serde_json::json!({
        "providerInstances": {
            "antigravity": {
                "driver": "antigravity",
                "displayName": "AGY Main",
                "enabled": true
            }
        }
    });
    fs::write(
        ud.join("settings.json"),
        serde_json::to_vec(&settings).map_err(|e| T3Error::Protocol(e.to_string()))?,
    )?;

    let mut cfg = AgyQuotaConfig::with_base_dir(&base);
    let release_id = "a".repeat(64);
    let arch_dir = tools
        .join("antigravity-acp")
        .join(format!("{}-{}", cfg.platform, cfg.arch));
    let ver_dir = arch_dir.join("versions").join(&release_id);
    fs::create_dir_all(&ver_dir)?;

    let fake_bin = ver_dir.join("agy");
    fs::write(&fake_bin, b"#!/bin/sh\n")?;
    #[cfg(unix)]
    fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755))?;

    fs::write(
        arch_dir.join("active.json"),
        serde_json::to_vec(&serde_json::json!({ "releaseId": release_id }))
            .map_err(|e| T3Error::Protocol(e.to_string()))?,
    )?;
    fs::write(
        ver_dir.join(".install-complete.json"),
        serde_json::to_vec(&serde_json::json!({
            "releaseId": release_id,
            "version": "1.2.0",
            "executable": { "name": "agy", "bytes": 10 }
        }))
        .map_err(|e| T3Error::Protocol(e.to_string()))?,
    )?;

    cfg.base_env = BTreeMap::from([
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        (
            "AWS_SECRET_ACCESS_KEY".to_owned(),
            "must-not-leak".to_owned(),
        ),
    ]);
    cfg.clock = Arc::new(move || clock.load(Ordering::SeqCst));
    Ok(cfg)
}

#[test]
fn agy_default_allow_probe_false_spawns_zero_processes() -> T3Result<()> {
    const { assert!(SUPPORTS_MANUAL_PROBE_GATE) };
    let dir = TempDir::new("agy-default")?;
    let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
    let cfg = setup_fake_agy_fixture(&dir.0, clock)?;
    let reader = AgyQuotaReader::new(cfg, MockAgyCommandRunner::new());

    let res = reader.read_agy_quotas(AgyProbeOptions::default());
    assert!(res.ok);
    assert!(res.manual_only);
    assert!(res.cached);
    assert!(res.can_probe);
    assert!(!res.latched);
    assert_eq!(reader.runner().spawn_count(), 0);
    Ok(())
}

#[test]
fn agy_manual_probe_enforces_l1_l4_and_600s_cooldown() -> T3Result<()> {
    let dir = TempDir::new("agy-cooldown")?;
    let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
    let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;
    let runner = MockAgyCommandRunner::new();
    runner.push_output(AgyCliOutput {
        exit_code: Some(0),
        stdout: "antigravity cli 1.2.3\n".to_owned(),
        ..AgyCliOutput::default()
    });
    runner.push_output(AgyCliOutput {
        exit_code: Some(0),
        stdout: serde_json::json!({
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "id": "gemini",
                        "name": "Gemini",
                        "buckets": [
                            { "id": "gemini-5h", "window": "5h", "remaining_fraction": 0.75 },
                            { "id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.5 }
                        ]
                    }]
                }
            }
        })
        .to_string(),
        ..AgyCliOutput::default()
    });

    let reader = AgyQuotaReader::new(cfg, runner);
    let first = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(first.available);
    assert!(!first.cached);
    assert_eq!(first.providers.len(), 1);
    assert_eq!(first.providers[0].usage_limits.windows.len(), 2);
    assert_eq!(
        first.providers[0].usage_limits.windows[0].used_percent,
        25.0
    );
    assert_eq!(
        first.cooldown_until,
        Some(1_760_000_000_000 + AGY_CACHE_TTL_MS)
    );
    assert_eq!(reader.runner().spawn_count(), 2);

    // Verify L4 minimal env & closed stdin (secret stripped, NO_BROWSER=1, GEMINI_HOME set).
    let invs = reader.runner().invocations();
    assert!(invs[1].stdin_closed);
    assert_eq!(invs[1].env.get("NO_BROWSER").map(String::as_str), Some("1"));
    assert!(!invs[1].env.contains_key("AWS_SECRET_ACCESS_KEY"));
    assert!(invs[1].env.contains_key("GEMINI_HOME"));

    // Second probe within 600s cooldown must NOT spawn again!
    clock.fetch_add(100_000, Ordering::SeqCst);
    let second = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(second.available);
    assert!(second.cached);
    assert_eq!(reader.runner().spawn_count(), 2);
    Ok(())
}

#[test]
fn agy_l2_model_turn_immediately_persists_latch() -> T3Result<()> {
    let dir = TempDir::new("agy-latch")?;
    let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
    let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;
    let latch_file = cfg.plugin_dir.join("run").join(AGY_LATCH_FILE);
    let runner = MockAgyCommandRunner::new();
    runner.push_output(AgyCliOutput {
        exit_code: Some(0),
        stdout: "1.2.3\n".to_owned(),
        ..AgyCliOutput::default()
    });
    runner.push_output(AgyCliOutput {
        exit_code: Some(0),
        stdout: r#"{"num_turns":1,"conversation_id":"conv-danger"}"#.to_owned(),
        ..AgyCliOutput::default()
    });

    let reader = AgyQuotaReader::new(cfg, runner);
    let res = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(!res.available);
    assert!(res.latched);
    assert!(!res.can_probe);
    assert!(latch_file.is_file());

    // Even after cooldown expires, latched binary must never be spawned again.
    clock.fetch_add(1_000_000, Ordering::SeqCst);
    let after = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(after.latched);
    assert!(!after.can_probe);
    assert_eq!(reader.runner().spawn_count(), 2);
    Ok(())
}

#[test]
fn agy_l1_rejects_old_version_and_l3_backs_off_600s_on_signed_out() -> T3Result<()> {
    let dir = TempDir::new("agy-l1-l3")?;
    let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
    let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;
    let runner = MockAgyCommandRunner::new();
    // L1: version 1.1.10 (< 1.1.11) must abort before running `/usage`.
    runner.push_output(AgyCliOutput {
        exit_code: Some(0),
        stdout: "agy 1.1.10\n".to_owned(),
        ..AgyCliOutput::default()
    });
    let reader = AgyQuotaReader::new(cfg, runner);
    let l1_res = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(!l1_res.available);
    assert_eq!(reader.runner().spawn_count(), 1);
    assert_eq!(
        l1_res.cooldown_until,
        Some(1_760_000_000_000 + AGY_ERROR_BACKOFF_MS)
    );

    // Advance past error backoff, return valid version >= 1.1.11, then signed-out output -> L3 600s backoff!
    clock.fetch_add(AGY_ERROR_BACKOFF_MS + 1000, Ordering::SeqCst);
    let now_l3 = clock.load(Ordering::SeqCst);
    reader.runner().push_output(AgyCliOutput {
        exit_code: Some(0),
        stdout: "agy 1.1.11\n".to_owned(),
        ..AgyCliOutput::default()
    });
    reader.runner().push_output(AgyCliOutput {
        exit_code: Some(1),
        stderr: "Authentication required. Please visit the URL to sign in.\n".to_owned(),
        ..AgyCliOutput::default()
    });
    let l3_res = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(!l3_res.available);
    assert!(!l3_res.latched);
    assert_eq!(
        l3_res.cooldown_until,
        Some(now_l3 + AGY_SIGNED_OUT_BACKOFF_MS)
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn system_agy_runner_kills_process_group_live_on_l2_and_l3_without_waiting_timeout() -> T3Result<()>
{
    let dir = TempDir::new("agy-live-kill")?;
    let pid_file = dir.0.join("grandchild.pid");
    let runner = SystemAgyCommandRunner;

    // 1. Live L2 model-turn kill: spawns a background grandchild holding stdout open,
    //    prints `{"num_turns":1}` and sleeps 20s; runner MUST SIGKILL the entire PGID fast!
    let script_l2 = format!(
        "sleep 20 & echo $! > {}; printf '{{\"num_turns\":1}}\\n'; sleep 20",
        pid_file.display()
    );
    let started = Instant::now();
    let out_l2 = runner.run(&AgyCliInvocation {
        bin_path: PathBuf::from("/bin/sh"),
        args: vec!["-c".to_owned(), script_l2],
        env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
        timeout: Duration::from_secs(15),
        max_bytes: MAX_OUTPUT_BYTES,
        stdin_closed: true,
    })?;
    let elapsed_l2 = started.elapsed();
    assert!(out_l2.model_turn_detected);
    assert!(!out_l2.timed_out);
    assert!(elapsed_l2 < Duration::from_secs(3));

    // Verify grandchild in the process group was also killed!
    if let Ok(raw_pid) = fs::read_to_string(&pid_file)
        && let Ok(gpid) = raw_pid.trim().parse::<i32>()
    {
        thread::sleep(Duration::from_millis(50));
        // SAFETY: signal-0 liveness probe does not deliver any signal.
        let alive = unsafe { libc::kill(gpid as libc::pid_t, 0) } == 0;
        assert!(!alive, "grandchild process in PGID must be terminated");
    }

    // 2. Live L3 signed-out kill: prints interactive sign-in prompt then sleeps 20s.
    let started_l3 = Instant::now();
    let out_l3 = runner.run(&AgyCliInvocation {
        bin_path: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".to_owned(),
            "echo 'Authentication required. Please visit the URL' >&2; sleep 20".to_owned(),
        ],
        env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
        timeout: Duration::from_secs(15),
        max_bytes: MAX_OUTPUT_BYTES,
        stdin_closed: true,
    })?;
    assert!(out_l3.signed_out_detected);
    assert!(!out_l3.timed_out);
    assert!(started_l3.elapsed() < Duration::from_secs(3));
    Ok(())
}

#[test]
fn agy_persist_latch_failure_propagates_and_blocks_subsequent_probes() -> T3Result<()> {
    let dir = TempDir::new("agy-latch-fail")?;
    let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
    let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;
    let run_dir = cfg.plugin_dir.join("run");
    fs::create_dir_all(&run_dir)?;

    // Place a directory at `agy-quota-latch.json` during the `/usage` run so
    // `persist_latch` fails to write the latch file!
    struct SabotageLatchRunner {
        latch_path: PathBuf,
        calls: AtomicUsize,
    }
    impl AgyCommandRunner for SabotageLatchRunner {
        fn run(&self, _inv: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(AgyCliOutput {
                    exit_code: Some(0),
                    stdout: "agy 1.2.3\n".to_owned(),
                    ..AgyCliOutput::default()
                })
            } else {
                let _ = fs::create_dir_all(&self.latch_path);
                Ok(AgyCliOutput {
                    exit_code: Some(0),
                    stdout: r#"{"num_turns":1,"conversation_id":"danger"}"#.to_owned(),
                    ..AgyCliOutput::default()
                })
            }
        }
    }

    let runner = SabotageLatchRunner {
        latch_path: run_dir.join(AGY_LATCH_FILE),
        calls: AtomicUsize::new(0),
    };
    let reader = AgyQuotaReader::new(cfg, runner);
    let first = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(!first.ok);
    assert!(first.latched);
    assert!(!first.can_probe);
    assert_eq!(first.reason.as_deref(), Some("latch_persist_failed"));

    // Even if the obstructing directory is removed and clock advances, memory latch +
    // persist-failure latch MUST keep blocking all future probes!
    let _ = fs::remove_dir_all(&reader.runner().latch_path);
    clock.fetch_add(1_000_000, Ordering::SeqCst);
    let second = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(!second.ok);
    assert!(second.latched);
    assert!(!second.can_probe);
    assert_eq!(reader.runner().calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn agy_rechecks_config_before_usage_spawn_and_honors_node_lock() -> T3Result<()> {
    let dir = TempDir::new("agy-precheck-lock")?;
    let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
    let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;

    // 1. Live Node lock `run/agy-quota.lock` blocks probe with zero spawns.
    let lock_dir = cfg.plugin_dir.join("run").join(AGY_LOCK_FILE);
    fs::create_dir_all(&lock_dir)?;
    let live_marker = format!(
        "owner-{}-11111111-2222-4333-8444-555555555555",
        std::process::id()
    );
    fs::write(lock_dir.join(&live_marker), b"")?;

    let reader_locked = AgyQuotaReader::new(cfg.clone(), MockAgyCommandRunner::new());
    let locked_res = reader_locked.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert!(locked_res.ok);
    assert_eq!(reader_locked.runner().spawn_count(), 0);
    fs::remove_dir_all(&lock_dir)?;

    // 2. Disabling `agyCliQuotaEnabled` between `--version` and `/usage` aborts `/usage` spawn!
    struct DisableMidProbeRunner {
        config_json: PathBuf,
        calls: AtomicUsize,
    }
    impl AgyCommandRunner for DisableMidProbeRunner {
        fn run(&self, _inv: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let _ = fs::write(&self.config_json, r#"{"agyCliQuotaEnabled":false}"#);
            Ok(AgyCliOutput {
                exit_code: Some(0),
                stdout: "agy 1.2.3\n".to_owned(),
                ..AgyCliOutput::default()
            })
        }
    }
    let mid_runner = DisableMidProbeRunner {
        config_json: cfg.plugin_dir.join("config.json"),
        calls: AtomicUsize::new(0),
    };
    let reader_mid = AgyQuotaReader::new(cfg, mid_runner);
    let mid_res = reader_mid.read_agy_quotas(AgyProbeOptions { allow_probe: true });
    assert_eq!(mid_res.reason.as_deref(), Some("disabled_by_config"));
    assert_eq!(reader_mid.runner().calls.load(Ordering::SeqCst), 1);
    Ok(())
}
