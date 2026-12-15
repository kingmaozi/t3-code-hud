use super::*;
use crate::guardian::tests::TempDir;
use std::time::Instant;

const PREV: i32 = 40;
const OLD: i32 = 41;
const NEW: i32 = 42;

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Normal,
    NoNode,
    Stuck,
    BootFails,
    NotMounted,
    Reused,
    Changed,
    Busy,
    AlwaysBusy,
    LateMount,
    NewChanged,
    Unverified,
    Relative,
    Drift,
    WrongNewHome,
    SlowNode,
}

struct MockHandoffRuntime {
    case: Case,
    now: Instant,
    lock: PathBuf,
    app: PathBuf,
    seen: Vec<PathBuf>,
    sleeps: Vec<u128>,
    events: Vec<&'static str>,
    notifications: Vec<String>,
    applied: Vec<bool>,
    mounted: bool,
    homes: Vec<PathBuf>,
    child_home: Option<PathBuf>,
    env_home: Option<PathBuf>,
    env_reads: usize,
    mounted_checks: usize,
    token_checks: usize,
    prev_checks: usize,
    app_available_after: usize,
    missing: usize,
    debug_port: bool,
    age: u64,
    booted: bool,
}

impl MockHandoffRuntime {
    fn new(mgr: &GuardianManager<MockLaunchd>, case: Case) -> Self {
        Self {
            case,
            now: Instant::now(),
            lock: mgr.run_dir().join("handoff.lock"),
            app: mgr.config.home_dir.join("Applications/T3 Code.app"),
            seen: Vec::new(),
            sleeps: Vec::new(),
            events: Vec::new(),
            notifications: Vec::new(),
            applied: Vec::new(),
            mounted: false,
            homes: Vec::new(),
            child_home: None,
            env_home: None,
            env_reads: 0,
            mounted_checks: 0,
            token_checks: 0,
            prev_checks: 0,
            app_available_after: 0,
            missing: 0,
            debug_port: false,
            age: 4,
            booted: false,
        }
    }

    fn check_lock(&self) {
        assert!(matches!(
            FlockGuard::try_lock_exclusive(&self.lock),
            Err(T3Error::LockBusy { .. })
        ));
    }
}

impl HandoffRuntime for MockHandoffRuntime {
    fn now(&self) -> Instant {
        self.now
    }
    fn sleep(&mut self, duration: Duration) {
        self.check_lock();
        self.sleeps.push(duration.as_millis());
        self.now += duration;
    }
    fn installed(&self, app: &Path) -> bool {
        self.sleeps.len() >= self.app_available_after
            && (app == self.app || app == self.app.with_file_name("T3 Code (Beta).app"))
    }
    fn find_process(&mut self, app: &Path) -> Option<Process> {
        self.check_lock();
        self.seen.push(app.to_owned());
        if app != self.app {
            return None;
        }
        if self.missing > 0 {
            self.missing -= 1;
            return None;
        }
        Some(Process {
            app: app.to_owned(),
            bin: app.join("Contents/MacOS/T3 Code"),
            pid: if self.booted && self.case != Case::Reused {
                NEW
            } else {
                OLD
            },
            elapsed_sec: Some(self.age),
            debug_port: self.debug_port,
        })
    }
    fn alive(&mut self, pid: i32) -> bool {
        self.check_lock();
        match pid {
            PREV => {
                assert!(self.seen.is_empty());
                self.prev_checks += 1;
                self.prev_checks == 1
            }
            OLD => {
                if self.events.last() == Some(&"quit") {
                    self.events.push("wait");
                    true
                } else {
                    self.case == Case::Stuck
                }
            }
            _ => true,
        }
    }
    fn start_token(&mut self, pid: i32) -> Option<String> {
        self.token_checks += 1;
        if (self.case == Case::Changed && self.token_checks == 2)
            || (self.case == Case::NewChanged && self.token_checks == 4)
        {
            return Some("different".to_owned());
        }
        Some(format!("start-{pid}"))
    }
    fn home_override(&mut self, proc: &Process) -> Result<Option<PathBuf>, ()> {
        self.env_reads += 1;
        match self.case {
            Case::Unverified => Err(()),
            Case::Relative => Ok(Some("relative".into())),
            Case::Drift if self.env_reads > 1 => Ok(Some(self.app.join("changed"))),
            Case::WrongNewHome if proc.pid == NEW => Ok(Some(self.app.join("other"))),
            _ => Ok(self.env_home.clone()),
        }
    }
    fn busy(&mut self, dir: &Path) -> bool {
        self.homes.push(dir.to_owned());
        self.case == Case::AlwaysBusy || (self.case == Case::Busy && self.homes.len() == 2)
    }
    fn apply_staged(&mut self, hot_reload: bool) -> bool {
        self.check_lock();
        self.applied.push(hot_reload);
        true
    }
    fn is_mounted(&mut self, _: &Path, pid: i32) -> bool {
        self.check_lock();
        self.mounted_checks += 1;
        if pid == NEW {
            self.events.push("verify");
            self.case != Case::NotMounted
        } else {
            self.mounted || (self.case == Case::LateMount && self.mounted_checks == 2)
        }
    }
    fn node_runtime(&mut self, _: &Process) -> Option<Node> {
        if self.case == Case::SlowNode {
            self.now += Duration::from_secs(15);
        }
        (self.case != Case::NoNode).then(|| Node {
            bin: "mock-node".into(),
            electron: false,
        })
    }
    fn quit(&mut self, app: &Path) {
        self.check_lock();
        assert_eq!(app, self.app);
        self.events.push("quit");
    }
    fn bootstrap(&mut self, _: &Node, app: &Path, _: &Path, home: Option<&Path>) -> bool {
        self.check_lock();
        assert_eq!(app, self.app);
        self.events.push("bootstrap");
        self.child_home = home.map(Path::to_owned);
        self.booted = self.case != Case::BootFails;
        self.booted
    }
    fn notify(&mut self, title: &str, _: &str) {
        self.notifications.push(title.to_owned());
    }
}

fn fixture() -> T3Result<(TempDir, GuardianManager<MockLaunchd>)> {
    let dir = TempDir::new("live-handoff")?;
    let cfg = GuardianConfig::with_home_dir(&dir.0, 501);
    fs::create_dir_all(cfg.plugin_dir.join("run"))?;
    fs::write(cfg.plugin_dir.join("bootstrap.cjs"), b"fixture only")?;
    Ok((dir, GuardianManager::new(cfg, MockLaunchd::new())))
}

fn options() -> Poll<'static> {
    Poll {
        mode: "plist-changed",
        userdata: None,
        prev_pid: None,
        now_ms: 1_000_000,
        timeout_ms: None,
        hud_cold_wait_ms: 0,
    }
}

fn auto_follow() -> Poll<'static> {
    Poll {
        mode: "auto-follow",
        ..options()
    }
}

#[test]
fn auto_follow_deduplicates_busy_and_cooldown_until_mount_or_exit() -> T3Result<()> {
    let (_dir, mgr) = fixture()?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::AlwaysBusy);
    for _ in 0..2 {
        assert_eq!(mgr.poll(&mut rt, auto_follow())?.action, "notified_only");
        assert_eq!(rt.notifications.len(), 1);
    }
    rt.mounted = true;
    assert_eq!(mgr.poll(&mut rt, auto_follow())?.action, "already_mounted");
    rt.mounted = false;
    mgr.poll(&mut rt, auto_follow())?;
    assert_eq!(rt.notifications.len(), 2);
    rt.missing = 1;
    assert_eq!(mgr.poll(&mut rt, auto_follow())?.action, "not_running");
    mgr.poll(&mut rt, auto_follow())?;
    assert_eq!(rt.notifications.len(), 3);
    let mut state = mgr.read_state();
    state.consecutive_failures = 2;
    state.last_attempt_at = auto_follow().now_ms;
    state.bundle_key = compute_bundle_key(&rt.app);
    mgr.write_state(&state)?;
    rt.case = Case::Normal;
    for elapsed in [45_000, 90_000] {
        let mut opts = auto_follow();
        opts.now_ms += elapsed;
        assert_eq!(mgr.poll(&mut rt, opts)?.action, "cooldown_notified");
        assert_eq!(rt.notifications.len(), 4);
        assert_eq!(mgr.read_state().consecutive_failures, 2);
    }
    assert!(rt.events.is_empty());
    rt.mounted = true;
    mgr.poll(&mut rt, auto_follow())?;
    rt.mounted = false;
    rt.case = Case::AlwaysBusy;
    mgr.poll(&mut rt, auto_follow())?;
    assert_eq!(rt.notifications.len(), 5);
    rt.case = Case::Normal;
    let mut opts = auto_follow();
    opts.now_ms += 700_000;
    let report = mgr.poll(&mut rt, opts)?;
    assert_eq!(report.action, "reattached");
    assert!(report.state.last_notified_pid.is_none());
    assert!(report.state.last_notified_reason.is_none());
    Ok(())
}

#[test]
fn busy_debug_port_cold_boot_is_silent() -> T3Result<()> {
    let (_dir, mgr) = fixture()?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::AlwaysBusy);
    rt.debug_port = true;
    let report = mgr.poll(&mut rt, auto_follow())?;
    assert!(report.busy);
    assert_eq!(report.decision, HandoffDecision::HudBootingSkipped);
    assert!(rt.notifications.is_empty() && rt.events.is_empty());
    Ok(())
}

#[test]
fn auto_follow_checks_once_and_skips_work_for_mounted_hosts() -> T3Result<()> {
    let (_dir, mgr) = fixture()?;
    let opts = || Poll {
        mode: "auto-follow",
        ..options()
    };
    let mut rt = MockHandoffRuntime::new(&mgr, Case::Normal);
    rt.missing = 1;
    assert_eq!(mgr.poll(&mut rt, opts())?.action, "not_running");
    assert!(rt.sleeps.is_empty() && rt.events.is_empty());
    rt.case = Case::LateMount;
    rt.mounted_checks = 1;
    assert_eq!(mgr.poll(&mut rt, opts())?.action, "already_mounted");
    assert!(rt.sleeps.is_empty() && rt.events.is_empty() && rt.homes.is_empty());
    assert_eq!(rt.env_reads + rt.token_checks, 0);
    assert!(rt.applied.is_empty());
    Ok(())
}

#[test]
fn auto_follow_applies_staged_offline_or_to_a_verified_idle_mount_only() -> T3Result<()> {
    let (dir, mgr) = fixture()?;
    let stage = dir.0.join(".t3/hub/staged");
    fs::create_dir_all(&stage)?;
    fs::write(stage.join("staged-ready.json"), br#"{"version":"1.5.5"}"#)?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::Normal);
    rt.missing = 1;
    assert_eq!(
        mgr.poll(&mut rt, auto_follow())?.decision,
        HandoffDecision::NotRunning
    );
    assert_eq!(rt.applied, [false]);
    rt.mounted = true;
    let report = mgr.poll(&mut rt, auto_follow())?;
    assert_eq!(report.decision, HandoffDecision::AlreadyMounted);
    assert!(!report.busy);
    assert_eq!(rt.applied, [false, true]);
    assert!(rt.events.is_empty() && rt.notifications.is_empty());
    for case in [
        Case::AlwaysBusy,
        Case::Busy,
        Case::Unverified,
        Case::Changed,
        Case::Drift,
    ] {
        let mut rt = MockHandoffRuntime::new(&mgr, case);
        rt.mounted = true;
        let report = mgr.poll(&mut rt, auto_follow())?;
        assert!(report.busy && report.mounted);
        assert!(rt.applied.is_empty() && rt.events.is_empty() && rt.notifications.is_empty());
    }
    fs::write(
        stage.join("attempted.json"),
        br#"{"version":"1.5.5","deferredUntilOffline":true}"#,
    )?;
    mgr.poll(&mut rt, auto_follow())?;
    assert_eq!(rt.applied, [false, true]);
    rt.missing = 1;
    mgr.poll(&mut rt, auto_follow())?;
    assert_eq!(rt.applied, [false, true, false]);
    fs::write(stage.join("attempted.json"), br#"{"version":"1.5.5"}"#)?;
    rt.missing = 1;
    mgr.poll(&mut rt, auto_follow())?;
    mgr.poll(&mut rt, auto_follow())?;
    assert_eq!(rt.applied, [false, true, false]);
    Ok(())
}

#[test]
fn auto_follow_offline_fast_path_dispatches_only_a_ready_release() -> T3Result<()> {
    let (dir, mut mgr) = fixture()?;
    mgr.config.env_app_path = Some(dir.0.join("missing.app"));
    let bin = dir.0.join(".t3/bin");
    fs::create_dir_all(&bin)?;
    fs::write(&mgr.config.cli_path, r#"echo "$@" >> "$HOME/calls""#)?;
    let calls = dir.0.join("calls");
    let poll = || mgr.run_polling_handoff("auto-follow", None, None, 1_000_000);
    let start = Instant::now();
    assert_eq!(poll()?.decision, HandoffDecision::NotRunning);
    eprintln!("auto-follow without staged release: {:?}", start.elapsed());
    assert!(!calls.exists());
    let stage = dir.0.join(".t3/hub/staged");
    fs::create_dir_all(&stage)?;
    fs::write(stage.join("staged-ready.json"), br#"{"version":"1.5.5"}"#)?;
    assert!(poll()?.ok);
    fs::write(stage.join("attempted.json"), br#"{"version":"1.5.5"}"#)?;
    assert!(poll()?.ok);
    assert_eq!(fs::read_to_string(calls)?, "apply-staged\n");
    Ok(())
}

#[test]
fn auto_follow_probe_requires_authenticated_status_and_matching_pid() -> T3Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let (_dir, mgr) = fixture()?;
    let run = SafePathGuard::new(mgr.run_dir())?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let token = "a".repeat(64);
    let write_rpc = |pid, url: &str| {
        fs::write(
            mgr.run_dir().join("rpc-42.json"),
            serde_json::json!({"pid":pid, "url":url, "adminToken":token}).to_string(),
        )
    };
    let url = format!("http://127.0.0.1:{port}");
    write_rpc(41, &url)?;
    assert!(!verified_mount(&run, 42));
    write_rpc(42, &format!("{url}/invalid"))?;
    assert!(!verified_mount(&run, 42));
    write_rpc(42, &url)?;
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        for pid in [41, 42] {
            let (mut socket, _) = listener.accept()?;
            socket.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut request = String::new();
            let mut reader = BufReader::new(&socket);
            while !request.ends_with("\r\n\r\n") && reader.read_line(&mut request)? > 0 {}
            assert!(request.starts_with("GET /admin/status HTTP/"));
            assert!(request.contains(&format!("X-T3-Hud-Token: {token}\r\n")));
            write!(
                socket,
                "HTTP/1.0 200 OK\r\nConnection: close\r\n\r\n{{\"ok\":true,\"mounted\":true,\"lastInjectError\":null,\"pid\":{pid}}}"
            )?;
        }
        Ok(())
    });
    assert!(!verified_mount(&run, 42));
    assert!(verified_mount(&run, 42));
    server
        .join()
        .map_err(|_| T3Error::Other("mock IPC failed".into()))??;
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn auto_follow_passive_snapshot_defers_live_processes_to_full_discovery() -> T3Result<()> {
    let (dir, mut mgr) = fixture()?;
    let app = dir.0.join("Fixture.app");
    let bin = app.join("Contents/MacOS/Fixture");
    fs::create_dir_all(app.join("Contents/MacOS"))?;
    fs::copy("/bin/sleep", &bin)?;
    mgr.config.env_app_path = Some(app);
    // SAFETY: getuid has no arguments or memory side effects.
    mgr.config.uid = unsafe { libc::getuid() };
    let mut rt = SystemHandoffRuntime::new(&mgr.config);
    let start = Instant::now();
    assert!(
        mgr.passive_snapshot(&mut rt)
            .is_some_and(|obs| obs.pid.is_none())
    );
    eprintln!("auto-follow absent fixture: {:?}", start.elapsed());
    let mut child = Command::new(bin).arg("1").spawn()?;
    let deferred = mgr.passive_snapshot(&mut rt).is_none();
    let _ = child.kill();
    child.wait()?;
    assert!(deferred);
    Ok(())
}

#[test]
fn auto_follow_rechecks_busy_before_quit_and_applies_staged_before_bootstrap() -> T3Result<()> {
    let (dir, mgr) = fixture()?;
    let opts = || Poll {
        mode: "auto-follow",
        ..options()
    };
    let stage = dir.0.join(".t3/hub/staged");
    fs::create_dir_all(&stage)?;
    fs::write(stage.join("staged-ready.json"), "{}")?;
    fs::create_dir_all(dir.0.join(".t3/bin"))?;
    fs::write(
        &mgr.config.cli_path,
        r#"
        test "$1" = "apply-staged-if-ready" || exit 2
        echo applied > "$T3_HUD_DIR/bootstrap.cjs"
    "#,
    )?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::Busy);
    rt.age = 50;
    assert_eq!(mgr.poll(&mut rt, opts())?.action, "notified_only");
    assert!(rt.notifications.is_empty());
    assert!(rt.events.is_empty());
    let script = mgr.config.plugin_dir.join("bootstrap.cjs");
    assert_eq!(fs::read_to_string(&script)?, "fixture only");
    assert_eq!(mgr.read_state().consecutive_failures, 0);
    rt.case = Case::Normal;
    rt.age += 45;
    let report = mgr.poll(&mut rt, opts())?;
    assert_eq!(report.action, "reattached");
    assert_eq!(rt.events, ["quit", "wait", "bootstrap", "verify"]);
    assert_eq!(fs::read_to_string(script)?, "applied\n");
    assert!(report.mounted);
    Ok(())
}

#[test]
fn relaunch_holds_lock_through_verification_and_resets_state() -> T3Result<()> {
    let (dir, mgr) = fixture()?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::Normal);
    let home = dir.0.join("custom data");
    rt.env_home = Some(home.clone());
    let report = mgr.poll(&mut rt, options())?;
    assert!(report.ok && report.mounted);
    assert_eq!(report.action, "reattached");
    assert_eq!(report.pid, Some(OLD));
    assert_eq!(report.new_pid, Some(NEW));
    assert_eq!(rt.events, ["quit", "wait", "bootstrap", "verify"]);
    assert_eq!(rt.homes, [home.clone(), home.clone()]);
    assert_eq!(rt.child_home, Some(home));
    assert_eq!(
        rt.seen,
        [
            rt.app.with_file_name("T3 Code (Beta).app"),
            rt.app.clone(),
            rt.app
        ]
    );
    assert_eq!(mgr.read_state(), report.state);
    assert_eq!(report.state.last_attempt_at, 1_000_000);
    assert_eq!(report.state.consecutive_failures, 0);
    assert!(mgr.try_handoff_lock()?.is_some());
    assert!(mgr.backend().calls().is_empty());
    Ok(())
}

#[test]
fn failed_attempts_are_persisted_and_third_wakeup_only_notifies() -> T3Result<()> {
    for (case, reason) in [
        (Case::Stuck, None),
        (Case::BootFails, Some("bootstrap_failed")),
        (Case::NotMounted, Some("mount_not_confirmed")),
        (Case::Reused, Some("mount_not_confirmed")),
        (Case::NewChanged, Some("mount_not_confirmed")),
        (Case::WrongNewHome, Some("mount_not_confirmed")),
        (Case::NoNode, Some("no_capable_node_runtime")),
    ] {
        let (_dir, mgr) = fixture()?;
        for n in 0..3 {
            let mut rt = MockHandoffRuntime::new(&mgr, case);
            let report = mgr.poll(
                &mut rt,
                Poll {
                    now_ms: 1_000_000 + n * 50_000,
                    ..options()
                },
            )?;
            assert_eq!(report.state, mgr.read_state());
            if n == 2 {
                assert!(report.ok);
                assert_eq!(report.action, "cooldown_notified");
                assert_eq!(rt.notifications.len(), 1);
                assert!(rt.events.is_empty());
                assert_eq!(report.state.consecutive_failures, 2);
            } else {
                assert!(!report.ok);
                assert_eq!(report.reason.as_deref(), reason);
                assert_eq!(u64::from(report.state.consecutive_failures), n + 1);
                assert_eq!(rt.notifications.len(), usize::from(case == Case::NoNode));
                if case == Case::Stuck {
                    assert_eq!(report.action, "old_process_still_alive");
                    assert_eq!(rt.events, ["quit", "wait"]);
                    assert_eq!(rt.sleeps, vec![200; 25]);
                } else {
                    assert_eq!(report.action, "reattach_failed");
                    if case == Case::NoNode {
                        assert!(rt.events.is_empty());
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn rechecks_cancel_before_quit_without_spending_an_attempt() -> T3Result<()> {
    for (case, action) in [
        (Case::Changed, "process_identity_changed"),
        (Case::Busy, "notified_only"),
        (Case::Drift, "process_data_home_unverified"),
        (Case::LateMount, "already_mounted"),
        (Case::Relative, "notified_only"),
        (Case::Unverified, "notified_only"),
    ] {
        let (_dir, mgr) = fixture()?;
        let mut rt = MockHandoffRuntime::new(&mgr, case);
        let report = mgr.poll(&mut rt, options())?;
        assert_eq!(report.action, action);
        assert_eq!(
            rt.notifications.len(),
            usize::from(action == "notified_only")
        );
        assert!(rt.events.is_empty());
        assert_eq!(mgr.read_state(), GuardianState::default());
    }
    Ok(())
}

#[test]
fn slow_node_probe_expires_cold_boot_without_quitting_or_charging() -> T3Result<()> {
    let (_dir, mgr) = fixture()?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::SlowNode);
    let report = mgr.poll(&mut rt, options())?;
    assert_eq!(report.action, "notified_only");
    assert_eq!(report.elapsed_sec, Some(19));
    assert_eq!(rt.notifications.len(), 1);
    assert!(rt.events.is_empty());
    assert_eq!(mgr.read_state(), GuardianState::default());
    Ok(())
}

#[test]
fn mounted_host_resets_failures_even_with_unverified_home() -> T3Result<()> {
    let (_dir, mgr) = fixture()?;
    mgr.write_state(&GuardianState {
        consecutive_failures: 2,
        ..GuardianState::default()
    })?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::LateMount);
    rt.debug_port = true;
    let report = mgr.poll(
        &mut rt,
        Poll {
            userdata: Some(Path::new("")),
            ..options()
        },
    )?;
    assert_eq!(report.action, "already_mounted");
    assert_eq!(mgr.read_state().consecutive_failures, 0);
    assert!(rt.homes.is_empty() && rt.events.is_empty());
    Ok(())
}

#[test]
fn debug_port_waits_for_mount_without_quitting() -> T3Result<()> {
    let (_dir, mgr) = fixture()?;
    mgr.write_state(&GuardianState {
        consecutive_failures: 2,
        ..GuardianState::default()
    })?;
    for (case, action, count) in [
        (Case::Normal, "hud_booting_skipped", 2),
        (Case::LateMount, "already_mounted", 0),
    ] {
        let mut rt = MockHandoffRuntime::new(&mgr, case);
        rt.debug_port = true;
        assert_eq!(
            mgr.poll(
                &mut rt,
                Poll {
                    hud_cold_wait_ms: 2500,
                    ..options()
                }
            )?
            .action,
            action
        );
        assert_eq!(rt.sleeps, [2500]);
        assert_eq!(rt.mounted_checks, 2);
        assert_eq!(mgr.read_state().consecutive_failures, count);
        assert!(rt.events.is_empty());
    }
    Ok(())
}

#[test]
fn concurrent_handoff_or_live_bootstrap_skips_discovery() -> T3Result<()> {
    let (_dir, mgr) = fixture()?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::Normal);
    let lock = mgr.try_handoff_lock()?;
    assert_eq!(mgr.poll(&mut rt, options())?.action, "handoff_in_progress");
    drop(lock);
    fs::write(
        mgr.run_dir().join("bootstrap.lock"),
        br#"{"pid":99,"startedAt":12345}"#,
    )?;
    assert_eq!(
        mgr.poll(&mut rt, options())?.action,
        "bootstrap_in_progress"
    );
    assert!(rt.seen.is_empty() && rt.events.is_empty());
    Ok(())
}

#[test]
fn polling_survives_bundle_replacement_before_process_start() -> T3Result<()> {
    for (mode, interval, prev_checks) in [("plist-changed", 1000, 0), ("upgrade-handoff", 1200, 2)]
    {
        let (_dir, mgr) = fixture()?;
        let mut rt = MockHandoffRuntime::new(&mgr, Case::Normal);
        rt.app_available_after = 3;
        rt.missing = 1;
        let report = mgr.poll(
            &mut rt,
            Poll {
                mode,
                prev_pid: Some(PREV),
                ..options()
            },
        )?;
        assert_eq!(report.action, "reattached");
        assert_eq!(report.new_pid, Some(NEW));
        assert_eq!(rt.prev_checks, prev_checks);
        assert_eq!(rt.sleeps, [interval, interval, interval, interval, 200]);
    }
    Ok(())
}

#[test]
fn polling_observes_prev_exit_then_new_process_and_honors_deadlines() -> T3Result<()> {
    for (mode, waits, deadline) in [
        ("upgrade-handoff", vec![1200, 1200, 200], 90_000),
        ("plist-changed", vec![1000, 200], 30_000),
    ] {
        let (dir, mgr) = fixture()?;
        let poll = || Poll {
            mode,
            prev_pid: Some(PREV),
            ..options()
        };
        let mut absent = MockHandoffRuntime::new(&mgr, Case::Normal);
        absent.app_available_after = usize::MAX;
        assert_eq!(mgr.poll(&mut absent, poll())?.action, "not_running");
        assert_eq!(absent.sleeps.iter().sum::<u128>(), deadline);
        assert!(absent.seen.is_empty());
        let mut rt = MockHandoffRuntime::new(&mgr, Case::Normal);
        rt.missing = 1;
        assert_eq!(mgr.poll(&mut rt, poll())?.action, "reattached");
        assert_eq!(rt.sleeps, waits);
        assert_eq!(rt.child_home, None);
        assert_eq!(rt.homes[0], dir.0.join(".t3/userdata"));
        let mut missing = MockHandoffRuntime::new(&mgr, Case::Normal);
        missing.missing = 200;
        assert_eq!(mgr.poll(&mut missing, poll())?.action, "not_running");
        assert_eq!(missing.sleeps.iter().sum::<u128>(), deadline);
    }
    Ok(())
}

#[test]
fn polling_with_zero_timeout_checks_once_and_short_timeout_clips_sleep() -> T3Result<()> {
    for mode in ["plist-changed", "upgrade-handoff"] {
        let (_dir, mut mgr) = fixture()?;
        for (timeout, sleeps, checks) in [(0, vec![], 1), (17, vec![17], 2)] {
            let mut rt = MockHandoffRuntime::new(&mgr, Case::Normal);
            mgr.config.env_app_path = Some(rt.app.clone());
            rt.missing = 2;
            let report = mgr.poll(
                &mut rt,
                Poll {
                    mode,
                    timeout_ms: Some(timeout),
                    ..options()
                },
            )?;
            assert_eq!(report.action, "not_running");
            assert_eq!(rt.seen.len(), checks);
            assert_eq!(rt.sleeps, sleeps);
        }
    }
    Ok(())
}

#[test]
fn explicit_app_and_userdata_do_not_consult_other_apps_or_environment() -> T3Result<()> {
    let (dir, mut mgr) = fixture()?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::Unverified);
    mgr.config.env_app_path = Some(dir.0.join("missing.app"));
    assert_eq!(mgr.poll(&mut rt, options())?.action, "not_running");
    assert_eq!(rt.sleeps, vec![1000; 30]);
    assert!(rt.seen.is_empty());
    mgr.config.env_app_path = Some(rt.app.clone());
    let explicit = dir.0.join("explicit");
    let report = mgr.poll(
        &mut rt,
        Poll {
            userdata: Some(&explicit),
            ..options()
        },
    )?;
    assert_eq!(report.action, "reattached");
    assert_eq!(rt.env_reads, 0);
    assert!(rt.seen.iter().all(|app| app == &rt.app));
    assert_eq!(rt.child_home, Some(explicit));
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlink_bootstrap_is_rejected_before_quit() -> T3Result<()> {
    let (dir, mgr) = fixture()?;
    let script = mgr.config.plugin_dir.join("bootstrap.cjs");
    let target = dir.0.join("actual.cjs");
    fs::rename(&script, &target)?;
    std::os::unix::fs::symlink(target, script)?;
    let mut rt = MockHandoffRuntime::new(&mgr, Case::Normal);
    let report = mgr.poll(&mut rt, options())?;
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("missing_bootstrap"));
    assert!(rt.events.is_empty());
    Ok(())
}
