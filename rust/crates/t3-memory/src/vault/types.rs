//! Public request/response/config types and internal state structs for [`super::MemoryVault`].

use crate::embed_client::EmbedHealth;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use t3_core::{FlockGuard, VerifiedProjectIdentity};
use t3_protocol::memory::{MemoryModule, MemoryRecord, SaveResponse, SearchResponse};

/// Configuration for opening a [`MemoryVault`].
#[derive(Debug, Clone)]
pub struct VaultConfig {
    /// Root directory of the memory vault (e.g., `~/.t3/hub/memory` or an isolated test dir).
    pub vault_dir: PathBuf,
    /// Additional roots forbidden as project roots (e.g., home dir, hub dir).
    pub forbidden_roots: Vec<PathBuf>,
    /// Fallback embedding model ID when provider health does not report one.
    pub default_embed_model_id: Option<String>,
}

impl VaultConfig {
    /// Creates a [`VaultConfig`] rooted at `vault_dir`.
    #[must_use]
    pub fn new(vault_dir: impl Into<PathBuf>) -> Self {
        Self {
            vault_dir: vault_dir.into(),
            forbidden_roots: Vec::new(),
            default_embed_model_id: None,
        }
    }
}

/// Extra options for [`MemoryVault::save_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveOptions {
    /// Enable automatic near-duplicate merge & same-topic evolution (default `true`).
    pub auto_evolve: bool,
}

impl Default for SaveOptions {
    fn default() -> Self {
        Self { auto_evolve: true }
    }
}

/// Extended search result including optional code-anchor drift warnings keyed by memory ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchDetailedResponse {
    /// Protocol-compatible search response payload.
    #[serde(flatten)]
    pub response: SearchResponse,
    /// Map of `memory_id -> drift_warning` populated when `check_code_anchors == Some(true)`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub drift_warnings: HashMap<String, String>,
}

/// Candidate conflicting memory returned when `SaveRequest::conflict_guard == Some(true)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictCandidate {
    /// Conflicting existing memory ID.
    pub id: String,
    /// Conflicting existing memory title.
    pub title: String,
    /// Module of the conflicting memory.
    pub module: MemoryModule,
    /// Leading content excerpt (`<= 160` chars).
    pub excerpt: String,
}

/// Extended save response carrying structured `conflictGuard` diagnostics and
/// Markdown outbox publication status alongside the protocol [`SaveResponse`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveDetailedResponse {
    /// Protocol-compatible save response payload.
    #[serde(flatten)]
    pub response: SaveResponse,
    /// `true` when `conflict_guard == Some(true)` blocked automatic merge/evolution.
    #[serde(default)]
    pub conflict: bool,
    /// Whether the record was actually written (`false` on conflict or error).
    #[serde(default)]
    pub saved: bool,
    /// Primary conflicting existing memory ID when `conflict == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_id: Option<String>,
    /// Machine-readable conflict reason (`polarity-flip-conflict`, `near-duplicate-conflict`, `similar-memory-conflict`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_reason: Option<String>,
    /// Up to 5 conflicting candidates when `conflict == true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<ConflictCandidate>,
    /// `true` when SQLite committed but Markdown/INDEX publication is still pending in the outbox.
    #[serde(default)]
    pub markdown_pending: bool,
}

/// Rollback response including the status of its committed Markdown projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<MemoryRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub markdown_pending: bool,
}

/// Candidate merge pair discovered during consolidation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsolidatePair {
    /// Surviving memory ID.
    pub id: String,
    /// Duplicate memory ID merged into `id`.
    pub merge_id: String,
    /// Optional cosine similarity between vectors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cosine: Option<f64>,
    /// Jaccard similarity of titles.
    pub title_sim: f64,
    /// Jaccard similarity of `title + content`.
    pub lexical_sim: f64,
}

/// Response payload for [`MemoryVault::consolidate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsolidateResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Whether the request ran in dry-run mode.
    pub dry_run: bool,
    /// Number of duplicate pairs merged.
    pub merged_count: usize,
    /// Exact duplicate pairs retained due to history-cap or concurrent edit conflict.
    #[serde(default)]
    pub retained_exact_duplicates: usize,
    /// Duplicate pairs retained because at least one record is referenced via `[[...]]` or `supersedes_id`.
    #[serde(default)]
    pub retained_referenced_duplicates: usize,
    /// Candidate pairs (populated on dry-run or non-empty scan).
    #[serde(default)]
    pub pairs: Vec<ConsolidatePair>,
    /// Surviving updated records after merge.
    #[serde(default)]
    pub items: Vec<MemoryRecord>,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for [`MemoryVault::health`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Stale threshold in days (default 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_days: Option<u64>,
    /// Active memory ceiling (default 250).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling: Option<u64>,
    /// Optional explicit current time in epoch ms (for deterministic testing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_epoch_ms: Option<i64>,
}

/// Request payload for [`MemoryVault::build_micro_index`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroIndexRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Maximum output characters (default 450, min 80).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
    /// Maximum SQL rows scanned per scope (default 100, clamped to 20..=200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// When `true`, include only project-shared records (exclude worktree-private records).
    #[serde(default)]
    pub shared_only: bool,
}

/// Module breakdown returned inside [`MicroIndexResponse`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroIndexCounts {
    /// Total visible memories counted.
    pub total: u64,
    /// Count in `constraints`.
    pub constraints: u64,
    /// Count in `architecture`.
    pub architecture: u64,
    /// Count in `pitfalls`.
    pub pitfalls: u64,
    /// Count in `topics`.
    pub topics: u64,
}

/// Response payload for [`MemoryVault::build_micro_index`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroIndexResponse {
    /// Operation success flag.
    pub ok: bool,
    /// `true` when no visible memories exist for the project.
    pub empty: bool,
    /// Resolved project slug.
    pub project_slug: String,
    /// Formatted micro-index text (`<= max_chars`).
    pub text: String,
    /// Included L0 record IDs.
    pub pinned_ids: Vec<String>,
    /// Included L1 record IDs.
    pub recent_ids: Vec<String>,
    /// Per-module counts.
    pub counts: MicroIndexCounts,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for [`MemoryVault::reindex_vectors`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Optional target model ID override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_model_id: Option<String>,
}

/// Response payload for [`MemoryVault::reindex_vectors`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexResponse {
    /// Operation success flag (`false` if embedding provider failed or partial failure occurred).
    pub ok: bool,
    /// Number of visible memories that needed embedding.
    pub queued: usize,
    /// Number of memories actually embedded and stored.
    pub indexed: usize,
    /// Number of queued memories that failed to embed or persist.
    #[serde(default)]
    pub failed_count: usize,
    /// `true` when the embedding provider is offline/unavailable (lexical fallback mode).
    #[serde(default)]
    pub degraded: bool,
    /// `true` if another reindex was already running.
    pub already_reindexing: bool,
    /// Active embedding model identifier used.
    pub model_id: String,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response payload for [`MemoryVault::sync_from_markdown_if_changed`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    /// Operation success flag.
    pub ok: bool,
    /// `true` if any Markdown file changed and triggered a write-locked sync.
    pub synced: bool,
    /// Number of changed Markdown files processed.
    pub changed_files: usize,
    /// Number of records inserted or updated in SQLite.
    pub upserted: usize,
    /// Number of records deleted from SQLite.
    pub deleted: usize,
}

#[derive(Debug, Clone)]
pub(super) struct BoundProject {
    pub(super) identity: VerifiedProjectIdentity,
    pub(super) slug: String,
    pub(super) canonical_root: PathBuf,
    pub(super) canonical_root_str: String,
    pub(super) input_root: PathBuf,
    pub(super) worktree_id: String,
    pub(super) branch_name: String,
    pub(super) is_linked_worktree: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PendingProjection {
    pub(super) slug: String,
    pub(super) project_root: String,
    pub(super) modules: Vec<MemoryModule>,
    pub(super) worktree_id: String,
    #[serde(default)]
    pub(super) deleted_worktree_hints: Vec<String>,
    pub(super) updated_at: String,
}

/// Ordered cooperative write locks (`_state/vault.lock` acquired first, then
/// `_state/dream-tx.lock`; dropped in reverse LIFO order).
pub(super) struct VaultWriteLocks {
    pub(super) _dream_tx_lock: FlockGuard,
    pub(super) _vault_lock: FlockGuard,
}

#[derive(Debug, Default)]
pub(super) struct CachedHealth {
    pub(super) fetched_at: Option<Instant>,
    pub(super) health: Option<EmbedHealth>,
}

pub(super) struct ReindexFlagGuard<'a>(pub(super) &'a AtomicBool);

impl Drop for ReindexFlagGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
