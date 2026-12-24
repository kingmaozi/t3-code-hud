//! Read-only external quota readers:
//! - Antigravity (AGY) manual-only CLI reader with 4-layer safety guardrails
//! - Devin quota reader (`toml_edit` lossless `credentials.toml` + [`HttpTransport`])
//! - OpenCode Go quota reader (`auth.json` + [`HttpTransport`])
//! - Unified `read_external_quotas` aggregator aligned with `quota:external`

mod aggregator;
mod agy;
mod agy_parse;
mod agy_runner;
mod agy_state;
mod devin;
mod muse;
mod muse_runner;
mod opencode;
mod types;

#[cfg(test)]
mod tests_agy;
#[cfg(test)]
mod tests_providers;

pub use aggregator::{
    ExternalQuotaAggregator, ExternalQuotaRequest, ExternalQuotaResponse, read_t3_environment_id,
};
pub use agy::AgyQuotaReader;
pub use agy_parse::{
    Semver, build_usage_cli_env, compare_semver, output_looks_signed_out, output_shows_model_turn,
    parse_agy_cli_usage_windows, parse_semver, parse_strict_cli_version_output,
};
pub use agy_runner::{MockAgyCommandRunner, SystemAgyCommandRunner};
pub use agy_state::AgyQuotaConfig;
pub use devin::{
    DevinCredentials, DevinQuotaConfig, DevinQuotaReader, normalize_devin_status_response,
    parse_devin_credentials_toml,
};
pub use muse::parse_muse_usage_json;
pub use muse::{MuseQuotaConfig, MuseQuotaReader, normalize_muse_usage_response};
pub use muse_runner::{MockMuseCommandRunner, SystemMuseCommandRunner};
pub use opencode::{
    OpencodeGoQuotaConfig, OpencodeGoQuotaReader, normalize_opencode_go_usage_response,
};
pub use types::{
    AGY_CACHE_TTL_MS, AGY_ERROR_BACKOFF_MS, AGY_LATCH_FILE, AGY_LOCK_FILE,
    AGY_SIGNED_OUT_BACKOFF_MS, AGY_STATE_FILE, AgyCliInvocation, AgyCliOutput, AgyCommandRunner,
    AgyProbeOptions, AgyQuotaResponse, DEVIN_CACHE_TTL_MS, DEVIN_DEFAULT_SERVER_URL,
    DEVIN_ERROR_BACKOFF_MS, MIN_USAGE_CLI_VERSION, MUSE_CACHE_TTL_MS, MUSE_ERROR_BACKOFF_MS,
    MuseCliInvocation, MuseCliOutput, MuseCommandRunner, OPENCODE_GO_CACHE_TTL_MS,
    OPENCODE_GO_ERROR_BACKOFF_MS, OPENCODE_GO_USAGE_URL, QuotaProvider, QuotaWindow,
    SUPPORTS_MANUAL_PROBE_GATE, SingleProviderQuotaResponse, UsageLimits,
};

fn remaining(
    deadline: Option<std::time::Instant>,
    limit: std::time::Duration,
) -> std::time::Duration {
    deadline.map_or(limit, |end| {
        end.saturating_duration_since(std::time::Instant::now())
            .min(limit)
    })
}
