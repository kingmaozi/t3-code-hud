use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use t3_core::SafePathGuard;

use super::types::{
    MUSE_CACHE_TTL_MS, MUSE_ERROR_BACKOFF_MS, MUSE_MAX_OUTPUT_BYTES, MuseCliInvocation,
    MuseCommandRunner, POSIX_ENV_ALLOWLIST, ProviderCacheKey, ProviderCacheState, QuotaProvider,
    QuotaWindow, SingleProviderQuotaResponse, UsageLimits, parse_finite_f64,
    parse_timestamp_ms_value, system_now_ms,
};

/// Configuration for [`MuseQuotaReader`].
#[derive(Clone)]
pub struct MuseQuotaConfig {
    /// Home directory root (also forced as the subprocess `HOME`).
    pub home_dir: PathBuf,
    /// Optional explicit T3 userdata directory (`settings.json` probe).
    pub user_data_dir: Option<PathBuf>,
    /// Explicit Muse binary override. When set, ONLY this path is checked
    /// (no PATH fallback), which keeps unit tests hermetic.
    pub bin_path_override: Option<PathBuf>,
    /// Explicit PATH string for binary lookup (defaults to process `PATH`).
    pub path_env: Option<String>,
    /// Cache TTL in milliseconds (default 90s).
    pub cache_ttl_ms: u64,
    /// Error backoff in milliseconds (default 300s).
    pub error_backoff_ms: u64,
    /// CLI execution timeout (default 8s).
    pub timeout: Duration,
    /// Whether to inspect T3 `settings.json` for Muse enablement.
    pub check_t3_enabled: bool,
    /// Injectable clock returning epoch milliseconds.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl MuseQuotaConfig {
    /// Creates a config rooted under `home_dir`.
    #[must_use]
    pub fn with_home_dir(home_dir: impl AsRef<Path>) -> Self {
        Self {
            home_dir: home_dir.as_ref().to_path_buf(),
            user_data_dir: None,
            bin_path_override: None,
            path_env: None,
            cache_ttl_ms: MUSE_CACHE_TTL_MS,
            error_backoff_ms: MUSE_ERROR_BACKOFF_MS,
            timeout: Duration::from_secs(8),
            check_t3_enabled: true,
            clock: Arc::new(system_now_ms),
        }
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Parses `muse usage --json` stdout into a JSON value.
///
/// Handles a leading non-JSON upgrade-notice line: first tries the whole
/// output, then scans for the first `{` that begins a JSON object containing
/// an `"allowance"` key (stream-decoded so trailing junk is tolerated).
#[must_use]
pub fn parse_muse_usage_json(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && val.is_object()
    {
        return Some(val);
    }
    let bytes = text.as_bytes();
    for idx in 0..bytes.len() {
        if bytes[idx] == b'{' {
            let mut stream = serde_json::Deserializer::from_str(&text[idx..]).into_iter::<Value>();
            if let Some(Ok(val)) = stream.next()
                && val.get("allowance").is_some()
            {
                return Some(val);
            }
        }
    }
    None
}

fn parse_muse_used_percent(win: &Value) -> Option<f64> {
    let obj = win.as_object()?;
    for key in ["usedPercent", "used_percent", "percent"] {
        if let Some(n) = obj.get(key).and_then(parse_finite_f64) {
            return Some((n.clamp(0.0, 100.0) * 10.0).round() / 10.0);
        }
    }
    for key in ["remainingPercent", "remaining_percent"] {
        if let Some(rem) = obj.get(key).and_then(parse_finite_f64) {
            return Some(((100.0 - rem).clamp(0.0, 100.0) * 10.0).round() / 10.0);
        }
    }
    None
}

fn parse_muse_resets_at(win: &Value) -> Option<String> {
    let obj = win.as_object()?;
    let ms = obj
        .get("resetsAtMs")
        .or_else(|| obj.get("resetsAt"))
        .or_else(|| obj.get("resets_at"))
        .and_then(parse_timestamp_ms_value)?;
    if ms < 0 {
        return None;
    }
    Some(crate::format_iso_utc(ms as u64))
}

fn parse_muse_window_duration_mins(win: &Value, default: u64) -> u64 {
    let Some(obj) = win.as_object() else {
        return default;
    };
    for key in [
        "windowDurationMins",
        "window_duration_mins",
        "windowMinutes",
        "durationMins",
    ] {
        if let Some(n) = obj.get(key).and_then(parse_finite_f64)
            && n.fract() == 0.0
            && (1.0..=525_600.0).contains(&n)
        {
            return n as u64;
        }
    }
    default
}

fn muse_window(
    win: &Value,
    id: &str,
    kind: &str,
    label: &str,
    default_duration_mins: u64,
) -> Option<QuotaWindow> {
    Some(QuotaWindow {
        id: id.to_owned(),
        kind: kind.to_owned(),
        label: label.to_owned(),
        window_duration_mins: Some(parse_muse_window_duration_mins(win, default_duration_mins)),
        used_percent: parse_muse_used_percent(win)?,
        resets_at: parse_muse_resets_at(win),
    })
}

/// Normalizes a `muse usage --json` payload into a [`QuotaProvider`].
///
/// Returns `None` when `allowance` is missing/`null` or no window carries a
/// valid used-percent.
#[must_use]
pub fn normalize_muse_usage_response(data: &Value, checked_at_ms: u64) -> Option<QuotaProvider> {
    let allowance = data.get("allowance")?.as_object()?;

    let as_of_ms = allowance
        .get("asOfMs")
        .or_else(|| allowance.get("as_of_ms"))
        .and_then(parse_timestamp_ms_value)
        .and_then(|ms| u64::try_from(ms).ok())
        .unwrap_or(checked_at_ms);

    let plan_name = allowance
        .get("tier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(40).collect::<String>());

    let mut windows = Vec::new();
    if let Some(win) = allowance.get("window")
        && let Some(w) = muse_window(win, "session", "session", "Session", 300)
    {
        windows.push(w);
    }
    if let Some(win) = allowance.get("weekly")
        && let Some(w) = muse_window(win, "weekly", "weekly", "Weekly", 10_080)
    {
        windows.push(w);
    }
    if windows.is_empty() {
        return None;
    }

    Some(QuotaProvider {
        instance_id: "muse".to_owned(),
        driver: "muse".to_owned(),
        display_name: "Muse".to_owned(),
        plan_name,
        usage_limits: UsageLimits {
            source: Some("muse-cli".to_owned()),
            checked_at: Some(crate::format_iso_utc(as_of_ms)),
            windows,
        },
    })
}

/// Reader-local cache state. The monotonic request sequence guards against
/// out-of-order completion: a slow older request (`force=false`) must never
/// overwrite the result committed by a newer request (`force=true`, e.g. an
/// explicit `allowance: null` cache clear) that shares the same cache key.
#[derive(Debug, Default)]
struct MuseReaderState {
    cache: ProviderCacheState,
    next_req_seq: u64,
    latest_committed_seq: u64,
}

/// Read-only Muse quota reader: runs `muse usage --json` (no model turn)
/// with a 90s TTL cache, 300s error backoff, and stale-cache fallback.
pub struct MuseQuotaReader<T: MuseCommandRunner> {
    config: MuseQuotaConfig,
    runner: T,
    state: Mutex<MuseReaderState>,
}

impl<T: MuseCommandRunner> MuseQuotaReader<T> {
    /// Creates a new [`MuseQuotaReader`].
    #[must_use]
    pub fn new(config: MuseQuotaConfig, runner: T) -> Self {
        Self {
            config,
            runner,
            state: Mutex::new(MuseReaderState::default()),
        }
    }

    /// Returns a reference to the command runner.
    #[must_use]
    pub fn runner(&self) -> &T {
        &self.runner
    }

    fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    /// Resolves the Muse binary.
    ///
    /// With `bin_path_override` only that path is checked (test isolation);
    /// otherwise PATH entries, then `<home>/.local/bin/muse`,
    /// `/opt/homebrew/bin/muse`, `/usr/local/bin/muse`. Symlinks are allowed
    /// (installers commonly symlink the binary); the target must be a regular
    /// file with a Unix execute bit.
    fn resolve_muse_bin(&self) -> Option<PathBuf> {
        if let Some(p) = &self.config.bin_path_override {
            return is_executable_file(p).then(|| p.clone());
        }
        let path_env = self
            .config
            .path_env
            .clone()
            .or_else(|| std::env::var("PATH").ok());
        if let Some(path_env) = path_env {
            for dir in std::env::split_paths(&path_env) {
                let candidate = dir.join("muse");
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
        [
            self.config.home_dir.join(".local").join("bin").join("muse"),
            PathBuf::from("/opt/homebrew/bin/muse"),
            PathBuf::from("/usr/local/bin/muse"),
        ]
        .into_iter()
        .find(|candidate| is_executable_file(candidate))
    }

    fn is_enabled_in_t3(&self) -> bool {
        let mut dirs = Vec::new();
        if let Some(ud) = &self.config.user_data_dir {
            dirs.push(ud.clone());
        }
        let std_ud = self.config.home_dir.join(".t3").join("userdata");
        if !dirs.iter().any(|d| d == &std_ud) {
            dirs.push(std_ud);
        }
        for ud in dirs {
            let Ok(guard) = SafePathGuard::new(&ud) else {
                continue;
            };
            let Ok(bytes) = guard.read_regular_limited(Path::new("settings.json"), 2 * 1024 * 1024)
            else {
                continue;
            };
            let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
                return true;
            };
            for field in ["providers", "providerInstances"] {
                if parsed
                    .get(field)
                    .and_then(|m| m.get("muse"))
                    .and_then(|e| e.get("enabled"))
                    .and_then(Value::as_bool)
                    == Some(false)
                {
                    return false;
                }
            }
            return true;
        }
        true
    }

    fn build_cli_env(&self) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = std::env::vars()
            .filter(|(k, _)| POSIX_ENV_ALLOWLIST.contains(&k.as_str()))
            .collect();
        env.insert(
            "HOME".to_owned(),
            self.config.home_dir.to_string_lossy().into_owned(),
        );
        env.insert("NO_COLOR".to_owned(), "1".to_owned());
        env.insert("CI".to_owned(), "1".to_owned());
        env
    }

    /// Reads Muse quota via `muse usage --json` with generation-guarded
    /// cache/backoff and stale fallback.
    pub fn read_muse_quota(&self, force: bool) -> SingleProviderQuotaResponse {
        self.read_until(force, None)
    }

    pub(super) fn read_until(
        &self,
        force: bool,
        deadline: Option<Instant>,
    ) -> SingleProviderQuotaResponse {
        if self.config.check_t3_enabled && !self.is_enabled_in_t3() {
            if let Ok(mut st) = self.state.lock() {
                st.cache.invalidate_for_key(Some(ProviderCacheKey {
                    credential_fingerprint: String::new(),
                    api_server_url: String::new(),
                    enabled: false,
                }));
            }
            return SingleProviderQuotaResponse {
                ok: true,
                available: false,
                cached: false,
                stale: false,
                reason: Some("disabled".to_owned()),
                provider: None,
            };
        }

        let Some(bin_path) = self.resolve_muse_bin() else {
            if let Ok(mut st) = self.state.lock() {
                st.cache.invalidate_for_key(None);
            }
            return SingleProviderQuotaResponse {
                ok: true,
                available: false,
                cached: false,
                stale: false,
                reason: Some("muse_cli_not_found".to_owned()),
                provider: None,
            };
        };

        let current_key = ProviderCacheKey {
            credential_fingerprint: bin_path.to_string_lossy().into_owned(),
            api_server_url: String::new(),
            enabled: true,
        };
        let ts = self.now_ms();
        let (req_gen, req_seq) = match self.state.lock() {
            Ok(mut st) => {
                st.cache.ensure_key(&current_key);
                if !force && ts < st.cache.cache_expires_at {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: st.cache.cached_provider.is_some(),
                        cached: true,
                        stale: false,
                        reason: None,
                        provider: st.cache.cached_provider.clone(),
                    };
                }
                if !force && ts < st.cache.error_backoff_until {
                    let stale_provider = st.cache.cached_provider.clone();
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: stale_provider.is_some(),
                        cached: true,
                        stale: stale_provider.is_some(),
                        reason: None,
                        provider: stale_provider,
                    };
                }
                st.next_req_seq = st.next_req_seq.saturating_add(1);
                let req_seq = st.next_req_seq;
                (st.cache.generation, req_seq)
            }
            Err(_) => {
                return SingleProviderQuotaResponse {
                    ok: true,
                    available: false,
                    cached: false,
                    stale: false,
                    reason: Some("cache_unavailable".to_owned()),
                    provider: None,
                };
            }
        };

        let timeout = super::remaining(deadline, self.config.timeout);
        if timeout < Duration::from_millis(1) {
            return SingleProviderQuotaResponse::expired();
        }
        let invocation = MuseCliInvocation {
            bin_path,
            args: vec!["usage".to_owned(), "--json".to_owned()],
            env: self.build_cli_env(),
            timeout,
            max_bytes: MUSE_MAX_OUTPUT_BYTES,
            stdin_closed: true,
        };

        // Explicit `allowance: null` (e.g. signed out) clears the cache,
        // while every transient failure keeps the old provider as stale.
        let mut allowance_null = false;
        let run_result = self.runner.run(&invocation);
        // A caller's shortened deadline must not evict a good cache or impose
        // provider-wide error backoff on later requests.
        let caller_expired = timeout < self.config.timeout
            && super::remaining(deadline, self.config.timeout) < Duration::from_millis(1);
        let normalized = match run_result {
            Ok(out) if out.exit_code == Some(0) && !out.timed_out && !out.overflowed => {
                match parse_muse_usage_json(&out.stdout) {
                    Some(val) => {
                        if matches!(val.get("allowance"), Some(Value::Null)) {
                            allowance_null = true;
                            None
                        } else {
                            normalize_muse_usage_response(&val, self.now_ms())
                        }
                    }
                    None => None,
                }
            }
            Ok(_) => None,
            Err(_) => {
                if caller_expired {
                    return SingleProviderQuotaResponse::expired();
                }
                None
            }
        };

        if caller_expired && normalized.is_none() {
            return SingleProviderQuotaResponse::expired();
        }

        if let Some(provider) = normalized {
            if let Ok(mut st) = self.state.lock() {
                if st.cache.generation != req_gen || st.cache.key.as_ref() != Some(&current_key) {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: false,
                        cached: false,
                        stale: false,
                        reason: Some("credentials_changed".to_owned()),
                        provider: None,
                    };
                }
                if req_seq < st.latest_committed_seq {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: false,
                        cached: false,
                        stale: false,
                        reason: Some("superseded".to_owned()),
                        provider: None,
                    };
                }
                st.latest_committed_seq = req_seq;
                st.cache.cached_provider = Some(provider.clone());
                st.cache.cache_expires_at = self.now_ms().saturating_add(self.config.cache_ttl_ms);
                st.cache.error_backoff_until = 0;
            }
            return SingleProviderQuotaResponse {
                ok: true,
                available: true,
                cached: false,
                stale: false,
                reason: None,
                provider: Some(provider),
            };
        }

        let stale_provider = match self.state.lock() {
            Ok(mut st) => {
                if st.cache.generation != req_gen || st.cache.key.as_ref() != Some(&current_key) {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: false,
                        cached: false,
                        stale: false,
                        reason: Some("credentials_changed".to_owned()),
                        provider: None,
                    };
                }
                if req_seq < st.latest_committed_seq {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: false,
                        cached: false,
                        stale: false,
                        reason: Some("superseded".to_owned()),
                        provider: None,
                    };
                }
                st.latest_committed_seq = req_seq;
                if allowance_null {
                    st.cache.cached_provider = None;
                }
                st.cache.cache_expires_at = 0;
                st.cache.error_backoff_until =
                    self.now_ms().saturating_add(self.config.error_backoff_ms);
                st.cache.cached_provider.clone()
            }
            Err(_) => None,
        };
        SingleProviderQuotaResponse {
            ok: true,
            available: stale_provider.is_some(),
            cached: stale_provider.is_some(),
            stale: stale_provider.is_some(),
            reason: None,
            provider: stale_provider,
        }
    }
}
