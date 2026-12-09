//! Model rate resolution, official tiered catalog loader, and token cost calculation.
//!
//! Aligns with `src/hub-model-rates.cjs` and the official `usage-model-rates.json`
//! loader in `src/backend.cjs`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;
use t3_core::{T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

static NEXT_CATALOG_VERSION: AtomicU64 = AtomicU64::new(1);

fn next_catalog_version() -> u64 {
    NEXT_CATALOG_VERSION.fetch_add(1, Ordering::Relaxed)
}

const PER_MILLION: f64 = 1_000_000.0;

const FIRST_PARTY_PROVIDERS: [&str; 7] = [
    "anthropic",
    "deepseek",
    "gemini",
    "meta",
    "mistral",
    "openai",
    "xai",
];

const RATE_MODEL_SUFFIXES: [&str; 8] = [
    "-extra-low",
    "-low",
    "-medium",
    "-high",
    "-tiered",
    "-control",
    "-thinking",
    "-agent",
];

/// Resolution mode for fallback model rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RateMode {
    /// Interactive HUD telemetry mode (`DEFAULT_HUD_FALLBACK_RATE` = Wonder fallback).
    Hud,
    /// Background Dream cost estimation mode (`DEFAULT_DREAM_FALLBACK_RATE`).
    Dream,
}

impl RateMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Hud => "hud",
            Self::Dream => "dream",
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// USD-per-token pricing schedule for a model.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRate {
    /// Uncached input token rate (USD / token).
    pub input: f64,
    /// Output token rate (USD / token).
    pub output: f64,
    /// Prompt cache-read token rate (USD / token).
    pub cache_read: f64,
    /// Prompt cache-creation / cache-write token rate (USD / token).
    pub cache_write: f64,
    /// True when HUD fell back to the default Wonder rate for an unknown model.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_wonder_fallback: bool,
}

impl ModelRate {
    /// Constructs a rate from USD-per-1M-token figures.
    #[must_use]
    pub const fn per_1m(input: f64, output: f64, cache_read: f64, cache_write: f64) -> Self {
        Self {
            input: input / PER_MILLION,
            output: output / PER_MILLION,
            cache_read: cache_read / PER_MILLION,
            cache_write: cache_write / PER_MILLION,
            is_wonder_fallback: false,
        }
    }

    /// Returns whether all four numeric fields are finite and non-negative.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        is_valid_rate_number(self.input)
            && is_valid_rate_number(self.output)
            && is_valid_rate_number(self.cache_read)
            && is_valid_rate_number(self.cache_write)
    }

    /// Returns a sanitized copy, replacing invalid numbers with `fallback`.
    #[must_use]
    pub fn sanitized_or(self, fallback: Self) -> Self {
        if self.is_valid() {
            Self {
                input: self.input,
                output: self.output,
                cache_read: self.cache_read,
                cache_write: self.cache_write,
                is_wonder_fallback: self.is_wonder_fallback,
            }
        } else {
            Self {
                input: fallback.input,
                output: fallback.output,
                cache_read: fallback.cache_read,
                cache_write: fallback.cache_write,
                is_wonder_fallback: fallback.is_wonder_fallback,
            }
        }
    }
}

/// Default HUD fallback rate: `5.4 / 27.0 / 0.54 / 5.4` USD per 1M tokens.
pub const DEFAULT_HUD_FALLBACK_RATE: ModelRate = ModelRate::per_1m(5.4, 27.0, 0.54, 5.4);

/// Default Dream fallback rate: `0.1 / 0.5 / 0.004 / 0.1` USD per 1M tokens.
pub const DEFAULT_DREAM_FALLBACK_RATE: ModelRate = ModelRate::per_1m(0.1, 0.5, 0.004, 0.1);

/// Serializable rule entry mirroring `FALLBACK_MODEL_RATE_RULES` in `src/hub-model-rates.cjs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackModelRateRule {
    /// Stable rule identifier.
    pub id: String,
    /// Substring patterns matched against the normalized model identifier.
    pub patterns: Vec<String>,
    /// Exact identifiers matched against either full or bare model identifier.
    pub exact: Vec<String>,
    /// Provider IDs eligible for Pass-2 fallback matching.
    pub providers: Vec<String>,
    /// Modes (`"hud"`, `"dream"`) in which Pass-2 provider matching is enabled.
    pub match_provider_in_modes: Vec<String>,
    /// Input rate (USD / token).
    pub input: f64,
    /// Output rate (USD / token).
    pub output: f64,
    /// Cache-read rate (USD / token).
    pub cache_read: f64,
    /// Cache-write rate (USD / token).
    pub cache_write: f64,
}

impl FallbackModelRateRule {
    fn to_rate(&self) -> ModelRate {
        ModelRate {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            is_wonder_fallback: false,
        }
    }
}

struct StaticRuleSpec {
    id: &'static str,
    patterns: &'static [&'static str],
    exact: &'static [&'static str],
    providers: &'static [&'static str],
    match_provider_in_modes: &'static [&'static str],
    rate: ModelRate,
}

// Order matters: more specific rules (e.g. gpt-6.1-terra) MUST precede broader rules (gpt-6).
const STATIC_FALLBACK_RULES: [StaticRuleSpec; 11] = [
    StaticRuleSpec {
        id: "local",
        patterns: &["mlx-vector-only", "local/"],
        exact: &["local"],
        providers: &["local"],
        match_provider_in_modes: &["hud", "dream"],
        rate: ModelRate::per_1m(0.0, 0.0, 0.0, 0.0),
    },
    StaticRuleSpec {
        id: "muse-ember",
        patterns: &["muse-ember"],
        exact: &[],
        providers: &["muse"],
        match_provider_in_modes: &["dream"],
        rate: ModelRate::per_1m(0.1, 0.5, 0.004, 0.1),
    },
    StaticRuleSpec {
        id: "muse-wonder",
        patterns: &["muse-wonder"],
        exact: &[],
        providers: &[],
        match_provider_in_modes: &[],
        rate: ModelRate::per_1m(5.4, 27.0, 0.54, 5.4),
    },
    StaticRuleSpec {
        id: "deepseek-flash",
        patterns: &["deepseek-v4.1-flash", "deepseek-flash"],
        exact: &[],
        providers: &[],
        match_provider_in_modes: &[],
        rate: ModelRate::per_1m(0.15, 0.6, 0.015, 0.15),
    },
    StaticRuleSpec {
        id: "gpt-6.1-terra",
        patterns: &["gpt-6.1-terra"],
        exact: &[],
        providers: &[],
        match_provider_in_modes: &[],
        rate: ModelRate::per_1m(1.0, 5.0, 0.05, 1.0),
    },
    StaticRuleSpec {
        id: "flagship-2-10",
        patterns: &[
            "gemini-4-neon",
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6",
            "carbon",
            "argon",
        ],
        exact: &["sol"],
        providers: &["antigravity"],
        match_provider_in_modes: &["dream"],
        rate: ModelRate::per_1m(2.0, 10.0, 0.1, 2.0),
    },
    StaticRuleSpec {
        id: "hydrogen",
        patterns: &["hydrogen"],
        exact: &[],
        providers: &[],
        match_provider_in_modes: &[],
        rate: ModelRate::per_1m(1.5, 7.5, 0.075, 1.5),
    },
    StaticRuleSpec {
        id: "opus",
        patterns: &["opus"],
        exact: &[],
        providers: &[],
        match_provider_in_modes: &[],
        rate: ModelRate::per_1m(5.0, 25.0, 0.5, 6.25),
    },
    StaticRuleSpec {
        id: "sonnet",
        patterns: &["sonnet"],
        exact: &[],
        providers: &["claude"],
        match_provider_in_modes: &["dream"],
        rate: ModelRate::per_1m(3.0, 15.0, 0.3, 3.75),
    },
    StaticRuleSpec {
        id: "haiku",
        patterns: &["haiku"],
        exact: &[],
        providers: &[],
        match_provider_in_modes: &[],
        rate: ModelRate::per_1m(0.8, 4.0, 0.08, 1.0),
    },
    StaticRuleSpec {
        id: "magpie-pi",
        patterns: &["magpie"],
        exact: &["pi"],
        providers: &["pi"],
        match_provider_in_modes: &["dream"],
        rate: ModelRate::per_1m(0.8, 4.0, 0.08, 0.8),
    },
];

/// Response payload matching RPC `hud:modelRates`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudModelRatesResponse {
    /// Always `true`.
    pub ok: bool,
    /// Ordered fallback model rate rules.
    pub fallback_model_rate_rules: Vec<FallbackModelRateRule>,
}

/// Token counts for a single step or aggregated usage window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsageCounts {
    /// Uncached input tokens.
    pub uncached: u64,
    /// Prompt cache-read tokens.
    pub cached: u64,
    /// Prompt cache-write / cache-creation tokens.
    pub cache_write: u64,
    /// Output tokens (includes reasoning tokens across Muse/AGY/Codex).
    pub output: u64,
}

impl TokenUsageCounts {
    /// Total prompt tokens (`uncached + cached + cache_write`).
    #[must_use]
    pub const fn prompt_tokens(self) -> u64 {
        self.uncached
            .saturating_add(self.cached)
            .saturating_add(self.cache_write)
    }
}

/// Calculated USD cost and prompt-cache savings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenCost {
    /// Total USD cost.
    pub usd: f64,
    /// Estimated USD saved by prompt cache hits.
    pub saved_usd: f64,
}

/// A prompt-length tier threshold from `usage-model-rates.json`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextRateTier {
    /// Minimum prompt token count strictly exceeded (`prompt_tokens > threshold_tokens`).
    pub threshold_tokens: u64,
    /// Rate applied when above `threshold_tokens`.
    pub rate: ModelRate,
}

/// Official catalog entry with base rate, descending context tiers, and optional context window.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogModelEntry {
    /// Base rate for prompts up to the first tier threshold.
    pub base: ModelRate,
    /// Tiers sorted strictly descending by `threshold_tokens`.
    pub context_tiers: Vec<ContextRateTier>,
    /// Reported context window (`max_input_tokens` / `context_window`), if present.
    pub context_max: Option<u64>,
}

/// In-memory official model rate table parsed from `usage-model-rates.json`.
#[derive(Debug, Clone, Default)]
pub struct OfficialRateCatalog {
    entries: HashMap<String, CatalogModelEntry>,
    version: u64,
}

impl OfficialRateCatalog {
    /// Parses an official catalog JSON document (either direct map or `{ "document": { ... } }`).
    pub fn from_json_str(raw_json: &str) -> T3Result<Self> {
        let parsed: Value = serde_json::from_str(raw_json)
            .map_err(|err| T3Error::Protocol(format!("invalid usage-model-rates JSON: {err}")))?;
        let doc = parsed.get("document").unwrap_or(&parsed);
        let Some(map) = doc.as_object() else {
            return Ok(Self {
                entries: HashMap::new(),
                version: next_catalog_version(),
            });
        };

        let mut entries: HashMap<String, CatalogModelEntry> = HashMap::with_capacity(map.len());
        for (name, val) in map {
            let Some(obj) = val.as_object() else {
                continue;
            };
            let Some(base) = read_token_rates(obj, "", None, None) else {
                continue;
            };

            let mut tiers: Vec<ContextRateTier> = Vec::new();
            for key in obj.keys() {
                if let Some(k_num) = parse_above_k_tokens_key(key) {
                    let suffix = format!("_above_{k_num}k_tokens");
                    if let Some(tier_rate) =
                        read_token_rates(obj, &suffix, Some(base), Some(base.output))
                    {
                        tiers.push(ContextRateTier {
                            threshold_tokens: k_num.saturating_mul(1_000),
                            rate: tier_rate,
                        });
                    }
                }
            }
            tiers.sort_by_key(|t| std::cmp::Reverse(t.threshold_tokens));

            let context_max = read_context_max(obj);
            let normalized_key = name.trim().to_lowercase();
            entries.insert(
                normalized_key,
                CatalogModelEntry {
                    base,
                    context_tiers: tiers,
                    context_max,
                },
            );
        }

        // Build bare-name aliases preferring first-party providers (exact T3 logic).
        let mut alias_map: HashMap<String, (CatalogModelEntry, bool)> = HashMap::new();
        for (key, entry) in &entries {
            let (alias, first_party) = if let Some(slash) = key.find('/') {
                let prefix = &key[..slash];
                let fp = FIRST_PARTY_PROVIDERS.contains(&prefix);
                (key[slash + 1..].to_owned(), fp)
            } else if let Some(rest) = key.strip_prefix("anthropic.") {
                (strip_trailing_version_suffix(rest).to_owned(), false)
            } else {
                continue;
            };

            if alias.is_empty() || alias == *key || entries.contains_key(&alias) {
                continue;
            }
            let should_insert = match alias_map.get(&alias) {
                None => true,
                Some((_, prev_first_party)) => first_party && !*prev_first_party,
            };
            if should_insert {
                alias_map.insert(alias, (entry.clone(), first_party));
            }
        }
        for (alias, (entry, _)) in alias_map {
            entries.entry(alias).or_insert(entry);
        }

        Ok(Self {
            entries,
            version: next_catalog_version(),
        })
    }

    /// Loads an official rate catalog from disk.
    pub fn from_file(path: impl AsRef<Path>) -> T3Result<Self> {
        let raw = fs::read_to_string(path.as_ref())?;
        Self::from_json_str(&raw)
    }

    /// Monotonic catalog version assigned when parsed (preserved across clones).
    #[must_use]
    pub const fn version(&self) -> u64 {
        self.version
    }

    /// Number of indexed model keys (including bare aliases).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no rate entries are loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up the effective rate for `(model, provider, prompt_tokens)` in the official catalog.
    #[must_use]
    pub fn lookup_rate(
        &self,
        model: Option<&str>,
        provider: Option<&str>,
        prompt_tokens: u64,
    ) -> Option<ModelRate> {
        let norm = normalize_model_for_rate(model.unwrap_or(""));
        if norm.is_empty() {
            return None;
        }
        for key in candidate_rate_keys(&norm, provider) {
            if let Some(entry) = self.entries.get(&key) {
                if let Some(tier) = entry
                    .context_tiers
                    .iter()
                    .find(|tier| prompt_tokens > tier.threshold_tokens)
                {
                    return Some(tier.rate);
                }
                return Some(entry.base);
            }
        }
        None
    }

    /// Looks up the reported context window (`max_input_tokens` / `context_window`) from the catalog.
    #[must_use]
    pub fn lookup_context_max(&self, model: Option<&str>, provider: Option<&str>) -> Option<u64> {
        let norm = normalize_model_for_rate(model.unwrap_or(""));
        if norm.is_empty() {
            return None;
        }
        for key in candidate_context_keys(&norm, provider) {
            if let Some(entry) = self.entries.get(&key)
                && let Some(max_ctx) = entry.context_max
            {
                return Some(max_ctx);
            }
        }
        None
    }
}

/// Mtime- and identity-aware cache around `usage-model-rates.json`.
#[derive(Debug, Clone)]
pub struct RateCatalogCache {
    path: PathBuf,
    cached_mtime: Option<SystemTime>,
    cached_len: Option<u64>,
    cached_dev: u64,
    cached_ino: u64,
    catalog: Option<OfficialRateCatalog>,
}

impl RateCatalogCache {
    /// Creates a cache bound to a specific `usage-model-rates.json` path.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            cached_mtime: None,
            cached_len: None,
            cached_dev: 0,
            cached_ino: 0,
            catalog: None,
        }
    }

    /// Returns the catalog, reloading from disk whenever file mtime, length, or `(dev, ino)` changes.
    ///
    /// Missing or unreadable files gracefully return the previously cached table (or `None`).
    pub fn get_or_reload(&mut self) -> Option<&OfficialRateCatalog> {
        let Ok(meta) = fs::metadata(&self.path) else {
            return self.catalog.as_ref();
        };
        let mtime = meta.modified().ok();
        let len = meta.len();
        let (dev, ino) = catalog_file_identity(&meta);
        if self.catalog.is_some()
            && mtime.is_some()
            && mtime == self.cached_mtime
            && self.cached_len == Some(len)
            && self.cached_dev == dev
            && self.cached_ino == ino
        {
            return self.catalog.as_ref();
        }
        if let Ok(loaded) = OfficialRateCatalog::from_file(&self.path) {
            self.catalog = Some(loaded);
            self.cached_mtime = mtime;
            self.cached_len = Some(len);
            self.cached_dev = dev;
            self.cached_ino = ino;
        }
        self.catalog.as_ref()
    }
}

fn catalog_file_identity(meta: &fs::Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        (meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (0, 0)
    }
}

/// Returns a cloned copy of the ordered fallback model rate rules.
#[must_use]
pub fn fallback_model_rate_rules() -> Vec<FallbackModelRateRule> {
    STATIC_FALLBACK_RULES
        .iter()
        .map(|spec| FallbackModelRateRule {
            id: spec.id.to_owned(),
            patterns: spec.patterns.iter().map(|s| (*s).to_owned()).collect(),
            exact: spec.exact.iter().map(|s| (*s).to_owned()).collect(),
            providers: spec.providers.iter().map(|s| (*s).to_owned()).collect(),
            match_provider_in_modes: spec
                .match_provider_in_modes
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            input: spec.rate.input,
            output: spec.rate.output,
            cache_read: spec.rate.cache_read,
            cache_write: spec.rate.cache_write,
        })
        .collect()
}

/// Builds the RPC `hud:modelRates` response payload `{ ok: true, fallbackModelRateRules }`.
#[must_use]
pub fn hud_model_rates_response() -> HudModelRatesResponse {
    HudModelRatesResponse {
        ok: true,
        fallback_model_rate_rules: fallback_model_rate_rules(),
    }
}

/// Normalizes a model string identically to `normalizeModelIdentifier` in `src/hub-model-rates.cjs`.
#[must_use]
pub fn normalize_model_identifier(model: &str) -> String {
    let lower = model.trim().to_lowercase();
    match lower.find('[') {
        Some(idx) => lower[..idx].trim().to_owned(),
        None => lower,
    }
}

/// Normalizes a model string for official catalog lookup (`normalizeModelForRate` in `src/backend.cjs`).
#[must_use]
pub fn normalize_model_for_rate(model: &str) -> String {
    let mut m = normalize_model_identifier(model);
    for suffix in RATE_MODEL_SUFFIXES {
        if let Some(stripped) = m.strip_suffix(suffix) {
            m = stripped.to_owned();
            break;
        }
    }
    if m == "muse-wonder-full-1.0" {
        return "muse-wonder-1.0".to_owned();
    }
    m
}

/// Resolves a fallback model rate using the built-in ordered rule table.
#[must_use]
pub fn resolve_fallback_model_rate(
    model: Option<&str>,
    provider: Option<&str>,
    mode: RateMode,
) -> ModelRate {
    let rules = fallback_model_rate_rules();
    resolve_fallback_model_rate_with_rules(model, provider, mode, &rules)
}

/// Resolves a fallback model rate against a caller-supplied rule list.
#[must_use]
pub fn resolve_fallback_model_rate_with_rules(
    model: Option<&str>,
    provider: Option<&str>,
    mode: RateMode,
    rules: &[FallbackModelRateRule],
) -> ModelRate {
    let default_rate = match mode {
        RateMode::Hud => DEFAULT_HUD_FALLBACK_RATE,
        RateMode::Dream => DEFAULT_DREAM_FALLBACK_RATE,
    };

    let m = model.map(normalize_model_identifier).unwrap_or_default();
    let bare = match m.rfind('/') {
        Some(idx) => &m[idx + 1..],
        None => m.as_str(),
    };
    let prov = provider
        .map(|p| p.trim().to_lowercase())
        .unwrap_or_default();

    // Pass 1: Match by explicit model identifier across all rules.
    if !m.is_empty() {
        for rule in rules {
            if rule_matches_model(rule, &m, bare) {
                return rule.to_rate().sanitized_or(default_rate);
            }
        }
    }

    // Pass 2: Match by provider identifier only for rules enabled in the active mode.
    if !prov.is_empty() {
        let mode_str = mode.as_str();
        for rule in rules {
            if rule_matches_provider(rule, &prov, mode_str) {
                return rule.to_rate().sanitized_or(default_rate);
            }
        }
    }

    let mut fallback = default_rate.sanitized_or(DEFAULT_HUD_FALLBACK_RATE);
    if mode == RateMode::Hud {
        fallback.is_wonder_fallback = true;
    }
    fallback
}

/// Resolves a model rate by checking the official catalog first, then falling back to HUD rules.
#[must_use]
pub fn resolve_model_rate(
    catalog: Option<&OfficialRateCatalog>,
    model: Option<&str>,
    provider: Option<&str>,
    prompt_tokens: u64,
) -> ModelRate {
    if let Some(table) = catalog
        && let Some(rate) = table.lookup_rate(model, provider, prompt_tokens)
    {
        return rate;
    }
    let norm = model.map(normalize_model_for_rate).unwrap_or_default();
    let fallback_input = if norm.is_empty() {
        model
    } else {
        Some(norm.as_str())
    };
    resolve_fallback_model_rate(fallback_input, provider, RateMode::Hud)
}

/// Computes USD cost and cache savings for a token count tuple under the given rate.
///
/// Note: reasoning tokens are already counted inside `output` across Muse, Antigravity, and Codex.
#[must_use]
pub fn compute_token_cost(counts: TokenUsageCounts, rate: ModelRate) -> TokenCost {
    let uncached = counts.uncached as f64;
    let cached = counts.cached as f64;
    let cache_write = counts.cache_write as f64;
    let output = counts.output as f64;

    let usd = uncached * rate.input
        + cached * rate.cache_read
        + cache_write * rate.cache_write
        + output * rate.output;
    let saved_usd = cached * (rate.input - rate.cache_read).max(0.0);
    TokenCost { usd, saved_usd }
}

/// Convenience helper combining rate resolution (official catalog + fallback) and token cost math.
#[must_use]
pub fn price_step(
    catalog: Option<&OfficialRateCatalog>,
    counts: TokenUsageCounts,
    model: Option<&str>,
    provider: Option<&str>,
) -> TokenCost {
    let rate = resolve_model_rate(catalog, model, provider, counts.prompt_tokens());
    compute_token_cost(counts, rate)
}

fn is_valid_rate_number(value: f64) -> bool {
    value.is_finite() && value >= 0.0
}

fn rule_matches_model(
    rule: &FallbackModelRateRule,
    normalized_model: &str,
    bare_model: &str,
) -> bool {
    if normalized_model.is_empty() {
        return false;
    }
    if rule
        .exact
        .iter()
        .any(|k| !k.is_empty() && (normalized_model == k || bare_model == k))
    {
        return true;
    }
    rule.patterns
        .iter()
        .any(|p| !p.is_empty() && normalized_model.contains(p.as_str()))
}

fn rule_matches_provider(
    rule: &FallbackModelRateRule,
    normalized_provider: &str,
    mode: &str,
) -> bool {
    if normalized_provider.is_empty() {
        return false;
    }
    if !rule.match_provider_in_modes.iter().any(|m| m == mode) {
        return false;
    }
    rule.providers.iter().any(|p| p == normalized_provider)
}

fn finite_json_f64(obj: &serde_json::Map<String, Value>, key: &str) -> Option<f64> {
    let val = obj.get(key)?.as_f64()?;
    if val.is_finite() { Some(val) } else { None }
}

fn read_token_rates(
    entry: &serde_json::Map<String, Value>,
    suffix: &str,
    standard: Option<ModelRate>,
    output_fallback: Option<f64>,
) -> Option<ModelRate> {
    let input_key = format!("input_cost_per_token{suffix}");
    let output_key = format!("output_cost_per_token{suffix}");
    let cache_read_key = format!("cache_read_input_token_cost{suffix}");
    let cache_write_key = format!("cache_creation_input_token_cost{suffix}");

    let input = finite_json_f64(entry, &input_key)?;
    let output = finite_json_f64(entry, &output_key).or(output_fallback)?;
    let cache_read = finite_json_f64(entry, &cache_read_key).unwrap_or_else(|| match standard {
        Some(std_rate) if std_rate.input > 0.0 => (std_rate.cache_read / std_rate.input) * input,
        _ => input * 0.1,
    });
    let cache_write = finite_json_f64(entry, &cache_write_key).unwrap_or_else(|| match standard {
        Some(std_rate) if std_rate.input > 0.0 => (std_rate.cache_write / std_rate.input) * input,
        _ => input,
    });

    Some(ModelRate {
        input,
        output,
        cache_read,
        cache_write,
        is_wonder_fallback: false,
    })
}

fn parse_above_k_tokens_key(key: &str) -> Option<u64> {
    let rest = key.strip_prefix("input_cost_per_token_above_")?;
    let digits = rest.strip_suffix("k_tokens")?;
    if digits.is_empty() || digits.len() > 7 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()
}

fn strip_trailing_version_suffix(name: &str) -> &str {
    if let Some(pos) = name.rfind("-v") {
        let digits = &name[pos + 2..];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return &name[..pos];
        }
    }
    name
}

fn read_context_max(entry: &serde_json::Map<String, Value>) -> Option<u64> {
    for key in [
        "max_input_tokens",
        "maxInputTokens",
        "context_window",
        "contextWindow",
    ] {
        if let Some(v) = entry.get(key) {
            if let Some(u) = v.as_u64()
                && u > 0
            {
                return Some(u);
            }
            if let Some(f) = v.as_f64()
                && f.is_finite()
                && f > 0.0
            {
                return Some(f.trunc() as u64);
            }
        }
    }
    None
}

fn candidate_rate_keys(norm: &str, provider: Option<&str>) -> Vec<String> {
    let mut keys = Vec::with_capacity(7);
    keys.push(norm.to_owned());
    if let Some(prov) = provider {
        let p = prov.trim().to_lowercase();
        if !p.is_empty() {
            keys.push(format!("{p}/{norm}"));
        }
    }
    for prefix in ["meta", "gemini", "openai", "azure_ai", "anthropic"] {
        keys.push(format!("{prefix}/{norm}"));
    }
    keys
}

fn candidate_context_keys(norm: &str, provider: Option<&str>) -> Vec<String> {
    let mut keys = Vec::with_capacity(6);
    keys.push(norm.to_owned());
    if let Some(prov) = provider {
        let p = prov.trim().to_lowercase();
        if !p.is_empty() {
            keys.push(format!("{p}/{norm}"));
        }
    }
    for prefix in ["meta", "gemini", "openai", "anthropic"] {
        keys.push(format!("{prefix}/{norm}"));
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn fallback_rule_order_prefers_specific_before_broad() {
        let terra =
            resolve_fallback_model_rate(Some("gpt-6.1-terra"), Some("codex"), RateMode::Hud);
        assert!(approx_eq(terra.input, 1.0 / PER_MILLION));
        assert!(approx_eq(terra.output, 5.0 / PER_MILLION));
        assert!(approx_eq(terra.cache_read, 0.05 / PER_MILLION));
        assert!(!terra.is_wonder_fallback);

        let sol = resolve_fallback_model_rate(Some("gpt-6.2-sol"), Some("codex"), RateMode::Hud);
        assert!(approx_eq(sol.input, 2.0 / PER_MILLION));
        assert!(approx_eq(sol.output, 10.0 / PER_MILLION));

        let bare_sol = resolve_fallback_model_rate(Some("openai/sol[high]"), None, RateMode::Hud);
        assert!(approx_eq(bare_sol.input, 2.0 / PER_MILLION));
    }

    #[test]
    fn fallback_mode_defaults_and_provider_pass_differ_between_hud_and_dream() {
        let unknown_hud =
            resolve_fallback_model_rate(Some("mystery-model-x"), Some("muse"), RateMode::Hud);
        assert!(unknown_hud.is_wonder_fallback);
        assert!(approx_eq(
            unknown_hud.input,
            DEFAULT_HUD_FALLBACK_RATE.input
        ));
        assert!(approx_eq(
            unknown_hud.output,
            DEFAULT_HUD_FALLBACK_RATE.output
        ));

        // In dream mode, provider "muse" hits the muse-ember rule in Pass 2.
        let unknown_dream_muse =
            resolve_fallback_model_rate(Some("mystery-model-x"), Some("muse"), RateMode::Dream);
        assert!(!unknown_dream_muse.is_wonder_fallback);
        assert!(approx_eq(
            unknown_dream_muse.input,
            DEFAULT_DREAM_FALLBACK_RATE.input
        ));

        // In dream mode with unknown provider, returns DEFAULT_DREAM_FALLBACK_RATE without wonder flag.
        let unknown_dream =
            resolve_fallback_model_rate(Some("mystery-model-x"), Some("other"), RateMode::Dream);
        assert!(!unknown_dream.is_wonder_fallback);
        assert!(approx_eq(unknown_dream.input, 0.1 / PER_MILLION));
        assert!(approx_eq(unknown_dream.cache_read, 0.004 / PER_MILLION));

        // Local provider matches in both HUD and Dream modes.
        let local_hud = resolve_fallback_model_rate(None, Some("local"), RateMode::Hud);
        assert!(approx_eq(local_hud.input, 0.0));
        assert!(!local_hud.is_wonder_fallback);
    }

    #[test]
    fn official_catalog_tiers_and_first_party_aliases() -> T3Result<()> {
        let json = r#"{
            "document": {
                "thirdparty/claude-sonnet-4": {
                    "input_cost_per_token": 0.000009,
                    "output_cost_per_token": 0.000045
                },
                "anthropic/claude-sonnet-4": {
                    "input_cost_per_token": 0.000003,
                    "output_cost_per_token": 0.000015,
                    "cache_read_input_token_cost": 0.0000003,
                    "cache_creation_input_token_cost": 0.00000375,
                    "input_cost_per_token_above_200k_tokens": 0.000006,
                    "output_cost_per_token_above_200k_tokens": 0.0000225,
                    "max_input_tokens": 1000000
                }
            }
        }"#;
        let catalog = OfficialRateCatalog::from_json_str(json)?;
        // First-party alias ("anthropic/...") wins over "thirdparty/..."
        let base = resolve_model_rate(Some(&catalog), Some("claude-sonnet-4-high"), None, 50_000);
        assert!(approx_eq(base.input, 0.000003));
        assert!(approx_eq(base.output, 0.000015));
        assert!(approx_eq(base.cache_read, 0.0000003));
        assert!(approx_eq(base.cache_write, 0.00000375));

        // Above 200k prompt tokens switches to tiered rate and scales cache rates proportionally.
        let tiered = resolve_model_rate(Some(&catalog), Some("claude-sonnet-4"), None, 250_000);
        assert!(approx_eq(tiered.input, 0.000006));
        assert!(approx_eq(tiered.output, 0.0000225));
        assert!(approx_eq(tiered.cache_read, 0.0000006));
        assert!(approx_eq(tiered.cache_write, 0.0000075));

        assert_eq!(
            catalog.lookup_context_max(Some("claude-sonnet-4"), None),
            Some(1_000_000)
        );

        let cost = compute_token_cost(
            TokenUsageCounts {
                uncached: 1_000_000,
                cached: 500_000,
                cache_write: 100_000,
                output: 200_000,
            },
            base,
        );
        // 1M*3e-6 + 0.5M*0.3e-6 + 0.1M*3.75e-6 + 0.2M*15e-6 = 3.0 + 0.15 + 0.375 + 3.0 = 6.525
        assert!(approx_eq(cost.usd, 6.525));
        // saved: 0.5M * (3e-6 - 0.3e-6) = 1.35
        assert!(approx_eq(cost.saved_usd, 1.35));
        Ok(())
    }

    #[test]
    fn hud_model_rates_rpc_response_has_expected_shape() {
        let resp = hud_model_rates_response();
        assert!(resp.ok);
        assert_eq!(resp.fallback_model_rate_rules.len(), 11);
        assert_eq!(resp.fallback_model_rate_rules[0].id, "local");
        assert_eq!(resp.fallback_model_rate_rules[4].id, "gpt-6.1-terra");
        assert_eq!(resp.fallback_model_rate_rules[5].id, "flagship-2-10");
        assert_eq!(resp.fallback_model_rate_rules[10].id, "magpie-pi");
    }
}
