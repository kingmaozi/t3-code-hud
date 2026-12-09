//! Incremental O(Δ) JSONL tailer and parser for Muse and Codex native session logs.
//!
//! Tracks `(dev, ino, byte_offset)` per file so appended events only read newly written bytes,
//! automatically resets on truncation/rotation/inode change, and preserves incomplete trailing
//! lines across partial writes.

use crate::rates::{OfficialRateCatalog, TokenUsageCounts, price_step};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use t3_core::{SafePathGuard, T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

const EPOCH_2000_MS: f64 = 946_684_800_000.0;
const MAX_JSONL_LINE_BYTES: usize = 8 * 1024 * 1024;
const READ_CHUNK_BYTES: usize = 64 * 1024;
const DEFAULT_MAX_CACHED_FILES: usize = 512;

/// Native JSONL log format supported by [`IncrementalJsonlTailer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JsonlFormat {
    /// Muse `session.jsonl` (`payload.event` with microsecond `recorded_at`).
    Muse,
    /// Codex `*.jsonl` (`event_msg`, `response_item`, `token_usage_record`).
    Codex,
}

/// Per-model streaming decode throughput accumulator.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDecodeBucket {
    /// Accumulated decoded output tokens.
    pub tok: u64,
    /// Accumulated streaming decode seconds.
    pub sec: f64,
}

/// Per-step token prompt/cache sample used for whole-turn weighted cache attribution.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageStepSample {
    /// Event timestamp in Unix milliseconds, if valid.
    pub event_ms: Option<f64>,
    /// Total prompt tokens for the step.
    pub prompt: u64,
    /// Prompt cache-read tokens for the step.
    pub cached: u64,
}

/// Cumulative usage and throughput summary parsed from a native session log or DB.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    /// Number of usage-bearing model steps/turns observed.
    pub step_count: u64,
    /// Latest resolved model identifier.
    pub model: Option<String>,
    /// Cumulative uncached input tokens.
    pub uncached: u64,
    /// Cumulative prompt cache-read tokens.
    pub cached: u64,
    /// Cumulative prompt cache-write tokens.
    pub cache_write: u64,
    /// Cumulative output tokens (including reasoning tokens).
    pub output: u64,
    /// Cumulative reasoning tokens.
    pub reasoning: u64,
    /// Cumulative USD cost.
    pub usd: f64,
    /// Cumulative USD saved via prompt caching.
    pub saved_usd: f64,
    /// Cache hit ratio of the latest step (`cached / prompt_total`).
    pub last_step_cache_rate: Option<f64>,
    /// Latest prompt + output token footprint (context occupancy estimate).
    pub last_context_prompt: Option<u64>,
    /// Timestamp of `last_context_prompt` in Unix milliseconds.
    pub last_context_prompt_event_ms: Option<f64>,
    /// Reported model context window, if available in the log.
    pub context_max: Option<u64>,
    /// Timestamp of `context_max` in Unix milliseconds.
    pub context_max_event_ms: Option<f64>,
    /// Provenance of `context_max` (`"reported"`, `"local-catalog"`, `"estimated"`).
    pub context_max_source: Option<String>,
    /// Primary tokens/second headline (`avg_decode_tps ?? last_decode_tps ?? avg_e2e_tps`).
    pub tok_per_sec: Option<f64>,
    /// Most recent streaming decode speed (tok/s).
    pub last_decode_tps: Option<f64>,
    /// Session-wide average streaming decode speed (tok/s).
    pub avg_decode_tps: Option<f64>,
    /// Cumulative streaming decode output tokens.
    pub decode_tokens_sum: u64,
    /// Cumulative streaming decode seconds.
    pub decode_sec_sum: f64,
    /// Per-model streaming decode buckets.
    pub by_model_decode: BTreeMap<String, ModelDecodeBucket>,
    /// Session-wide average E2E speed (tok/s).
    pub e2e_tok_per_sec: Option<f64>,
    /// Cumulative E2E output tokens.
    pub e2e_tokens_sum: u64,
    /// Cumulative E2E seconds.
    pub e2e_sec_sum: f64,
    /// Duration of the latest measured step in seconds.
    pub duration_sec: Option<f64>,
    /// Latest event timestamp in Unix milliseconds.
    pub last_event_ms: Option<f64>,
    /// Latest usage event timestamp in Unix milliseconds.
    pub last_usage_event_ms: Option<f64>,
    /// Latest speed sample event timestamp in Unix milliseconds.
    pub last_speed_event_ms: Option<f64>,
    /// True when a new request/turn started after the latest usage record without finishing yet.
    pub has_pending_unfinished_call_after_last_usage: bool,
    /// Individual usage step samples (populated by AGY and Devin readers).
    pub usage_steps: Vec<UsageStepSample>,
}

/// Snapshot of a cached JSONL file cursor for inspection and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailCursorSnapshot {
    /// Filesystem device ID (`0` on non-Unix platforms).
    pub dev: u64,
    /// Filesystem inode number (`0` on non-Unix platforms).
    pub ino: u64,
    /// Total bytes consumed from the file so far.
    pub byte_offset: u64,
    /// Length of currently buffered incomplete trailing line bytes.
    pub pending_bytes: usize,
    /// Number of full resets triggered by truncation/rotation/inode change.
    pub reset_count: u64,
    /// Total incremental bytes read across all `tail_file` calls for this entry.
    pub total_bytes_read: u64,
}

#[derive(Debug, Default)]
struct ParserCursorState {
    // Muse streaming decode window start (microseconds).
    pending_response_created_us: Option<f64>,
    // Codex step timing markers (milliseconds).
    step_input_ready_ms: Option<f64>,
    reasoning_done_ms: Option<f64>,
    last_decode_sec: Option<f64>,
    last_e2e_sec: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct RawStepTokens {
    counts: TokenUsageCounts,
    explicit_model_idx: Option<usize>,
}

#[derive(Debug)]
struct TailFileState {
    format: JsonlFormat,
    dev: u64,
    ino: u64,
    byte_offset: u64,
    pending_line: Vec<u8>,
    overflowing_line: bool,
    summary: UsageSummary,
    parser: ParserCursorState,
    seen_models: Vec<String>,
    explicit_model_idx: Option<usize>,
    raw_steps: Vec<RawStepTokens>,
    pricing_initialized: bool,
    priced_catalog_version: Option<u64>,
    priced_fallback_model: Option<String>,
    last_access_tick: u64,
    reset_count: u64,
    total_bytes_read: u64,
}

impl TailFileState {
    fn new(format: JsonlFormat, dev: u64, ino: u64, fallback_model: Option<&str>) -> Self {
        let summary = UsageSummary {
            model: fallback_model.map(str::to_owned),
            ..UsageSummary::default()
        };
        Self {
            format,
            dev,
            ino,
            byte_offset: 0,
            pending_line: Vec::new(),
            overflowing_line: false,
            summary,
            parser: ParserCursorState::default(),
            seen_models: Vec::new(),
            explicit_model_idx: None,
            raw_steps: Vec::new(),
            pricing_initialized: false,
            priced_catalog_version: None,
            priced_fallback_model: None,
            last_access_tick: 0,
            reset_count: 0,
            total_bytes_read: 0,
        }
    }

    fn reset(&mut self, format: JsonlFormat, dev: u64, ino: u64, fallback_model: Option<&str>) {
        self.format = format;
        self.dev = dev;
        self.ino = ino;
        self.byte_offset = 0;
        self.pending_line.clear();
        self.overflowing_line = false;
        self.summary = UsageSummary {
            model: fallback_model.map(str::to_owned),
            ..UsageSummary::default()
        };
        self.parser = ParserCursorState::default();
        self.seen_models.clear();
        self.explicit_model_idx = None;
        self.raw_steps.clear();
        self.pricing_initialized = false;
        self.priced_catalog_version = None;
        self.priced_fallback_model = None;
        self.reset_count = self.reset_count.saturating_add(1);
    }

    fn intern_explicit_model(&mut self, model: &str) {
        let idx = match self.seen_models.iter().position(|m| m == model) {
            Some(existing) => existing,
            None => {
                let next = self.seen_models.len();
                self.seen_models.push(model.to_owned());
                next
            }
        };
        self.explicit_model_idx = Some(idx);
        self.summary.model = Some(model.to_owned());
    }

    fn current_model_for<'a>(&'a self, fallback_model: Option<&'a str>) -> Option<&'a str> {
        self.explicit_model_idx
            .and_then(|idx| self.seen_models.get(idx).map(String::as_str))
            .or(fallback_model)
    }

    const fn format_provider(&self) -> &'static str {
        match self.format {
            JsonlFormat::Muse => "meta",
            JsonlFormat::Codex => "openai",
        }
    }

    fn pricing_matches(
        &self,
        fallback_model: Option<&str>,
        catalog: Option<&OfficialRateCatalog>,
    ) -> bool {
        self.pricing_initialized
            && self.priced_catalog_version == catalog.map(OfficialRateCatalog::version)
            && self.priced_fallback_model.as_deref() == fallback_model
    }

    fn recompute_all_pricing(
        &mut self,
        fallback_model: Option<&str>,
        catalog: Option<&OfficialRateCatalog>,
    ) {
        if self.explicit_model_idx.is_none() {
            self.summary.model = fallback_model.map(str::to_owned);
        }
        let provider = self.format_provider();
        let mut usd = 0.0_f64;
        let mut saved_usd = 0.0_f64;
        for step in &self.raw_steps {
            let step_model = step
                .explicit_model_idx
                .and_then(|idx| self.seen_models.get(idx).map(String::as_str))
                .or(fallback_model);
            let priced = price_step(catalog, step.counts, step_model, Some(provider));
            usd += priced.usd;
            saved_usd += priced.saved_usd;
        }
        self.summary.usd = usd;
        self.summary.saved_usd = saved_usd;
        self.priced_catalog_version = catalog.map(OfficialRateCatalog::version);
        self.priced_fallback_model = fallback_model.map(str::to_owned);
        self.pricing_initialized = true;
    }

    fn price_new_steps(
        &mut self,
        prev_len: usize,
        fallback_model: Option<&str>,
        catalog: Option<&OfficialRateCatalog>,
    ) {
        let provider = self.format_provider();
        for step in &self.raw_steps[prev_len..] {
            let step_model = step
                .explicit_model_idx
                .and_then(|idx| self.seen_models.get(idx).map(String::as_str))
                .or(fallback_model);
            let priced = price_step(catalog, step.counts, step_model, Some(provider));
            self.summary.usd += priced.usd;
            self.summary.saved_usd += priced.saved_usd;
        }
    }
}

/// Incremental JSONL tailer caching `(dev, ino, byte_offset)` and cumulative [`UsageSummary`] per file.
#[derive(Debug)]
pub struct IncrementalJsonlTailer {
    entries: HashMap<PathBuf, TailFileState>,
    max_entries: usize,
    access_tick: u64,
}

impl Default for IncrementalJsonlTailer {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_CACHED_FILES)
    }
}

impl IncrementalJsonlTailer {
    /// Creates a tailer with a maximum LRU cache capacity.
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: max_entries.max(1),
            access_tick: 0,
        }
    }

    /// Number of currently cached file cursors.
    #[must_use]
    pub fn cached_file_count(&self) -> usize {
        self.entries.len()
    }

    /// Returns a snapshot of the cursor state for `path`, if cached.
    #[must_use]
    pub fn cursor_snapshot(&self, path: impl AsRef<Path>) -> Option<TailCursorSnapshot> {
        self.entries
            .get(path.as_ref())
            .map(|st| TailCursorSnapshot {
                dev: st.dev,
                ino: st.ino,
                byte_offset: st.byte_offset,
                pending_bytes: st.pending_line.len(),
                reset_count: st.reset_count,
                total_bytes_read: st.total_bytes_read,
            })
    }

    /// Removes a specific file from the cursor cache.
    pub fn invalidate(&mut self, path: impl AsRef<Path>) {
        self.entries.remove(path.as_ref());
    }

    /// Clears all cached file cursors.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Incrementally reads new bytes from a Muse or Codex JSONL file and updates its [`UsageSummary`].
    ///
    /// Recomputes step pricing in memory whenever `catalog` version or `fallback_model` changes,
    /// without mixing stale rates or re-reading unchanged bytes from disk.
    /// Returns `Ok(None)` when the file does not exist.
    pub fn tail_file(
        &mut self,
        path: impl AsRef<Path>,
        format: JsonlFormat,
        fallback_model: Option<&str>,
        catalog: Option<&OfficialRateCatalog>,
    ) -> T3Result<Option<UsageSummary>> {
        let path_ref = path.as_ref();
        let meta = match fs::metadata(path_ref) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.entries.remove(path_ref);
                return Ok(None);
            }
            Err(err) => return Err(err.into()),
        };

        self.tail_with_opener(path_ref, &meta, format, fallback_model, catalog, || {
            File::open(path_ref).map_err(T3Error::from)
        })
    }

    /// Incrementally reads a JSONL file anchored inside `guard`, opening via
    /// [`SafePathGuard::open_regular_nofollow`] to prevent symlink escapes and TOCTOU races.
    ///
    /// Returns `Ok(None)` when the file does not exist.
    pub fn tail_file_in_guard(
        &mut self,
        guard: &SafePathGuard,
        path: impl AsRef<Path>,
        format: JsonlFormat,
        fallback_model: Option<&str>,
        catalog: Option<&OfficialRateCatalog>,
    ) -> T3Result<Option<UsageSummary>> {
        let path_ref = path.as_ref();
        let file = match guard.open_regular_nofollow(path_ref) {
            Ok(f) => f,
            Err(T3Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                self.entries.remove(path_ref);
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        let meta = file.metadata()?;
        let mut opened = Some(file);
        self.tail_with_opener(path_ref, &meta, format, fallback_model, catalog, || {
            opened
                .take()
                .ok_or_else(|| T3Error::Other("guarded file already consumed".to_owned()))
        })
    }

    fn tail_with_opener<F>(
        &mut self,
        path_ref: &Path,
        meta: &fs::Metadata,
        format: JsonlFormat,
        fallback_model: Option<&str>,
        catalog: Option<&OfficialRateCatalog>,
        mut open_file: F,
    ) -> T3Result<Option<UsageSummary>>
    where
        F: FnMut() -> T3Result<File>,
    {
        let (dev, ino) = file_identity(meta);
        let file_len = meta.len();

        self.access_tick = self.access_tick.saturating_add(1);
        let tick = self.access_tick;

        if !self.entries.contains_key(path_ref) {
            self.evict_if_full();
            self.entries.insert(
                path_ref.to_path_buf(),
                TailFileState::new(format, dev, ino, fallback_model),
            );
        }

        let Some(state) = self.entries.get_mut(path_ref) else {
            return Ok(None);
        };
        state.last_access_tick = tick;

        let needs_reset = state.format != format
            || state.dev != dev
            || state.ino != ino
            || file_len < state.byte_offset;

        if needs_reset {
            state.reset(format, dev, ino, fallback_model);
        } else if file_len == state.byte_offset {
            if !state.pricing_matches(fallback_model, catalog) {
                state.recompute_all_pricing(fallback_model, catalog);
            }
            return Ok(Some(state.summary.clone()));
        }

        let prev_step_count = state.raw_steps.len();
        let pricing_unchanged = state.pricing_matches(fallback_model, catalog);

        let mut file = open_file()?;
        if state.byte_offset > 0 {
            file.seek(SeekFrom::Start(state.byte_offset))?;
        }

        let mut chunk = vec![0_u8; READ_CHUNK_BYTES];
        loop {
            let n = file.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            state.byte_offset = state.byte_offset.saturating_add(n as u64);
            state.total_bytes_read = state.total_bytes_read.saturating_add(n as u64);
            consume_bytes(state, &chunk[..n], fallback_model);
        }

        if pricing_unchanged {
            state.price_new_steps(prev_step_count, fallback_model, catalog);
        } else {
            state.recompute_all_pricing(fallback_model, catalog);
        }

        finalize_computed_metrics(state);
        Ok(Some(state.summary.clone()))
    }

    fn evict_if_full(&mut self) {
        if self.entries.len() < self.max_entries {
            return;
        }
        let oldest_key = self
            .entries
            .iter()
            .min_by_key(|(_, st)| st.last_access_tick)
            .map(|(k, _)| k.clone());
        if let Some(key) = oldest_key {
            self.entries.remove(&key);
        }
    }
}

fn file_identity(meta: &fs::Metadata) -> (u64, u64) {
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

fn consume_bytes(state: &mut TailFileState, data: &[u8], fallback_model: Option<&str>) {
    let mut start = 0_usize;
    while start < data.len() {
        if let Some(rel_nl) = data[start..].iter().position(|&b| b == b'\n') {
            let segment = &data[start..start + rel_nl];
            start += rel_nl + 1;

            if state.overflowing_line {
                state.overflowing_line = false;
                state.pending_line.clear();
                continue;
            }

            if state.pending_line.is_empty() {
                let line_bytes = strip_trailing_cr(segment);
                dispatch_line_bytes(state, line_bytes, fallback_model);
            } else {
                if state.pending_line.len().saturating_add(segment.len()) <= MAX_JSONL_LINE_BYTES {
                    state.pending_line.extend_from_slice(segment);
                    let owned = std::mem::take(&mut state.pending_line);
                    let line_bytes = strip_trailing_cr(&owned);
                    dispatch_line_bytes(state, line_bytes, fallback_model);
                } else {
                    state.pending_line.clear();
                }
            }
        } else {
            let tail = &data[start..];
            if !state.overflowing_line {
                if state.pending_line.len().saturating_add(tail.len()) > MAX_JSONL_LINE_BYTES {
                    state.pending_line.clear();
                    state.overflowing_line = true;
                } else {
                    state.pending_line.extend_from_slice(tail);
                }
            }
            break;
        }
    }
}

fn strip_trailing_cr(bytes: &[u8]) -> &[u8] {
    match bytes.strip_suffix(b"\r") {
        Some(stripped) => stripped,
        None => bytes,
    }
}

fn dispatch_line_bytes(state: &mut TailFileState, line_bytes: &[u8], fallback_model: Option<&str>) {
    if line_bytes.is_empty() {
        return;
    }
    let line_cow = String::from_utf8_lossy(line_bytes);
    let line = line_cow.as_ref();
    if line.is_empty() {
        return;
    }
    match state.format {
        JsonlFormat::Muse => apply_muse_line(state, line, fallback_model),
        JsonlFormat::Codex => apply_codex_line(state, line, fallback_model),
    }
}

fn apply_muse_line(state: &mut TailFileState, line: &str, fallback_model: Option<&str>) {
    let Ok(rec) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let Some(evt) = rec.get("payload").and_then(|p| p.get("event")) else {
        return;
    };
    let recorded_at = rec.get("recorded_at").and_then(json_finite_f64);
    let event_ms = recorded_at.and_then(|us| {
        let ms = us / 1_000.0;
        if ms >= EPOCH_2000_MS { Some(ms) } else { None }
    });
    if let Some(ms) = event_ms {
        state.summary.last_event_ms = Some(ms);
    }

    let kind = evt.get("kind").and_then(Value::as_str).unwrap_or("");
    match kind {
        "model_response_created" => {
            state.summary.has_pending_unfinished_call_after_last_usage = true;
            state.parser.pending_response_created_us = recorded_at;
        }
        "turn_started" | "turn_start" | "request_started" => {
            state.summary.has_pending_unfinished_call_after_last_usage = true;
        }
        "model_completed" => {
            // Supersede prior step metrics even when this call lacks usage or decode samples.
            state.summary.last_decode_tps = None;
            state.parser.last_decode_sec = None;
            state.summary.last_step_cache_rate = None;
            state.summary.last_speed_event_ms = None;
            state.summary.last_usage_event_ms = None;
            state.summary.has_pending_unfinished_call_after_last_usage = false;

            let Some(u) = evt.get("usage").and_then(Value::as_object) else {
                state.parser.pending_response_created_us = None;
                return;
            };

            let input_total = json_nonneg_u64(u.get("input_tokens"));
            let cache_read_raw = u
                .get("cache_read_tokens")
                .or_else(|| u.get("cached_tokens"));
            let cache_read = json_nonneg_u64(cache_read_raw).min(input_total);
            let cache_write =
                json_nonneg_u64(u.get("cache_write_tokens")).min(input_total - cache_read);
            let uncached = input_total.saturating_sub(cache_read + cache_write);
            let output = json_nonneg_u64(u.get("output_tokens"));
            let reasoning = json_nonneg_u64(u.get("reasoning_tokens")).min(output);

            let evt_model = evt.get("model").and_then(|m| {
                if let Some(s) = m.as_str() {
                    if s.is_empty() { None } else { Some(s) }
                } else {
                    m.get("model_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                }
            });
            if let Some(m) = evt_model {
                state.intern_explicit_model(m);
            }

            if input_total.saturating_add(output) == 0 {
                state.parser.pending_response_created_us = None;
                return;
            }

            state.summary.step_count = state.summary.step_count.saturating_add(1);
            state.summary.last_usage_event_ms = event_ms;
            state.summary.uncached = state.summary.uncached.saturating_add(uncached);
            state.summary.cached = state.summary.cached.saturating_add(cache_read);
            state.summary.cache_write = state.summary.cache_write.saturating_add(cache_write);
            state.summary.output = state.summary.output.saturating_add(output);
            state.summary.reasoning = state.summary.reasoning.saturating_add(reasoning);

            state.raw_steps.push(RawStepTokens {
                counts: TokenUsageCounts {
                    uncached,
                    cached: cache_read,
                    cache_write,
                    output,
                },
                explicit_model_idx: state.explicit_model_idx,
            });

            if input_total > 0 {
                state.summary.last_step_cache_rate =
                    Some((cache_read as f64) / (input_total as f64));
                state.summary.last_context_prompt = Some(input_total.saturating_add(output));
            }

            // Pure streaming decode window: model_response_created -> model_completed.
            if let (Some(created_us), Some(done_us)) =
                (state.parser.pending_response_created_us, recorded_at)
                && output >= 20
            {
                let dec_sec = (done_us - created_us) / 1_000_000.0;
                if dec_sec >= 0.12 && (output as f64) / dec_sec <= 1_200.0 {
                    state.summary.decode_tokens_sum =
                        state.summary.decode_tokens_sum.saturating_add(output);
                    state.summary.decode_sec_sum += dec_sec;
                    if let Some(model_key) =
                        state.current_model_for(fallback_model).map(str::to_owned)
                    {
                        let bucket = state.summary.by_model_decode.entry(model_key).or_default();
                        bucket.tok = bucket.tok.saturating_add(output);
                        bucket.sec += dec_sec;
                    }
                    state.summary.last_decode_tps = Some((output as f64) / dec_sec);
                    state.parser.last_decode_sec = Some(dec_sec);
                    state.summary.last_speed_event_ms = event_ms;
                }
            }

            if let Some(dur_ms) = evt.get("duration_ms").and_then(json_finite_f64)
                && dur_ms > 50.0
                && output > 0
            {
                state.summary.e2e_tokens_sum = state.summary.e2e_tokens_sum.saturating_add(output);
                state.summary.e2e_sec_sum += dur_ms / 1_000.0;
            }

            state.parser.pending_response_created_us = None;
        }
        _ => {}
    }
}

fn apply_codex_line(state: &mut TailFileState, line: &str, fallback_model: Option<&str>) {
    let Ok(rec) = serde_json::from_str::<Value>(line) else {
        return;
    };

    let ts_ms = rec
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_iso8601_ms);
    let event_ms = ts_ms.filter(|&ms| ms >= EPOCH_2000_MS);
    if let Some(ms) = event_ms {
        state.summary.last_event_ms = Some(ms);
    }

    let rec_type = rec.get("type").and_then(Value::as_str).unwrap_or("");
    let payload = rec.get("payload");
    let p_type = payload
        .and_then(|p| p.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let is_start_signal = rec_type == "model_response_created"
        || (rec_type == "event_msg"
            && matches!(
                p_type,
                "model_response_created"
                    | "task_started"
                    | "turn_started"
                    | "turn_start"
                    | "request_started"
            ))
        || (rec_type == "response_item"
            && p_type == "message"
            && payload.and_then(|p| p.get("role")).and_then(Value::as_str) == Some("user"));

    if is_start_signal {
        state.summary.has_pending_unfinished_call_after_last_usage = true;
        state.parser.step_input_ready_ms = ts_ms;
        state.parser.reasoning_done_ms = None;
    }

    if let Some(m) = payload
        .and_then(|p| p.get("thread_settings"))
        .and_then(|ts| ts.get("model"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        state.intern_explicit_model(m);
    } else if let Some(m) = payload
        .and_then(|p| p.get("model"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        state.intern_explicit_model(m);
    }

    if rec_type == "event_msg" && p_type == "token_count" {
        let reported_max = payload
            .and_then(|p| p.get("info"))
            .and_then(|i| i.get("model_context_window"))
            .and_then(json_positive_u64);
        if let Some(max_ctx) = reported_max {
            state.summary.context_max = Some(max_ctx);
            state.summary.context_max_event_ms = event_ms;
            state.summary.context_max_source = Some("reported".to_owned());
        }
    }

    let is_input_ready = (rec_type == "event_msg"
        && payload
            .and_then(|p| p.get("item"))
            .and_then(|i| i.get("type"))
            .and_then(Value::as_str)
            == Some("UserMessage"))
        || (rec_type == "response_item"
            && matches!(p_type, "custom_tool_call_output" | "function_call_output"));

    if is_input_ready {
        state.parser.step_input_ready_ms = ts_ms;
        state.parser.reasoning_done_ms = None;
        state.summary.has_pending_unfinished_call_after_last_usage = true;
    } else if rec_type == "response_item" && p_type == "reasoning" {
        state.parser.reasoning_done_ms = ts_ms;
    } else if rec_type == "token_usage_record" {
        // Supersede previous turn samples first so empty/short turns cannot leak stale metrics.
        state.summary.last_decode_tps = None;
        state.parser.last_decode_sec = None;
        state.parser.last_e2e_sec = None;
        state.summary.last_step_cache_rate = None;
        state.summary.last_usage_event_ms = None;
        state.summary.last_speed_event_ms = None;
        state.summary.has_pending_unfinished_call_after_last_usage = false;

        let Some(u) = payload
            .and_then(|p| p.get("usage"))
            .and_then(Value::as_object)
        else {
            state.summary.step_count = state.summary.step_count.saturating_add(1);
            state.parser.step_input_ready_ms = ts_ms;
            state.parser.reasoning_done_ms = None;
            return;
        };

        let inp = json_nonneg_u64(u.get("input_tokens"));
        let cr = json_nonneg_u64(u.get("cached_input_tokens")).min(inp);
        let cw = json_nonneg_u64(u.get("cache_write_input_tokens")).min(inp - cr);
        let uncached = inp.saturating_sub(cr + cw);
        let out = json_nonneg_u64(u.get("output_tokens"));
        let reas = json_nonneg_u64(u.get("reasoning_output_tokens")).min(out);

        if inp.saturating_add(out) == 0 {
            state.summary.step_count = state.summary.step_count.saturating_add(1);
            state.parser.step_input_ready_ms = ts_ms;
            state.parser.reasoning_done_ms = None;
            return;
        }

        state.summary.step_count = state.summary.step_count.saturating_add(1);
        state.summary.last_usage_event_ms = event_ms;
        state.summary.uncached = state.summary.uncached.saturating_add(uncached);
        state.summary.cached = state.summary.cached.saturating_add(cr);
        state.summary.cache_write = state.summary.cache_write.saturating_add(cw);
        state.summary.output = state.summary.output.saturating_add(out);
        state.summary.reasoning = state.summary.reasoning.saturating_add(reas);

        state.raw_steps.push(RawStepTokens {
            counts: TokenUsageCounts {
                uncached,
                cached: cr,
                cache_write: cw,
                output: out,
            },
            explicit_model_idx: state.explicit_model_idx,
        });

        if inp > 0 {
            state.summary.last_step_cache_rate = Some((cr as f64) / (inp as f64));
            state.summary.last_context_prompt = Some(inp.saturating_add(out));
            state.summary.last_context_prompt_event_ms = event_ms;
        }

        if let (Some(now_ms), Some(ready_ms)) = (ts_ms, state.parser.step_input_ready_ms)
            && now_ms > ready_ms + 50.0
            && out > 0
        {
            let e2e_sec = (now_ms - ready_ms) / 1_000.0;
            state.summary.e2e_tokens_sum = state.summary.e2e_tokens_sum.saturating_add(out);
            state.summary.e2e_sec_sum += e2e_sec;
            state.parser.last_e2e_sec = Some(e2e_sec);
        }

        let vis_out = out.saturating_sub(reas);
        if let (Some(now_ms), Some(reas_ms)) = (ts_ms, state.parser.reasoning_done_ms)
            && now_ms > reas_ms + 80.0
            && vis_out >= 15
        {
            let d_sec = (now_ms - reas_ms) / 1_000.0;
            if (vis_out as f64) / d_sec <= 1_500.0 {
                state.summary.decode_tokens_sum =
                    state.summary.decode_tokens_sum.saturating_add(vis_out);
                state.summary.decode_sec_sum += d_sec;
                state.parser.last_decode_sec = Some(d_sec);
                if let Some(model_key) = state.current_model_for(fallback_model).map(str::to_owned)
                {
                    let bucket = state.summary.by_model_decode.entry(model_key).or_default();
                    bucket.tok = bucket.tok.saturating_add(vis_out);
                    bucket.sec += d_sec;
                }
                state.summary.last_decode_tps = Some((vis_out as f64) / d_sec);
                state.summary.last_speed_event_ms = event_ms;
            }
        }

        state.parser.step_input_ready_ms = ts_ms;
        state.parser.reasoning_done_ms = None;
    }
}

fn finalize_computed_metrics(state: &mut TailFileState) {
    let min_decode_sec = match state.format {
        JsonlFormat::Muse => 0.05,
        JsonlFormat::Codex => 0.1,
    };
    let avg_decode_tps = if state.summary.decode_sec_sum > min_decode_sec {
        Some((state.summary.decode_tokens_sum as f64) / state.summary.decode_sec_sum)
    } else {
        None
    };
    let avg_e2e_tps = if state.summary.e2e_sec_sum > 0.1 {
        Some((state.summary.e2e_tokens_sum as f64) / state.summary.e2e_sec_sum)
    } else {
        None
    };

    state.summary.avg_decode_tps = avg_decode_tps;
    state.summary.e2e_tok_per_sec = avg_e2e_tps;
    state.summary.tok_per_sec = avg_decode_tps
        .or(state.summary.last_decode_tps)
        .or(avg_e2e_tps);
    state.summary.duration_sec = match state.format {
        JsonlFormat::Muse => state.parser.last_decode_sec,
        JsonlFormat::Codex => state.parser.last_decode_sec.or(state.parser.last_e2e_sec),
    };
}

fn json_finite_f64(v: &Value) -> Option<f64> {
    let f = v.as_f64()?;
    if f.is_finite() { Some(f) } else { None }
}

fn json_nonneg_u64(v: Option<&Value>) -> u64 {
    let Some(val) = v else {
        return 0;
    };
    if let Some(u) = val.as_u64() {
        return u;
    }
    if let Some(i) = val.as_i64() {
        return if i > 0 { i as u64 } else { 0 };
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f > 0.0
    {
        return f.trunc() as u64;
    }
    0
}

fn json_positive_u64(v: &Value) -> Option<u64> {
    let n = json_nonneg_u64(Some(v));
    if n > 0 { Some(n) } else { None }
}

/// Parses RFC 3339 / ISO 8601 timestamps (with optional fractional seconds and timezone offset)
/// into Unix epoch milliseconds without external date/time dependencies.
#[must_use]
pub fn parse_iso8601_ms(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }

    let year = s.get(0..4)?.parse::<i64>().ok()?;
    let month = s.get(5..7)?.parse::<u32>().ok()?;
    let day = s.get(8..10)?.parse::<u32>().ok()?;
    let hour = s.get(11..13)?.parse::<u32>().ok()?;
    let minute = s.get(14..16)?.parse::<u32>().ok()?;
    let second = s.get(17..19)?.parse::<u32>().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut idx = 19_usize;
    let mut millis_frac = 0.0_f64;

    if bytes.get(idx) == Some(&b'.') {
        idx += 1;
        let frac_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == frac_start {
            return None;
        }
        let frac_str = s.get(frac_start..idx)?;
        let scale = 10_f64.powi(i32::try_from(frac_str.len().min(9)).ok()?);
        let prefix = frac_str.get(..frac_str.len().min(9))?;
        let frac_num = prefix.parse::<u64>().ok()?;
        millis_frac = ((frac_num as f64) / scale) * 1_000.0;
    }

    let tz_offset_sec: i64 = if idx >= bytes.len() {
        0
    } else if matches!(bytes[idx], b'Z' | b'z') {
        idx += 1;
        if idx != bytes.len() {
            return None;
        }
        0
    } else if matches!(bytes[idx], b'+' | b'-') {
        let sign = if bytes[idx] == b'+' { 1_i64 } else { -1_i64 };
        let rest = s.get(idx + 1..)?;
        let (tz_h, tz_m) = if rest.len() == 5 && rest.as_bytes().get(2) == Some(&b':') {
            (
                rest.get(0..2)?.parse::<i64>().ok()?,
                rest.get(3..5)?.parse::<i64>().ok()?,
            )
        } else if rest.len() == 4 {
            (
                rest.get(0..2)?.parse::<i64>().ok()?,
                rest.get(2..4)?.parse::<i64>().ok()?,
            )
        } else {
            return None;
        };
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        sign * (tz_h * 3_600 + tz_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, i64::from(month), i64::from(day));
    let total_sec = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(tz_offset_sec)?;

    Some((total_sec as f64) * 1_000.0 + millis_frac)
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m_adj = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "t3-tel-jsonl-{label}-{}-{nanos}.jsonl",
            std::process::id()
        ))
    }

    #[test]
    fn incremental_muse_tail_handles_append_partial_line_and_truncation() -> T3Result<()> {
        let path = unique_temp_path("muse");
        let line1 = concat!(
            r#"{"recorded_at":1760000000000000,"payload":{"event":{"kind":"model_response_created"}}}"#,
            "\n",
            r#"{"recorded_at":1760000002000000,"payload":{"event":{"kind":"model_completed","model":{"model_id":"muse-ember-1.1"},"duration_ms":2000,"usage":{"input_tokens":1000,"cache_read_tokens":700,"cache_write_tokens":100,"output_tokens":200,"reasoning_tokens":50}}}}"#,
            "\n"
        );
        // Deliberately write a half-finished second event without trailing '\n'.
        let half_line_a = r#"{"recorded_at":1760000005000000,"payload":{"event":{"kind":"model_completed","model":"muse-ember-1.1","usage":{"input_tokens":500,"cached_tokens":"#;
        let half_line_b = "300,\"output_tokens\":100}}}}\n";

        fs::write(&path, format!("{line1}{half_line_a}"))?;

        let mut tailer = IncrementalJsonlTailer::default();
        let first = tailer
            .tail_file(&path, JsonlFormat::Muse, None, None)?
            .ok_or_else(|| t3_core::T3Error::Other("missing summary".to_owned()))?;
        assert_eq!(first.step_count, 1);
        assert_eq!(first.uncached, 200);
        assert_eq!(first.cached, 700);
        assert_eq!(first.cache_write, 100);
        assert_eq!(first.output, 200);
        assert_eq!(first.reasoning, 50);
        assert_eq!(first.model.as_deref(), Some("muse-ember-1.1"));
        assert_eq!(first.last_decode_tps, Some(100.0));

        let snap1 = tailer
            .cursor_snapshot(&path)
            .ok_or_else(|| t3_core::T3Error::Other("missing cursor".to_owned()))?;
        assert_eq!(snap1.pending_bytes, half_line_a.len());
        let bytes_after_first = snap1.total_bytes_read;

        // Append the rest of the half-written line — tailer must read ONLY delta bytes and recover the line.
        {
            let mut f = fs::OpenOptions::new().append(true).open(&path)?;
            f.write_all(half_line_b.as_bytes())?;
        }
        let second = tailer
            .tail_file(&path, JsonlFormat::Muse, None, None)?
            .ok_or_else(|| t3_core::T3Error::Other("missing summary 2".to_owned()))?;
        assert_eq!(second.step_count, 2);
        assert_eq!(second.uncached, 400);
        assert_eq!(second.cached, 1000);
        assert_eq!(second.output, 300);

        let snap2 = tailer
            .cursor_snapshot(&path)
            .ok_or_else(|| t3_core::T3Error::Other("missing cursor 2".to_owned()))?;
        assert_eq!(snap2.pending_bytes, 0);
        assert_eq!(
            snap2.total_bytes_read - bytes_after_first,
            half_line_b.len() as u64
        );
        assert_eq!(snap2.reset_count, 0);

        // Truncate file to a smaller single-step log — tailer must detect truncation and reset cleanly.
        let truncated = concat!(
            r#"{"recorded_at":1760000010000000,"payload":{"event":{"kind":"model_completed","model":"muse-wonder-1.0","usage":{"input_tokens":50,"output_tokens":25}}}}"#,
            "\n"
        );
        fs::write(&path, truncated)?;
        let third = tailer
            .tail_file(&path, JsonlFormat::Muse, None, None)?
            .ok_or_else(|| t3_core::T3Error::Other("missing summary 3".to_owned()))?;
        assert_eq!(third.step_count, 1);
        assert_eq!(third.uncached, 50);
        assert_eq!(third.output, 25);
        assert_eq!(third.model.as_deref(), Some("muse-wonder-1.0"));
        let snap3 = tailer
            .cursor_snapshot(&path)
            .ok_or_else(|| t3_core::T3Error::Other("missing cursor 3".to_owned()))?;
        assert_eq!(snap3.reset_count, 1);

        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn codex_tail_parses_context_window_and_token_usage_records() -> T3Result<()> {
        let path = unique_temp_path("codex");
        let content = concat!(
            r#"{"timestamp":"2026-11-16T10:00:00.000Z","type":"event_msg","payload":{"type":"task_started","thread_settings":{"model":"gpt-6.2-sol"}}}"#,
            "\n",
            r#"{"timestamp":"2026-11-16T10:00:00.500Z","type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":400000}}}"#,
            "\n",
            r#"{"timestamp":"2026-11-16T10:00:01.000Z","type":"response_item","payload":{"type":"reasoning"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-16T10:00:02.000Z","type":"token_usage_record","payload":{"usage":{"input_tokens":10000,"cached_input_tokens":8000,"cache_write_input_tokens":0,"output_tokens":250,"reasoning_output_tokens":50}}}"#,
            "\n"
        );
        fs::write(&path, content)?;

        let mut tailer = IncrementalJsonlTailer::default();
        let summary = tailer
            .tail_file(&path, JsonlFormat::Codex, None, None)?
            .ok_or_else(|| t3_core::T3Error::Other("missing codex summary".to_owned()))?;

        assert_eq!(summary.step_count, 1);
        assert_eq!(summary.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(summary.context_max, Some(400_000));
        assert_eq!(summary.context_max_source.as_deref(), Some("reported"));
        assert_eq!(summary.uncached, 2_000);
        assert_eq!(summary.cached, 8_000);
        assert_eq!(summary.output, 250);
        assert_eq!(summary.reasoning, 50);
        assert_eq!(summary.last_context_prompt, Some(10_250));
        // Visible output = 200 over 1.0s => 200 tok/s
        assert_eq!(summary.last_decode_tps, Some(200.0));
        assert!(!summary.has_pending_unfinished_call_after_last_usage);

        let _ = fs::remove_file(&path);
        Ok(())
    }

    #[test]
    fn iso8601_parser_handles_utc_fractional_and_offsets() {
        let utc = parse_iso8601_ms("2026-11-16T10:00:00.250Z");
        let plus8 = parse_iso8601_ms("2026-11-16T18:00:00.250+08:00");
        assert!(utc.is_some());
        assert_eq!(utc, plus8);
        assert_eq!(parse_iso8601_ms("not-a-timestamp"), None);
    }

    #[test]
    fn rotation_with_new_inode_resets_cursor_even_if_larger() -> T3Result<()> {
        let path = unique_temp_path("rotate");
        let rotated_tmp = unique_temp_path("rotate-new");
        let v1 = concat!(
            r#"{"recorded_at":1760000000000000,"payload":{"event":{"kind":"model_completed","model":"muse-ember-1.1","usage":{"input_tokens":100,"output_tokens":10}}}}"#,
            "\n"
        );
        fs::write(&path, v1)?;

        let mut tailer = IncrementalJsonlTailer::default();
        let s1 = tailer
            .tail_file(&path, JsonlFormat::Muse, None, None)?
            .ok_or_else(|| t3_core::T3Error::Other("missing s1".to_owned()))?;
        assert_eq!(s1.uncached, 100);

        // Write a LARGER replacement file to a new inode and atomically rename over `path`.
        let v2 = concat!(
            r#"{"recorded_at":1760000001000000,"payload":{"event":{"kind":"model_completed","model":"muse-ember-1.1","usage":{"input_tokens":400,"output_tokens":40}}}}"#,
            "\n",
            r#"{"recorded_at":1760000002000000,"payload":{"event":{"kind":"model_completed","model":"muse-ember-1.1","usage":{"input_tokens":500,"output_tokens":50}}}}"#,
            "\n"
        );
        fs::write(&rotated_tmp, v2)?;
        fs::rename(&rotated_tmp, &path)?;

        let s2 = tailer
            .tail_file(&path, JsonlFormat::Muse, None, None)?
            .ok_or_else(|| t3_core::T3Error::Other("missing s2".to_owned()))?;
        assert_eq!(s2.step_count, 2);
        assert_eq!(s2.uncached, 900);
        assert_eq!(s2.output, 90);
        let snap = tailer
            .cursor_snapshot(&path)
            .ok_or_else(|| t3_core::T3Error::Other("missing snap".to_owned()))?;
        assert_eq!(snap.reset_count, 1);

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&rotated_tmp);
        Ok(())
    }

    #[test]
    fn rate_catalog_refresh_and_fallback_model_change_reprice_all_steps_without_stale_mix()
    -> T3Result<()> {
        let path = unique_temp_path("reprice");
        let step1 = concat!(
            r#"{"recorded_at":1760000000000000,"payload":{"event":{"kind":"model_completed","model":"custom-model-a","usage":{"input_tokens":1000000,"cache_read_tokens":0,"output_tokens":1000000}}}}"#,
            "\n"
        );
        fs::write(&path, step1)?;

        let cat_v1 = OfficialRateCatalog::from_json_str(
            r#"{
                "custom-model-a": {
                    "input_cost_per_token": 0.000001,
                    "output_cost_per_token": 0.000002
                }
            }"#,
        )?;
        let cat_v2 = OfficialRateCatalog::from_json_str(
            r#"{
                "custom-model-a": {
                    "input_cost_per_token": 0.000010,
                    "output_cost_per_token": 0.000020
                }
            }"#,
        )?;

        let mut tailer = IncrementalJsonlTailer::default();
        let s1 = tailer
            .tail_file(&path, JsonlFormat::Muse, None, Some(&cat_v1))?
            .ok_or_else(|| T3Error::Other("missing s1".to_owned()))?;
        // 1M * $1/1M + 1M * $2/1M = $3.0
        assert!((s1.usd - 3.0).abs() < 1e-9);
        let bytes_after_s1 = tailer
            .cursor_snapshot(&path)
            .ok_or_else(|| T3Error::Other("missing cursor".to_owned()))?
            .total_bytes_read;

        // Refresh catalog without appending bytes: MUST recompute to $30.0 in memory (0 extra disk reads).
        let s2 = tailer
            .tail_file(&path, JsonlFormat::Muse, None, Some(&cat_v2))?
            .ok_or_else(|| T3Error::Other("missing s2".to_owned()))?;
        assert!((s2.usd - 30.0).abs() < 1e-9);
        let snap2 = tailer
            .cursor_snapshot(&path)
            .ok_or_else(|| T3Error::Other("missing cursor 2".to_owned()))?;
        assert_eq!(snap2.total_bytes_read, bytes_after_s1);
        assert_eq!(snap2.reset_count, 0);

        // Append a second identical step under catalog v2: total MUST be $60.0 (never $3 + $30 = $33).
        {
            let mut f = fs::OpenOptions::new().append(true).open(&path)?;
            f.write_all(step1.as_bytes())?;
        }
        let s3 = tailer
            .tail_file(&path, JsonlFormat::Muse, None, Some(&cat_v2))?
            .ok_or_else(|| T3Error::Other("missing s3".to_owned()))?;
        assert_eq!(s3.step_count, 2);
        assert!((s3.usd - 60.0).abs() < 1e-9);

        // Now test fallback_model change on a file without an explicit model field.
        let path_fb = unique_temp_path("reprice-fb");
        let no_model_step = concat!(
            r#"{"recorded_at":1760000000000000,"payload":{"event":{"kind":"model_completed","usage":{"input_tokens":1000000,"output_tokens":0}}}}"#,
            "\n"
        );
        fs::write(&path_fb, no_model_step)?;
        let fb1 = tailer
            .tail_file(&path_fb, JsonlFormat::Muse, Some("muse-ember-1.1"), None)?
            .ok_or_else(|| T3Error::Other("missing fb1".to_owned()))?;
        assert!((fb1.usd - 0.1).abs() < 1e-9);
        assert_eq!(fb1.model.as_deref(), Some("muse-ember-1.1"));

        let fb2 = tailer
            .tail_file(&path_fb, JsonlFormat::Muse, Some("muse-wonder-1.0"), None)?
            .ok_or_else(|| T3Error::Other("missing fb2".to_owned()))?;
        assert!((fb2.usd - 5.4).abs() < 1e-9);
        assert_eq!(fb2.model.as_deref(), Some("muse-wonder-1.0"));

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&path_fb);
        Ok(())
    }
}
