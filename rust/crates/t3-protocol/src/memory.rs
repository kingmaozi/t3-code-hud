//! Strongly-typed Memory Vault contracts 100% compatible with SQLite `memories`
//! rows and JS `rowToItem` / IPC / MCP camelCase JSON payloads.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

/// Memory visibility scope within a project.
///
/// Global memory is explicitly forbidden by T3 Hub policy; attempting to
/// deserialize `"global"` always fails with an explicit error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryScope {
    /// Shared across the primary project and its linked worktrees.
    #[default]
    Shared,
    /// Private to a specific linked Git worktree.
    Worktree,
}

impl MemoryScope {
    /// Returns the canonical lowercase string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Worktree => "worktree",
        }
    }
}

impl<'de> Deserialize<'de> for MemoryScope {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "shared" | "project" => Ok(Self::Shared),
            "worktree" => Ok(Self::Worktree),
            "global" | "_global" => Err(serde::de::Error::custom(
                "global memory scope is rejected; only 'shared', 'project', or 'worktree' are allowed",
            )),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["shared", "project", "worktree"],
            )),
        }
    }
}

/// Scope filter accepted by memory search/list/consolidate queries.
///
/// Explicitly rejects `"global"` and `"_global"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScopeFilter {
    /// Current project shared records plus current worktree records.
    #[default]
    Auto,
    /// Only project-shared records.
    Shared,
    /// Only records private to the active worktree.
    Worktree,
    /// All records visible to the active project + worktree (never global).
    All,
}

impl<'de> Deserialize<'de> for ScopeFilter {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "default" => Ok(Self::Auto),
            "shared" | "project" => Ok(Self::Shared),
            "worktree" => Ok(Self::Worktree),
            "all" => Ok(Self::All),
            "global" | "_global" => Err(serde::de::Error::custom(
                "global scope filter is rejected; only 'auto', 'default', 'shared', 'project', 'worktree', or 'all' are allowed",
            )),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["auto", "default", "shared", "project", "worktree", "all"],
            )),
        }
    }
}

/// Canonical memory vault modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryModule {
    /// Project ironclad constraints (`constraints.md`).
    Constraints,
    /// Architecture decisions and core facts (`architecture.md`).
    Architecture,
    /// Debugging pitfalls and verified fixes (`pitfalls.md`).
    Pitfalls,
    /// Topic notes and handoffs (`topics.md`).
    Topics,
}

impl MemoryModule {
    /// Returns the lowercase module identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Constraints => "constraints",
            Self::Architecture => "architecture",
            Self::Pitfalls => "pitfalls",
            Self::Topics => "topics",
        }
    }
}

/// Archived historical revision stored in `memories.history_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRevision {
    /// Stable revision identifier (`rev_...`).
    pub revision_id: String,
    /// 1-based revision number.
    pub version: u32,
    /// Snapshot title.
    pub title: String,
    /// Snapshot content.
    pub content: String,
    /// ISO-8601 timestamp when that revision was written.
    pub updated_at: String,
    /// Authoring agent or `"user"`.
    pub agent: String,
    /// Optional reason tag (`"updated"`, `"superseded"`, `"rollback"`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

const fn default_version() -> u32 {
    1
}

/// Canonical memory item matching SQLite `memories` and JS `rowToItem`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecord {
    #[serde(flatten)]
    pub spec: RecordSpec,
    /// Unique record ID (`mem_<24-hex>`).
    pub id: String,
    /// Canonical vault project slug.
    pub project_slug: String,
    /// Optional canonical project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Vault module bucket.
    pub module: MemoryModule,
    /// Memory semantic kind (`constraint`, `decision`, `pitfall`, `topic`, etc.).
    pub kind: String,
    /// Short record title.
    pub title: String,
    /// Body text.
    pub content: String,
    /// Authoring agent or `"user"`.
    pub agent: String,
    /// Search and lifecycle tags (e.g., `"pinned"`, `"core"`, `"wip"`).
    #[serde(default)]
    pub tags: Vec<String>,
    /// SHA-256 hex of normalized content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    /// ISO-8601 creation timestamp.
    pub created_at: String,
    /// ISO-8601 last modification timestamp.
    pub updated_at: String,
    /// Project visibility scope (`shared` or `worktree`; never `global`).
    #[serde(default, alias = "memory_scope", alias = "memoryScope")]
    pub scope: MemoryScope,
    /// Stable worktree ID (empty for shared memories).
    #[serde(default, alias = "worktree_id")]
    pub worktree_id: String,
    /// Git branch name recorded at write time.
    #[serde(default, alias = "branch_name")]
    pub branch_name: String,
    /// Monotonic 1-based revision number.
    #[serde(default = "default_version")]
    pub version: u32,
    /// Number of recall hits.
    #[serde(default)]
    pub hit_count: u64,
    /// ISO-8601 timestamp of most recent recall hit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recalled_at: Option<String>,
    /// Optional ID of the memory superseded by this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_id: Option<String>,
    /// Bounded archive of prior revisions (at most 10 entries).
    #[serde(default)]
    pub history: Vec<MemoryRevision>,
    /// Optional hybrid ranking score populated during search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

/// Request payload for searching or listing project memories.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_history: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_candidates: bool,
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Full-text / semantic search query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Module filter (`"all"` or a specific module name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// Legacy visibility scope field (`project`, `shared`, `worktree`, `auto`, `default`, `all`).
    ///
    /// Kept separate from `scope_filter` so desktop payloads containing both
    /// `scope: "project"` and `scopeFilter: "default"` deserialize without
    /// duplicate-field conflicts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeFilter>,
    /// Explicit visibility scope filter (`auto`, `default`, `shared`, `project`, `worktree`, `all`).
    #[serde(
        default,
        rename = "scopeFilter",
        skip_serializing_if = "Option::is_none"
    )]
    pub scope_filter: Option<ScopeFilter>,
    /// Optional exact memory ID filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Maximum returned results (capped at 500 by vault).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Minimum cosine similarity threshold for semantic-only candidates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_cosine: Option<f64>,
    /// Whether to attach code-anchor drift warnings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_code_anchors: Option<bool>,
    /// Whether to increment `hitCount` on returned items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_hits: Option<bool>,
    /// Whether an explicit single-ID read should record a recall hit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_read: Option<bool>,
}

impl SearchRequest {
    /// Resolves the effective [`ScopeFilter`], preferring explicit `scope_filter`
    /// over legacy `scope`, and defaulting to [`ScopeFilter::Auto`].
    ///
    /// `"global"` and `"_global"` inputs are already rejected during deserialization.
    pub fn effective_scope_filter(&self) -> Result<ScopeFilter, String> {
        Ok(self
            .scope_filter
            .or(self.scope)
            .unwrap_or(ScopeFilter::Auto))
    }
}

/// Alias for listing project memories using the same query contract as [`SearchRequest`].
pub type ListRequest = SearchRequest;

/// Response payload for memory search/list queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Resolved project slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Matching memory records ordered by relevance or recency.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<MemoryRecord>,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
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

/// Request payload for creating, updating, or superseding a memory record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveRequest {
    #[serde(flatten)]
    pub spec: RecordSpec,
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Existing memory ID to update in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Existing memory ID to supersede with a new revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_id: Option<String>,
    /// Target vault module (inferred from `kind` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<MemoryModule>,
    /// Semantic kind (`constraint`, `decision`, `pitfall`, `topic`, `wip`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Concise title.
    pub title: String,
    /// Memory content body.
    pub content: String,
    /// Authoring agent or `"user"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Tags attached to the record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Optional explicit scope (`shared` or `worktree`; `global` is rejected).
    #[serde(
        default,
        alias = "memory_scope",
        alias = "memoryScope",
        skip_serializing_if = "Option::is_none"
    )]
    pub scope: Option<MemoryScope>,
    /// Optional explicit worktree ID assertion.
    #[serde(
        default,
        alias = "worktree_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub worktree_id: Option<String>,
    /// Optional branch name override.
    #[serde(
        default,
        alias = "branch",
        alias = "branch_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub branch_name: Option<String>,
    /// Whether to archive previous revision into `history`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_history: Option<bool>,
    /// Whether to reject agent supersedes targeting pinned/core records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_protected_supersedes: Option<bool>,
    /// Whether to enforce conflict checks against existing memories before writing.
    #[serde(
        default,
        rename = "conflictGuard",
        skip_serializing_if = "Option::is_none"
    )]
    pub conflict_guard: Option<bool>,
    /// Whether to allow automatic evolution/merging of near-duplicate records.
    #[serde(
        default,
        rename = "autoEvolve",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_evolve: Option<bool>,
}

/// Request payload for consolidating duplicate or stale project memories.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsolidateRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Legacy visibility scope field (`project`, `shared`, `worktree`, `auto`, `default`, `all`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeFilter>,
    /// Explicit visibility scope filter (`auto`, `default`, `shared`, `project`, `worktree`, `all`).
    #[serde(
        default,
        rename = "scopeFilter",
        skip_serializing_if = "Option::is_none"
    )]
    pub scope_filter: Option<ScopeFilter>,
    /// Defaults to preview only. Only explicit false permits a merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    /// When `Some(true)`, only merge byte-identical duplicates in the same scope/module/branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_only: Option<bool>,
}

impl ConsolidateRequest {
    /// Resolves the effective [`ScopeFilter`], preferring explicit `scope_filter`
    /// over legacy `scope`, and defaulting to [`ScopeFilter::Auto`].
    ///
    /// `"global"` and `"_global"` inputs are already rejected during deserialization.
    pub fn effective_scope_filter(&self) -> Result<ScopeFilter, String> {
        Ok(self
            .scope_filter
            .or(self.scope)
            .unwrap_or(ScopeFilter::Auto))
    }
}

/// Response payload for saving a memory record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Performed mutation (`created`, `updated`, `superseded`, `merged`, `deduplicated`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Whether the write deduplicated against an existing record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deduplicated: Option<bool>,
    /// Prior version number when evolved/superseded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evolved_from_version: Option<u32>,
    /// Saved memory record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<MemoryRecord>,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for rolling a memory back to a historical revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Target memory ID.
    pub id: String,
    /// Specific revision ID to restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_id: Option<String>,
    /// Alternative target version number to restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<u32>,
    /// Whether to block rollback of pinned/core entries by agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reject_protected_rollback: Option<bool>,
}

/// Response payload for memory rollback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Action label (`"rolled-back"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Restored revision version number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from_version: Option<u32>,
    /// Restored revision ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from_revision_id: Option<String>,
    /// Updated memory record after rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<MemoryRecord>,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for deleting a memory record by ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Target memory ID.
    pub id: String,
}

/// Response payload for memory deletion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResponse {
    /// Operation success flag.
    pub ok: bool,
    /// `true` if a matching record was deleted, `false` if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<bool>,
    /// True if SQLite committed but the Markdown projection still needs publication.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub markdown_pending: bool,
    /// Failure message, or a projection warning when committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Per-module memory counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleCounts {
    /// Count in `constraints`.
    #[serde(default)]
    pub constraints: u64,
    /// Count in `architecture`.
    #[serde(default)]
    pub architecture: u64,
    /// Count in `pitfalls`.
    #[serde(default)]
    pub pitfalls: u64,
    /// Count in `topics`.
    #[serde(default)]
    pub topics: u64,
}

/// Per-project summary included in [`OverviewResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    /// Canonical project slug.
    pub slug: String,
    /// Display title.
    pub title: String,
    /// Canonical project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Total visible memories in this project.
    pub total: u64,
    /// Breakdown by module.
    pub by_module: ModuleCounts,
    /// Most recent `updatedAt` ISO-8601 timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// Broken cross-reference link detected during health analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokenLink {
    /// Source memory ID containing the broken reference.
    pub from_id: String,
    /// Source memory title.
    pub from_title: String,
    /// Unresolved link target text.
    pub target: String,
}

/// Capacity threshold status for project memory count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CeilingStatus {
    /// Below warning watermark.
    #[default]
    Ok,
    /// Above 80% of ceiling.
    Warn,
    /// Exceeds ceiling.
    Over,
}

/// Health diagnostics payload mirroring `getMemoryHealth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Total visible memories analyzed.
    #[serde(default)]
    pub total: u64,
    /// Count of records tagged `pinned` or `core`.
    #[serde(default)]
    pub pinned_count: u64,
    /// Count of records older than `staleDays`.
    #[serde(default)]
    pub stale_count: u64,
    /// List of unresolved `[[...]]` memory links.
    #[serde(default)]
    pub broken_links: Vec<BrokenLink>,
    /// Count of records with neither incoming nor outgoing links.
    #[serde(default)]
    pub isolated_count: u64,
    /// Capacity watermark status (`ok`, `warn`, `over`).
    #[serde(default)]
    pub ceiling_status: CeilingStatus,
    /// Convenience count equal to `broken_links.len()`.
    #[serde(default)]
    pub broken_count: u64,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Vault overview response mirroring `getOverview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverviewResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Active project slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_project_slug: Option<String>,
    /// Total visible memories in the active project.
    #[serde(default)]
    pub total_memories: u64,
    /// Project summary list (strictly scoped to current project).
    #[serde(default)]
    pub projects: Vec<ProjectSummary>,
    /// Count of synchronized vector embeddings for visible memories.
    #[serde(default)]
    pub vector_count: u64,
    /// Count of worktree-private memories in the current worktree.
    #[serde(default)]
    pub worktree_memory_count: u64,
    /// Embedded health diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<HealthResponse>,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Vector synchronization metrics nested inside [`VectorStatsResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorStats {
    /// Total visible memories in the bound project.
    pub total_memories: u64,
    /// Memories with an up-to-date vector for `active_model_id`.
    pub synced_vectors: u64,
    /// Active embedding model identifier.
    pub active_model_id: String,
    /// Whether a background reindex is currently active.
    pub reindexing: bool,
}

/// Response payload mirroring `getVectorStats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorStatsResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Vector coverage statistics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_stats: Option<VectorStats>,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Returns `true` if `record` carries a `pinned` or `core` tag (case-insensitive).
#[must_use]
pub fn is_pinned_or_core(record: &MemoryRecord) -> bool {
    record.tags.iter().any(|tag| {
        let low = tag.trim().to_ascii_lowercase();
        low == "pinned" || low == "core"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_global_and_unknown_scopes_in_deserialization() {
        for bad in [r#""global""#, r#""GLOBAL""#, r#""_global""#, r#""_GLOBAL""#] {
            let err_scope = serde_json::from_str::<MemoryScope>(bad).unwrap_err();
            assert!(err_scope.to_string().contains("global"), "bad={bad}");

            let err_filter = serde_json::from_str::<ScopeFilter>(bad).unwrap_err();
            assert!(err_filter.to_string().contains("global"), "bad={bad}");
        }

        let err_unknown_scope = serde_json::from_str::<MemoryScope>(r#""unknown""#).unwrap_err();
        assert!(err_unknown_scope.to_string().contains("unknown"));

        let err_unknown_filter = serde_json::from_str::<ScopeFilter>(r#""unknown""#).unwrap_err();
        assert!(err_unknown_filter.to_string().contains("unknown"));

        let err_save =
            serde_json::from_str::<SaveRequest>(r#"{"title":"t","content":"c","scope":"global"}"#)
                .unwrap_err();
        assert!(err_save.to_string().contains("global"));

        let err_save_under =
            serde_json::from_str::<SaveRequest>(r#"{"title":"t","content":"c","scope":"_global"}"#)
                .unwrap_err();
        assert!(err_save_under.to_string().contains("global"));

        let err_search =
            serde_json::from_str::<SearchRequest>(r#"{"scopeFilter":"global"}"#).unwrap_err();
        assert!(err_search.to_string().contains("global"));

        let err_search_under =
            serde_json::from_str::<SearchRequest>(r#"{"scopeFilter":"_global"}"#).unwrap_err();
        assert!(err_search_under.to_string().contains("global"));

        let err_search_legacy_global =
            serde_json::from_str::<SearchRequest>(r#"{"scope":"global","scopeFilter":"default"}"#)
                .unwrap_err();
        assert!(err_search_legacy_global.to_string().contains("global"));

        let err_search_unknown =
            serde_json::from_str::<SearchRequest>(r#"{"scope":"unknown"}"#).unwrap_err();
        assert!(err_search_unknown.to_string().contains("unknown"));

        let err_consolidate_under = serde_json::from_str::<ConsolidateRequest>(
            r#"{"scope":"project","scopeFilter":"_global"}"#,
        )
        .unwrap_err();
        assert!(err_consolidate_under.to_string().contains("global"));
    }

    #[test]
    fn normalizes_legacy_desktop_scope_payloads_without_duplicate_field_error() {
        // Desktop memory panel sends both `scope: "project"` and `scopeFilter: "default"`.
        let list_req: ListRequest = serde_json::from_str(
            r#"{"projectRoot":"/repo","scope":"project","scopeFilter":"default","limit":500}"#,
        )
        .unwrap();
        assert_eq!(list_req.scope, Some(ScopeFilter::Shared));
        assert_eq!(list_req.scope_filter, Some(ScopeFilter::Auto));
        assert_eq!(
            list_req.effective_scope_filter().unwrap(),
            ScopeFilter::Auto
        );

        // Explicit `scopeFilter` overrides legacy `scope`.
        let wt_req: SearchRequest =
            serde_json::from_str(r#"{"scope":"project","scopeFilter":"worktree"}"#).unwrap();
        assert_eq!(wt_req.scope, Some(ScopeFilter::Shared));
        assert_eq!(wt_req.scope_filter, Some(ScopeFilter::Worktree));
        assert_eq!(
            wt_req.effective_scope_filter().unwrap(),
            ScopeFilter::Worktree
        );

        // When only legacy `scope` is provided, `effective_scope_filter` falls back to it.
        let legacy_only: SearchRequest = serde_json::from_str(r#"{"scope":"project"}"#).unwrap();
        assert_eq!(legacy_only.scope, Some(ScopeFilter::Shared));
        assert_eq!(legacy_only.scope_filter, None);
        assert_eq!(
            legacy_only.effective_scope_filter().unwrap(),
            ScopeFilter::Shared
        );

        // Empty query defaults to `ScopeFilter::Auto`.
        let empty_req = SearchRequest::default();
        assert_eq!(
            empty_req.effective_scope_filter().unwrap(),
            ScopeFilter::Auto
        );

        // Saving with legacy `scope: "project"` normalizes to `MemoryScope::Shared`
        // and preserves optional `conflictGuard` / `autoEvolve`.
        let save_req: SaveRequest = serde_json::from_str(
            r#"{"title":"Rule","content":"Body","scope":"project","conflictGuard":true,"autoEvolve":false}"#,
        )
        .unwrap();
        assert_eq!(save_req.scope, Some(MemoryScope::Shared));
        assert_eq!(save_req.conflict_guard, Some(true));
        assert_eq!(save_req.auto_evolve, Some(false));
        let serialized_save = serde_json::to_value(&save_req).unwrap();
        assert_eq!(serialized_save["scope"], "shared");
        assert_eq!(serialized_save["conflictGuard"], true);
        assert_eq!(serialized_save["autoEvolve"], false);

        // ConsolidateRequest supports all fields plus simultaneous `scope` & `scopeFilter`.
        let cons_req: ConsolidateRequest = serde_json::from_str(
            r#"{"projectRoot":"/repo","projectSlug":"repo","scope":"project","scopeFilter":"default","dryRun":true,"exactOnly":false}"#,
        )
        .unwrap();
        assert_eq!(cons_req.project_root.as_deref(), Some("/repo"));
        assert_eq!(cons_req.project_slug.as_deref(), Some("repo"));
        assert_eq!(cons_req.scope, Some(ScopeFilter::Shared));
        assert_eq!(cons_req.scope_filter, Some(ScopeFilter::Auto));
        assert_eq!(cons_req.dry_run, Some(true));
        assert_eq!(cons_req.exact_only, Some(false));
        assert_eq!(
            cons_req.effective_scope_filter().unwrap(),
            ScopeFilter::Auto
        );
    }

    #[test]
    fn memory_record_camel_case_roundtrip_matches_js_row_to_item() {
        let record = MemoryRecord {
            id: "mem_0123456789abcdef01234567".to_owned(),
            project_slug: "t3-hub".to_owned(),
            project_root: Some("/Users/dev/t3-hub".to_owned()),
            module: MemoryModule::Constraints,
            kind: "constraint".to_owned(),
            title: "Never restart T3".to_owned(),
            content: "Use hot reload instead of full restart.".to_owned(),
            agent: "user".to_owned(),
            tags: vec!["pinned".to_owned(), "core".to_owned()],
            content_hash: Some("deadbeef".to_owned()),
            created_at: "2026-12-01T00:00:00.000Z".to_owned(),
            updated_at: "2026-12-09T10:00:00.000Z".to_owned(),
            scope: MemoryScope::Worktree,
            worktree_id: "~abc123".to_owned(),
            branch_name: "feat/rust".to_owned(),
            version: 2,
            hit_count: 7,
            last_recalled_at: Some("2026-12-09T10:05:00.000Z".to_owned()),
            supersedes_id: None,
            history: vec![MemoryRevision {
                revision_id: "rev_1".to_owned(),
                version: 1,
                title: "Old title".to_owned(),
                content: "Old content".to_owned(),
                updated_at: "2026-12-01T00:00:00.000Z".to_owned(),
                agent: "user".to_owned(),
                reason: Some("updated".to_owned()),
            }],
            spec: Default::default(),
            score: Some(0.95),
        };

        let val = serde_json::to_value(&record).unwrap();
        assert_eq!(val["projectSlug"], "t3-hub");
        assert_eq!(val["projectRoot"], "/Users/dev/t3-hub");
        assert_eq!(val["module"], "constraints");
        assert_eq!(val["createdAt"], "2026-12-01T00:00:00.000Z");
        assert_eq!(val["updatedAt"], "2026-12-09T10:00:00.000Z");
        assert_eq!(val["scope"], "worktree");
        assert_eq!(val["worktreeId"], "~abc123");
        assert_eq!(val["branchName"], "feat/rust");
        assert_eq!(val["hitCount"], 7);
        assert_eq!(val["lastRecalledAt"], "2026-12-09T10:05:00.000Z");
        assert!(val.get("supersedesId").is_none());
        assert_eq!(val["history"][0]["revisionId"], "rev_1");

        let decoded: MemoryRecord = serde_json::from_value(val).unwrap();
        assert_eq!(decoded, record);
    }

    #[test]
    fn memory_record_accepts_js_snake_case_aliases() {
        let js_payload = r#"{
            "id": "mem_1",
            "projectSlug": "t3-hub",
            "module": "pitfalls",
            "kind": "pitfall",
            "title": "FIFO hang",
            "content": "Open with O_NONBLOCK",
            "agent": "neon",
            "createdAt": "2026-12-09T00:00:00Z",
            "updatedAt": "2026-12-09T00:00:00Z",
            "memory_scope": "shared",
            "worktree_id": "",
            "branch_name": "main"
        }"#;
        let rec: MemoryRecord = serde_json::from_str(js_payload).unwrap();
        assert_eq!(rec.scope, MemoryScope::Shared);
        assert_eq!(rec.branch_name, "main");
        assert_eq!(rec.version, 1);
        assert!(rec.tags.is_empty());
    }

    #[test]
    fn request_and_response_contracts_omit_none_fields_and_roundtrip() {
        let search_req = SearchRequest {
            project_root: Some("/repo".to_owned()),
            query: Some("sqlite wal".to_owned()),
            scope_filter: Some(ScopeFilter::Auto),
            limit: Some(10),
            ..SearchRequest::default()
        };
        let v = serde_json::to_value(&search_req).unwrap();
        assert_eq!(v["projectRoot"], "/repo");
        assert_eq!(v["scopeFilter"], "auto");
        assert!(v.get("minCosine").is_none());
        assert!(v.get("trackHits").is_none());
        assert_eq!(
            serde_json::from_value::<SearchRequest>(v).unwrap(),
            search_req
        );

        let overview = OverviewResponse {
            ok: true,
            current_project_slug: Some("t3-hub".to_owned()),
            total_memories: 12,
            projects: vec![ProjectSummary {
                slug: "t3-hub".to_owned(),
                title: "t3-hub".to_owned(),
                project_root: Some("/repo".to_owned()),
                total: 12,
                by_module: ModuleCounts {
                    constraints: 3,
                    architecture: 4,
                    pitfalls: 3,
                    topics: 2,
                },
                updated_at: Some("2026-12-09T00:00:00Z".to_owned()),
            }],
            vector_count: 10,
            worktree_memory_count: 2,
            health: Some(HealthResponse {
                ok: true,
                total: 12,
                pinned_count: 2,
                stale_count: 1,
                broken_links: vec![BrokenLink {
                    from_id: "mem_1".to_owned(),
                    from_title: "A".to_owned(),
                    target: "missing".to_owned(),
                }],
                isolated_count: 4,
                ceiling_status: CeilingStatus::Ok,
                broken_count: 1,
                error: None,
            }),
            error: None,
        };
        let ov = serde_json::to_value(&overview).unwrap();
        assert_eq!(ov["currentProjectSlug"], "t3-hub");
        assert_eq!(ov["vectorCount"], 10);
        assert_eq!(ov["worktreeMemoryCount"], 2);
        assert_eq!(ov["health"]["ceilingStatus"], "ok");
        assert_eq!(ov["health"]["brokenLinks"][0]["fromId"], "mem_1");
        assert_eq!(
            serde_json::from_value::<OverviewResponse>(ov).unwrap(),
            overview
        );

        let vec_stats = VectorStatsResponse {
            ok: true,
            vector_stats: Some(VectorStats {
                total_memories: 12,
                synced_vectors: 10,
                active_model_id: "qwen3-embedding".to_owned(),
                reindexing: false,
            }),
            error: None,
        };
        let vs = serde_json::to_value(&vec_stats).unwrap();
        assert_eq!(vs["vectorStats"]["syncedVectors"], 10);
        assert_eq!(
            serde_json::from_value::<VectorStatsResponse>(vs).unwrap(),
            vec_stats
        );

        let rb = RollbackRequest {
            project_root: Some("/repo".to_owned()),
            project_slug: None,
            id: "mem_1".to_owned(),
            revision_id: Some("rev_1".to_owned()),
            target_version: None,
            reject_protected_rollback: Some(true),
        };
        let rb_val = serde_json::to_value(&rb).unwrap();
        assert_eq!(rb_val["revisionId"], "rev_1");
        assert!(rb_val.get("targetVersion").is_none());
        assert_eq!(
            serde_json::from_value::<RollbackRequest>(rb_val).unwrap(),
            rb
        );

        let del = DeleteRequest {
            project_root: Some("/repo".to_owned()),
            project_slug: None,
            id: "mem_1".to_owned(),
        };
        let del_val = serde_json::to_value(&del).unwrap();
        assert_eq!(del_val["id"], "mem_1");
        assert!(del_val.get("projectSlug").is_none());
        assert_eq!(
            serde_json::from_value::<DeleteRequest>(del_val).unwrap(),
            del
        );
    }

    #[test]
    fn dream_state_new_fields_default_for_legacy_payloads_and_drift_report_camel_case() {
        let legacy = r#"{
            "scopeKey":"repo::shared","autoEnabled":true,"cooldownSecs":600,
            "lastRunAtMs":1,"lastSourceHash":"abc","lastRecordGen":2,
            "currentRecordGen":3,"openConflictCount":4,"updatedAt":"2026-12-01T00:00:00Z"
        }"#;
        let state: DreamState = serde_json::from_str(legacy).unwrap();
        assert_eq!(state.last_merged_count, 0);
        assert_eq!(state.last_conflicts_queued, 0);
        assert_eq!(state.last_outcome, "");

        let report = DriftScanReport {
            total_checked: 3,
            drifted_count: 1,
            items: vec![CodeAnchorDriftItem {
                record_id: "mem_1".to_owned(),
                title: "Anchor".to_owned(),
                module: "topics".to_owned(),
                missing_paths: vec!["src/gone.rs".to_owned()],
                stale_symbols: vec!["old_fn".to_owned()],
            }],
        };
        let val = serde_json::to_value(&report).unwrap();
        assert_eq!(val["totalChecked"], 3);
        assert_eq!(val["driftedCount"], 1);
        assert_eq!(val["items"][0]["recordId"], "mem_1");
        assert_eq!(val["items"][0]["missingPaths"][0], "src/gone.rs");
        assert_eq!(val["items"][0]["staleSymbols"][0], "old_fn");
        assert_eq!(
            serde_json::from_value::<DriftScanReport>(val).unwrap(),
            report
        );
    }
}

macro_rules! memory_enum {
    ($name:ident { $($variant:ident => $wire:literal),+ }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name { $(#[serde(rename=$wire)] $variant),+ }
        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }
        }
    }
}
memory_enum!(RecordType { Contract=>"contract", Regression=>"regression", Decision=>"decision" });
memory_enum!(LifecycleState { Active=>"active", Superseded=>"superseded", Retired=>"retired" });
memory_enum!(EvidenceState { Verified=>"verified", Drifted=>"drifted", Unverified=>"unverified" });
memory_enum!(VaultTier { Verified=>"verified", Candidate=>"candidate" });
memory_enum!(EdgeType { DependsOn=>"depends_on", Supersedes=>"supersedes", Contradicts=>"contradicts", References=>"references", SubsystemLink=>"subsystem_link" });
memory_enum!(ReviewAction { List=>"list", Approve=>"approve", Reject=>"reject", Audit=>"audit" });
memory_enum!(SourceOrigin { Agent=>"agent", CompanionBoss=>"companion_boss", Dream=>"dream", Migrated=>"migrated" });
memory_enum!(DefectState { Open=>"open", Deferred=>"deferred", Fixed=>"fixed", Wontfix=>"wontfix" });
memory_enum!(DefectSeverity { Critical=>"critical", High=>"high", Medium=>"medium", Low=>"low" });
memory_enum!(ConflictStatus { Open=>"open", ResolvedKeepOld=>"resolved_keep_old", ResolvedAcceptNew=>"resolved_accept_new", ResolvedMerged=>"resolved_merged", Dismissed=>"dismissed" });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordEdge {
    pub dst_id: String,
    pub rel_type: EdgeType,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CodeAnchor {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha: Option<String>,
}

/// Empty metadata preserves the legacy write contract. An explicit v2 write
/// without verification starts in quarantine.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecordSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_type: Option<RecordType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subsystem: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle_state: Option<LifecycleState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_state: Option<EvidenceState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_tier: Option<VaultTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchors: Option<Vec<CodeAnchor>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edges: Option<Vec<RecordEdge>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<SourceOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defect_state: Option<DefectState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<DefectSeverity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_blocker: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
}

/// Single-source Dreaming state persisted per project scope in Vault A.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DreamState {
    pub scope_key: String,
    pub auto_enabled: bool,
    pub cooldown_secs: u64,
    pub last_run_at_ms: i64,
    pub last_source_hash: String,
    pub last_record_gen: i64,
    pub current_record_gen: i64,
    pub open_conflict_count: u64,
    pub updated_at: String,
    /// Exact duplicates merged by the last completed Pass A run.
    #[serde(default)]
    pub last_merged_count: u64,
    /// Conflicts queued by the last completed Pass A run.
    #[serde(default)]
    pub last_conflicts_queued: u64,
    /// Outcome of the most recent Pass A attempt (`"ran"`,
    /// `"skipped_cooldown"`, `"skipped_no_delta"`, `"skipped_disabled"`, or `""`).
    #[serde(default)]
    pub last_outcome: String,
}

/// One record whose structured or inline code anchors no longer resolve.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeAnchorDriftItem {
    pub record_id: String,
    pub title: String,
    pub module: String,
    pub missing_paths: Vec<String>,
    pub stale_symbols: Vec<String>,
}

/// Aggregate result of a read-only code-anchor drift scan over active records.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftScanReport {
    pub total_checked: u64,
    pub drifted_count: u64,
    pub items: Vec<CodeAnchorDriftItem>,
}

/// A conflict surfaced by single-source Dreaming for explicit boss decision
/// (never silently overwritten).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictEntry {
    pub id: String,
    pub scope_key: String,
    pub existing_record_id: String,
    pub proposed_record_id: String,
    pub existing_title: String,
    pub proposed_title: String,
    pub conflict_reason: String,
    pub summary: String,
    pub status: ConflictStatus,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
}

/// High-risk or explicitly release-blocking skipped/open defect tracked in Vault A.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseBlockerDefect {
    pub id: String,
    pub title: String,
    pub content: String,
    pub defect_state: DefectState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<DefectSeverity>,
    pub release_blocker: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    pub updated_at: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportSpecRequest {
    pub project_root: String,
    pub subsystem: Option<String>,
    #[serde(default)]
    pub include_transitive: bool,
    pub max_depth: Option<u8>,
    #[serde(default)]
    pub include_candidates: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CandidateReviewRequest {
    pub project_root: String,
    pub action: ReviewAction,
    pub id: Option<String>,
}
