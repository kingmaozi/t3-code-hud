//! Public data structures and base-ref allowlist for Git Graph and branch diff analysis.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Allowed `baseRef` values for `git:branchDiffDetail` (strict allowlist preventing argument injection).
pub const ALLOWED_BASE_REFS: [&str; 5] = ["HEAD", "origin/main", "origin/master", "main", "master"];

/// Returns `true` iff `base_ref` is in the strict [`ALLOWED_BASE_REFS`] whitelist.
#[must_use]
pub fn is_allowed_base_ref(base_ref: &str) -> bool {
    ALLOWED_BASE_REFS.contains(&base_ref)
}

/// Parent edge geometry kind inside a commit swimlane row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParentConnectionKind {
    /// Straight continuation down the same lane.
    #[serde(rename = "primary")]
    Primary,
    /// First parent already occupies another lane (branch merges into existing lane).
    #[serde(rename = "merge-into")]
    MergeInto,
    /// Secondary parent (merge commit's extra parent branch).
    #[serde(rename = "branch-parent")]
    BranchParent,
}

/// Directed edge from a commit's lane to one of its parent lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParentConnection {
    /// Source lane index of the child commit.
    pub from_lane: usize,
    /// Target lane index of the parent commit.
    pub to_lane: usize,
    /// Edge classification (`"primary"`, `"merge-into"`, `"branch-parent"`).
    #[serde(rename = "type")]
    pub kind: ParentConnectionKind,
}

/// Ref badge kind extracted from `git log --format=%D`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitRefKind {
    /// `HEAD` or `HEAD -> <branch>`.
    Head,
    /// Annotated or lightweight tag.
    Tag,
    /// Remote-tracking ref (contains `/`).
    Remote,
    /// Local branch ref.
    Branch,
}

/// Filtered ref badge attached to a commit (`refs/t3/*` excluded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRef {
    /// Ref classification (`head`, `tag`, `remote`, `branch`).
    pub kind: GitRefKind,
    /// Display label.
    pub label: String,
    /// Whether this ref represents `HEAD`.
    pub is_head: bool,
}

/// Line and file count bucket for code, test, or total diff statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffStatBucket {
    /// Lines added.
    pub added: u64,
    /// Lines deleted.
    pub deleted: u64,
    /// File count.
    pub files: u64,
}

/// Code vs test vs total diff statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffStats {
    /// Non-test source/config files.
    pub code: DiffStatBucket,
    /// Test/spec/fixture files.
    pub test: DiffStatBucket,
    /// Combined totals.
    pub total: DiffStatBucket,
}

/// A commit node in the Git Graph with computed swimlane geometry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommit {
    /// Full 40-char commit SHA.
    pub hash: String,
    /// Abbreviated commit SHA.
    pub short_hash: String,
    /// Parent commit SHAs in order (`parents[0]` is primary parent).
    pub parents: Vec<String>,
    /// Filtered refs attached to this commit.
    pub refs: Vec<GitRef>,
    /// Commit author name.
    pub author: String,
    /// Relative author time (`%ar`).
    pub rel_time: String,
    /// Commit Unix timestamp in seconds (`%ct`).
    pub timestamp: i64,
    /// Commit subject line (`%s`).
    pub subject: String,
    /// Per-commit diff stats when `--numstat` succeeded and touched at least one file.
    pub diff_stats: Option<DiffStats>,
    /// Assigned swimlane column index (`0..max_lanes`).
    pub lane: usize,
    /// All lane indices that routed into this commit.
    pub incoming_lanes: Vec<usize>,
    /// Active lane indices passing vertically past this commit.
    pub pass_through_lanes: Vec<usize>,
    /// Outgoing edges to parent commits.
    pub parent_connections: Vec<ParentConnection>,
}

/// Output of [`super::build_swimlanes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwimlaneLayout {
    /// Commits annotated with lane geometry.
    pub commits: Vec<GitCommit>,
    /// Maximum concurrent lane width (`>= 1`).
    pub max_lanes: usize,
}

/// Working-tree dirty status parsed from `git status --porcelain`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkingTreeStatus {
    /// `true` when working tree has no tracked or untracked changes.
    pub clean: bool,
    /// Total lines returned by `git status --porcelain`.
    pub total: usize,
    /// Files with staged index modifications.
    pub staged: usize,
    /// Files with unstaged working-tree modifications.
    pub modified: usize,
    /// Untracked files (`??`).
    pub untracked: usize,
}

/// Summary of branch or worktree diff probed during `get_git_graph`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDiffSummary {
    /// Matched baseline ref (`origin/main`, `main`, `HEAD`, etc.).
    pub base_ref: String,
    /// `"branch"` or `"worktree"`.
    pub kind: String,
    /// Code vs test diff stats against `base_ref`.
    pub diff_stats: DiffStats,
}

/// Response returned by [`super::get_git_graph`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitGraphResponse {
    /// Whether git history was loaded cleanly.
    pub ok: bool,
    /// Canonical repository path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    /// Project directory basename.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_title: Option<String>,
    /// Current branch name or `"HEAD"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_branch: Option<String>,
    /// Working tree cleanliness and dirty counts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_tree: Option<WorkingTreeStatus>,
    /// Probed diff against base branch or `HEAD`.
    pub branch_diff: Option<BranchDiffSummary>,
    /// Present and `true` if `--numstat` degraded to plain `git log`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stats_degraded: bool,
    /// Maximum swimlane column count (`>= 1`).
    pub max_lanes: usize,
    /// Ordered commits with swimlane assignments.
    pub commits: Vec<GitCommit>,
    /// Error description when `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// File category in diff file listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileCategory {
    /// Production/source/config file.
    Code,
    /// Test/spec/fixture file.
    Test,
}

/// Raw file entry parsed from `git diff --numstat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NumstatFile {
    /// Lines added (`None` for binary `-`).
    pub added: Option<u64>,
    /// Lines deleted (`None` for binary `-`).
    pub deleted: Option<u64>,
    /// Path reported by git.
    pub path: String,
}

/// Annotated file entry returned by `git:branchDiffDetail` and `get_commit_detail`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffFileEntry {
    /// Lines added (`None` for binary `-`).
    pub added: Option<u64>,
    /// Lines deleted (`None` for binary `-`).
    pub deleted: Option<u64>,
    /// Path reported by git.
    pub path: String,
    /// `"code"` or `"test"`.
    pub category: FileCategory,
    /// Number of static insights attributed to this file.
    pub insight_count: usize,
}

/// Source location attached to a static diff insight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InsightLocation {
    /// Normalized repo-relative file path.
    pub file: String,
    /// 1-based line number in the new file, if line-scoped.
    pub line: Option<usize>,
    /// Short code or line-count snippet (<= 120 chars).
    pub snippet: String,
}

/// Static over-defensive / code-quality insight emitted by [`super::analyze_commit_diff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffInsight {
    /// Stable insight rule ID (e.g. `"empty-catch"`, `"deep-defensive-chain"`).
    pub id: String,
    /// Category (`"over_defensive"` or `"optimizable"`).
    pub category: String,
    /// Severity (`"warn"` or `"info"`).
    pub severity: String,
    /// Chinese title.
    pub title_zh: String,
    /// English title.
    pub title_en: String,
    /// Chinese detail explanation.
    pub detail_zh: String,
    /// English detail explanation.
    pub detail_en: String,
    /// Total hit count.
    pub count: usize,
    /// Up to 6 representative locations.
    pub locations: Vec<InsightLocation>,
}

/// Output of [`super::analyze_commit_diff`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffAnalysis {
    /// Code vs test vs total diff statistics.
    pub diff_stats: DiffStats,
    /// Emitted static insights.
    pub insights: Vec<DiffInsight>,
    /// Per-normalized-file hit counts.
    pub file_insight_counts: HashMap<String, usize>,
}

/// Request parameters for [`super::get_branch_diff_detail`] (`git:branchDiffDetail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDiffDetailRequest {
    /// Local repository directory path.
    pub repo_path: PathBuf,
    /// Baseline reference (must be in [`ALLOWED_BASE_REFS`]).
    pub base_ref: String,
}

/// Response returned by [`super::get_branch_diff_detail`] (`git:branchDiffDetail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDiffDetailResponse {
    /// Whether the branch diff was computed cleanly.
    pub ok: bool,
    /// Equals `base_ref` when `ok == true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Always `true` when `ok == true`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_branch_diff: bool,
    /// Validated baseline ref.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// Empty string for branch diff compatibility.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_name: Option<String>,
    /// Empty string for branch diff compatibility.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_email: Option<String>,
    /// Empty string for branch diff compatibility.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_date: Option<String>,
    /// Human-readable summary message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Up to 80 changed files tagged with `category` and `insightCount`.
    #[serde(default)]
    pub files: Vec<DiffFileEntry>,
    /// Code vs test vs total line/file statistics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_stats: Option<DiffStats>,
    /// Static over-defensive / optimizable insights.
    #[serde(default)]
    pub insights: Vec<DiffInsight>,
    /// Unified diff text truncated at 36,000 characters.
    #[serde(default)]
    pub patch: String,
    /// Set when `git diff --unified=2` failed while `--numstat` succeeded.
    #[serde(default, skip_serializing_if = "is_false")]
    pub diff_unavailable: bool,
    /// Set when insights could not be computed due to patch failure.
    #[serde(default, skip_serializing_if = "is_false")]
    pub insights_unavailable: bool,
    /// Underlying patch error message, if patch failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_error: Option<String>,
    /// Top-level error when `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}
