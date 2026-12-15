//! One guardian wakeup owns handoff.lock from discovery through final state persistence.

use super::runtime::{HandoffRuntime, Node, Process, SystemHandoffRuntime};
use super::*;
use std::time::Duration;

struct Poll<'a> {
    mode: &'a str,
    userdata: Option<&'a Path>,
    prev_pid: Option<i32>,
    now_ms: u64,
    timeout_ms: Option<u64>,
    hud_cold_wait_ms: u64,
}

#[derive(PartialEq, Eq)]
struct DataHome {
    directory: PathBuf,
    override_path: Option<PathBuf>,
}

impl GuardianHandoffReport {
    fn action(mut self, action: &str) -> Self {
        self.action = action.to_owned();
        self
    }

    fn failed(mut self, reason: &str) -> Self {
        self.ok = false;
        self.reason = Some(reason.to_owned());
        self.action("reattach_failed")
    }
}

fn absent(bootstrap_in_progress: bool) -> HandoffObservation {
    HandoffObservation {
        bootstrap_in_progress,
        pid: None,
        elapsed_sec: None,
        has_remote_debugging_port: false,
        mounted: false,
        busy: true,
        bundle_key: "unknown".to_owned(),
    }
}

impl GuardianConfig {
    // The shell owns the atomic attempt claim. Avoid even spawning it on
    // subsequent wakeups for a failed version or a deferred live install.
    fn staged_pending(&self, hot_reload: bool) -> bool {
        let root = self.home_dir.join(".t3");
        let stage = root.join("hub/staged");
        if self.plugin_dir != root.join("hud-plugin")
            || !fs::symlink_metadata(stage.join("staged-ready.json")).is_ok_and(|m| m.is_file())
        {
            return false;
        }
        let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(&stage) else {
            return false;
        };
        let read = |name: &str| {
            let bytes = guard.read_regular_limited(name, 65536).ok()?;
            serde_json::from_slice::<serde_json::Value>(&bytes).ok()
        };
        let Some(attempt) = read("attempted.json") else {
            return true;
        };
        let Some(ready) = read("staged-ready.json") else {
            return false;
        };
        ready["version"] != attempt["version"]
            || (!hot_reload && attempt["deferredUntilOffline"] == true)
    }

    pub(super) fn staged_command(&self, hot_reload: bool) -> Option<Command> {
        if !self.staged_pending(hot_reload)
            || !fs::symlink_metadata(&self.cli_path).is_ok_and(|m| m.is_file())
        {
            return None;
        }
        let mut cmd = Command::new("/bin/bash");
        cmd.arg(&self.cli_path)
            .env("HOME", &self.home_dir)
            .env("T3_HUD_DIR", &self.plugin_dir)
            .env_remove("NODE_OPTIONS")
            .env_remove("ELECTRON_RUN_AS_NODE")
            .env_remove("T3_HUD_IDLE_PID")
            .stdout(std::process::Stdio::null());
        Some(cmd)
    }
}

impl<B: LaunchdBackend> GuardianManager<B> {
    /// Runs the live handoff with an explicitly selected T3 userdata directory.
    pub fn run_live_handoff(
        &self,
        mode: &str,
        t3_userdata: &Path,
        now_ms: u64,
    ) -> T3Result<GuardianHandoffReport> {
        self.run_polling_handoff(mode, Some(t3_userdata), None, now_ms)
    }

    /// Poll for a new T3 main process, then safely reattach a cold, idle instance.
    /// Without a userdata override, only the target process can select its data home.
    pub fn run_polling_handoff(
        &self,
        mode: &str,
        userdata: Option<&Path>,
        prev_pid: Option<i32>,
        now_ms: u64,
    ) -> T3Result<GuardianHandoffReport> {
        self.run_polling_handoff_with_deadline(mode, userdata, prev_pid, now_ms, None)
    }

    /// Override the discovery timeout in milliseconds. Zero checks once without waiting.
    pub fn run_polling_handoff_with_deadline(
        &self,
        mode: &str,
        userdata: Option<&Path>,
        prev_pid: Option<i32>,
        now_ms: u64,
        timeout_ms: Option<u64>,
    ) -> T3Result<GuardianHandoffReport> {
        let mut rt = SystemHandoffRuntime::new(&self.config);
        #[cfg(target_os = "macos")]
        if mode == "auto-follow"
            && timeout_ms.unwrap_or_default() == 0
            && let Some(obs) = self.passive_snapshot(&mut rt)
            && (obs.bootstrap_in_progress || !self.config.staged_pending(obs.mounted))
        {
            return self.evaluate_handoff_report(mode, &obs, now_ms);
        }
        self.poll(
            &mut rt,
            Poll {
                mode,
                userdata,
                prev_pid,
                now_ms,
                timeout_ms,
                hud_cold_wait_ms: 2500,
            },
        )
    }

    // Only short-circuit passive outcomes. Any possible relaunch goes through
    // full discovery, both busy checks and PID identity checks under handoff.lock.
    #[cfg(target_os = "macos")]
    fn passive_snapshot(&self, rt: &mut SystemHandoffRuntime<'_>) -> Option<HandoffObservation> {
        use std::os::unix::ffi::OsStrExt;
        if self.bootstrap_active(rt) {
            return Some(absent(true));
        }
        let apps = self.apps(rt);
        if apps.is_empty() {
            return Some(absent(false));
        }
        let bins: Vec<_> = apps.iter().map(|p| p.join("Contents/MacOS")).collect();
        let app_index = |pid| {
            let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
            // SAFETY: proc_pidpath writes at most the supplied buffer length.
            let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
            let raw = path.get(..usize::try_from(n).ok()?)?;
            let parent = Path::new(std::ffi::OsStr::from_bytes(raw)).parent()?;
            bins.iter().position(|p| p == parent)
        };
        let run = SafePathGuard::new(self.run_dir()).ok()?;
        if let Ok(marker) = run.read_regular_limited("active.pid", 64)
            && let Some(pid) = std::str::from_utf8(&marker)
                .ok()?
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|p| *p > 0)
            && let Some(i) = app_index(pid)
        {
            return verified_mount(&run, pid).then(|| HandoffObservation {
                pid: Some(pid),
                mounted: true,
                bundle_key: compute_bundle_key(&apps[i]),
                ..absent(false)
            });
        }
        // Avoid launching ps once per installed edition on every idle wakeup.
        const PROC_UID_ONLY: u32 = 4;
        let mut pids = [0_i32; 4096];
        let size = std::mem::size_of_val(&pids) as i32;
        // SAFETY: libproc accepts the writable PID array size in bytes.
        let n = unsafe {
            libc::proc_listpids(
                PROC_UID_ONLY,
                self.config.uid,
                pids.as_mut_ptr().cast(),
                size,
            )
        };
        if n <= 0 || n >= size {
            return None;
        }
        let count = n as usize / std::mem::size_of::<i32>();
        if pids[..count].iter().any(|&pid| app_index(pid).is_some()) {
            return None;
        }
        Some(absent(false))
    }

    fn apps(&self, rt: &impl HandoffRuntime) -> Vec<PathBuf> {
        if let Some(app) = &self.config.env_app_path {
            return if rt.installed(app) {
                vec![app.clone()]
            } else {
                Vec::new()
            };
        }
        [
            PathBuf::from("/Applications"),
            self.config.home_dir.join("Applications"),
        ]
        .into_iter()
        .flat_map(|dir| {
            ["T3 Code (Beta).app", "T3 Code.app", "T3 Code (Nightly).app"]
                .map(|name| dir.join(name))
        })
        .filter(|app| rt.installed(app))
        .collect()
    }

    /// Read host signals without triggering notifications, quits or launches.
    #[must_use]
    pub fn observe_live_host(&self, t3_userdata: &Path) -> HandoffObservation {
        let mut rt = SystemHandoffRuntime::new(&self.config);
        let booting = self.bootstrap_active(&mut rt);
        let Some(proc) = self.apps(&rt).iter().find_map(|app| rt.find_process(app)) else {
            return absent(booting);
        };
        HandoffObservation {
            bootstrap_in_progress: booting,
            pid: Some(proc.pid),
            elapsed_sec: proc.elapsed_sec,
            has_remote_debugging_port: proc.debug_port,
            mounted: rt.is_mounted(&self.run_dir(), proc.pid),
            busy: rt.busy(t3_userdata),
            bundle_key: compute_bundle_key(&proc.app),
        }
    }

    fn bootstrap_active(&self, rt: &mut impl HandoffRuntime) -> bool {
        let run = self.run_dir();
        let Ok(guard) = SafePathGuard::new(&run) else {
            return run.exists();
        };
        let lock = Path::new("bootstrap.lock");
        // bootstrap.cjs uses an atomically linked JSON file, not a flock.
        if run.join(lock).is_dir() {
            return crate::inspect_node_dir_lock(&guard, "bootstrap.lock")
                .map_or(true, |owner| owner.is_some_and(|o| o.alive));
        }
        match guard.read_regular_limited(lock, 16 * 1024) {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| i32::try_from(v.get("pid")?.as_i64()?).ok())
                .filter(|pid| *pid > 0)
                .is_none_or(|pid| rt.alive(pid)),
            Err(_) => fs::symlink_metadata(run.join(lock)).is_ok(),
        }
    }

    fn poll(
        &self,
        rt: &mut impl HandoffRuntime,
        opts: Poll<'_>,
    ) -> T3Result<GuardianHandoffReport> {
        let mode = opts.mode;
        let (default_timeout, interval) = match mode {
            "auto-follow" => (0, 1000),
            "plist-changed" => (30_000, 1000),
            "upgrade-handoff" => (90_000, 1200),
            _ => {
                return Err(T3Error::Protocol(format!(
                    "unsupported guardian handoff mode: {mode}"
                )));
            }
        };
        let timeout = Duration::from_millis(opts.timeout_ms.unwrap_or(default_timeout));
        let Some(_lock) = self.try_handoff_lock()? else {
            return Ok(self.report(mode, &absent(false), HandoffDecision::HandoffInProgress));
        };
        let start = rt.now();
        let mut previous = opts
            .prev_pid
            .filter(|p| mode == "upgrade-handoff" && *p > 0);
        loop {
            // Once the old PID exits, never wait on a recycled PID.
            previous = previous.filter(|pid| rt.alive(*pid));
            if previous.is_none() {
                if self.bootstrap_active(rt) {
                    return Ok(self.report(
                        mode,
                        &absent(true),
                        HandoffDecision::BootstrapInProgress,
                    ));
                }
                // ShipIt can temporarily remove the bundle during an in-place update.
                if let Some(proc) = self.apps(rt).iter().find_map(|app| rt.find_process(app)) {
                    let now_ms = opts
                        .now_ms
                        .saturating_add(rt.now().duration_since(start).as_millis() as u64);
                    return self.handoff(rt, &opts, proc, now_ms);
                }
            }
            let remaining = timeout.saturating_sub(rt.now().duration_since(start));
            if remaining.is_zero() {
                break;
            }
            rt.sleep(remaining.min(Duration::from_millis(interval)));
        }
        let obs = absent(false);
        let decision = self.decide_locked(mode, &obs, opts.now_ms)?;
        let mut report = self.report(mode, &obs, decision);
        if mode == "auto-follow" && self.config.staged_pending(false) && !rt.apply_staged(false) {
            report.ok = false;
            report.reason = Some("staged_update_failed".to_owned());
        }
        Ok(report)
    }

    fn data_home(
        &self,
        rt: &mut impl HandoffRuntime,
        proc: &Process,
        explicit: Option<&Path>,
    ) -> Option<DataHome> {
        let override_path = if let Some(path) = explicit {
            if path.as_os_str().is_empty() {
                return None;
            }
            Some(std::path::absolute(path).ok()?)
        } else {
            rt.home_override(proc).ok()?
        };
        if override_path.as_ref().is_some_and(|p| !p.is_absolute()) {
            return None;
        }
        let path = override_path
            .clone()
            .unwrap_or_else(|| self.config.home_dir.join(".t3/userdata"));
        Some(DataHome {
            directory: fs::canonicalize(&path).unwrap_or(path),
            override_path,
        })
    }

    fn handoff(
        &self,
        rt: &mut impl HandoffRuntime,
        opts: &Poll<'_>,
        proc: Process,
        now_ms: u64,
    ) -> T3Result<GuardianHandoffReport> {
        let handoff_start = rt.now();
        let mode = opts.mode;
        let pid = proc.pid;
        let run = self.run_dir();
        let cold = proc
            .elapsed_sec
            .is_some_and(|age| age <= self.config.cold_boot_max_age_sec);
        let mut mounted = rt.is_mounted(&run, pid);
        if !mounted && cold && proc.debug_port {
            rt.sleep(Duration::from_millis(opts.hud_cold_wait_ms));
            mounted = rt.is_mounted(&run, pid);
        }
        let mut obs = HandoffObservation {
            bootstrap_in_progress: false,
            pid: Some(pid),
            elapsed_sec: proc.elapsed_sec,
            has_remote_debugging_port: proc.debug_port,
            mounted,
            busy: true,
            bundle_key: compute_bundle_key(&proc.app),
        };
        if mounted {
            let decision = self.decide_locked(mode, &obs, now_ms)?;
            let mut report = self.report(mode, &obs, decision);
            if mode == "auto-follow"
                && self.config.staged_pending(true)
                && let Some(token) = rt.start_token(pid)
                && let Some(home) = self.data_home(rt, &proc, opts.userdata)
                && !rt.busy(&home.directory)
                && rt.is_mounted(&run, pid)
                && !self.bootstrap_active(rt)
                && self.data_home(rt, &proc, opts.userdata).as_ref() == Some(&home)
                && rt.start_token(pid).as_ref() == Some(&token)
            {
                report.busy = rt.busy(&home.directory);
                if !report.busy && !rt.apply_staged(true) {
                    report.ok = false;
                    report.reason = Some("staged_update_failed".to_owned());
                }
            }
            return Ok(report);
        }
        let token = rt.start_token(pid);
        let Some(home) = self.data_home(rt, &proc, opts.userdata) else {
            let decision = self.decide_locked(mode, &obs, now_ms)?;
            return self.finish(rt, mode, &obs, decision);
        };
        obs.busy = rt.busy(&home.directory);
        let decision = self.decide_locked(mode, &obs, now_ms)?;
        if !matches!(decision, HandoffDecision::TriggerRelaunch { .. }) {
            return self.finish(rt, mode, &obs, decision);
        }
        let node = self
            .valid_bootstrap()
            .then(|| rt.node_runtime(&proc))
            .flatten();
        if rt.is_mounted(&run, pid) {
            obs.mounted = true;
        } else if self.bootstrap_active(rt) {
            obs.bootstrap_in_progress = true;
        } else {
            let current = self.data_home(rt, &proc, opts.userdata);
            obs.busy = rt.busy(&home.directory);
            if token.is_none() || rt.start_token(pid) != token {
                return Ok(self
                    .report(mode, &obs, decision)
                    .action("process_identity_changed"));
            }
            if current.as_ref() != Some(&home) {
                return Ok(self
                    .report(mode, &obs, decision)
                    .action("process_data_home_unverified"));
            }
        }
        let elapsed = rt.now().duration_since(handoff_start).as_secs();
        obs.elapsed_sec = proc.elapsed_sec.map(|age| age.saturating_add(elapsed));
        let decision = self.decide_locked(mode, &obs, now_ms)?;
        let HandoffDecision::TriggerRelaunch {
            recorded_attempt_count,
        } = decision
        else {
            return self.finish(rt, mode, &obs, decision);
        };

        self.record_attempt(&obs, now_ms, recorded_attempt_count)?;
        let report = self.report(mode, &obs, decision);
        if !self.valid_bootstrap() {
            return Ok(report.failed("missing_bootstrap"));
        }
        let Some(node) = node else {
            rt.notify(
                "T3 Code HUD 重挂失败",
                "未找到支持 fetch 和 WebSocket 的 Node 运行时，已保留现场。",
            );
            return Ok(report.failed("no_capable_node_runtime"));
        };
        self.replace(rt, &proc, &node, &home, opts.userdata, report)
    }

    fn valid_bootstrap(&self) -> bool {
        fs::symlink_metadata(self.config.plugin_dir.join("bootstrap.cjs"))
            .is_ok_and(|m| m.is_file())
    }

    fn replace(
        &self,
        rt: &mut impl HandoffRuntime,
        proc: &Process,
        node: &Node,
        home: &DataHome,
        userdata: Option<&Path>,
        mut report: GuardianHandoffReport,
    ) -> T3Result<GuardianHandoffReport> {
        rt.quit(&proc.app);
        let mut checks = 0;
        while rt.alive(proc.pid) {
            if checks == 25 {
                report.ok = false;
                return Ok(report.action("old_process_still_alive"));
            }
            rt.sleep(Duration::from_millis(200));
            checks += 1;
        }
        self.apply_staged_if_ready(proc, node);
        if !self.valid_bootstrap() {
            return Ok(report.failed("missing_bootstrap"));
        }
        if !rt.bootstrap(
            node,
            &proc.app,
            &self.config.plugin_dir,
            home.override_path.as_deref(),
        ) {
            return Ok(report.failed("bootstrap_failed"));
        }
        let Some(new) = rt.find_process(&proc.app) else {
            return Ok(report.failed("mount_not_confirmed"));
        };
        report.new_pid = Some(new.pid);
        let new_token = rt.start_token(new.pid);
        if new.pid == proc.pid
            || new_token.is_none()
            || !rt.is_mounted(&self.run_dir(), new.pid)
            || self.data_home(rt, &new, userdata).as_ref() != Some(home)
            || rt.start_token(new.pid) != new_token
        {
            return Ok(report.failed("mount_not_confirmed"));
        }
        self.record_reattach_success(&report.bundle_key, report.state.last_attempt_at)?;
        report.state = self.read_state();
        report.mounted = true;
        Ok(report.action("reattached"))
    }

    // Keep the verified Node runtime, data home, bootstrap and mount confirmation
    // in this handoff. Only the offline install step is shared with t3-hud start.
    fn apply_staged_if_ready(&self, proc: &Process, node: &Node) {
        let Some(mut cmd) = self.config.staged_command(false) else {
            return;
        };
        cmd.arg("apply-staged-if-ready")
            .env("T3_APP_PATH", &proc.app);
        if !node.electron {
            cmd.env("T3_HUD_NODE_BIN", &node.bin);
        }
        if !cmd.status().is_ok_and(|s| s.success()) {
            eprintln!("t3-hud guardian: staged update skipped, continuing bootstrap");
        }
    }

    fn finish(
        &self,
        rt: &mut impl HandoffRuntime,
        mode: &str,
        obs: &HandoffObservation,
        decision: HandoffDecision,
    ) -> T3Result<GuardianHandoffReport> {
        let (reason, title, message) = match decision {
            HandoffDecision::NotifiedOnly { .. } => (
                "busy",
                "T3 Code HUD 待重挂",
                "已保留运行现场，任务结束后可执行 t3-hud restart。",
            ),
            HandoffDecision::CooldownNotified { .. } => (
                "cooldown",
                "T3 Code HUD 自动重挂已暂停",
                "近期已尝试重挂，请稍后手动执行 t3-hud restart。",
            ),
            _ => return Ok(self.report(mode, obs, decision)),
        };
        let mut report = self.report(mode, obs, decision);
        if mode == "auto-follow" {
            let state = &mut report.state;
            if (obs.busy && self.config.staged_pending(false))
                || (state.last_notified_pid == obs.pid
                    && state.last_notified_reason.as_deref() == Some(reason))
            {
                return Ok(report);
            }
            state.last_notified_pid = obs.pid;
            state.last_notified_reason = Some(reason.to_owned());
            self.write_state(state)?;
        }
        rt.notify(title, message);
        Ok(report)
    }
}

#[cfg(any(target_os = "macos", test))]
fn verified_mount(run: &SafePathGuard, pid: i32) -> bool {
    use crate::{HttpRequest, HttpTransport};
    let probe = || -> Option<bool> {
        let raw = run
            .read_regular_limited(format!("rpc-{pid}.json"), 65536)
            .ok()?;
        let rpc: serde_json::Value = serde_json::from_slice(&raw).ok()?;
        if rpc["pid"] != pid {
            return None;
        }
        let url = rpc["url"].as_str()?.trim_end_matches('/');
        let req = HttpRequest::get(
            format!("{url}/admin/status"),
            Duration::from_millis(4),
            65536,
        )
        .with_header("X-T3-Hud-Token", rpc["adminToken"].as_str()?);
        let response = HudLoopbackTransport.request(&req).ok()?;
        let body: serde_json::Value = response.json().ok()?;
        Some(
            response.status == 200
                && body["ok"] == true
                && body["pid"] == pid
                && body["mounted"] == true
                && body
                    .get("lastInjectError")
                    .is_some_and(serde_json::Value::is_null),
        )
    };
    probe() == Some(true)
}

#[cfg(test)]
mod tests;
