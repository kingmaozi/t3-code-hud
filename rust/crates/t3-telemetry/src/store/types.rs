//! Public snapshot types and internal row/aggregation models for telemetry store.

use super::TaskRuntime;
use super::task_runtime::TurnTiming;
use crate::jsonl_tail::UsageSummary;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Summary of a project row from `projection_projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    /// Project identifier.
    pub project_id: String,
    /// Human-readable project title.
    pub title: String,
    /// Project workspace root directory.
    pub workspace_root: String,
    /// Last updated timestamp string, if present.
    pub updated_at: Option<String>,
}

/// Summary of a subagent row from `orchestration_v2_projection_subagents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentSummary {
    /// Subagent identifier.
    pub subagent_id: Option<String>,
    /// Parent run identifier.
    pub run_id: Option<String>,
    /// Delegated child thread identifier, if app-owned.
    pub child_thread_id: Option<String>,
    /// Provider driver name.
    pub driver: Option<String>,
    /// Current status string.
    pub status: Option<String>,
    /// Start timestamp.
    pub started_at: Option<String>,
    /// Completion timestamp.
    pub completed_at: Option<String>,
}

/// Structured thread telemetry snapshot returned by [`super::TelemetryAggregator::aggregate_thread`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTelemetrySnapshot {
    /// `true` when a thread was located and aggregated; `false` for missing DB / missing thread.
    pub ok: bool,
    /// Resolved T3 thread ID.
    pub thread_id: Option<String>,
    /// Associated project ID.
    pub project_id: Option<String>,
    /// Associated project title.
    pub project_title: Option<String>,
    /// Local repository or worktree path if it exists on disk.
    pub repo_path: Option<String>,
    /// Git branch recorded on the thread payload, if any.
    pub branch: Option<String>,
    /// Thread title.
    pub title: Option<String>,
    /// Attribution source (`"native"`, `"sqlite-fallback"`, or `"empty"`).
    pub source: String,
    /// Effective provider/driver identifier.
    pub provider: Option<String>,
    /// Effective model identifier.
    pub model: Option<String>,
    /// Whether the latest turn or active provider session is running.
    pub is_running: bool,
    /// Canonical provider turn and alternate identities for live sampling.
    #[serde(default)]
    pub active_turn_ids: Vec<String>,
    #[serde(default)]
    pub active_turn_id: Option<String>,
    /// The session has started but no active turn has been projected yet.
    #[serde(default)]
    pub running_without_active_turn: bool,
    /// Most recent completed turn's cache hit ratio for this provider.
    #[serde(default)]
    pub prev_turn_rate: Option<f64>,
    /// Most recent completed turn's decode throughput for this provider.
    #[serde(default)]
    pub prev_decode_tps: Option<f64>,
    /// Estimated throughput from items belonging to the running turn.
    #[serde(default)]
    pub current_turn_estimate_tps: Option<f64>,
    /// Human task timing, including descendants of the current run.
    #[serde(default)]
    pub task_runtime: TaskRuntime,
    /// Total provider turns recorded.
    pub turn_count: u64,
    /// Total usage steps observed.
    pub step_count: u64,
    /// Main-thread uncached input tokens.
    pub uncached: u64,
    /// Main-thread cache-read input tokens.
    pub cached: u64,
    /// Main-thread cache-write input tokens.
    pub cache_write: u64,
    /// Main-thread total prompt tokens (`uncached + cached + cache_write`).
    pub input: u64,
    /// Main-thread output tokens (includes reasoning tokens).
    pub output: u64,
    /// Main-thread reasoning tokens.
    pub reasoning: u64,
    /// Main-thread USD cost.
    pub usd: f64,
    /// Main-thread USD saved via prompt caching.
    pub saved_usd: f64,
    /// Session-wide cache hit ratio across main + subagents.
    pub session_cache_rate: Option<f64>,
    /// Latest turn cache hit ratio (with AGY double-count dedup).
    pub turn_cache_rate: Option<f64>,
    /// Latest individual call cache hit ratio from native logs.
    pub last_call_cache_rate: Option<f64>,
    /// Headline tokens/second throughput.
    pub tok_per_sec: Option<f64>,
    /// Most recent streaming decode throughput (tok/s).
    pub last_decode_tps: Option<f64>,
    /// Session-wide E2E throughput (tok/s).
    pub e2e_tok_per_sec: Option<f64>,
    /// Per-model rounded decode throughput (`tok / sec`).
    pub by_model_speed: BTreeMap<String, f64>,
    /// Latest context window usage estimate.
    pub context_used: Option<u64>,
    /// Latest retained or discarded context event, in Unix milliseconds.
    pub context_updated_ms: Option<i64>,
    /// A rewind or compaction invalidated the previous context estimate.
    #[serde(default)]
    pub context_cleared: bool,
    /// Effective context window capacity.
    pub context_max: Option<u64>,
    /// Provenance of `context_max`.
    pub context_max_source: Option<String>,
    /// Number of unique descendant subagents aggregated.
    pub subagent_count: u64,
    /// Subagent USD cost.
    pub subagent_usd: f64,
    /// Subagent USD saved via prompt caching.
    pub subagent_saved_usd: f64,
    /// Subagent total prompt tokens.
    pub subagent_input: u64,
    /// Subagent cache-read tokens.
    pub subagent_cached: u64,
    /// Subagent output tokens.
    pub subagent_output: u64,
    /// Subagent reasoning tokens.
    pub subagent_reasoning: u64,
    /// Combined main + subagent USD cost.
    pub combined_usd: f64,
    /// Combined main + subagent USD saved.
    pub combined_saved_usd: f64,
    /// Combined main + subagent total tokens (`input + output`).
    pub combined_tokens: u64,
    /// Deduplicated descendant subagent metadata records.
    pub subagents: Vec<SubagentSummary>,
}

impl ThreadTelemetrySnapshot {
    /// Returns a clean empty snapshot for missing databases or threads.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            ok: false,
            source: "empty".to_owned(),
            ..Self::default()
        }
    }
}

pub(super) struct SingleThreadTelemetry {
    pub(super) source: String,
    pub(super) provider: Option<String>,
    pub(super) model: Option<String>,
    pub(super) is_running: bool,
    pub(super) turn_metrics: super::turn_metrics::TurnMetrics,
    pub(super) turn_timeline: Vec<TurnTiming>,
    pub(super) turn_count: u64,
    pub(super) step_count: u64,
    pub(super) uncached: u64,
    pub(super) cached: u64,
    pub(super) cache_write: u64,
    pub(super) input: u64,
    pub(super) output: u64,
    pub(super) reasoning: u64,
    pub(super) usd: f64,
    pub(super) saved_usd: f64,
    pub(super) session_cache_rate: Option<f64>,
    pub(super) turn_cache_rate: Option<f64>,
    pub(super) last_call_cache_rate: Option<f64>,
    pub(super) tok_per_sec: Option<f64>,
    pub(super) last_decode_tps: Option<f64>,
    pub(super) e2e_tok_per_sec: Option<f64>,
    pub(super) by_model_speed: BTreeMap<String, f64>,
    pub(super) context_used: Option<u64>,
    pub(super) context_updated_ms: Option<i64>,
    pub(super) context_cleared: bool,
    pub(super) context_max: Option<u64>,
    pub(super) context_max_source: Option<String>,
}

pub(super) struct NativePart {
    pub(super) summary: UsageSummary,
    pub(super) driver: String,
    pub(super) native_id: String,
    pub(super) mtime_ms: f64,
}

pub(super) struct DriverContextInfo {
    pub(super) used: Option<u64>,
    pub(super) max: Option<u64>,
    pub(super) updated_ms: Option<f64>,
    pub(super) is_active: bool,
}

#[derive(Debug)]
pub(super) struct ThreadRow {
    pub(super) thread_id: String,
    pub(super) project_id: String,
    pub(super) title: Option<String>,
    pub(super) default_provider: Option<String>,
    pub(super) payload_json: Option<String>,
}

#[derive(Debug)]
pub(super) struct ProviderSessionRow {
    pub(super) updated_ms: Option<i64>,
    pub(super) provider: Option<String>,
    pub(super) driver: Option<String>,
    pub(super) model: Option<String>,
    pub(super) status: Option<String>,
}

#[derive(Debug)]
pub(super) struct ProviderThreadRow {
    pub(super) provider_thread_id: Option<String>,
    pub(super) driver: Option<String>,
    pub(super) updated_at: Option<String>,
    pub(super) payload_json: Option<String>,
}

#[derive(Debug)]
pub(super) struct ProviderTurnRow {
    pub(super) turn_id: Option<String>,
    pub(super) id: Option<String>,
    pub(super) driver: Option<String>,
    pub(super) attempt_id: Option<String>,
    pub(super) provider_turn_id: Option<String>,
    pub(super) provider_thread_id: Option<String>,
    pub(super) provider_session_id: Option<String>,
    pub(super) status: Option<String>,
    pub(super) started_at: Option<String>,
    pub(super) completed_at: Option<String>,
    pub(super) payload_json: Option<String>,
}

#[derive(Debug)]
pub(super) struct SubagentRow {
    pub(super) subagent_id: Option<String>,
    pub(super) run_id: Option<String>,
    pub(super) driver: Option<String>,
    pub(super) child_thread_id: Option<String>,
    pub(super) status: Option<String>,
    pub(super) started_at: Option<String>,
    pub(super) completed_at: Option<String>,
}

pub(super) struct ThreadAggregationTarget<'a> {
    pub(super) thread_id: &'a str,
    pub(super) fallback_model: Option<&'a str>,
    pub(super) fallback_provider: Option<&'a str>,
    pub(super) active_provider_thread_id: Option<&'a str>,
}
