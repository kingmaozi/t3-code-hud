use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use t3_core::T3Result;

/// Signals that this reader strictly enforces the manual-only AGY probe gate.
pub const SUPPORTS_MANUAL_PROBE_GATE: bool = true;
/// Minimum official AGY CLI version required for `/usage`.
pub const MIN_USAGE_CLI_VERSION: &str = "1.1.11";
/// Success cooldown / TTL for AGY manual probes (600s).
pub const AGY_CACHE_TTL_MS: u64 = 600_000;
/// Error backoff for AGY probes (300s).
pub const AGY_ERROR_BACKOFF_MS: u64 = 300_000;
/// Signed-out backoff for AGY probes (600s).
pub const AGY_SIGNED_OUT_BACKOFF_MS: u64 = 600_000;
/// Persisted AGY quota state filename under `<plugin_dir>/run/`.
pub const AGY_STATE_FILE: &str = "agy-quota-state.json";
/// Persisted AGY model-turn latch filename under `<plugin_dir>/run/`.
pub const AGY_LATCH_FILE: &str = "agy-quota-latch.json";
/// Cross-process directory lock aligned with `src/hub-agy-quota.cjs:1001` (`run/agy-quota.lock`).
pub const AGY_LOCK_FILE: &str = "agy-quota.lock";

/// Default Devin API server URL when omitted from `credentials.toml`.
pub const DEVIN_DEFAULT_SERVER_URL: &str = "https://server.codeium.com";
/// Default Devin cache TTL (120s).
pub const DEVIN_CACHE_TTL_MS: u64 = 120_000;
/// Default Devin error backoff (300s).
pub const DEVIN_ERROR_BACKOFF_MS: u64 = 300_000;

/// Default OpenCode Go usage endpoint.
pub const OPENCODE_GO_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
/// Default OpenCode Go cache TTL (120s).
pub const OPENCODE_GO_CACHE_TTL_MS: u64 = 120_000;
/// Default OpenCode Go error backoff (300s).
pub const OPENCODE_GO_ERROR_BACKOFF_MS: u64 = 300_000;

/// Default Muse (`muse usage --json`) cache TTL (90s).
pub const MUSE_CACHE_TTL_MS: u64 = 90_000;
/// Default Muse error backoff (300s).
pub const MUSE_ERROR_BACKOFF_MS: u64 = 300_000;
pub(super) const MUSE_MAX_OUTPUT_BYTES: usize = 64 * 1024;

pub(super) const MAX_OUTPUT_BYTES: usize = 512 * 1024;
pub(super) const AGY_STREAM_MAX_BYTES: usize = 256 * 1024;
pub(super) const MAX_VERSION_OUTPUT_BYTES: usize = 64 * 1024;
pub(super) const MIN_VALID_RESET_MS: i64 = 946_684_800_000; // 2000-01-01T00:00:00Z
pub(super) const MAX_VALID_RESET_MS: i64 = 8_640_000_000_000_000;

pub(super) const POSIX_ENV_ALLOWLIST: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "TERM",
];

// ---------------------------------------------------------------------------
// Shared quota wire types
// ---------------------------------------------------------------------------

/// Single quota window (5-hour, daily, weekly, monthly, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// Stable window identifier (e.g. `devin-weekly`, `opencode-go-5h`).
    pub id: String,
    /// Kind (`session`, `weekly`, `daily`, `monthly`, `5h`, `other`).
    pub kind: String,
    /// Display label.
    pub label: String,
    /// Used quota percentage (`0.0..=100.0`, rounded to 0.1).
    pub used_percent: f64,
    /// Window duration in minutes when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u64>,
    /// ISO-8601 UTC reset timestamp when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// Usage limits payload attached to a [`QuotaProvider`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimits {
    /// Optional source tag (e.g. `opencode-go-api`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Optional ISO-8601 UTC check timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    /// Ordered quota windows.
    pub windows: Vec<QuotaWindow>,
}

/// Normalized external quota provider entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaProvider {
    /// Provider instance ID (e.g. `antigravity`, `acpRegistry_devin`, `opencode-go`).
    pub instance_id: String,
    /// Driver identifier (`antigravity`, `devin`, `opencode`).
    pub driver: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Optional subscription plan name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
    /// Parsed usage limits and windows.
    pub usage_limits: UsageLimits,
}

// ---------------------------------------------------------------------------
// AGY manual-only 4-layer guardrail reader
// ---------------------------------------------------------------------------

/// Command invocation specification passed to [`AgyCommandRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCliInvocation {
    /// Verified T3-managed AGY executable path.
    pub bin_path: PathBuf,
    /// Exact CLI arguments (`["--version"]` or `["-p", "/usage", ...]`).
    pub args: Vec<String>,
    /// Minimal allowlist non-interactive environment (L4).
    pub env: BTreeMap<String, String>,
    /// Execution timeout.
    pub timeout: Duration,
    /// Maximum combined output bytes.
    pub max_bytes: usize,
    /// Must always be `true` (L4 closed stdin).
    pub stdin_closed: bool,
}

/// Captured result of running an AGY CLI command.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgyCliOutput {
    /// Process exit code if terminated normally.
    pub exit_code: Option<i32>,
    /// Captured stdout text.
    pub stdout: String,
    /// Captured stderr text.
    pub stderr: String,
    /// Whether the process timed out and was killed.
    pub timed_out: bool,
    /// Whether output exceeded `max_bytes`.
    pub overflowed: bool,
    /// Whether L2 model-turn signal triggered an immediate kill.
    pub model_turn_detected: bool,
    /// Whether L3 signed-out signal triggered an immediate kill.
    pub signed_out_detected: bool,
}

/// Injectable command runner trait for AGY CLI probes.
///
/// Unit tests inject [`MockAgyCommandRunner`] and NEVER spawn a real AGY CLI binary.
pub trait AgyCommandRunner: Send + Sync {
    /// Runs a single bounded AGY CLI invocation under L4 environment isolation.
    fn run(&self, invocation: &AgyCliInvocation) -> T3Result<AgyCliOutput>;
}

/// Options for [`AgyQuotaReader::read_agy_quotas`].
///
/// Defaults strictly to `allow_probe = false` (fail-closed cache-only read).
#[derive(Debug, Clone, Copy, Default)]
pub struct AgyProbeOptions {
    /// Must be explicitly `true` (manual user action) to permit spawning AGY CLI.
    pub allow_probe: bool,
}

/// Response returned by [`AgyQuotaReader::read_agy_quotas`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyQuotaResponse {
    /// A manual probe is still refreshing the persisted cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
    /// False when the AGY reader fails closed, independent of the aggregate quota status.
    pub ok: bool,
    /// Whether at least one AGY provider has cached/probed usage limits.
    pub available: bool,
    /// Whether the result came from cache without spawning a probe.
    pub cached: bool,
    /// Always `true`: AGY probes are manual-only.
    pub manual_only: bool,
    /// Whether at least one unlatched AGY candidate exists.
    pub can_probe: bool,
    /// Whether all configured AGY binaries are latched off due to L2 model-turn detection.
    pub latched: bool,
    /// Earliest persisted cooldown deadline (epoch ms) when all candidates are cooling down.
    pub cooldown_until: Option<u64>,
    /// Optional reason when disabled (`disabled_by_config`, `config_unsafe`, `config_invalid`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Normalized AGY quota providers.
    pub providers: Vec<QuotaProvider>,
}

/// Response returned by single-provider quota readers (Devin / OpenCode Go).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SingleProviderQuotaResponse {
    /// Always `true`.
    pub ok: bool,
    /// Whether provider quota data is available.
    pub available: bool,
    /// Whether served from cache.
    pub cached: bool,
    /// Whether returning stale cached data after an upstream failure.
    pub stale: bool,
    /// Optional unavailable reason (`disabled`, `no_credentials`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Normalized provider entry when available.
    pub provider: Option<QuotaProvider>,
}

impl SingleProviderQuotaResponse {
    pub(super) fn expired() -> Self {
        Self {
            ok: false,
            available: false,
            cached: false,
            stale: false,
            reason: Some("deadline_exceeded".into()),
            provider: None,
        }
    }
}

/// Command invocation specification passed to [`MuseCommandRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuseCliInvocation {
    /// Verified Muse executable path.
    pub bin_path: PathBuf,
    /// Exact CLI arguments (`["usage", "--json"]`, no model turn).
    pub args: Vec<String>,
    /// Minimal allowlist non-interactive environment.
    pub env: BTreeMap<String, String>,
    /// Execution timeout.
    pub timeout: Duration,
    /// Maximum combined output bytes.
    pub max_bytes: usize,
    /// Must always be `true` (closed stdin).
    pub stdin_closed: bool,
}

/// Captured result of running a Muse CLI command.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MuseCliOutput {
    /// Process exit code if terminated normally.
    pub exit_code: Option<i32>,
    /// Captured stdout text.
    pub stdout: String,
    /// Captured stderr text.
    pub stderr: String,
    /// Whether the process timed out and was killed.
    pub timed_out: bool,
    /// Whether output exceeded `max_bytes`.
    pub overflowed: bool,
}

/// Injectable command runner trait for Muse CLI probes.
///
/// Unit tests inject [`MockMuseCommandRunner`](super::MockMuseCommandRunner)
/// and NEVER spawn a real `muse` binary.
pub trait MuseCommandRunner: Send + Sync {
    /// Runs a single bounded Muse CLI invocation (`usage --json`, no model turn).
    fn run(&self, invocation: &MuseCliInvocation) -> T3Result<MuseCliOutput>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProviderCacheKey {
    pub(super) credential_fingerprint: String,
    pub(super) api_server_url: String,
    pub(super) enabled: bool,
}

#[derive(Debug, Default)]
pub(super) struct ProviderCacheState {
    pub(super) key: Option<ProviderCacheKey>,
    pub(super) generation: u64,
    pub(super) cached_provider: Option<QuotaProvider>,
    pub(super) cache_expires_at: u64,
    pub(super) error_backoff_until: u64,
}

impl ProviderCacheState {
    pub(super) fn invalidate_for_key(&mut self, next_key: Option<ProviderCacheKey>) {
        if self.key != next_key
            || self.cached_provider.is_some()
            || self.cache_expires_at != 0
            || self.error_backoff_until != 0
        {
            self.generation = self.generation.saturating_add(1);
            self.key = next_key;
            self.cached_provider = None;
            self.cache_expires_at = 0;
            self.error_backoff_until = 0;
        }
    }

    pub(super) fn ensure_key(&mut self, key: &ProviderCacheKey) {
        if self.key.as_ref() != Some(key) {
            self.generation = self.generation.saturating_add(1);
            self.key = Some(key.clone());
            self.cached_provider = None;
            self.cache_expires_at = 0;
            self.error_backoff_until = 0;
        }
    }
}

// ---------------------------------------------------------------------------
// Internal numeric & timestamp helpers
// ---------------------------------------------------------------------------

pub(super) fn parse_finite_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.parse::<f64>().ok().filter(|f| f.is_finite())
            }
        }
        _ => None,
    }
}

pub(super) fn parse_remaining_percent_to_used(val: Option<&Value>) -> Option<f64> {
    let rem = parse_finite_f64(val?)?;
    if !(0.0..=100.0).contains(&rem) {
        return None;
    }
    Some((((100.0 - rem) * 10.0).round() / 10.0).clamp(0.0, 100.0))
}

pub(super) fn parse_timestamp_ms_value(val: &Value) -> Option<i64> {
    match val {
        Value::Number(n) => {
            let f = n.as_f64()?;
            if !f.is_finite() || f <= 0.0 {
                return None;
            }
            let ms = if f > 1e12 { f } else { f * 1000.0 };
            Some(ms.round() as i64)
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if trimmed.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                let f = trimmed.parse::<f64>().ok()?;
                if !f.is_finite() || f <= 0.0 {
                    return None;
                }
                let ms = if f > 1e12 { f } else { f * 1000.0 };
                return Some(ms.round() as i64);
            }
            crate::parse_iso_utc_ms(trimmed)
        }
        _ => None,
    }
}

pub(super) fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
