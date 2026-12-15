use std::path::Path;
use std::sync::{Arc, OnceLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use t3_core::SafePathGuard;

use crate::http_transport::HttpTransport;

use super::agy::AgyQuotaReader;
use super::devin::DevinQuotaReader;
use super::opencode::OpencodeGoQuotaReader;
use super::types::{AgyCommandRunner, QuotaProvider};

/// Request payload aligned with `quota:external` in `src/backend.cjs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalQuotaRequest {
    /// Force-refresh Devin and OpenCode Go caches (NEVER bypasses AGY cooldown or manual gate).
    #[serde(default)]
    pub force: bool,
    /// Must be `true` to permit manual AGY CLI probing.
    #[serde(default)]
    pub manual_agy_probe: bool,
    /// Target Connect environment ID.
    pub environment_id: Option<String>,
    /// Observed Connect environment ID.
    pub observed_env_id: Option<String>,
    /// Explicit caller override to skip local AGY.
    #[serde(default)]
    pub skip_local_agy: bool,
    /// Whether native T3 already reported AGY quota for the observed environment.
    #[serde(default)]
    pub has_native_agy_quota: bool,
}

/// Aggregated response aligned with `quota:external`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalQuotaResponse {
    /// A manual AGY probe is still in flight. Cache-only polls retain this flag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
    /// Always `true`.
    pub ok: bool,
    /// Combined quota providers (Devin + AGY + OpenCode Go).
    pub providers: Vec<QuotaProvider>,
    /// Local T3 environment UUID if present.
    pub t3_environment_id: String,
    /// Always `true`.
    pub agy_manual_only: bool,
    /// `true` when local AGY was skipped because the request targets a remote environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_skipped_remote: Option<bool>,
    /// `true` when AGY was skipped because native T3 already provides AGY quota locally.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_skipped_native: Option<bool>,
    /// `true` when an unlatched AGY binary can be manually probed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_can_probe: Option<bool>,
    /// Earliest AGY cooldown deadline in epoch ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_cooldown_until: Option<u64>,
    /// `true` when AGY is latched off due to L2 model-turn detection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_latched: Option<bool>,
}

/// Unified external quota aggregator coordinating Devin, AGY, and OpenCode Go.
pub struct ExternalQuotaAggregator<R: AgyCommandRunner, TD: HttpTransport, TO: HttpTransport> {
    local_env_id: String,
    agy: Arc<AgyQuotaReader<R>>,
    devin: DevinQuotaReader<TD>,
    opencode_go: OpencodeGoQuotaReader<TO>,
}

impl<R: AgyCommandRunner + 'static, TD: HttpTransport, TO: HttpTransport>
    ExternalQuotaAggregator<R, TD, TO>
{
    /// Creates an aggregator with explicit local environment ID and sub-readers.
    #[must_use]
    pub fn new(
        local_env_id: impl Into<String>,
        agy: AgyQuotaReader<R>,
        devin: DevinQuotaReader<TD>,
        opencode_go: OpencodeGoQuotaReader<TO>,
    ) -> Self {
        Self {
            local_env_id: local_env_id.into(),
            agy: Arc::new(agy),
            devin,
            opencode_go,
        }
    }

    /// Reads and aggregates external quotas aligned with `quota:external`.
    pub fn read_external_quotas(&self, req: &ExternalQuotaRequest) -> ExternalQuotaResponse {
        let local_env = self.local_env_id.trim();
        let target_env = req.environment_id.as_deref().unwrap_or("").trim();
        let observed = req
            .observed_env_id
            .as_deref()
            .or(req.environment_id.as_deref())
            .unwrap_or("")
            .trim();

        let is_remote_observed = !target_env.is_empty()
            && (local_env.is_empty() || !target_env.eq_ignore_ascii_case(local_env));
        let skip_local_agy = req.skip_local_agy || is_remote_observed;
        let skip_agy_for_native = !skip_local_agy
            && req.has_native_agy_quota
            && !local_env.is_empty()
            && !observed.is_empty()
            && observed.eq_ignore_ascii_case(local_env);
        let skip_agy = skip_local_agy || skip_agy_for_native;

        let opencode_env = if !target_env.is_empty() {
            target_env
        } else {
            observed
        };
        let is_opencode_remote = !opencode_env.is_empty()
            && (local_env.is_empty() || !opencode_env.eq_ignore_ascii_case(local_env));
        let skip_opencode_go = is_remote_observed || is_opencode_remote;

        // The two HTTP readers each have a four-second timeout. Do not add
        // either timeout to the manual AGY wait (the renderer allows 8 s total).
        let read_devin = || self.devin.read_devin_quota(req.force);
        let read_opencode =
            || (!skip_opencode_go).then(|| self.opencode_go.read_opencode_go_quota(req.force));
        let read_agy = || (!skip_agy).then(|| self.agy.read_for_rpc(req.manual_agy_probe));
        let (devin_res, agy_res, opencode_res) = if req.manual_agy_probe && !skip_agy {
            std::thread::scope(|scope| {
                let devin = scope.spawn(read_devin);
                let opencode = scope.spawn(read_opencode);
                let agy = read_agy();
                (devin.join().ok(), agy, opencode.join().ok().flatten())
            })
        } else {
            (Some(read_devin()), read_agy(), read_opencode())
        };

        let mut providers = Vec::new();
        if let Some(devin) = devin_res
            && devin.available
            && let Some(p) = devin.provider
        {
            providers.push(p);
        }
        if let Some(agy) = &agy_res
            && agy.available
        {
            providers.extend(agy.providers.clone());
        }
        if let Some(oc) = opencode_res
            && oc.available
            && let Some(p) = oc.provider
        {
            providers.push(p);
        }

        ExternalQuotaResponse {
            pending: agy_res.as_ref().and_then(|a| a.pending),
            ok: true,
            providers,
            t3_environment_id: local_env.to_owned(),
            agy_manual_only: true,
            agy_skipped_remote: is_remote_observed.then_some(true),
            agy_skipped_native: skip_agy_for_native.then_some(true),
            agy_can_probe: agy_res.as_ref().and_then(|a| a.can_probe.then_some(true)),
            agy_cooldown_until: agy_res.as_ref().and_then(|a| a.cooldown_until),
            agy_latched: agy_res.as_ref().and_then(|a| a.latched.then_some(true)),
        }
    }
}

/// Reads the local T3 `environment-id` UUID file safely under `user_data_dir`.
#[must_use]
pub fn read_t3_environment_id(user_data_dir: &Path) -> String {
    static UUID_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Ok(guard) = SafePathGuard::new(user_data_dir) else {
        return String::new();
    };
    let Ok(bytes) = guard.read_regular_limited(Path::new("environment-id"), 128) else {
        return String::new();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return String::new();
    };
    let trimmed = text.trim();
    let is_uuid = UUID_RE
        .get_or_init(|| Regex::new(r"(?i)^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(trimmed));
    if is_uuid {
        trimmed.to_owned()
    } else {
        String::new()
    }
}
