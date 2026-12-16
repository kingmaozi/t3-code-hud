use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use t3_core::{SafePathGuard, sha256_hex};

use crate::http_transport::{HttpRequest, HttpTransport};

use super::types::{
    OPENCODE_GO_CACHE_TTL_MS, OPENCODE_GO_ERROR_BACKOFF_MS, OPENCODE_GO_USAGE_URL,
    ProviderCacheKey, ProviderCacheState, QuotaProvider, QuotaWindow, SingleProviderQuotaResponse,
    UsageLimits, parse_finite_f64, parse_timestamp_ms_value, system_now_ms,
};

/// Normalizes an OpenCode Go `/zen/go/v1/usage` JSON payload into a [`QuotaProvider`].
#[must_use]
pub fn normalize_opencode_go_usage_response(
    data: &Value,
    checked_at_ms: u64,
) -> Option<QuotaProvider> {
    let usage = data.get("usage").filter(|v| v.is_object()).unwrap_or(data);
    let specs: [(&str, &str, &str, &str, u64); 3] = [
        ("weekly", "opencode-go-weekly", "weekly", "Weekly", 10080),
        ("rolling", "opencode-go-5h", "5h", "5h", 300),
        (
            "monthly",
            "opencode-go-monthly",
            "monthly",
            "Monthly",
            43200,
        ),
    ];
    let mut windows = Vec::new();
    for (key, id, kind, label, mins) in specs {
        let Some(raw_win) = usage.get(key) else {
            continue;
        };
        let Some(used_percent) = parse_opencode_used_percent(raw_win) else {
            continue;
        };
        let resets_at = raw_win
            .get("resetsAt")
            .or_else(|| raw_win.get("resets_at"))
            .and_then(parse_timestamp_ms_value)
            .map(|ms| crate::format_iso_utc(ms as u64));
        windows.push(QuotaWindow {
            id: id.to_owned(),
            kind: kind.to_owned(),
            label: label.to_owned(),
            window_duration_mins: Some(mins),
            used_percent,
            resets_at,
        });
    }
    if windows.is_empty() {
        return None;
    }
    Some(QuotaProvider {
        instance_id: "opencode-go".to_owned(),
        driver: "opencode".to_owned(),
        display_name: "OpenCode Go".to_owned(),
        plan_name: Some("Go".to_owned()),
        usage_limits: UsageLimits {
            source: Some("opencode-go-api".to_owned()),
            checked_at: Some(crate::format_iso_utc(checked_at_ms)),
            windows,
        },
    })
}

fn parse_opencode_used_percent(win: &Value) -> Option<f64> {
    let obj = win.as_object()?;
    for key in ["percent", "usedPercent", "used_percent"] {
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

/// Configuration for [`OpencodeGoQuotaReader`].
#[derive(Clone)]
pub struct OpencodeGoQuotaConfig {
    /// Home directory root.
    pub home_dir: PathBuf,
    /// Optional explicit XDG data home directory (`<xdg>/opencode/auth.json`).
    pub xdg_data_home: Option<PathBuf>,
    /// Optional explicit T3 userdata directory.
    pub user_data_dir: Option<PathBuf>,
    /// OpenCode Go usage endpoint URL.
    pub endpoint: String,
    /// Cache TTL in milliseconds (default 120s).
    pub cache_ttl_ms: u64,
    /// Error backoff in milliseconds (default 300s).
    pub error_backoff_ms: u64,
    /// Request timeout.
    pub timeout: Duration,
    /// Whether to inspect T3 `settings.json` for OpenCode enablement.
    pub check_t3_enabled: bool,
    /// Injectable clock returning epoch milliseconds.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl OpencodeGoQuotaConfig {
    /// Creates a config rooted under `home_dir`.
    #[must_use]
    pub fn with_home_dir(home_dir: impl AsRef<Path>) -> Self {
        Self {
            home_dir: home_dir.as_ref().to_path_buf(),
            xdg_data_home: None,
            user_data_dir: None,
            endpoint: OPENCODE_GO_USAGE_URL.to_owned(),
            cache_ttl_ms: OPENCODE_GO_CACHE_TTL_MS,
            error_backoff_ms: OPENCODE_GO_ERROR_BACKOFF_MS,
            timeout: Duration::from_secs(4),
            check_t3_enabled: true,
            clock: Arc::new(system_now_ms),
        }
    }
}

/// Read-only OpenCode Go quota reader with 120s TTL cache and 300s backoff.
pub struct OpencodeGoQuotaReader<T: HttpTransport> {
    config: OpencodeGoQuotaConfig,
    transport: T,
    state: Mutex<ProviderCacheState>,
}

impl<T: HttpTransport> OpencodeGoQuotaReader<T> {
    /// Creates a new [`OpencodeGoQuotaReader`].
    #[must_use]
    pub fn new(config: OpencodeGoQuotaConfig, transport: T) -> Self {
        Self {
            config,
            transport,
            state: Mutex::new(ProviderCacheState::default()),
        }
    }

    /// Returns a reference to the HTTP transport.
    #[must_use]
    pub fn transport(&self) -> &T {
        &self.transport
    }

    fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    fn read_api_key(&self) -> Option<String> {
        let data_home = self
            .config
            .xdg_data_home
            .clone()
            .unwrap_or_else(|| self.config.home_dir.join(".local").join("share"));
        let guard = SafePathGuard::new(&data_home).ok()?;
        let bytes = guard
            .read_regular_limited(Path::new("opencode/auth.json"), 256 * 1024)
            .ok()?;
        let parsed: Value = serde_json::from_slice(&bytes).ok()?;
        let key = parsed
            .get("opencode-go")
            .and_then(|v| v.get("key"))
            .and_then(Value::as_str)?
            .trim();
        if key.is_empty() {
            None
        } else {
            Some(key.to_owned())
        }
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
                    .and_then(|m| m.get("opencode"))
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

    /// Reads OpenCode Go quota via [`HttpTransport`] with credential-fingerprinted,
    /// generation-guarded cache and backoff isolation.
    pub fn read_opencode_go_quota(&self, force: bool) -> SingleProviderQuotaResponse {
        self.read_until(force, None)
    }

    pub(super) fn read_until(
        &self,
        force: bool,
        deadline: Option<Instant>,
    ) -> SingleProviderQuotaResponse {
        if self.config.check_t3_enabled && !self.is_enabled_in_t3() {
            if let Ok(mut st) = self.state.lock() {
                st.invalidate_for_key(Some(ProviderCacheKey {
                    credential_fingerprint: String::new(),
                    api_server_url: self.config.endpoint.clone(),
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

        let Some(api_key) = self.read_api_key() else {
            if let Ok(mut st) = self.state.lock() {
                st.invalidate_for_key(None);
            }
            return SingleProviderQuotaResponse {
                ok: true,
                available: false,
                cached: false,
                stale: false,
                reason: Some("no_credentials".to_owned()),
                provider: None,
            };
        };

        let current_key = ProviderCacheKey {
            credential_fingerprint: sha256_hex(api_key.as_bytes()),
            api_server_url: self.config.endpoint.clone(),
            enabled: true,
        };
        let ts = self.now_ms();
        let req_gen = match self.state.lock() {
            Ok(mut st) => {
                st.ensure_key(&current_key);
                if !force && ts < st.error_backoff_until {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: false,
                        cached: true,
                        stale: false,
                        reason: None,
                        provider: None,
                    };
                }
                if !force && ts < st.cache_expires_at {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: st.cached_provider.is_some(),
                        cached: true,
                        stale: false,
                        reason: None,
                        provider: st.cached_provider.clone(),
                    };
                }
                st.generation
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
        let req = HttpRequest::get(&self.config.endpoint, timeout, 512 * 1024)
            .with_header("Authorization", format!("Bearer {api_key}"))
            .with_header("Accept", "application/json");

        match self.transport.request(&req) {
            Ok(resp) if resp.is_success() => {
                if let Ok(val) = resp.json::<Value>() {
                    let normalized = normalize_opencode_go_usage_response(&val, self.now_ms());
                    if let Ok(mut st) = self.state.lock() {
                        if st.generation != req_gen || st.key.as_ref() != Some(&current_key) {
                            return SingleProviderQuotaResponse {
                                ok: true,
                                available: false,
                                cached: false,
                                stale: false,
                                reason: Some("credentials_changed".to_owned()),
                                provider: None,
                            };
                        }
                        st.cached_provider = normalized.clone();
                        st.cache_expires_at =
                            self.now_ms().saturating_add(self.config.cache_ttl_ms);
                        st.error_backoff_until = 0;
                    }
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: normalized.is_some(),
                        cached: false,
                        stale: false,
                        reason: None,
                        provider: normalized,
                    };
                }
            }
            // A caller's shortened deadline must not evict a good cache or
            // impose provider-wide error backoff on later requests.
            Err(_)
                if timeout < self.config.timeout
                    && super::remaining(deadline, self.config.timeout)
                        < Duration::from_millis(1) =>
            {
                return SingleProviderQuotaResponse::expired();
            }
            _ => {}
        }

        if let Ok(mut st) = self.state.lock() {
            if st.generation != req_gen || st.key.as_ref() != Some(&current_key) {
                return SingleProviderQuotaResponse {
                    ok: true,
                    available: false,
                    cached: false,
                    stale: false,
                    reason: Some("credentials_changed".to_owned()),
                    provider: None,
                };
            }
            st.cached_provider = None;
            st.cache_expires_at = 0;
            st.error_backoff_until = self.now_ms().saturating_add(self.config.error_backoff_ms);
        }
        SingleProviderQuotaResponse {
            ok: true,
            available: false,
            cached: false,
            stale: false,
            reason: None,
            provider: None,
        }
    }
}
