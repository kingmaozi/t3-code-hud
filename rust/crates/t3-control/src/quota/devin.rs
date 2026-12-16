use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use t3_core::{SafePathGuard, sha256_hex};
use toml_edit::DocumentMut;

use crate::http_transport::{HttpRequest, HttpTransport, ParsedUrl};

use super::types::{
    DEVIN_CACHE_TTL_MS, DEVIN_DEFAULT_SERVER_URL, DEVIN_ERROR_BACKOFF_MS, ProviderCacheKey,
    ProviderCacheState, QuotaProvider, QuotaWindow, SingleProviderQuotaResponse, UsageLimits,
    parse_finite_f64, parse_remaining_percent_to_used, parse_timestamp_ms_value, system_now_ms,
};

/// Parsed Devin credentials from `credentials.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevinCredentials {
    /// Windsurf/Devin API key (never logged or returned to renderer).
    pub api_key: String,
    /// Validated HTTPS server origin (defaults to `https://server.codeium.com`).
    pub server_url: String,
}

/// Parses Devin `credentials.toml` losslessly via `toml_edit`.
///
/// Rejects non-HTTPS `api_server_url` or URLs containing embedded credentials.
#[must_use]
pub fn parse_devin_credentials_toml(text: &str) -> Option<DevinCredentials> {
    if text.trim().is_empty() {
        return None;
    }
    let doc = text.parse::<DocumentMut>().ok()?;
    let api_key = doc.get("windsurf_api_key")?.as_str()?.trim().to_owned();
    if api_key.is_empty() {
        return None;
    }
    let server_url = match doc.get("api_server_url") {
        None => DEVIN_DEFAULT_SERVER_URL.to_owned(),
        Some(item) => {
            let raw = item.as_str()?.trim();
            if raw.is_empty() {
                return None;
            }
            let parsed = ParsedUrl::parse(raw).ok()?;
            if parsed.scheme != "https" || parsed.has_userinfo {
                return None;
            }
            parsed.origin()
        }
    };
    Some(DevinCredentials {
        api_key,
        server_url,
    })
}

/// Normalizes a Devin `GetUserStatus` JSON response into a [`QuotaProvider`].
#[must_use]
pub fn normalize_devin_status_response(data: &Value) -> Option<QuotaProvider> {
    let user_status = data
        .get("userStatus")
        .or_else(|| data.get("user_status"))
        .unwrap_or(data);
    let plan_status = user_status
        .get("planStatus")
        .or_else(|| user_status.get("plan_status"))
        .and_then(Value::as_object)?;
    let plan_info = plan_status
        .get("planInfo")
        .or_else(|| plan_status.get("plan_info"))
        .and_then(Value::as_object);

    let plan_name = plan_info
        .and_then(|pi| pi.get("planName").or_else(|| pi.get("plan_name")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(40).collect::<String>());

    let mut windows = Vec::new();

    if let Some(used) = parse_remaining_percent_to_used(
        plan_status
            .get("weeklyQuotaRemainingPercent")
            .or_else(|| plan_status.get("weekly_quota_remaining_percent")),
    ) {
        let resets_at = plan_status
            .get("weeklyQuotaResetAtUnix")
            .or_else(|| plan_status.get("weekly_quota_reset_at_unix"))
            .and_then(parse_timestamp_ms_value)
            .map(|ms| crate::format_iso_utc(ms as u64));
        windows.push(QuotaWindow {
            id: "devin-weekly".to_owned(),
            kind: "weekly".to_owned(),
            label: "Weekly".to_owned(),
            window_duration_mins: Some(10080),
            used_percent: used,
            resets_at,
        });
    }

    let hide_daily = plan_status
        .get("hideDailyQuota")
        .or_else(|| plan_status.get("hide_daily_quota"))
        .and_then(Value::as_bool)
        == Some(true);
    if !hide_daily
        && let Some(used) = parse_remaining_percent_to_used(
            plan_status
                .get("dailyQuotaRemainingPercent")
                .or_else(|| plan_status.get("daily_quota_remaining_percent")),
        )
    {
        let resets_at = plan_status
            .get("dailyQuotaResetAtUnix")
            .or_else(|| plan_status.get("daily_quota_reset_at_unix"))
            .and_then(parse_timestamp_ms_value)
            .map(|ms| crate::format_iso_utc(ms as u64));
        windows.push(QuotaWindow {
            id: "devin-daily".to_owned(),
            kind: "daily".to_owned(),
            label: "Daily".to_owned(),
            window_duration_mins: Some(1440),
            used_percent: used,
            resets_at,
        });
    }

    if windows.is_empty()
        && let Some(monthly) = plan_info
            .and_then(|pi| {
                pi.get("monthlyPromptCredits")
                    .or_else(|| pi.get("monthly_prompt_credits"))
            })
            .and_then(parse_finite_f64)
        && monthly > 0.0
        && let Some(available) = plan_status
            .get("availablePromptCredits")
            .or_else(|| plan_status.get("available_prompt_credits"))
            .and_then(parse_finite_f64)
        && available >= 0.0
    {
        let used_pct = (((monthly - available) / monthly) * 1000.0)
            .round()
            .clamp(0.0, 1000.0)
            / 10.0;
        let resets_at = plan_status
            .get("planEnd")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        windows.push(QuotaWindow {
            id: "devin-monthly".to_owned(),
            kind: "monthly".to_owned(),
            label: "Monthly Credits".to_owned(),
            window_duration_mins: Some(43200),
            used_percent: used_pct,
            resets_at,
        });
    }

    if windows.is_empty() {
        return None;
    }

    let display_name = match &plan_name {
        Some(name) => format!("Devin · {name}"),
        None => "Devin".to_owned(),
    };
    Some(QuotaProvider {
        instance_id: "acpRegistry_devin".to_owned(),
        driver: "devin".to_owned(),
        display_name,
        plan_name,
        usage_limits: UsageLimits {
            source: None,
            checked_at: None,
            windows,
        },
    })
}

/// Configuration for [`DevinQuotaReader`].
#[derive(Clone)]
pub struct DevinQuotaConfig {
    /// Home directory root.
    pub home_dir: PathBuf,
    /// Optional explicit XDG data home directory (`<xdg>/devin/credentials.toml`).
    pub xdg_data_home: Option<PathBuf>,
    /// Cache TTL in milliseconds (default 120s).
    pub cache_ttl_ms: u64,
    /// Error backoff in milliseconds (default 300s).
    pub error_backoff_ms: u64,
    /// Request timeout.
    pub timeout: Duration,
    /// Whether to inspect `<home>/.t3/userdata/settings.json` for Devin enablement.
    pub check_t3_enabled: bool,
    /// Injectable clock returning epoch milliseconds.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl DevinQuotaConfig {
    /// Creates a config rooted under `home_dir`.
    #[must_use]
    pub fn with_home_dir(home_dir: impl AsRef<Path>) -> Self {
        Self {
            home_dir: home_dir.as_ref().to_path_buf(),
            xdg_data_home: None,
            cache_ttl_ms: DEVIN_CACHE_TTL_MS,
            error_backoff_ms: DEVIN_ERROR_BACKOFF_MS,
            timeout: Duration::from_secs(4),
            check_t3_enabled: true,
            clock: Arc::new(system_now_ms),
        }
    }
}

/// Read-only Devin quota reader with 120s TTL cache and 300s error backoff.
pub struct DevinQuotaReader<T: HttpTransport> {
    config: DevinQuotaConfig,
    transport: T,
    state: Mutex<ProviderCacheState>,
}

impl<T: HttpTransport> DevinQuotaReader<T> {
    /// Creates a new [`DevinQuotaReader`].
    #[must_use]
    pub fn new(config: DevinQuotaConfig, transport: T) -> Self {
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

    fn credentials_anchor_and_rel(&self) -> (PathBuf, PathBuf) {
        let data_home = self
            .config
            .xdg_data_home
            .clone()
            .unwrap_or_else(|| self.config.home_dir.join(".local").join("share"));
        (data_home, PathBuf::from("devin").join("credentials.toml"))
    }

    fn is_enabled_in_t3(&self) -> bool {
        let ud = self.config.home_dir.join(".t3").join("userdata");
        let Ok(guard) = SafePathGuard::new(&ud) else {
            return true;
        };
        let Ok(bytes) = guard.read_regular_limited(Path::new("settings.json"), 2 * 1024 * 1024)
        else {
            return true;
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
            return true;
        };
        let providers = parsed
            .get("providers")
            .and_then(Value::as_object)
            .or_else(|| parsed.get("providerInstances").and_then(Value::as_object));
        let Some(map) = providers else {
            return true;
        };
        let entry = map
            .get("acpRegistry_devin")
            .or_else(|| map.get("devin"))
            .and_then(Value::as_object);
        match entry {
            None => false,
            Some(obj) => obj.get("enabled").and_then(Value::as_bool) != Some(false),
        }
    }

    /// Reads Devin quota using credential-fingerprinted, generation-guarded
    /// cache/backoff rules and [`HttpTransport`].
    pub fn read_devin_quota(&self, force: bool) -> SingleProviderQuotaResponse {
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

        let (anchor, rel) = self.credentials_anchor_and_rel();
        let creds = SafePathGuard::new(&anchor)
            .ok()
            .and_then(|g| g.read_regular_limited(&rel, 64 * 1024).ok())
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| parse_devin_credentials_toml(&s));

        let Some(creds) = creds else {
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
            credential_fingerprint: sha256_hex(creds.api_key.as_bytes()),
            api_server_url: creds.server_url.clone(),
            enabled: true,
        };
        let ts = self.now_ms();
        let req_gen = match self.state.lock() {
            Ok(mut st) => {
                st.ensure_key(&current_key);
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
                if !force && ts < st.error_backoff_until {
                    let stale_provider = st.cached_provider.clone();
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: stale_provider.is_some(),
                        cached: true,
                        stale: stale_provider.is_some(),
                        reason: None,
                        provider: stale_provider,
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

        let endpoint = format!(
            "{}/exa.seat_management_pb.SeatManagementService/GetUserStatus",
            creds.server_url
        );
        let payload = serde_json::json!({
            "metadata": {
                "api_key": creds.api_key,
                "ide_name": "devin",
                "ide_version": "1.0.0",
                "extension_name": "devin-cli",
                "extension_version": "1.0.0"
            }
        });
        let body = serde_json::to_vec(&payload).unwrap_or_default();
        let timeout = super::remaining(deadline, self.config.timeout);
        if timeout < Duration::from_millis(1) {
            return SingleProviderQuotaResponse::expired();
        }
        let req = HttpRequest::post_json(endpoint, body, timeout, 512 * 1024);

        match self.transport.request(&req) {
            Ok(resp) if resp.is_success() => {
                if let Ok(val) = resp.json::<Value>() {
                    let normalized = normalize_devin_status_response(&val);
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

        let stale_provider = match self.state.lock() {
            Ok(mut st) => {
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
                st.cache_expires_at = 0;
                st.error_backoff_until = self.now_ms().saturating_add(self.config.error_backoff_ms);
                st.cached_provider.clone()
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

// ---------------------------------------------------------------------------
// OpenCode Go quota reader (`auth.json` + HttpTransport)
// ---------------------------------------------------------------------------
