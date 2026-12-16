use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::Value;
use t3_core::{SafePathGuard, T3Error, T3Result, sha256_hex};

use super::agy_parse::{
    build_usage_cli_env, compare_semver, output_looks_signed_out, output_shows_model_turn,
    parse_agy_cli_usage_windows, parse_strict_cli_version_output,
};
use super::agy_state::{AgyInstance, AgyQuotaConfig, ManagedBinary, PersistedAgyRecord};
use super::types::{
    AGY_LOCK_FILE, AgyCliInvocation, AgyCommandRunner, AgyProbeOptions, AgyQuotaResponse,
    MAX_OUTPUT_BYTES, MAX_VERSION_OUTPUT_BYTES, MIN_USAGE_CLI_VERSION, QuotaProvider, UsageLimits,
};

/// Manual-only Antigravity (AGY) quota reader enforcing all 4 safety guardrails.
pub struct AgyQuotaReader<R: AgyCommandRunner> {
    pub(super) config: AgyQuotaConfig,
    pub(super) runner: R,
    probing: AtomicBool,
    pub(super) memory_latch: Mutex<HashSet<String>>,
    pub(super) latch_persist_failed: AtomicBool,
    pub(super) version_cache: Mutex<HashSet<String>>,
}

impl<R: AgyCommandRunner> AgyQuotaReader<R> {
    /// Creates a new [`AgyQuotaReader`] with the specified runner.
    #[must_use]
    pub fn new(config: AgyQuotaConfig, runner: R) -> Self {
        Self {
            config,
            runner,
            probing: AtomicBool::new(false),
            memory_latch: Mutex::new(HashSet::new()),
            latch_persist_failed: AtomicBool::new(false),
            version_cache: Mutex::new(HashSet::new()),
        }
    }

    /// Returns a reference to the underlying command runner (useful in tests).
    #[must_use]
    pub fn runner(&self) -> &R {
        &self.runner
    }

    fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    fn empty_response(reason: Option<String>, cached: bool) -> AgyQuotaResponse {
        AgyQuotaResponse {
            pending: None,
            ok: true,
            available: false,
            cached,
            manual_only: true,
            can_probe: false,
            latched: false,
            cooldown_until: None,
            reason,
            providers: Vec::new(),
        }
    }

    fn blocked_response(
        reason: impl Into<String>,
        latched: bool,
        cached: bool,
    ) -> AgyQuotaResponse {
        AgyQuotaResponse {
            pending: None,
            ok: false,
            available: false,
            cached,
            manual_only: true,
            can_probe: false,
            latched,
            cooldown_until: None,
            reason: Some(reason.into()),
            providers: Vec::new(),
        }
    }

    /// Fail-closed check for `config.json[agyCliQuotaEnabled]`.
    fn check_config_enabled(&self) -> Result<(), &'static str> {
        if !self.config.plugin_dir.exists() {
            return Ok(());
        }
        let Ok(guard) = SafePathGuard::new(&self.config.plugin_dir) else {
            return Err("config_unsafe");
        };
        let cfg_path = Path::new("config.json");
        match guard.read_regular_limited(cfg_path, 256 * 1024) {
            Ok(bytes) => {
                let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
                    return Err("config_invalid");
                };
                let Some(obj) = val.as_object() else {
                    return Err("config_invalid");
                };
                match obj.get("agyCliQuotaEnabled") {
                    None => Ok(()),
                    Some(Value::Bool(true)) => Ok(()),
                    Some(Value::Bool(false)) => Err("disabled_by_config"),
                    Some(_) => Err("config_invalid"),
                }
            }
            Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("config_unsafe"),
        }
    }

    /// Re-verifies config enablement, managed binary identity, profile directory safety,
    /// and latch state immediately before every CLI subprocess spawn.
    fn verify_ready_to_spawn(
        &self,
        run_guard: &SafePathGuard,
        instance: &AgyInstance,
        binary: &ManagedBinary,
    ) -> T3Result<bool> {
        if self.latch_persist_failed.load(Ordering::Acquire) {
            return Err(T3Error::Other("latch_persist_failed".to_owned()));
        }
        if self.check_config_enabled().is_err() {
            return Ok(false);
        }
        let Ok(ud_guard) = SafePathGuard::new(&self.config.user_data_dir) else {
            return Ok(false);
        };
        if ud_guard
            .assert_no_symlink_segments(&instance.profile_dir, false)
            .is_err()
        {
            return Ok(false);
        }
        let recheck_bin = self.resolve_managed_binary(instance.binary_path.as_deref());
        let still_same = recheck_bin.as_ref().is_some_and(|b| {
            b.canonical_key == binary.canonical_key && b.record_key == binary.record_key
        });
        if !still_same {
            return Ok(false);
        }
        if self.is_binary_latched(Some(run_guard), binary)? {
            return Ok(false);
        }
        Ok(true)
    }

    fn probe_instance(
        &self,
        run_guard: &SafePathGuard,
        instance: &AgyInstance,
        binary: &ManagedBinary,
        state_key: &str,
    ) -> T3Result<()> {
        let _lock = crate::acquire_node_dir_lock(run_guard, AGY_LOCK_FILE, ".agy-quota-lock-")?;
        let mut records = Self::read_state_file(run_guard)?;
        let prev = records.get(state_key).cloned();
        let now = self.now_ms();
        if prev.as_ref().is_some_and(|r| now < r.next_probe_at)
            || !self.verify_ready_to_spawn(run_guard, instance, binary)?
        {
            return Ok(());
        }

        // Reject known-old release version before spawning.
        if let Some(rel_ver) = &binary.release_version
            && compare_semver(rel_ver, MIN_USAGE_CLI_VERSION) == Some(std::cmp::Ordering::Less)
        {
            return Ok(());
        }

        let env = build_usage_cli_env(
            &self.config.base_env,
            &instance.profile_dir,
            &self.config.user_data_dir,
        )?;

        // Persist error backoff BEFORE spawning so an interrupted probe cannot busy-loop.
        records.insert(
            state_key.to_owned(),
            PersistedAgyRecord {
                usage_limits: prev.as_ref().and_then(|r| r.usage_limits.clone()),
                next_probe_at: now.saturating_add(self.config.error_backoff_ms),
                owner: Some(format!("pid-{}", std::process::id())),
            },
        );
        Self::write_state_file(run_guard, &records)?;

        let version_key = format!("{}:{}", binary.canonical_key, binary.record_key);
        let version_already_ok = self
            .version_cache
            .lock()
            .map(|g| g.contains(&version_key))
            .unwrap_or(false);

        let mut model_turn = false;
        let mut signed_out = false;
        let mut next_usage_limits = prev.as_ref().and_then(|r| r.usage_limits.clone());
        let mut succeeded = false;

        // L1: Strict version gate (`--version >= 1.1.11`).
        let mut version_ok = version_already_ok;
        if !version_ok {
            if !self.verify_ready_to_spawn(run_guard, instance, binary)? {
                next_usage_limits = None;
            } else {
                let ver_out = self.runner.run(&AgyCliInvocation {
                    bin_path: binary.bin_path.clone(),
                    args: vec!["--version".to_owned()],
                    env: env.clone(),
                    timeout: Duration::from_secs(5),
                    max_bytes: MAX_VERSION_OUTPUT_BYTES,
                    stdin_closed: true,
                })?;
                if ver_out.model_turn_detected
                    || output_shows_model_turn(&ver_out.stdout)
                    || output_shows_model_turn(&ver_out.stderr)
                {
                    model_turn = true;
                    self.persist_latch(run_guard, binary)?;
                }
                if ver_out.signed_out_detected
                    || output_looks_signed_out(&ver_out.stdout)
                    || output_looks_signed_out(&ver_out.stderr)
                {
                    signed_out = true;
                }
                if !model_turn
                    && !signed_out
                    && !ver_out.timed_out
                    && !ver_out.overflowed
                    && ver_out.exit_code == Some(0)
                    && let Some(parsed) = parse_strict_cli_version_output(&ver_out.stdout)
                    && compare_semver(&parsed.raw, MIN_USAGE_CLI_VERSION)
                        != Some(std::cmp::Ordering::Less)
                {
                    version_ok = true;
                    if let Ok(mut vc) = self.version_cache.lock() {
                        vc.insert(version_key);
                    }
                } else {
                    next_usage_limits = None;
                }
            }
        }

        // Re-verify config enablement, managed binary identity, and latch right before `/usage`.
        if version_ok && !model_turn && !signed_out {
            if self.verify_ready_to_spawn(run_guard, instance, binary)? {
                let requested_at = self.now_ms();
                let usage_out = self.runner.run(&AgyCliInvocation {
                    bin_path: binary.bin_path.clone(),
                    args: vec![
                        "-p".to_owned(),
                        "/usage".to_owned(),
                        "--output-format".to_owned(),
                        "json".to_owned(),
                        "--print-timeout".to_owned(),
                        "20s".to_owned(),
                        "--log-file".to_owned(),
                        "/dev/null".to_owned(),
                    ],
                    env,
                    timeout: Duration::from_secs(25),
                    max_bytes: MAX_OUTPUT_BYTES,
                    stdin_closed: true,
                })?;

                // L2: Immediate persistent latch on model-turn signals.
                if usage_out.model_turn_detected
                    || output_shows_model_turn(&usage_out.stdout)
                    || output_shows_model_turn(&usage_out.stderr)
                {
                    model_turn = true;
                    self.persist_latch(run_guard, binary)?;
                }
                // L3: Interactive sign-in kill switch -> 600s backoff.
                if usage_out.signed_out_detected
                    || output_looks_signed_out(&usage_out.stdout)
                    || output_looks_signed_out(&usage_out.stderr)
                {
                    signed_out = true;
                }

                if !model_turn
                    && !signed_out
                    && !usage_out.timed_out
                    && !usage_out.overflowed
                    && usage_out.exit_code == Some(0)
                    && self.check_config_enabled().is_ok()
                {
                    let windows = parse_agy_cli_usage_windows(&usage_out.stdout, requested_at);
                    if !windows.is_empty() {
                        next_usage_limits = Some(UsageLimits {
                            source: None,
                            checked_at: Some(crate::format_iso_utc(requested_at)),
                            windows,
                        });
                        succeeded = true;
                    }
                }
            } else {
                next_usage_limits = None;
            }
        }

        if signed_out || model_turn || self.check_config_enabled().is_err() {
            next_usage_limits = None;
        }
        let delay = if signed_out {
            self.config.signed_out_backoff_ms
        } else if succeeded {
            self.config.cache_ttl_ms
        } else {
            self.config.error_backoff_ms
        };
        records.insert(
            state_key.to_owned(),
            PersistedAgyRecord {
                usage_limits: next_usage_limits,
                next_probe_at: self.now_ms().saturating_add(delay),
                owner: None,
            },
        );
        Self::write_state_file(run_guard, &records)?;
        Ok(())
    }

    /// Keep the same latch, version cache and cross-process lock alive after an
    /// RPC times out. Polls and simultaneous clicks only read the cache.
    pub(super) fn read_for_rpc(
        self: &Arc<Self>,
        manual: bool,
        deadline: Option<std::time::Instant>,
        on_late_refresh: Arc<dyn Fn() + Send + Sync>,
    ) -> AgyQuotaResponse
    where
        R: 'static,
    {
        let cached = |pending: bool| {
            let mut result = self.read_agy_quotas(AgyProbeOptions::default());
            if pending {
                result.pending = Some(true);
                result.cooldown_until = None;
            }
            result
        };
        if !manual || deadline.is_some_and(|end| end <= std::time::Instant::now()) {
            return cached(self.probing.load(Ordering::Acquire));
        }
        if self.probing.load(Ordering::Acquire) {
            return cached(true);
        }
        let preview = self.read_agy_quotas(AgyProbeOptions::default());
        if !preview.can_probe || preview.cooldown_until.is_some() {
            return preview;
        }
        if self.probing.swap(true, Ordering::AcqRel) {
            return cached(true);
        }

        struct ProbeGuard<'a>(&'a AtomicBool);
        impl Drop for ProbeGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }

        let reader = Arc::clone(self);
        // Rendezvous distinguishes a delivered result from a probe that finished
        // after the RPC returned pending, even if the timeout races the send.
        let (tx, rx) = mpsc::sync_channel(0);
        let started = std::thread::Builder::new()
            .name("agy-quota".into())
            .spawn(move || {
                let guard = ProbeGuard(&reader.probing);
                let result = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
                drop(guard);
                if let Err(mpsc::SendError(late)) = tx.send(result)
                    && late.available
                    && !late.cached
                {
                    on_late_refresh();
                }
            });
        if started.is_err() {
            self.probing.store(false, Ordering::Release);
            return Self::blocked_response("probe_unavailable", false, true);
        }
        match rx.recv_timeout(super::remaining(deadline, self.config.manual_wait)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => cached(true),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Self::blocked_response("probe_failed", false, true)
            }
        }
    }

    /// Reads AGY quotas. When `opts.allow_probe == false` (the default), strictly
    /// reads persisted disk cache only with ZERO child-process spawns.
    pub fn read_agy_quotas(&self, opts: AgyProbeOptions) -> AgyQuotaResponse {
        if self.latch_persist_failed.load(Ordering::Acquire) {
            return Self::blocked_response("latch_persist_failed", true, true);
        }
        if let Err(reason) = self.check_config_enabled() {
            return Self::empty_response(Some(reason.to_owned()), true);
        }
        let instances = self.resolve_instances();
        if instances.is_empty() {
            return Self::empty_response(None, true);
        }

        let Ok(base_real) = fs::canonicalize(&self.config.base_dir) else {
            return Self::empty_response(None, true);
        };
        let Ok(data_real) = fs::canonicalize(&self.config.user_data_dir) else {
            return Self::empty_response(None, true);
        };
        let Ok(run_guard_opt) = self.open_run_guard(opts.allow_probe) else {
            return Self::empty_response(None, true);
        };

        let initial_records = match run_guard_opt.as_ref() {
            Some(g) => match Self::read_state_file(g) {
                Ok(r) => r,
                Err(_) => return Self::empty_response(None, true),
            },
            None => BTreeMap::new(),
        };

        let mut candidates: Vec<(AgyInstance, ManagedBinary, String)> = Vec::new();
        let mut configured_binary_count = 0usize;
        let mut probed_any = false;

        for instance in instances {
            let Ok(ud_guard) = SafePathGuard::new(&self.config.user_data_dir) else {
                continue;
            };
            if ud_guard
                .assert_no_symlink_segments(&instance.profile_dir, false)
                .is_err()
            {
                continue;
            }
            let Some(binary) = self.resolve_managed_binary(instance.binary_path.as_deref()) else {
                continue;
            };
            configured_binary_count += 1;
            let latched = match self.is_binary_latched(run_guard_opt.as_ref(), &binary) {
                Ok(v) => v,
                Err(_) => return Self::blocked_response("latch_unsafe", true, true),
            };
            if latched {
                continue;
            }
            let key_input = serde_json::json!([
                base_real.to_string_lossy(),
                data_real.to_string_lossy(),
                instance.instance_id
            ]);
            let state_key = sha256_hex(key_input.to_string().as_bytes());

            if opts.allow_probe
                && let Some(run_guard) = run_guard_opt.as_ref()
            {
                let prev = initial_records.get(&state_key);
                let cooled = prev.is_none_or(|r| self.now_ms() >= r.next_probe_at);
                if cooled {
                    match self.probe_instance(run_guard, &instance, &binary, &state_key) {
                        Ok(()) => {
                            probed_any = true;
                        }
                        Err(T3Error::LockBusy { .. }) => {
                            // Another process (e.g. Node HUD) holds `agy-quota.lock`;
                            // skip spawning without discarding persisted cache.
                        }
                        Err(err) => {
                            let is_latch_err = self.latch_persist_failed.load(Ordering::Acquire)
                                || err.to_string().contains("latch");
                            let reason = if is_latch_err {
                                "latch_persist_failed".to_owned()
                            } else {
                                err.to_string()
                            };
                            return Self::blocked_response(reason, is_latch_err, false);
                        }
                    }
                }
            }
            candidates.push((instance, binary, state_key));
        }

        if self.latch_persist_failed.load(Ordering::Acquire) {
            return Self::blocked_response("latch_persist_failed", true, false);
        }
        if let Err(reason) = self.check_config_enabled() {
            return Self::empty_response(Some(reason.to_owned()), !probed_any);
        }

        let latest_records = match run_guard_opt.as_ref() {
            Some(g) if probed_any => Self::read_state_file(g).unwrap_or_default(),
            _ => initial_records,
        };

        let now = self.now_ms();
        let mut providers = Vec::new();
        let mut unlatched_count = 0usize;
        let mut all_cooling_down = true;
        let mut earliest_cooldown: Option<u64> = None;

        for (instance, binary, state_key) in &candidates {
            if self
                .is_binary_latched(run_guard_opt.as_ref(), binary)
                .unwrap_or(true)
            {
                continue;
            }
            unlatched_count += 1;
            let rec = latest_records.get(state_key);
            if let Some(r) = rec
                && now < r.next_probe_at
            {
                earliest_cooldown = Some(match earliest_cooldown {
                    Some(prev) => prev.min(r.next_probe_at),
                    None => r.next_probe_at,
                });
            } else {
                all_cooling_down = false;
            }
            if let Some(limits) = rec.and_then(|r| r.usage_limits.clone()) {
                providers.push(QuotaProvider {
                    instance_id: instance.instance_id.clone(),
                    driver: "antigravity".to_owned(),
                    display_name: instance.display_name.clone(),
                    plan_name: None,
                    usage_limits: limits,
                });
            }
        }

        let can_probe = unlatched_count > 0;
        let latched = configured_binary_count > 0 && unlatched_count == 0;
        let cooldown_until = if unlatched_count > 0 && all_cooling_down {
            earliest_cooldown
        } else {
            None
        };

        AgyQuotaResponse {
            pending: None,
            ok: true,
            available: !providers.is_empty(),
            cached: !probed_any,
            manual_only: true,
            can_probe,
            latched,
            cooldown_until,
            reason: None,
            providers,
        }
    }
}
