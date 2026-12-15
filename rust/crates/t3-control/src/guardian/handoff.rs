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
        self.poll(
            &mut SystemHandoffRuntime::new(&self.config.home_dir),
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
        let mut rt = SystemHandoffRuntime::new(&self.config.home_dir);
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
        Ok(self.report(mode, &absent(false), HandoffDecision::NotRunning))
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
        let token = rt.start_token(pid);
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
        let Some(home) = self.data_home(rt, &proc, opts.userdata) else {
            let decision = self.decide_locked(&obs, now_ms)?;
            return Ok(self.finish(rt, mode, &obs, decision));
        };
        obs.busy = rt.busy(&home.directory);
        let decision = self.decide_locked(&obs, now_ms)?;
        if !matches!(decision, HandoffDecision::TriggerRelaunch { .. }) {
            return Ok(self.finish(rt, mode, &obs, decision));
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
        let decision = self.decide_locked(&obs, now_ms)?;
        let HandoffDecision::TriggerRelaunch {
            recorded_attempt_count,
        } = decision
        else {
            return Ok(self.finish(rt, mode, &obs, decision));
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

    fn finish(
        &self,
        rt: &mut impl HandoffRuntime,
        mode: &str,
        obs: &HandoffObservation,
        decision: HandoffDecision,
    ) -> GuardianHandoffReport {
        match decision {
            HandoffDecision::NotifiedOnly { .. } => rt.notify(
                "T3 Code HUD 待重挂",
                "已保留运行现场，任务结束后可执行 t3-hud restart。",
            ),
            HandoffDecision::CooldownNotified { .. } => rt.notify(
                "T3 Code HUD 自动重挂已暂停",
                "近期已尝试重挂，请稍后手动执行 t3-hud restart。",
            ),
            _ => {}
        }
        self.report(mode, obs, decision)
    }
}

#[cfg(test)]
mod tests;
