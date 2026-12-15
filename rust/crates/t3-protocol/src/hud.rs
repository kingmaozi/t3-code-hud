//! Strongly-typed Rust <-> HUD / Hub RPC wire contracts.
//!
//! All types serialize in `camelCase` and mirror the exact JSON payloads
//! produced by `t3-daemon`, `t3-telemetry`, `t3-control`, `t3-plugin-host`,
//! `t3-mcp`, `t3-memory`, and `src/rust-daemon-bridge.cjs`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use crate::hud_ops::*;

const fn is_false(v: &bool) -> bool {
    !*v
}

// ---------------------------------------------------------------------------
// Generic Envelope & Empty Request
// ---------------------------------------------------------------------------

/// Standard RPC error envelope returned on failed daemon/bridge actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RpcErrorEnvelope {
    /// Always `false` for error envelopes.
    pub ok: bool,
    /// Optional machine-readable error code (e.g. `MODULE_RETIRED`, `INVALID_PARAMS`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Human-readable error message.
    pub error: String,
}

/// Empty request payload for parameterless RPC actions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudEmptyRequest {}

/// Response returned by `daemon:health` and `daemon:status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudDaemonStatusResponse {
    pub ok: bool,
    pub running: bool,
    pub pid: u32,
    pub uptime_ms: u64,
    pub version: String,
    pub socket_path: String,
    pub http_url: String,
}

// ---------------------------------------------------------------------------
// Telemetry & Model Rates
// ---------------------------------------------------------------------------

/// Request payload for `telemetry:thread`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudThreadStatsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// Active context window occupancy attached to thread telemetry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudContextUsage {
    pub used: Option<u64>,
    pub max: Option<u64>,
    pub max_source: Option<String>,
}

/// Running task status summary attached to thread telemetry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudTaskRuntime {
    pub is_running: bool,
    #[serde(default)]
    pub main_running: bool,
    pub active_subagent_count: u64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub elapsed_ms: Option<u64>,
}

/// Subagent summary item inside `telemetry:thread`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudThreadSubagentSummary {
    pub subagent_id: Option<String>,
    pub run_id: Option<String>,
    pub child_thread_id: Option<String>,
    pub driver: Option<String>,
    pub status: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

/// Aggregated token usage metrics emitted by `normalizeThreadStats`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudTokenUsage {
    pub input: u64,
    pub uncached: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub main_total: u64,
    pub subagent_tokens: u64,
    pub total: u64,
    pub context_used: Option<u64>,
    #[serde(default)]
    pub context_cleared: bool,
    pub context_updated_ms: Option<i64>,
    pub context_max: Option<u64>,
    pub context_max_source: Option<String>,
}

/// USD cost breakdown across main session and descendant subagents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudCostBreakdown {
    pub session_usd: f64,
    pub main_usd: f64,
    pub subagent_usd: f64,
    pub subagent_count: u64,
    pub with_subagents_usd: f64,
    pub estimated: bool,
}

/// Prompt-cache hit rates and savings metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudCacheMetrics {
    pub cached_tokens: u64,
    pub main_cached_tokens: u64,
    pub with_subagents_cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub display_rate: Option<f64>,
    pub turn_rate: Option<f64>,
    pub last_turn_rate: Option<f64>,
    pub prev_turn_rate: Option<f64>,
    pub last_call_rate: Option<f64>,
    pub session_rate: Option<f64>,
    pub main_session_rate: Option<f64>,
    pub with_subagents_session_rate: Option<f64>,
    pub saved_usd: f64,
}

/// Token decode and end-to-end throughput metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudSpeedMetrics {
    pub tok_per_sec: Option<f64>,
    pub by_model: BTreeMap<String, f64>,
    pub last_decode_tps: Option<f64>,
    pub prev_decode_tps: Option<f64>,
    pub current_turn_estimate_tps: Option<f64>,
    pub e2e_tok_per_sec: Option<f64>,
    pub duration_sec: Option<f64>,
}

/// Raw flat wire snapshot from `t3-daemon` (`telemetry:thread`, mirroring
/// `t3_telemetry::ThreadTelemetrySnapshot`); bridge normalizes into [`HudThreadStatsResponse`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawThreadTelemetrySnapshot {
    pub ok: bool,
    pub thread_id: Option<String>,
    pub project_id: Option<String>,
    pub project_title: Option<String>,
    pub repo_path: Option<String>,
    pub branch: Option<String>,
    pub title: Option<String>,
    pub source: String,
    pub provider: Option<String>,
    pub model: Option<String>,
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
    #[serde(default)]
    pub task_runtime: HudTaskRuntime,
    pub turn_count: u64,
    pub step_count: u64,
    pub uncached: u64,
    pub cached: u64,
    pub cache_write: u64,
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub usd: f64,
    pub saved_usd: f64,
    pub session_cache_rate: Option<f64>,
    pub turn_cache_rate: Option<f64>,
    pub last_call_cache_rate: Option<f64>,
    pub tok_per_sec: Option<f64>,
    pub last_decode_tps: Option<f64>,
    pub e2e_tok_per_sec: Option<f64>,
    pub by_model_speed: BTreeMap<String, f64>,
    pub context_used: Option<u64>,
    #[serde(default)]
    pub context_cleared: bool,
    pub context_updated_ms: Option<i64>,
    pub context_max: Option<u64>,
    pub context_max_source: Option<String>,
    pub subagent_count: u64,
    pub subagent_usd: f64,
    pub subagent_saved_usd: f64,
    pub subagent_input: u64,
    pub subagent_cached: u64,
    pub subagent_output: u64,
    pub subagent_reasoning: u64,
    pub combined_usd: f64,
    pub combined_saved_usd: f64,
    pub combined_tokens: u64,
    pub subagents: Vec<HudThreadSubagentSummary>,
}

/// Normalized thread telemetry response produced by `getThreadStats` / `normalizeThreadStats`
/// and consumed by the HUD composer strip.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudThreadStatsResponse {
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default)]
    pub descendant_child_thread_ids: Vec<String>,
    pub ok: bool,
    pub thread_id: Option<String>,
    pub project_id: Option<String>,
    pub project_title: String,
    pub repo_path: Option<String>,
    pub branch: Option<String>,
    pub title: String,
    pub source: String,
    pub telemetry_source: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    pub is_running: bool,
    /// Canonical provider turn and alternate identities for live sampling.
    #[serde(default)]
    pub active_turn_ids: Vec<String>,
    #[serde(default)]
    pub active_turn_id: Option<String>,
    /// The session has started but no active turn has been projected yet.
    #[serde(default)]
    pub running_without_active_turn: bool,
    pub turn_count: u64,
    pub step_count: u64,
    pub task_runtime: HudTaskRuntime,
    pub context: HudContextUsage,
    pub tokens: HudTokenUsage,
    pub cache: HudCacheMetrics,
    pub speed: HudSpeedMetrics,
    pub cost: HudCostBreakdown,
    pub subagents: Vec<HudThreadSubagentSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_thread_route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Fallback USD/token rate rule entry returned by `hud:modelRates`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudFallbackModelRateRule {
    pub id: String,
    pub patterns: Vec<String>,
    pub exact: Vec<String>,
    pub providers: Vec<String>,
    pub match_provider_in_modes: Vec<String>,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// Response returned by `hud:modelRates`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudModelRatesResponse {
    pub ok: bool,
    pub fallback_model_rate_rules: Vec<HudFallbackModelRateRule>,
}

// ---------------------------------------------------------------------------
// Git Graph & Commit Detail
// ---------------------------------------------------------------------------

/// Request payload for `git:graph`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudGitGraphRequest {
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_commits: Option<usize>,
}

/// Request payload for `git:commitDetail`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudGitCommitDetailRequest {
    pub repo_path: String,
    pub commit_sha: String,
}

/// Request payload for `git:branchDiffDetail`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudGitBranchDiffDetailRequest {
    pub repo_path: String,
    pub base_ref: String,
}

/// Directed swimlane parent edge classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum HudGitParentConnectionKind {
    #[default]
    #[serde(rename = "primary")]
    Primary,
    #[serde(rename = "merge-into")]
    MergeInto,
    #[serde(rename = "branch-parent")]
    BranchParent,
}

/// Swimlane edge from a commit node to a parent lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGitParentConnection {
    pub from_lane: usize,
    pub to_lane: usize,
    #[serde(rename = "type")]
    pub kind: HudGitParentConnectionKind,
}

/// Git ref badge classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HudGitRefKind {
    #[default]
    Head,
    Tag,
    Remote,
    Branch,
}

/// Ref badge attached to a commit node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGitRef {
    pub kind: HudGitRefKind,
    pub label: String,
    pub is_head: bool,
}

/// Line and file diff count bucket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudGitDiffStatBucket {
    pub added: u64,
    pub deleted: u64,
    pub files: u64,
}

/// Code vs test vs total diff statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudGitDiffStats {
    pub code: HudGitDiffStatBucket,
    pub test: HudGitDiffStatBucket,
    pub total: HudGitDiffStatBucket,
}

/// Working-tree dirty counts parsed from `git status --porcelain`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudGitWorkingTreeStatus {
    pub clean: bool,
    pub total: usize,
    pub staged: usize,
    pub modified: usize,
    pub untracked: usize,
}

/// Probed branch or worktree diff summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGitBranchDiffSummary {
    pub base_ref: String,
    pub kind: String,
    pub diff_stats: HudGitDiffStats,
}

/// Commit node in the Git Graph swimlane layout (`git:graph`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudGitCommitNode {
    pub hash: String,
    pub short_hash: String,
    pub parents: Vec<String>,
    pub refs: Vec<HudGitRef>,
    pub author: String,
    pub rel_time: String,
    pub timestamp: i64,
    pub subject: String,
    pub diff_stats: Option<HudGitDiffStats>,
    pub lane: usize,
    pub incoming_lanes: Vec<usize>,
    pub pass_through_lanes: Vec<usize>,
    pub parent_connections: Vec<HudGitParentConnection>,
}

/// Response returned by `git:graph`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGitGraphResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_tree: Option<HudGitWorkingTreeStatus>,
    pub branch_diff: Option<HudGitBranchDiffSummary>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stats_degraded: bool,
    pub max_lanes: usize,
    pub commits: Vec<HudGitCommitNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// File category in commit / branch diff listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HudGitFileCategory {
    #[default]
    Code,
    Test,
}

/// Annotated file diff entry in `git:commitDetail` and `git:branchDiffDetail`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGitDiffFile {
    pub added: Option<u64>,
    pub deleted: Option<u64>,
    pub path: String,
    pub category: HudGitFileCategory,
    pub insight_count: usize,
}

/// Source location attached to a static diff insight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGitInsightLocation {
    pub file: String,
    pub line: Option<usize>,
    pub snippet: String,
}

/// Static code-quality insight emitted for a commit or branch diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGitDiffInsight {
    pub id: String,
    pub category: String,
    pub severity: String,
    pub title_zh: String,
    pub title_en: String,
    pub detail_zh: String,
    pub detail_en: String,
    pub count: usize,
    pub locations: Vec<HudGitInsightLocation>,
}

/// Response returned by `git:commitDetail` (and compatible with `git:branchDiffDetail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGitCommitDetailResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_hash: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_branch_diff: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_date: Option<String>,
    #[serde(default)]
    pub files: Vec<HudGitDiffFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<HudGitDiffStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_stats: Option<HudGitDiffStats>,
    #[serde(default)]
    pub insights: Vec<HudGitDiffInsight>,
    #[serde(default)]
    pub diff: String,
    #[serde(default)]
    pub patch: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub diff_unavailable: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub insights_unavailable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// External Quota Rings
// ---------------------------------------------------------------------------

/// Request payload for `quota:external`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudExternalQuotaRequest {
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub manual_agy_probe: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_env_id: Option<String>,
    #[serde(default)]
    pub skip_local_agy: bool,
    #[serde(default)]
    pub has_native_agy_quota: bool,
}

/// Single quota window (5-hour, weekly, monthly, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudQuotaWindow {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub used_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// Usage limits block attached to a single quota provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudQuotaUsageLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    pub windows: Vec<HudQuotaWindow>,
}

/// Normalized single provider quota entry inside `quota:external`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudSingleProviderQuota {
    pub instance_id: String,
    pub driver: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
    pub usage_limits: HudQuotaUsageLimits,
}

/// Aggregated response returned by `quota:external`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudExternalQuotaResponse {
    pub ok: bool,
    pub providers: Vec<HudSingleProviderQuota>,
    pub t3_environment_id: String,
    pub agy_manual_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_skipped_remote: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_skipped_native: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_can_probe: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_cooldown_until: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_latched: Option<bool>,
}

// ---------------------------------------------------------------------------
// Task Board & Artifact Dock
// ---------------------------------------------------------------------------

/// Normalized plan step status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HudPlanStepStatus {
    #[default]
    Completed,
    InProgress,
    Pending,
    Cancelled,
}

/// Single step in a header plan board snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudPlanStep {
    pub id: String,
    pub text: String,
    pub status: HudPlanStepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Aggregated plan progress summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudPlanProgress {
    pub completed: usize,
    pub in_progress: usize,
    pub pending: usize,
    pub total: usize,
    pub label: String,
    pub percent: u8,
}

/// Subagent status record inside `board:get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudBoardSubagentSummary {
    pub thread_id: String,
    pub title: String,
    pub status: HudPlanStepStatus,
    pub raw_status: String,
    pub provider_instance_id: String,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
    pub elapsed_sec: u64,
}

/// Pinned inode/device entry along an artifact path chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudArtifactEntityEntry {
    pub path: String,
    pub dev: u64,
    pub ino: u64,
    pub directory: bool,
}

/// Symlink-free entity chain pinning a board artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudArtifactIdentity {
    pub anchor: String,
    pub root: String,
    pub real_root: String,
    pub entries: Vec<HudArtifactEntityEntry>,
}

/// Scoped artifact listed in a [`HudBoardSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudBoardArtifact {
    pub name: String,
    pub path: String,
    pub summary: String,
    pub updated_at: String,
    pub size_bytes: Option<u64>,
    pub is_directory: bool,
    pub ext: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_identity: Option<HudArtifactIdentity>,
}

/// Query payload for `board:get`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudBoardGetRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(default)]
    pub strict_thread_match: bool,
    #[serde(default)]
    pub exclude_subagent_inference: bool,
}

/// Unified task board snapshot returned by `board:get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudBoardSnapshot {
    pub ok: bool,
    pub thread_id: String,
    pub project_root: String,
    pub title: String,
    pub background: String,
    pub steps: Vec<HudPlanStep>,
    pub plan_markdown: String,
    pub plan_status: String,
    pub plan_read_error: String,
    pub progress_known: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_plan_reason: Option<String>,
    pub subagents: Vec<HudBoardSubagentSummary>,
    pub artifacts: Vec<HudBoardArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_scope_error: Option<String>,
    pub source: String,
    pub plan_revision: String,
    pub progress: HudPlanProgress,
    pub updated_at: String,
}

/// Request payload for `board:readArtifact`, `artifact:preview`, `artifact:openDefault`, `artifact:listApps`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudArtifactAccessRequest {
    pub path: String,
    pub project_root: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
}

/// Request payload for `board:openArtifact` and `artifact:openWith`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudArtifactOpenWithRequest {
    pub path: String,
    pub project_root: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choose_app: Option<bool>,
}

/// Trusted desktop application entry returned by `artifact:listApps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudArtifactApp {
    pub name: String,
    pub path: String,
    pub is_default: bool,
}

/// Response returned by `artifact:listApps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudArtifactListAppsResponse {
    pub ok: bool,
    pub kind: String,
    pub path: String,
    pub is_executable: bool,
    pub apps: Vec<HudArtifactApp>,
}

/// Response returned by `board:openArtifact`, `artifact:openDefault`, and `artifact:openWith`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudArtifactOpenResponse {
    pub ok: bool,
    pub kind: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_with: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
}

/// Response returned by `board:readArtifact` and `artifact:preview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudArtifactPreviewResponse {
    pub ok: bool,
    pub kind: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_with: Option<String>,
}
