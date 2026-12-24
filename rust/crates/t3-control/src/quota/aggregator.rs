use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use t3_core::SafePathGuard;

use crate::http_transport::HttpTransport;

use super::agy::AgyQuotaReader;
use super::devin::DevinQuotaReader;
use super::muse::MuseQuotaReader;
use super::opencode::OpencodeGoQuotaReader;
use super::types::{AgyCommandRunner, MuseCommandRunner, QuotaProvider};

/// Request payload aligned with `quota:external` in `src/backend.cjs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalQuotaRequest {
    /// Caller wait budget, shared across all providers.
    #[serde(default, rename = "timeoutMs", skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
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
    /// False if the caller ran out of time or the worker failed.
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

// Never coalesce peers whose local provider gates or skip flags differ.
// Only normalized booleans enter the key, so arbitrary environment IDs cannot
// create unbounded concurrent workers.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FlightKey {
    force: bool,
    manual: bool,
    skip_agy: bool,
    skip_opencode: bool,
    skip_muse: bool,
    remote: bool,
    native: bool,
}

type Flights = Arc<Mutex<HashMap<FlightKey, Arc<InFlightQuota>>>>;

#[derive(Default)]
struct InFlightQuota {
    result: Mutex<Option<ExternalQuotaResponse>>,
    ready: Condvar,
}

// Ownership moves into the worker closure. Drop also runs on spawn failure
// or unwinding, so no abandoned entry can strand followers.
struct Leader {
    flights: Flights,
    key: FlightKey,
    flight: Arc<InFlightQuota>,
    response: ExternalQuotaResponse,
}

impl Drop for Leader {
    fn drop(&mut self) {
        let mut flights = self.flights.lock().unwrap_or_else(|e| e.into_inner());
        flights.remove(&self.key);
        *self.flight.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.response.clone());
        drop(flights);
        self.flight.ready.notify_all();
    }
}

/// Unified external quota aggregator coordinating Devin, AGY, OpenCode Go, and Muse.
pub struct ExternalQuotaAggregator<
    R: AgyCommandRunner,
    TD: HttpTransport,
    TO: HttpTransport,
    TM: MuseCommandRunner,
> {
    local_env_id: String,
    agy: Arc<AgyQuotaReader<R>>,
    devin: Arc<DevinQuotaReader<TD>>,
    opencode_go: Arc<OpencodeGoQuotaReader<TO>>,
    muse: Arc<MuseQuotaReader<TM>>,
    flights: Flights,
}

impl<
    R: AgyCommandRunner + 'static,
    TD: HttpTransport + 'static,
    TO: HttpTransport + 'static,
    TM: MuseCommandRunner + 'static,
> ExternalQuotaAggregator<R, TD, TO, TM>
{
    /// Creates an aggregator with explicit local environment ID and sub-readers.
    #[must_use]
    pub fn new(
        local_env_id: impl Into<String>,
        agy: AgyQuotaReader<R>,
        devin: DevinQuotaReader<TD>,
        opencode_go: OpencodeGoQuotaReader<TO>,
        muse: MuseQuotaReader<TM>,
    ) -> Self {
        Self {
            local_env_id: local_env_id.into(),
            agy: Arc::new(agy),
            devin: Arc::new(devin),
            opencode_go: Arc::new(opencode_go),
            muse: Arc::new(muse),
            flights: Arc::default(),
        }
    }

    /// Reads and aggregates external quotas aligned with `quota:external`.
    pub fn read_external_quotas(&self, req: &ExternalQuotaRequest) -> ExternalQuotaResponse {
        self.read_external_quotas_with_refresh(req, Arc::new(|| {}))
    }

    /// Notify the initiator once per fresh result, including late completions.
    pub fn read_external_quotas_with_refresh(
        &self,
        req: &ExternalQuotaRequest,
        on_refresh: Arc<dyn Fn() + Send + Sync>,
    ) -> ExternalQuotaResponse {
        let start = Instant::now();
        let deadline = req
            .timeout_ms
            .and_then(|ms| start.checked_add(Duration::from_millis(ms)));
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

        let key = FlightKey {
            force: req.force,
            manual: req.manual_agy_probe,
            skip_agy,
            skip_opencode: skip_opencode_go,
            // Same remote isolation as OpenCode Go: never spawn the local
            // Muse CLI when the target/observed environment is not local.
            skip_muse: skip_opencode_go,
            remote: is_remote_observed,
            native: skip_agy_for_native,
        };
        let failed = ExternalQuotaResponse {
            pending: None,
            ok: false,
            providers: Vec::new(),
            t3_environment_id: local_env.to_owned(),
            agy_manual_only: true,
            agy_skipped_remote: key.remote.then_some(true),
            agy_skipped_native: key.native.then_some(true),
            agy_can_probe: None,
            agy_cooldown_until: None,
            agy_latched: None,
        };
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return failed;
        }
        let mut flights = self.flights.lock().unwrap_or_else(|e| e.into_inner());
        let flight = if let Some(active) = flights.get(&key) {
            Arc::clone(active)
        } else {
            let flight = Arc::new(InFlightQuota::default());
            flights.insert(key, Arc::clone(&flight));
            let leader = Leader {
                flights: Arc::clone(&self.flights),
                key,
                flight: Arc::clone(&flight),
                response: failed.clone(),
            };
            drop(flights);
            self.launch(leader, on_refresh);
            return flight.wait(deadline, failed);
        };
        drop(flights);
        flight.wait(deadline, failed)
    }

    // Caller deadlines bound only wait(). A shared fetch uses each provider's
    // own timeout, even when its first waiter has already left.
    fn launch(&self, mut leader: Leader, on_refresh: Arc<dyn Fn() + Send + Sync>) {
        let devin = Arc::clone(&self.devin);
        let opencode = Arc::clone(&self.opencode_go);
        let agy = Arc::clone(&self.agy);
        let muse = Arc::clone(&self.muse);
        let key = leader.key;
        let _worker = std::thread::Builder::new()
            .name("quota-flight".into())
            .spawn(move || {
                let (devin, agy, opencode, muse) = std::thread::scope(|scope| {
                    let d = scope.spawn(|| devin.read_devin_quota(key.force));
                    let o = scope.spawn(|| {
                        (!key.skip_opencode).then(|| opencode.read_opencode_go_quota(key.force))
                    });
                    let m =
                        scope.spawn(|| (!key.skip_muse).then(|| muse.read_muse_quota(key.force)));
                    let a = (!key.skip_agy)
                        .then(|| agy.read_for_rpc(key.manual, None, Arc::clone(&on_refresh)));
                    (
                        d.join().ok(),
                        a,
                        o.join().ok().flatten(),
                        m.join().ok().flatten(),
                    )
                });
                let response = &mut leader.response;
                let ok = devin.as_ref().is_some_and(|d| d.ok)
                    && (key.skip_opencode || opencode.as_ref().is_some_and(|o| o.ok));
                let mut fresh = false;
                if let Some(d) = devin
                    && d.available
                    && let Some(p) = d.provider
                {
                    fresh |= !d.cached && !d.stale;
                    response.providers.push(p);
                }
                if let Some(a) = agy {
                    response.pending = a.pending;
                    response.agy_can_probe = a.can_probe.then_some(true);
                    response.agy_latched = a.latched.then_some(true);
                    response.agy_cooldown_until = a.cooldown_until;
                    if a.available {
                        fresh |= !a.cached;
                        response.providers.extend(a.providers);
                    }
                }
                if let Some(o) = opencode
                    && o.available
                    && let Some(p) = o.provider
                {
                    fresh |= !o.cached && !o.stale;
                    response.providers.push(p);
                }
                // Muse is fail-open like AGY: its failure never lowers `ok`.
                if let Some(m) = muse
                    && m.available
                    && let Some(p) = m.provider
                {
                    fresh |= !m.cached && !m.stale;
                    response.providers.push(p);
                }
                response.ok = ok;
                if fresh {
                    on_refresh();
                }
                drop(leader);
            });
    }
}

impl InFlightQuota {
    fn wait(
        &self,
        deadline: Option<Instant>,
        failed: ExternalQuotaResponse,
    ) -> ExternalQuotaResponse {
        let result = self.result.lock().unwrap_or_else(|e| e.into_inner());
        let ready = match deadline {
            Some(end) => {
                self.ready
                    .wait_timeout_while(
                        result,
                        end.saturating_duration_since(Instant::now()),
                        |v| v.is_none(),
                    )
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            }
            None => self
                .ready
                .wait_while(result, |v| v.is_none())
                .unwrap_or_else(|e| e.into_inner()),
        };
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return failed;
        }
        ready.clone().unwrap_or(failed)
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
