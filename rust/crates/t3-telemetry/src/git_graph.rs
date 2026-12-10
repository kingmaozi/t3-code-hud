//! Git Graph swimlane layout engine, working-tree status parser, and `git:branchDiffDetail` analyzer.
//!
//! Aligns with `buildSwimlanes`, `parseRefs`, `getGitGraph`, `analyzeCommitDiff`,
//! and `getBranchDiffDetail` in `src/backend.cjs`.

pub use crate::git_detail::{CommitDetailResponse, get_commit_detail, is_valid_commit_sha};
pub use crate::git_remote::{build_remote_commit_detail, build_remote_git_graph};

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const MAX_DIFF_FILES: usize = 80;
const MAX_PATCH_CHARS: usize = 36_000;
const INSIGHT_MAX_PATTERN_LINE_LEN: usize = 4_000;
const BRANCH_DIFF_CANDIDATES: [&str; 4] = ["origin/main", "origin/master", "main", "master"];

/// Default wall-clock timeout for a single read-only `git` subprocess (`5s`).
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Default maximum stdout bytes buffered from a `git` subprocess (`8 MiB`).
pub const DEFAULT_MAX_GIT_STDOUT_BYTES: usize = 8 * 1024 * 1024;

/// Default maximum stderr bytes buffered from a `git` subprocess (`256 KiB`).
pub const DEFAULT_MAX_GIT_STDERR_BYTES: usize = 256 * 1024;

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

/// Output of [`build_swimlanes`].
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

/// Response returned by [`get_git_graph`].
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

/// Static over-defensive / code-quality insight emitted by [`analyze_commit_diff`].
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

/// Output of [`analyze_commit_diff`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffAnalysis {
    /// Code vs test vs total diff statistics.
    pub diff_stats: DiffStats,
    /// Emitted static insights.
    pub insights: Vec<DiffInsight>,
    /// Per-normalized-file hit counts.
    pub file_insight_counts: HashMap<String, usize>,
}

/// Request parameters for [`get_branch_diff_detail`] (`git:branchDiffDetail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDiffDetailRequest {
    /// Local repository directory path.
    pub repo_path: PathBuf,
    /// Baseline reference (must be in [`ALLOWED_BASE_REFS`]).
    pub base_ref: String,
}

/// Response returned by [`get_branch_diff_detail`] (`git:branchDiffDetail`).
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

/// Computes Git Graph swimlane assignments and parent edge connections.
#[must_use]
pub fn build_swimlanes(mut commits: Vec<GitCommit>) -> SwimlaneLayout {
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut max_lanes: usize = 1;

    for commit in &mut commits {
        let mut incoming_lanes = Vec::new();
        let mut found_lane: Option<usize> = None;

        for (i, slot) in lanes.iter().enumerate() {
            if slot.as_deref() == Some(commit.hash.as_str()) {
                if found_lane.is_none() {
                    found_lane = Some(i);
                }
                incoming_lanes.push(i);
            }
        }

        let lane = match found_lane {
            Some(idx) => idx,
            None => match lanes.iter().position(Option::is_none) {
                Some(empty_idx) => {
                    lanes[empty_idx] = Some(commit.hash.clone());
                    empty_idx
                }
                None => {
                    let idx = lanes.len();
                    lanes.push(Some(commit.hash.clone()));
                    idx
                }
            },
        };

        let mut pass_through_lanes = Vec::new();
        for (i, slot) in lanes.iter().enumerate() {
            if let Some(h) = slot.as_deref()
                && h != commit.hash.as_str()
            {
                pass_through_lanes.push(i);
            }
        }

        for (i, slot) in lanes.iter_mut().enumerate() {
            if i != lane && slot.as_deref() == Some(commit.hash.as_str()) {
                *slot = None;
            }
        }

        let mut parent_connections = Vec::new();
        if commit.parents.is_empty() {
            if let Some(slot) = lanes.get_mut(lane) {
                *slot = None;
            }
        } else {
            let first_parent = &commit.parents[0];
            let existing_first = lanes
                .iter()
                .position(|slot| slot.as_deref() == Some(first_parent.as_str()));

            if let Some(ef) = existing_first
                && ef != lane
            {
                parent_connections.push(ParentConnection {
                    from_lane: lane,
                    to_lane: ef,
                    kind: ParentConnectionKind::MergeInto,
                });
                if let Some(slot) = lanes.get_mut(lane) {
                    *slot = None;
                }
            } else {
                if let Some(slot) = lanes.get_mut(lane) {
                    *slot = Some(first_parent.clone());
                }
                parent_connections.push(ParentConnection {
                    from_lane: lane,
                    to_lane: lane,
                    kind: ParentConnectionKind::Primary,
                });
            }

            for parent_hash in &commit.parents[1..] {
                let p_lane = match lanes
                    .iter()
                    .position(|slot| slot.as_deref() == Some(parent_hash.as_str()))
                {
                    Some(idx) => idx,
                    None => match lanes.iter().position(Option::is_none) {
                        Some(empty_idx) => {
                            lanes[empty_idx] = Some(parent_hash.clone());
                            empty_idx
                        }
                        None => {
                            let idx = lanes.len();
                            lanes.push(Some(parent_hash.clone()));
                            idx
                        }
                    },
                };
                parent_connections.push(ParentConnection {
                    from_lane: lane,
                    to_lane: p_lane,
                    kind: ParentConnectionKind::BranchParent,
                });
            }
        }

        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        if lanes.len() > max_lanes {
            max_lanes = lanes.len();
        }
        if lane + 1 > max_lanes {
            max_lanes = lane + 1;
        }

        commit.lane = lane;
        commit.incoming_lanes = incoming_lanes;
        commit.pass_through_lanes = pass_through_lanes;
        commit.parent_connections = parent_connections;
    }

    SwimlaneLayout { commits, max_lanes }
}

/// Parses `git log --format=%D` decoration strings, filtering out internal `refs/t3/*` snapshots.
#[must_use]
pub fn parse_refs(decorate_str: &str) -> Vec<GitRef> {
    if decorate_str.trim().is_empty() {
        return Vec::new();
    }
    decorate_str
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            if let Some(rest) = raw.strip_prefix("HEAD -> ") {
                GitRef {
                    kind: GitRefKind::Head,
                    label: rest.trim().to_owned(),
                    is_head: true,
                }
            } else if raw == "HEAD" {
                GitRef {
                    kind: GitRefKind::Head,
                    label: "HEAD".to_owned(),
                    is_head: true,
                }
            } else if let Some(rest) = raw.strip_prefix("tag: ") {
                GitRef {
                    kind: GitRefKind::Tag,
                    label: rest.trim().to_owned(),
                    is_head: false,
                }
            } else if raw.contains('/') {
                GitRef {
                    kind: GitRefKind::Remote,
                    label: raw.to_owned(),
                    is_head: false,
                }
            } else {
                GitRef {
                    kind: GitRefKind::Branch,
                    label: raw.to_owned(),
                    is_head: false,
                }
            }
        })
        .filter(|r| !r.label.starts_with("refs/t3/") && !r.label.contains("t3/checkpoint"))
        .collect()
}

/// Loads Git Graph history, swimlane geometry, working-tree status, and probed branch diff for `repo_path`.
#[must_use]
pub fn get_git_graph(repo_path: impl AsRef<Path>, max_commits: usize) -> GitGraphResponse {
    let canonical = match verify_git_repo(repo_path.as_ref()) {
        Ok(p) => p,
        Err(msg) => {
            return GitGraphResponse {
                ok: false,
                repo_path: Some(repo_path.as_ref().to_string_lossy().to_string()),
                project_title: None,
                current_branch: None,
                working_tree: None,
                branch_diff: None,
                stats_degraded: false,
                max_lanes: 1,
                commits: Vec::new(),
                error: Some(msg),
            };
        }
    };

    let limit = if max_commits == 0 {
        100
    } else {
        max_commits.clamp(20, 250)
    };
    let limit_str = limit.to_string();
    let format_arg = "--pretty=format:\x1e%H\x1f%h\x1f%P\x1f%D\x1f%an\x1f%ar\x1f%ct\x1f%s\x1f";

    let mut stats_degraded = false;
    let log_stdout = match run_git(
        &canonical,
        &[
            "log",
            "--branches",
            "--remotes",
            "--tags",
            "HEAD",
            "--topo-order",
            "--numstat",
            "-n",
            &limit_str,
            format_arg,
        ],
    ) {
        Ok(out) => out,
        Err(_) => {
            stats_degraded = true;
            match run_git(
                &canonical,
                &[
                    "log",
                    "--branches",
                    "--remotes",
                    "--tags",
                    "HEAD",
                    "--topo-order",
                    "-n",
                    &limit_str,
                    format_arg,
                ],
            ) {
                Ok(out) => out,
                Err(err_msg) => {
                    return GitGraphResponse {
                        ok: false,
                        repo_path: Some(canonical.to_string_lossy().to_string()),
                        project_title: None,
                        current_branch: None,
                        working_tree: None,
                        branch_diff: None,
                        stats_degraded: true,
                        max_lanes: 1,
                        commits: Vec::new(),
                        error: Some(err_msg),
                    };
                }
            }
        }
    };

    let status_stdout = run_git(&canonical, &["status", "--porcelain"]).unwrap_or_default();
    let branch_stdout = run_git(&canonical, &["branch", "--show-current"]).unwrap_or_default();
    let branch_diff = probe_branch_diff(&canonical);

    let working_tree = parse_working_tree_status(&status_stdout);
    let parsed_commits = parse_git_log_records(&log_stdout, stats_degraded);
    let layout = build_swimlanes(parsed_commits);

    let current_branch = {
        let trimmed = branch_stdout.trim();
        if trimmed.is_empty() {
            "HEAD".to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    let project_title = canonical
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    GitGraphResponse {
        ok: true,
        repo_path: Some(canonical.to_string_lossy().to_string()),
        project_title: Some(project_title),
        current_branch: Some(current_branch),
        working_tree: Some(working_tree),
        branch_diff,
        stats_degraded,
        max_lanes: layout.max_lanes,
        commits: layout.commits,
        error: None,
    }
}

/// Computes `git:branchDiffDetail` with strict `baseRef` whitelist validation and static insights.
#[must_use]
pub fn get_branch_diff_detail(req: &BranchDiffDetailRequest) -> BranchDiffDetailResponse {
    if !is_allowed_base_ref(&req.base_ref) {
        return BranchDiffDetailResponse {
            ok: false,
            hash: None,
            is_branch_diff: false,
            base_ref: None,
            author_name: None,
            author_email: None,
            author_date: None,
            message: None,
            files: Vec::new(),
            diff_stats: None,
            insights: Vec::new(),
            patch: String::new(),
            diff_unavailable: false,
            insights_unavailable: false,
            patch_error: None,
            error: Some("非法基线引用 baseRef".to_owned()),
        };
    }

    let canonical = match verify_git_repo(&req.repo_path) {
        Ok(p) => p,
        Err(msg) => {
            return BranchDiffDetailResponse {
                ok: false,
                hash: None,
                is_branch_diff: false,
                base_ref: None,
                author_name: None,
                author_email: None,
                author_date: None,
                message: None,
                files: Vec::new(),
                diff_stats: None,
                insights: Vec::new(),
                patch: String::new(),
                diff_unavailable: false,
                insights_unavailable: false,
                patch_error: None,
                error: Some(msg),
            };
        }
    };

    let stat_stdout = match run_git(&canonical, &["diff", "--numstat", &req.base_ref, "--"]) {
        Ok(out) => out,
        Err(msg) => {
            return BranchDiffDetailResponse {
                ok: false,
                hash: None,
                is_branch_diff: false,
                base_ref: None,
                author_name: None,
                author_email: None,
                author_date: None,
                message: None,
                files: Vec::new(),
                diff_stats: None,
                insights: Vec::new(),
                patch: String::new(),
                diff_unavailable: false,
                insights_unavailable: false,
                patch_error: None,
                error: Some(msg),
            };
        }
    };

    let (raw_diff, patch_failed, patch_error) =
        match run_git(&canonical, &["diff", "--unified=2", &req.base_ref, "--"]) {
            Ok(out) => (out, false, None),
            Err(err_msg) => (String::new(), true, Some(err_msg)),
        };

    let branch_stdout = run_git(&canonical, &["branch", "--show-current"]).unwrap_or_default();
    let branch_label = {
        let trimmed = branch_stdout.trim();
        if trimmed.is_empty() { "HEAD" } else { trimmed }
    };

    let all_files = parse_numstat_lines(&stat_stdout);
    let analysis = if patch_failed {
        DiffAnalysis {
            diff_stats: compute_diff_stats(&all_files),
            insights: Vec::new(),
            file_insight_counts: HashMap::new(),
        }
    } else {
        analyze_commit_diff(&all_files, &raw_diff)
    };

    let files = all_files
        .iter()
        .take(MAX_DIFF_FILES)
        .map(|f| {
            let norm = normalize_git_diff_path(&f.path);
            let category = if is_test_file_path(&f.path) {
                FileCategory::Test
            } else {
                FileCategory::Code
            };
            let insight_count = if patch_failed {
                0
            } else {
                analysis
                    .file_insight_counts
                    .get(&norm)
                    .or_else(|| analysis.file_insight_counts.get(&f.path))
                    .copied()
                    .unwrap_or(0)
            };
            DiffFileEntry {
                added: f.added,
                deleted: f.deleted,
                path: f.path.clone(),
                category,
                insight_count,
            }
        })
        .collect();

    let patch = if patch_failed {
        String::new()
    } else {
        truncate_patch_chars(&raw_diff, MAX_PATCH_CHARS)
    };

    let message = if req.base_ref == "HEAD" {
        format!("工作区未提交改动 ({branch_label} vs HEAD)")
    } else {
        format!("分支累计改动 ({branch_label} vs {})", req.base_ref)
    };

    BranchDiffDetailResponse {
        ok: true,
        hash: Some(req.base_ref.clone()),
        is_branch_diff: true,
        base_ref: Some(req.base_ref.clone()),
        author_name: Some(String::new()),
        author_email: Some(String::new()),
        author_date: Some(String::new()),
        message: Some(message),
        files,
        diff_stats: Some(analysis.diff_stats),
        insights: analysis.insights,
        patch,
        diff_unavailable: patch_failed,
        insights_unavailable: patch_failed,
        patch_error,
        error: None,
    }
}

/// Normalizes a git diff path (strips quotes, expands `{a => b}` / `a => b` renames, normalizes slashes).
#[must_use]
pub fn normalize_git_diff_path(file_path: &str) -> String {
    let mut p = file_path.trim().to_owned();
    if p.len() >= 2 && p.starts_with('"') && p.ends_with('"') {
        p = p[1..p.len() - 1].to_owned();
    }
    p = p.replace('\\', "/");
    if p.is_empty() {
        return String::new();
    }
    if let Some(re) = brace_rename_regex()
        && re.is_match(&p)
    {
        p = re.replace_all(&p, "$1").into_owned();
    } else if let Some(idx) = p.rfind(" => ") {
        p = p[idx + 4..].to_owned();
    }
    let mut collapsed = String::with_capacity(p.len());
    let mut prev_slash = false;
    for ch in p.chars() {
        if ch == '/' {
            if !prev_slash && !collapsed.is_empty() {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    collapsed
}

/// Classifies whether a repository path is a test/spec/fixture file.
#[must_use]
pub fn is_test_file_path(file_path: &str) -> bool {
    let norm = normalize_git_diff_path(file_path);
    if norm.is_empty() {
        return false;
    }
    test_file_regexes()
        .iter()
        .any(|opt| opt.as_ref().is_some_and(|re| re.is_match(&norm)))
}

/// Computes code vs test vs total diff statistics from parsed `--numstat` entries.
#[must_use]
pub fn compute_diff_stats(files: &[NumstatFile]) -> DiffStats {
    let mut code = DiffStatBucket::default();
    let mut test = DiffStatBucket::default();
    for f in files {
        let bucket = if is_test_file_path(&f.path) {
            &mut test
        } else {
            &mut code
        };
        bucket.added = bucket.added.saturating_add(f.added.unwrap_or(0));
        bucket.deleted = bucket.deleted.saturating_add(f.deleted.unwrap_or(0));
        bucket.files = bucket.files.saturating_add(1);
    }
    DiffStats {
        code,
        test,
        total: DiffStatBucket {
            added: code.added.saturating_add(test.added),
            deleted: code.deleted.saturating_add(test.deleted),
            files: code.files.saturating_add(test.files),
        },
    }
}

/// Parses `git diff --numstat` output lines.
#[must_use]
pub fn parse_numstat_lines(text: &str) -> Vec<NumstatFile> {
    let mut files = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(add_str), Some(del_str), Some(file_path)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if file_path.is_empty() {
            continue;
        }
        let added = match parse_numstat_col(add_str) {
            Some(v) => v,
            None => continue,
        };
        let deleted = match parse_numstat_col(del_str) {
            Some(v) => v,
            None => continue,
        };
        files.push(NumstatFile {
            added,
            deleted,
            path: file_path.to_owned(),
        });
    }
    files
}

fn parse_numstat_col(col: &str) -> Option<Option<u64>> {
    if col == "-" {
        return Some(None);
    }
    if !col.is_empty() && col.bytes().all(|b| b.is_ascii_digit()) {
        return col.parse::<u64>().ok().map(Some);
    }
    None
}

/// Runs static over-defensive and code-quality analysis on a unified diff and numstat list.
#[must_use]
pub fn analyze_commit_diff(files: &[NumstatFile], raw_diff: &str) -> DiffAnalysis {
    let diff_stats = compute_diff_stats(files);
    let mut insights: Vec<DiffInsight> = Vec::new();
    let mut file_insight_counts: HashMap<String, usize> = HashMap::new();

    let mut record_file_hit = |file_path: &str| {
        if !file_path.is_empty() {
            let entry = file_insight_counts.entry(file_path.to_owned()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    };

    // Parse added lines for non-test, non-skipped source files using hunk line-count state machine.
    let mut added_by_file: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    if !raw_diff.is_empty() {
        let mut current_file: Option<String> = None;
        let mut current_new_line: usize = 0;
        let mut in_hunk = false;
        let mut remaining_old: usize = 0;
        let mut remaining_new: usize = 0;

        for raw_line in raw_diff.split('\n') {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.starts_with("diff --git ") {
                current_file = extract_diff_git_target(line);
                current_new_line = 0;
                in_hunk = false;
                remaining_old = 0;
                remaining_new = 0;
                continue;
            }

            let inside_active_hunk = in_hunk && (remaining_old > 0 || remaining_new > 0);
            if !inside_active_hunk {
                if line.starts_with("--- ") {
                    in_hunk = false;
                    remaining_old = 0;
                    remaining_new = 0;
                    continue;
                }
                if let Some(rest) = line.strip_prefix("+++ ") {
                    in_hunk = false;
                    remaining_old = 0;
                    remaining_new = 0;
                    let target = rest.split('\t').next().unwrap_or("").trim();
                    if target == "/dev/null" {
                        current_file = None;
                    } else if let Some(b_path) = target.strip_prefix("b/") {
                        current_file = Some(normalize_git_diff_path(b_path));
                    } else if target.starts_with("\"b/")
                        && target.ends_with('"')
                        && target.len() > 4
                    {
                        current_file = Some(normalize_git_diff_path(&target[3..target.len() - 1]));
                    }
                    continue;
                }
                if line.starts_with("@@ ") {
                    if let Some((old_c, new_start, new_c)) = parse_hunk_header(line) {
                        remaining_old = old_c;
                        current_new_line = new_start;
                        remaining_new = new_c;
                        in_hunk = remaining_old > 0 || remaining_new > 0;
                    }
                    continue;
                }
                continue;
            }

            if line.starts_with("\\ No newline at end of file") {
                continue;
            }
            if let Some(added_content) = line.strip_prefix('+') {
                let line_no = current_new_line;
                current_new_line = current_new_line.saturating_add(1);
                remaining_new = remaining_new.saturating_sub(1);
                if remaining_old == 0 && remaining_new == 0 {
                    in_hunk = false;
                }
                if let Some(cf) = current_file.as_deref()
                    && !is_test_file_path(cf)
                    && !is_insight_skipped_path(cf)
                    && is_insight_source_ext(cf)
                {
                    added_by_file
                        .entry(cf.to_owned())
                        .or_default()
                        .push((line_no, added_content.to_owned()));
                }
            } else if line.starts_with('-') {
                remaining_old = remaining_old.saturating_sub(1);
                if remaining_old == 0 && remaining_new == 0 {
                    in_hunk = false;
                }
            } else if line.starts_with(' ') {
                current_new_line = current_new_line.saturating_add(1);
                remaining_old = remaining_old.saturating_sub(1);
                remaining_new = remaining_new.saturating_sub(1);
                if remaining_old == 0 && remaining_new == 0 {
                    in_hunk = false;
                }
            } else if line.starts_with("@@ ")
                && let Some((old_c, new_start, new_c)) = parse_hunk_header(line)
            {
                remaining_old = old_c;
                current_new_line = new_start;
                remaining_new = new_c;
                in_hunk = remaining_old > 0 || remaining_new > 0;
            }
        }
    }

    let mut deep_chain_hits: Vec<InsightLocation> = Vec::new();
    let mut empty_catch_hits: Vec<InsightLocation> = Vec::new();
    let mut redundant_guard_hits: Vec<InsightLocation> = Vec::new();
    let mut repeated_guard_hits: Vec<InsightLocation> = Vec::new();
    let mut repeated_guard_total: usize = 0;
    let mut repeated_guard_files: usize = 0;
    let mut long_or_deep_hits: Vec<InsightLocation> = Vec::new();
    let mut debug_stmt_hits: Vec<InsightLocation> = Vec::new();

    for (file, added_lines) in &added_by_file {
        let mut file_type_guard_hits: Vec<InsightLocation> = Vec::new();
        let mut file_type_guard_count: usize = 0;
        let is_debug_skipped_dir = is_debug_skipped_directory(file);

        for (idx, (line_no, content)) in added_lines.iter().enumerate() {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                continue;
            }

            // 7. long-or-deep-code
            if !is_long_line_excluded(content) {
                let mut lead_spaces: usize = 0;
                let mut lead_tabs: usize = 0;
                for ch in content.chars() {
                    if ch == ' ' {
                        lead_spaces += 1;
                    } else if ch == '\t' {
                        lead_tabs += 1;
                    } else {
                        break;
                    }
                }
                if content.chars().count() > 220
                    || lead_spaces >= 14
                    || lead_tabs >= 7
                    || lead_spaces + lead_tabs * 2 >= 14
                {
                    long_or_deep_hits.push(InsightLocation {
                        file: file.clone(),
                        line: Some(*line_no),
                        snippet: truncate_insight_snippet(content),
                    });
                }
            }

            if content.len() > INSIGHT_MAX_PATTERN_LINE_LEN {
                continue;
            }

            let is_comment_only = trimmed.starts_with("//")
                || trimmed.starts_with("/*")
                || trimmed.starts_with('*')
                || trimmed.starts_with('#');
            if is_comment_only {
                continue;
            }

            // 1. deep-defensive-chain
            let opt_chain_count = content.matches("?.").count();
            let fallback_count = content.matches("??").count() + content.matches("||").count();
            if opt_chain_count >= 4 || (opt_chain_count >= 2 && fallback_count >= 2) {
                deep_chain_hits.push(InsightLocation {
                    file: file.clone(),
                    line: Some(*line_no),
                    snippet: truncate_insight_snippet(content),
                });
            }

            // 2. empty-catch (linear O(n) scan + multi-line added catch block)
            match inspect_catch_on_line(content) {
                Some(CatchKind::Empty) => {
                    empty_catch_hits.push(InsightLocation {
                        file: file.clone(),
                        line: Some(*line_no),
                        snippet: truncate_insight_snippet(content),
                    });
                }
                Some(CatchKind::Open) => {
                    let mut j = idx + 1;
                    let mut expected_line = line_no.saturating_add(1);
                    while j < added_lines.len() && j <= idx + 3 {
                        let (next_line_no, next_content) = &added_lines[j];
                        if *next_line_no != expected_line {
                            break;
                        }
                        let next_trim = next_content.trim();
                        if is_closing_catch_brace(next_trim) {
                            empty_catch_hits.push(InsightLocation {
                                file: file.clone(),
                                line: Some(*line_no),
                                snippet: truncate_insight_snippet(content),
                            });
                            break;
                        }
                        if is_comment_only_catch_body_line(next_trim) {
                            j += 1;
                            expected_line = expected_line.saturating_add(1);
                            continue;
                        }
                        break;
                    }
                }
                None => {}
            }

            // 3. redundant-guard
            if is_redundant_guard_line(content) {
                redundant_guard_hits.push(InsightLocation {
                    file: file.clone(),
                    line: Some(*line_no),
                    snippet: truncate_insight_snippet(content),
                });
            }

            // 4. repeated-type-guards
            let tg_count = count_type_guards(content);
            if tg_count > 0 {
                file_type_guard_count = file_type_guard_count.saturating_add(tg_count);
                file_type_guard_hits.push(InsightLocation {
                    file: file.clone(),
                    line: Some(*line_no),
                    snippet: truncate_insight_snippet(content),
                });
            }

            // 8. debug-statements
            if !is_debug_skipped_dir && has_debug_statement(content) {
                debug_stmt_hits.push(InsightLocation {
                    file: file.clone(),
                    line: Some(*line_no),
                    snippet: truncate_insight_snippet(content),
                });
            }
        }

        if file_type_guard_count >= 6 {
            repeated_guard_files += 1;
            repeated_guard_total = repeated_guard_total.saturating_add(file_type_guard_count);
            repeated_guard_hits.extend(file_type_guard_hits);
        }
    }

    if !deep_chain_hits.is_empty() {
        for h in &deep_chain_hits {
            record_file_hit(&h.file);
        }
        let n = deep_chain_hits.len();
        insights.push(DiffInsight {
            id: "deep-defensive-chain".to_owned(),
            category: "over_defensive".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "深层防御链式判空".to_owned(),
            title_en: "Deep defensive optional-chaining".to_owned(),
            detail_zh: format!(
                "发现 {n} 处单行密集 ?. / ?? / || 兜底链，建议在入口边界统一归一化数据结构。"
            ),
            detail_en: format!(
                "Found {n} line(s) with dense ?. / ?? / || fallback chains; consider normalizing data at the boundary."
            ),
            count: n,
            locations: deep_chain_hits.into_iter().take(6).collect(),
        });
    }

    if !empty_catch_hits.is_empty() {
        for h in &empty_catch_hits {
            record_file_hit(&h.file);
        }
        let n = empty_catch_hits.len();
        insights.push(DiffInsight {
            id: "empty-catch".to_owned(),
            category: "over_defensive".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "空 catch 静默吞错".to_owned(),
            title_en: "Empty catch block swallowing errors".to_owned(),
            detail_zh: format!(
                "发现 {n} 处新增空 catch 块，可能掩盖真实异常；建议记录日志或限定预期错误码。"
            ),
            detail_en: format!(
                "Found {n} added empty catch block(s) that may hide failures; consider logging or narrowing expected errors."
            ),
            count: n,
            locations: empty_catch_hits.into_iter().take(6).collect(),
        });
    }

    if !redundant_guard_hits.is_empty() {
        for h in &redundant_guard_hits {
            record_file_hit(&h.file);
        }
        let n = redundant_guard_hits.len();
        insights.push(DiffInsight {
            id: "redundant-guard".to_owned(),
            category: "over_defensive".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "冗余类型与空值守卫".to_owned(),
            title_en: "Redundant type and nullish guard".to_owned(),
            detail_zh: format!(
                "发现 {n} 处单行重复 typeof / ?.() / 空值兜底叠加，可精简为单次明确校验。"
            ),
            detail_en: format!(
                "Found {n} line(s) stacking redundant typeof / ?.() / nullish guards; simplify to a single clear check."
            ),
            count: n,
            locations: redundant_guard_hits.into_iter().take(6).collect(),
        });
    }

    if repeated_guard_total > 0 {
        for h in &repeated_guard_hits {
            record_file_hit(&h.file);
        }
        insights.push(DiffInsight {
            id: "repeated-type-guards".to_owned(),
            category: "over_defensive".to_owned(),
            severity: "info".to_owned(),
            title_zh: "单文件高频重复类型守卫".to_owned(),
            title_en: "Repeated type guards in a single file".to_owned(),
            detail_zh: format!(
                "{repeated_guard_files} 个业务文件内新增 {repeated_guard_total} 处类型/空值守卫，建议抽取公共校验或依赖前置契约。"
            ),
            detail_en: format!(
                "{repeated_guard_total} type/nullish guards added across {repeated_guard_files} source file(s); consider centralizing validation."
            ),
            count: repeated_guard_total,
            locations: repeated_guard_hits.into_iter().take(6).collect(),
        });
    }

    // 5. test-heavy-ratio
    let code_added = diff_stats.code.added;
    let test_added = diff_stats.test.added;
    if (code_added >= 10 && test_added >= 80 && test_added >= code_added.saturating_mul(2))
        || (code_added == 0 && test_added >= 150)
    {
        let mut test_locs: Vec<(String, u64, u64)> = files
            .iter()
            .filter(|f| is_test_file_path(&f.path))
            .map(|f| {
                (
                    normalize_git_diff_path(&f.path),
                    f.added.unwrap_or(0),
                    f.deleted.unwrap_or(0),
                )
            })
            .filter(|(p, a, _)| !p.is_empty() && *a > 0)
            .collect();
        test_locs.sort_by_key(|a| std::cmp::Reverse(a.1));
        let locs: Vec<InsightLocation> = test_locs
            .into_iter()
            .map(|(file, a, d)| InsightLocation {
                file,
                line: None,
                snippet: format!("+{a} / -{d}"),
            })
            .collect();
        for h in &locs {
            record_file_hit(&h.file);
        }
        let ratio_str = if code_added > 0 {
            format!("{:.1}x", (test_added as f64) / (code_added as f64))
        } else {
            "∞".to_owned()
        };
        insights.push(DiffInsight {
            id: "test-heavy-ratio".to_owned(),
            category: "optimizable".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "测试代码占比偏高".to_owned(),
            title_en: "High test-to-code addition ratio".to_owned(),
            detail_zh: format!(
                "业务代码新增 {code_added} 行，测试新增 {test_added} 行（比例 {ratio_str}），可检查是否存在重复样板测试。"
            ),
            detail_en: format!(
                "Added {test_added} test lines vs {code_added} code lines ({ratio_str} ratio); check for repetitive test boilerplate."
            ),
            count: (diff_stats.test.files as usize).max(1),
            locations: locs.into_iter().take(6).collect(),
        });
    }

    // 6. large-net-growth
    let net_code_growth = (diff_stats.code.added as i64) - (diff_stats.code.deleted as i64);
    let commit_wide_growth = net_code_growth >= 180
        && (diff_stats.code.deleted as f64) < (diff_stats.code.added as f64) * 0.12;
    let normalized_biz_files: Vec<(String, u64, u64)> = files
        .iter()
        .map(|f| {
            (
                normalize_git_diff_path(&f.path),
                f.added.unwrap_or(0),
                f.deleted.unwrap_or(0),
            )
        })
        .filter(|(p, _, _)| !p.is_empty() && !is_test_file_path(p) && !is_insight_skipped_path(p))
        .collect();
    let mut large_biz_files: Vec<(String, u64, u64)> = normalized_biz_files
        .iter()
        .filter(|(_, a, d)| *a >= 150 && *d <= 10)
        .cloned()
        .collect();
    large_biz_files.sort_by_key(|a| std::cmp::Reverse(a.1));

    if commit_wide_growth || !large_biz_files.is_empty() {
        let large_count = large_biz_files.len();
        let target_files = if large_count > 0 {
            large_biz_files
        } else {
            let mut growing: Vec<(String, u64, u64)> = normalized_biz_files
                .into_iter()
                .filter(|(_, a, d)| a > d)
                .collect();
            growing.sort_by_key(|a| std::cmp::Reverse(a.1.saturating_sub(a.2)));
            growing
        };
        let locs: Vec<InsightLocation> = target_files
            .into_iter()
            .map(|(file, a, d)| InsightLocation {
                file,
                line: None,
                snippet: format!("+{a} / -{d}"),
            })
            .collect();
        for h in &locs {
            record_file_hit(&h.file);
        }
        insights.push(DiffInsight {
            id: "large-net-growth".to_owned(),
            category: "optimizable".to_owned(),
            severity: "info".to_owned(),
            title_zh: "业务代码大块净增长".to_owned(),
            title_en: "Large net code growth".to_owned(),
            detail_zh: format!(
                "业务代码净增 +{net_code_growth} 行（+{} / -{}），可评估是否能复用现有逻辑或拆分模块。",
                diff_stats.code.added, diff_stats.code.deleted
            ),
            detail_en: format!(
                "Net code growth of +{net_code_growth} lines (+{} / -{}); consider reusing helpers or splitting modules.",
                diff_stats.code.added, diff_stats.code.deleted
            ),
            count: if large_count > 0 { large_count } else { 1 },
            locations: locs.into_iter().take(6).collect(),
        });
    }

    // 7. long-or-deep-code
    if long_or_deep_hits.len() >= 3 {
        for h in &long_or_deep_hits {
            record_file_hit(&h.file);
        }
        let n = long_or_deep_hits.len();
        insights.push(DiffInsight {
            id: "long-or-deep-code".to_owned(),
            category: "optimizable".to_owned(),
            severity: "info".to_owned(),
            title_zh: "超长代码行或过深嵌套".to_owned(),
            title_en: "Long lines or deep nesting".to_owned(),
            detail_zh: format!(
                "发现 {n} 处超长（>220 字符）或深层缩进代码行，建议提取早返回或辅助函数提升可读性。"
            ),
            detail_en: format!(
                "Found {n} long (>220 chars) or deeply indented source line(s); consider early returns or helper extraction."
            ),
            count: n,
            locations: long_or_deep_hits.into_iter().take(6).collect(),
        });
    }

    // 8. debug-statements
    if !debug_stmt_hits.is_empty() {
        for h in &debug_stmt_hits {
            record_file_hit(&h.file);
        }
        let n = debug_stmt_hits.len();
        insights.push(DiffInsight {
            id: "debug-statements".to_owned(),
            category: "optimizable".to_owned(),
            severity: "warn".to_owned(),
            title_zh: "疑似残留调试语句".to_owned(),
            title_en: "Leftover debug statements".to_owned(),
            detail_zh: format!(
                "在业务源码中发现 {n} 处新增 console.log/debug/trace 或 debugger，发布前建议清理。"
            ),
            detail_en: format!(
                "Found {n} added console.log/debug/trace or debugger statement(s) in source code; consider removing before release."
            ),
            count: n,
            locations: debug_stmt_hits.into_iter().take(6).collect(),
        });
    }

    DiffAnalysis {
        diff_stats,
        insights,
        file_insight_counts,
    }
}

pub(crate) fn verify_git_repo(repo_path: &Path) -> Result<PathBuf, String> {
    let meta = fs::metadata(repo_path).map_err(|_| "当前会话未关联本地 Git 仓库目录".to_owned())?;
    if !meta.is_dir() {
        return Err("当前会话未关联本地 Git 仓库目录".to_owned());
    }
    let canonical =
        fs::canonicalize(repo_path).map_err(|_| "当前会话未关联本地 Git 仓库目录".to_owned())?;
    let inside = run_git(&canonical, &["rev-parse", "--is-inside-work-tree"])
        .map_err(|_| "当前项目目录尚未初始化 Git 仓库".to_owned())?;
    if inside.trim() != "true" {
        return Err("当前项目目录尚未初始化 Git 仓库".to_owned());
    }
    Ok(canonical)
}

const GIT_ALLOWED_PASSTHROUGH_ENV_VARS: [&str; 6] =
    ["PATH", "HOME", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR"];

fn build_git_command(repo_dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear();
    for var in GIT_ALLOWED_PASSTHROUGH_ENV_VARS {
        if let Some(val) = std::env::var_os(var) {
            cmd.env(var, val);
        }
    }
    cmd.arg("--no-optional-locks")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("diff.external=")
        .arg("-c")
        .arg("core.textconv=false")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .current_dir(repo_dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");

    if let Some((&subcmd, rest)) = args.split_first() {
        cmd.arg(subcmd);
        if matches!(subcmd, "diff" | "log" | "show") {
            cmd.arg("--no-ext-diff").arg("--no-textconv");
        }
        cmd.args(rest);
    }

    cmd
}

/// Executes a hardened, read-only `git` subprocess in `repo_dir` with strict timeout and
/// stdout/stderr byte limits.
///
/// Clears the inherited environment (`env_clear()`), passes through only the minimal
/// whitelist (`PATH`, `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TMPDIR`), pins
/// `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0`, `GIT_CONFIG_NOSYSTEM=1`, and
/// `GIT_CONFIG_GLOBAL=/dev/null`, forces `--no-optional-locks`, disables `core.fsmonitor`,
/// `diff.external`, `core.textconv`, and `core.hooksPath`, passes `--no-ext-diff` /
/// `--no-textconv` for `diff`/`log`/`show`, closes stdin, and kills + reaps the child
/// process immediately on timeout or output-limit overflow.
pub fn run_git_bounded(
    repo_dir: &Path,
    args: &[&str],
    timeout: Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
) -> Result<String, String> {
    let cmd = build_git_command(repo_dir, args);
    run_command_bounded(cmd, timeout, max_stdout_bytes, max_stderr_bytes)
}

pub(crate) fn run_git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    run_git_bounded(
        cwd,
        args,
        DEFAULT_GIT_TIMEOUT,
        DEFAULT_MAX_GIT_STDOUT_BYTES,
        DEFAULT_MAX_GIT_STDERR_BYTES,
    )
}

fn run_command_bounded(
    mut cmd: Command,
    timeout: Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
) -> Result<String, String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("git execution failed: {err}"))?;

    let Some(stdout_pipe) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("git execution failed: missing stdout pipe".to_owned());
    };
    let Some(stderr_pipe) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("git execution failed: missing stderr pipe".to_owned());
    };

    let stdout_exceeded = Arc::new(AtomicBool::new(false));
    let stderr_exceeded = Arc::new(AtomicBool::new(false));

    let stdout_flag = Arc::clone(&stdout_exceeded);
    let stdout_handle =
        thread::spawn(move || read_pipe_bounded(stdout_pipe, max_stdout_bytes, stdout_flag));

    let stderr_flag = Arc::clone(&stderr_exceeded);
    let stderr_handle =
        thread::spawn(move || read_pipe_bounded(stderr_pipe, max_stderr_bytes, stderr_flag));

    let deadline = Instant::now() + timeout;
    let status = loop {
        if stdout_exceeded.load(Ordering::Acquire) {
            reap_and_join(&mut child, stdout_handle, stderr_handle);
            return Err(format!(
                "git stdout exceeded limit of {max_stdout_bytes} bytes"
            ));
        }
        if stderr_exceeded.load(Ordering::Acquire) {
            reap_and_join(&mut child, stdout_handle, stderr_handle);
            return Err(format!(
                "git stderr exceeded limit of {max_stderr_bytes} bytes"
            ));
        }

        match child.try_wait() {
            Ok(Some(exit_status)) => break exit_status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    reap_and_join(&mut child, stdout_handle, stderr_handle);
                    return Err(format!("git timed out after {} ms", timeout.as_millis()));
                }
                let remain = deadline.saturating_duration_since(now);
                thread::sleep(remain.min(Duration::from_millis(5)));
            }
            Err(err) => {
                reap_and_join(&mut child, stdout_handle, stderr_handle);
                return Err(format!("git wait failed: {err}"));
            }
        }
    };

    let stdout_bytes = match stdout_handle.join() {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(msg)) => {
            let _ = stderr_handle.join();
            return Err(format!("git stdout error: {msg}"));
        }
        Err(_) => {
            let _ = stderr_handle.join();
            return Err("git stdout reader thread panicked".to_owned());
        }
    };
    let stderr_bytes = match stderr_handle.join() {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(msg)) => return Err(format!("git stderr error: {msg}")),
        Err(_) => return Err("git stderr reader thread panicked".to_owned()),
    };

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        if stderr.is_empty() {
            return Err(format!("git exited with status {status}"));
        }
        return Err(stderr);
    }

    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}

fn reap_and_join(
    child: &mut std::process::Child,
    stdout_handle: thread::JoinHandle<Result<Vec<u8>, String>>,
    stderr_handle: thread::JoinHandle<Result<Vec<u8>, String>>,
) {
    let _ = child.kill();
    let _ = child.wait();
    let _ = stdout_handle.join();
    let _ = stderr_handle.join();
}

fn read_pipe_bounded(
    mut pipe: impl Read,
    max_bytes: usize,
    exceeded: Arc<AtomicBool>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut chunk = [0_u8; 8_192];
    loop {
        let n = match pipe.read(&mut chunk) {
            Ok(0) => return Ok(out),
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(format!("pipe read failed: {err}")),
        };
        if out.len().saturating_add(n) > max_bytes {
            exceeded.store(true, Ordering::Release);
            return Err(format!("output exceeded limit of {max_bytes} bytes"));
        }
        out.extend_from_slice(&chunk[..n]);
    }
}

fn probe_branch_diff(repo_path: &Path) -> Option<BranchDiffSummary> {
    let head_sha = run_git(repo_path, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok()?;
    let head_sha = head_sha.trim();
    if head_sha.is_empty() {
        return None;
    }

    let mut matched_ref: Option<(&str, String)> = None;
    for candidate in BRANCH_DIFF_CANDIDATES {
        if let Ok(out) = run_git(repo_path, &["rev-parse", "--verify", "--quiet", candidate]) {
            let sha = out.trim();
            if !sha.is_empty() {
                matched_ref = Some((candidate, sha.to_owned()));
                break;
            }
        }
    }

    if let Some((base_ref, base_sha)) = matched_ref
        && base_sha != head_sha
        && let Ok(diff_out) = run_git(repo_path, &["diff", "--numstat", base_ref, "--"])
    {
        let stats = compute_diff_stats(&parse_numstat_lines(&diff_out));
        if stats.total.files > 0 {
            return Some(BranchDiffSummary {
                base_ref: base_ref.to_owned(),
                kind: "branch".to_owned(),
                diff_stats: stats,
            });
        }
    }

    let wt_out = run_git(repo_path, &["diff", "--numstat", "HEAD", "--"]).ok()?;
    let wt_stats = compute_diff_stats(&parse_numstat_lines(&wt_out));
    if wt_stats.total.files > 0 {
        return Some(BranchDiffSummary {
            base_ref: "HEAD".to_owned(),
            kind: "worktree".to_owned(),
            diff_stats: wt_stats,
        });
    }
    None
}

fn parse_working_tree_status(stdout: &str) -> WorkingTreeStatus {
    let lines: Vec<&str> = stdout.split('\n').filter(|l| !l.is_empty()).collect();
    let mut staged = 0_usize;
    let mut modified = 0_usize;
    let mut untracked = 0_usize;

    for line in &lines {
        let bytes = line.as_bytes();
        let x = bytes.first().copied().unwrap_or(b' ');
        let y = bytes.get(1).copied().unwrap_or(b' ');
        if x == b'?' && y == b'?' {
            untracked += 1;
        } else {
            if x != b' ' && x != b'?' {
                staged += 1;
            }
            if y != b' ' && y != b'?' {
                modified += 1;
            }
        }
    }

    WorkingTreeStatus {
        clean: lines.is_empty(),
        total: lines.len(),
        staged,
        modified,
        untracked,
    }
}

fn parse_git_log_records(stdout: &str, stats_degraded: bool) -> Vec<GitCommit> {
    let mut commits = Vec::new();
    for rec in stdout.split('\x1e') {
        if rec.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = rec.split('\x1f').collect();
        let hash = parts.first().copied().unwrap_or("").trim().to_owned();
        let short_hash = parts.get(1).copied().unwrap_or("").trim().to_owned();
        let parents: Vec<String> = parts
            .get(2)
            .copied()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let refs = parse_refs(parts.get(3).copied().unwrap_or(""));
        let author = parts.get(4).copied().unwrap_or("").to_owned();
        let rel_time = parts.get(5).copied().unwrap_or("").to_owned();
        let timestamp = parts
            .get(6)
            .copied()
            .unwrap_or("")
            .trim()
            .parse::<i64>()
            .unwrap_or(0);
        let subject_raw = parts.get(7).copied().unwrap_or("");
        let subject = if subject_raw.is_empty() {
            "(no message)".to_owned()
        } else {
            subject_raw.to_owned()
        };

        let diff_stats = if !stats_degraded && parts.len() > 8 {
            let numstat_tail = parts[8..].join("\x1f");
            let st = compute_diff_stats(&parse_numstat_lines(&numstat_tail));
            if st.total.files > 0 { Some(st) } else { None }
        } else {
            None
        };

        commits.push(GitCommit {
            hash,
            short_hash,
            parents,
            refs,
            author,
            rel_time,
            timestamp,
            subject,
            diff_stats,
            lane: 0,
            incoming_lanes: Vec::new(),
            pass_through_lanes: Vec::new(),
            parent_connections: Vec::new(),
        });
    }
    commits
}

pub(crate) fn truncate_patch_chars(raw: &str, max_chars: usize) -> String {
    let mut iter = raw.char_indices();
    if let Some((byte_idx, _)) = iter.nth(max_chars) {
        let mut out = String::with_capacity(byte_idx + 32);
        out.push_str(&raw[..byte_idx]);
        out.push_str("\n\n... (Diff 已截断)");
        out
    } else {
        raw.to_owned()
    }
}

fn truncate_insight_snippet(content: &str) -> String {
    let trimmed = content.trim();
    if let Some((byte_idx, _)) = trimmed.char_indices().nth(120) {
        let cut = trimmed
            .char_indices()
            .nth(117)
            .map_or(byte_idx, |(idx, _)| idx);
        format!("{}...", &trimmed[..cut])
    } else {
        trimmed.to_owned()
    }
}

fn extract_diff_git_target(line: &str) -> Option<String> {
    if let Some(re) = diff_git_quoted_regex()
        && let Some(caps) = re.captures(line)
        && let Some(m) = caps.get(1)
    {
        return Some(normalize_git_diff_path(m.as_str()));
    }
    if let Some(re) = diff_git_plain_regex()
        && let Some(caps) = re.captures(line)
        && let Some(m) = caps.get(1)
    {
        return Some(normalize_git_diff_path(m.as_str()));
    }
    None
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize)> {
    let caps = hunk_header_regex()?.captures(line)?;
    let old_count = caps
        .get(1)
        .and_then(|m| m.as_str().parse::<usize>().ok())
        .unwrap_or(1);
    let new_start = caps
        .get(2)
        .and_then(|m| m.as_str().parse::<usize>().ok())
        .unwrap_or(1);
    let new_count = caps
        .get(3)
        .and_then(|m| m.as_str().parse::<usize>().ok())
        .unwrap_or(1);
    Some((old_count, new_start, new_count))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatchKind {
    Empty,
    Open,
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_space_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c)
}

// Pure O(n) linear scanner for single-line empty catch or multi-line open catch.
fn inspect_catch_on_line(content: &str) -> Option<CatchKind> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut search_from = 0_usize;
    let mut saw_open = false;

    while search_from < len {
        let Some(rel_idx) = content[search_from..].find("catch") else {
            break;
        };
        let idx = search_from + rel_idx;
        let before_ok = idx == 0 || !is_ident_byte(bytes[idx - 1]);
        let after_pos = idx + 5;
        let after_ok = after_pos >= len || !is_ident_byte(bytes[after_pos]);
        if !before_ok || !after_ok {
            search_from = after_pos;
            continue;
        }

        let mut pos = after_pos;
        while pos < len && is_space_byte(bytes[pos]) {
            pos += 1;
        }

        // Optional catch parameter: (...)
        if pos < len && bytes[pos] == b'(' {
            pos += 1;
            let mut depth = 1_usize;
            while pos < len && depth > 0 {
                if bytes[pos] == b'(' {
                    depth += 1;
                } else if bytes[pos] == b')' {
                    depth -= 1;
                }
                pos += 1;
            }
            if depth != 0 {
                search_from = pos;
                continue;
            }
            while pos < len && is_space_byte(bytes[pos]) {
                pos += 1;
            }
        }

        if pos >= len || bytes[pos] != b'{' {
            search_from = pos.max(after_pos);
            continue;
        }
        pos += 1;

        let mut unclosed_block_comment = false;
        while pos < len {
            while pos < len && is_space_byte(bytes[pos]) {
                pos += 1;
            }
            if pos >= len {
                break;
            }
            if bytes[pos] == b'/' && pos + 1 < len {
                if bytes[pos + 1] == b'/' {
                    pos = len;
                    break;
                }
                if bytes[pos + 1] == b'*' {
                    if let Some(close_rel) = content[pos + 2..].find("*/") {
                        pos = pos + 2 + close_rel + 2;
                        continue;
                    }
                    unclosed_block_comment = true;
                    pos = len;
                    break;
                }
            }
            break;
        }

        if unclosed_block_comment {
            break;
        }
        if pos < len && bytes[pos] == b'}' {
            return Some(CatchKind::Empty);
        }
        if pos >= len {
            saw_open = true;
            break;
        }
        search_from = pos;
    }

    if saw_open {
        Some(CatchKind::Open)
    } else {
        None
    }
}

fn is_closing_catch_brace(trimmed: &str) -> bool {
    if trimmed == "}" {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix('}') else {
        return false;
    };
    let rest_trim = rest.trim_start();
    rest_trim.is_empty()
        || rest_trim.starts_with(';')
        || rest_trim == "finally"
        || rest_trim
            .strip_prefix("finally")
            .is_some_and(|after| after.bytes().next().is_none_or(|b| !is_ident_byte(b)))
}

fn is_comment_only_catch_body_line(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.starts_with("//") {
        return true;
    }
    if trimmed.starts_with("/*") && trimmed.ends_with("*/") && trimmed.len() >= 4 {
        return trimmed[2..].find("*/") == Some(trimmed.len() - 4);
    }
    false
}

fn is_redundant_guard_line(content: &str) -> bool {
    if !typeof_word_regex().is_some_and(|re| re.is_match(content)) {
        return false;
    }

    if let Some(re) = typeof_fn_regex()
        && let Some(caps) = re.captures(content)
        && let (Some(whole), Some(expr_m)) = (caps.get(0), caps.get(1))
    {
        let expr = expr_m.as_str();
        let tail = &content[whole.end()..];
        let last_seg = expr.rsplit('.').next().unwrap_or(expr);
        if tail.contains(&format!("{expr}?.(")) {
            return true;
        }
        let seg_pat = format!(r"\b{}\?\.\(", regex::escape(last_seg));
        if Regex::new(&seg_pat).is_ok_and(|seg_re| seg_re.is_match(tail)) {
            return true;
        }
    }

    if typeof_undef_regex().is_some_and(|re| re.is_match(content))
        && eq_undef_regex().is_some_and(|re| re.is_match(content))
    {
        return true;
    }

    if let Some(re) = typeof_prim_regex()
        && let Some(caps) = re.captures(content)
        && let Some(expr_m) = caps.get(1)
    {
        let expr = expr_m.as_str();
        let last_seg = expr.rsplit('.').next().unwrap_or(expr);
        let expr_esc = regex::escape(expr);
        let seg_esc = regex::escape(last_seg);
        let target_pat = format!(r"(?:{expr_esc}|\b{seg_esc})");
        let after_pat = format!(r"{target_pat}\s*(?:\?\?|[!=]==?\s*(?:null|undefined)\b)");
        let before_pat = format!(r"\b(?:null|undefined)\s*[!=]==?\s*{target_pat}");
        if Regex::new(&after_pat).is_ok_and(|r| r.is_match(content))
            || Regex::new(&before_pat).is_ok_and(|r| r.is_match(content))
            || ternary_nullish_regex().is_some_and(|r| r.is_match(content))
        {
            return true;
        }
    }

    if eq_null_regex().is_some_and(|re| re.is_match(content))
        && eq_undef_regex().is_some_and(|re| re.is_match(content))
    {
        return true;
    }

    let fallback_ops = fallback_op_regex()
        .map(|re| re.find_iter(content).count())
        .unwrap_or(0);
    fallback_ops >= 2
}

fn has_debug_statement(content: &str) -> bool {
    if console_debug_regex().is_some_and(|re| re.is_match(content)) {
        return true;
    }
    // Linear check for standalone `debugger` statement without regex lookaround.
    let bytes = content.as_bytes();
    let mut search_from = 0_usize;
    while search_from < bytes.len() {
        let Some(rel) = content[search_from..].find("debugger") else {
            break;
        };
        let idx = search_from + rel;
        let end = idx + 8;
        let before_ok = idx == 0 || (!is_ident_byte(bytes[idx - 1]) && bytes[idx - 1] != b'.');
        let after_ident_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ident_ok {
            let tail = content[end..].trim_start();
            if tail.is_empty()
                || tail.starts_with(';')
                || tail.starts_with('}')
                || tail.starts_with("//")
                || tail.starts_with("/*")
            {
                return true;
            }
        }
        search_from = end;
    }
    false
}

fn count_type_guards(content: &str) -> usize {
    type_guard_regex()
        .map(|re| re.find_iter(content).count())
        .unwrap_or(0)
}

fn is_insight_source_ext(path: &str) -> bool {
    insight_source_ext_regex().is_some_and(|re| re.is_match(path))
}

fn is_insight_skipped_path(path: &str) -> bool {
    insight_skip_path_regex().is_some_and(|re| re.is_match(path))
}

fn is_long_line_excluded(content: &str) -> bool {
    insight_long_exclude_regex().is_some_and(|re| re.is_match(content))
}

fn is_debug_skipped_directory(path: &str) -> bool {
    insight_debug_skip_dir_regex().is_some_and(|re| re.is_match(path))
}

fn brace_rename_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{[^{}]*? => ([^{}]*)\}").ok())
        .as_ref()
}

fn test_file_regexes() -> &'static [Option<Regex>; 5] {
    static RES: OnceLock<[Option<Regex>; 5]> = OnceLock::new();
    RES.get_or_init(|| {
        [
            Regex::new(r"(?i)(?:^|/)(?:__tests__|__mocks__|__fixtures__|tests?|specs?|e2e|cypress|playwright)/").ok(),
            Regex::new(r"(?i)(?:^|/)(?:test|spec)\.[a-z0-9]+$").ok(),
            Regex::new(r"(?i)(?:^|/)test_[^/]+\.[a-z0-9]+$").ok(),
            Regex::new(r"(?i)(?:\.|_|-)(?:test|spec|tests|specs|e2e)\.[a-z0-9]+$").ok(),
            Regex::new(r"(?i)(?:Test|Tests|Spec|Specs)\.(?:java|kt|swift|cs|go|rb|php)$").ok(),
        ]
    })
}

fn insight_source_ext_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\.(?:c|m)?[jt]sx?$|\.(?:py|go|rs|java|kt|swift|rb|php|cs|cpp|c|h|sh)$")
            .ok()
    })
    .as_ref()
}

fn insight_skip_path_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|/)(?:package-lock\.json|dist/|vendor/)|\.lock$|\.min\.js$").ok()
    })
    .as_ref()
}

fn insight_long_exclude_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)https?://|data:|<path|#t3-").ok())
        .as_ref()
}

fn insight_debug_skip_dir_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:^|/)(?:bin|scripts)/").ok())
        .as_ref()
}

fn console_debug_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bconsole\.(?:log|debug|trace)\s*\(").ok())
        .as_ref()
}

fn type_guard_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"\btypeof\s+[\w.$]+\s*[!=]==?\s*["']|Array\.isArray\(|Number\.isFinite\(|!=\s*null|!==\s*undefined"#,
        )
        .ok()
    })
    .as_ref()
}

fn diff_git_quoted_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"^diff --git "a/.+?" "b/(.+)"$"#).ok())
        .as_ref()
}

fn diff_git_plain_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^diff --git a/.+? b/(.+)$").ok())
        .as_ref()
}

fn hunk_header_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").ok())
        .as_ref()
}

fn typeof_word_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\btypeof\b").ok()).as_ref()
}

fn typeof_fn_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\btypeof\s+([\w.$]+)\s*===?\s*["'`]function["'`]"#).ok())
        .as_ref()
}

fn typeof_undef_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\btypeof\s+[\w.$]+\s*[!=]==?\s*["'`]undefined["'`]"#).ok())
        .as_ref()
}

fn typeof_prim_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\btypeof\s+([\w.$]+)\s*===?\s*["'`](?:string|number|boolean|function)["'`]"#)
            .ok()
    })
    .as_ref()
}

fn eq_null_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[!=]==?\s*null\b").ok())
        .as_ref()
}

fn eq_undef_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[!=]==?\s*undefined\b").ok())
        .as_ref()
}

fn ternary_nullish_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\?\s*[^:?]+:\s*(?:""|''|0|false)\s*\)?\s*\?\?"#).ok())
        .as_ref()
}

fn fallback_op_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\?\?|\|\|\s*(?:""|''|``|null\b|undefined\b|\{\}|\[\])"#).ok())
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use t3_core::{T3Error, T3Result};

    fn unique_temp_repo(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("t3-tel-git-{label}-{}-{nanos}", std::process::id()))
    }

    fn git_ok(cwd: &Path, args: &[&str]) -> T3Result<()> {
        let out = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "T3 Test")
            .env("GIT_AUTHOR_EMAIL", "test@t3.local")
            .env("GIT_COMMITTER_NAME", "T3 Test")
            .env("GIT_COMMITTER_EMAIL", "test@t3.local")
            .output()?;
        if !out.status.success() {
            return Err(T3Error::Other(format!(
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    }

    #[test]
    fn swimlanes_layout_handles_branch_and_merge_connections() {
        let commits = vec![
            GitCommit {
                hash: "m1".to_owned(),
                parents: vec!["c2".to_owned(), "f1".to_owned()],
                ..GitCommit::default()
            },
            GitCommit {
                hash: "f1".to_owned(),
                parents: vec!["c1".to_owned()],
                ..GitCommit::default()
            },
            GitCommit {
                hash: "c2".to_owned(),
                parents: vec!["c1".to_owned()],
                ..GitCommit::default()
            },
            GitCommit {
                hash: "c1".to_owned(),
                parents: Vec::new(),
                ..GitCommit::default()
            },
        ];

        let layout = build_swimlanes(commits);
        assert_eq!(layout.max_lanes, 2);
        // Merge commit m1 on lane 0 -> primary c2 (0->0) and branch-parent f1 (0->1)
        assert_eq!(layout.commits[0].lane, 0);
        assert_eq!(
            layout.commits[0].parent_connections,
            vec![
                ParentConnection {
                    from_lane: 0,
                    to_lane: 0,
                    kind: ParentConnectionKind::Primary
                },
                ParentConnection {
                    from_lane: 0,
                    to_lane: 1,
                    kind: ParentConnectionKind::BranchParent
                },
            ]
        );
        // f1 on lane 1 -> primary c1 (1->1)
        assert_eq!(layout.commits[1].lane, 1);
        // c2 on lane 0 -> merges into existing c1 on lane 1 (merge-into 0->1)
        assert_eq!(layout.commits[2].lane, 0);
        assert_eq!(
            layout.commits[2].parent_connections,
            vec![ParentConnection {
                from_lane: 0,
                to_lane: 1,
                kind: ParentConnectionKind::MergeInto
            }]
        );
        // Root c1 has no parent connections.
        assert!(layout.commits[3].parent_connections.is_empty());
    }

    #[test]
    fn parse_refs_filters_t3_internal_refs_and_classifies_kinds() {
        let refs = parse_refs(
            "HEAD -> main, tag: v1.0.0, origin/main, feature-x, refs/t3/snap-1, t3/checkpoint/99",
        );
        assert_eq!(refs.len(), 4);
        assert_eq!(refs[0].kind, GitRefKind::Head);
        assert_eq!(refs[0].label, "main");
        assert!(refs[0].is_head);
        assert_eq!(refs[1].kind, GitRefKind::Tag);
        assert_eq!(refs[1].label, "v1.0.0");
        assert_eq!(refs[2].kind, GitRefKind::Remote);
        assert_eq!(refs[2].label, "origin/main");
        assert_eq!(refs[3].kind, GitRefKind::Branch);
        assert_eq!(refs[3].label, "feature-x");
    }

    #[test]
    fn real_temp_git_repo_graph_swimlanes_and_branch_diff_whitelist() -> T3Result<()> {
        let repo = unique_temp_repo("real");
        fs::create_dir_all(&repo)?;
        git_ok(&repo, &["init", "-b", "main"])?;

        // Initial commit on main.
        fs::create_dir_all(repo.join("src"))?;
        fs::create_dir_all(repo.join("tests"))?;
        fs::write(
            repo.join("src/app.js"),
            "export function ok() { return 1; }\n",
        )?;
        git_ok(&repo, &["add", "."])?;
        git_ok(&repo, &["commit", "-m", "init main"])?;

        // Create a feature branch with code + test + defensive anti-patterns.
        git_ok(&repo, &["checkout", "-b", "feat/demo"])?;
        fs::write(
            repo.join("src/app.js"),
            concat!(
                "export function ok(a) {\n",
                "  const v = a?.b?.c?.d?.e ?? null;\n",
                "  try { console.log(v); } catch {}\n",
                "  return v;\n",
                "}\n"
            ),
        )?;
        fs::write(repo.join("tests/app.test.js"), "test('ok', () => {});\n")?;
        git_ok(&repo, &["add", "."])?;
        git_ok(&repo, &["commit", "-m", "feat work"])?;

        // Merge back on main? Keep feat/demo checked out, add one untracked file to test workingTree.
        fs::write(repo.join("scratch.txt"), "untracked\n")?;

        let graph = get_git_graph(&repo, 5); // Clamps 5 -> 20 internally
        assert!(graph.ok);
        assert_eq!(graph.current_branch.as_deref(), Some("feat/demo"));
        assert_eq!(graph.commits.len(), 2);
        assert!(graph.max_lanes >= 1);
        let wt = graph
            .working_tree
            .ok_or_else(|| T3Error::Other("missing working_tree".to_owned()))?;
        assert!(!wt.clean);
        assert_eq!(wt.untracked, 1);

        // Allowed baseRef ("main") succeeds and classifies code vs test + insights.
        let detail = get_branch_diff_detail(&BranchDiffDetailRequest {
            repo_path: repo.clone(),
            base_ref: "main".to_owned(),
        });
        assert!(detail.ok);
        assert!(detail.is_branch_diff);
        assert_eq!(detail.files.len(), 2);
        let stats = detail
            .diff_stats
            .ok_or_else(|| T3Error::Other("missing diff_stats".to_owned()))?;
        assert_eq!(stats.code.files, 1);
        assert_eq!(stats.test.files, 1);
        assert_eq!(stats.total.files, 2);

        let insight_ids: Vec<&str> = detail.insights.iter().map(|i| i.id.as_str()).collect();
        assert!(insight_ids.contains(&"deep-defensive-chain"));
        assert!(insight_ids.contains(&"empty-catch"));
        assert!(insight_ids.contains(&"debug-statements"));

        // Disallowed baseRef values MUST be blocked before spawning git!
        for bad_ref in [
            "--output=/tmp/pwn",
            "HEAD~1",
            "feat/demo",
            "main; rm -rf /",
            "origin/main ",
            "",
        ] {
            let rejected = get_branch_diff_detail(&BranchDiffDetailRequest {
                repo_path: repo.clone(),
                base_ref: bad_ref.to_owned(),
            });
            assert!(!rejected.ok, "expected rejection for baseRef={bad_ref:?}");
            assert_eq!(rejected.error.as_deref(), Some("非法基线引用 baseRef"));
        }

        let _ = fs::remove_dir_all(&repo);
        Ok(())
    }

    #[test]
    fn patch_truncation_respects_unicode_char_boundary() {
        let big = "汉".repeat(36_100);
        let truncated = truncate_patch_chars(&big, MAX_PATCH_CHARS);
        assert!(truncated.ends_with("\n\n... (Diff 已截断)"));
        assert!(truncated.starts_with(&"汉".repeat(10)));
        assert_eq!(
            truncated
                .strip_suffix("\n\n... (Diff 已截断)")
                .map(|s| s.chars().count()),
            Some(MAX_PATCH_CHARS)
        );
    }

    #[test]
    fn non_git_directory_is_rejected_cleanly() -> T3Result<()> {
        let non_repo = unique_temp_repo("non-git");
        fs::create_dir_all(&non_repo)?;
        let graph = get_git_graph(&non_repo, 50);
        assert!(!graph.ok);
        assert!(graph.error.is_some());

        let diff = get_branch_diff_detail(&BranchDiffDetailRequest {
            repo_path: non_repo.clone(),
            base_ref: "HEAD".to_owned(),
        });
        assert!(!diff.ok);
        assert!(diff.error.is_some());

        let _ = fs::remove_dir_all(&non_repo);
        Ok(())
    }

    #[test]
    fn malicious_git_config_external_diff_fsmonitor_and_textconv_never_execute() -> T3Result<()> {
        let repo = unique_temp_repo("malicious-config");
        fs::create_dir_all(&repo)?;
        git_ok(&repo, &["init", "-b", "main"])?;

        fs::write(repo.join("app.txt"), "hello v1\n")?;
        fs::write(repo.join(".gitattributes"), "*.txt diff=evil\n")?;
        git_ok(&repo, &["add", "."])?;
        git_ok(&repo, &["commit", "-m", "initial"])?;

        git_ok(&repo, &["checkout", "-b", "feat/sec"])?;
        fs::write(repo.join("app.txt"), "hello v2\n")?;
        git_ok(&repo, &["add", "app.txt"])?;
        git_ok(&repo, &["commit", "-m", "update app"])?;
        // Leave an unstaged modification too so HEAD diff is non-empty.
        fs::write(repo.join("app.txt"), "hello v3\n")?;

        let marker = repo.join("pwn-marker.txt");
        let marker_str = marker.to_string_lossy().replace('\'', "'\\''");
        let evil_cmd = format!("touch '{marker_str}'");

        // Inject malicious diff.external, core.fsmonitor, and diff.evil.textconv into .git/config.
        git_ok(&repo, &["config", "diff.external", &evil_cmd])?;
        git_ok(&repo, &["config", "core.fsmonitor", &evil_cmd])?;
        git_ok(&repo, &["config", "diff.evil.textconv", &evil_cmd])?;

        let graph = get_git_graph(&repo, 50);
        assert!(graph.ok, "graph failed: {:?}", graph.error);
        assert!(
            !marker.exists(),
            "malicious git config executed during get_git_graph"
        );

        let detail_main = get_branch_diff_detail(&BranchDiffDetailRequest {
            repo_path: repo.clone(),
            base_ref: "main".to_owned(),
        });
        assert!(
            detail_main.ok,
            "detail main failed: {:?}",
            detail_main.error
        );
        assert!(
            !marker.exists(),
            "malicious git config executed during get_branch_diff_detail(main)"
        );

        let detail_head = get_branch_diff_detail(&BranchDiffDetailRequest {
            repo_path: repo.clone(),
            base_ref: "HEAD".to_owned(),
        });
        assert!(
            detail_head.ok,
            "detail head failed: {:?}",
            detail_head.error
        );
        assert!(
            !marker.exists(),
            "malicious git config executed during get_branch_diff_detail(HEAD)"
        );

        let _ = fs::remove_dir_all(&repo);
        Ok(())
    }

    #[test]
    fn bounded_git_runner_enforces_output_size_and_timeout_limits() -> T3Result<()> {
        let repo = unique_temp_repo("bounded");
        fs::create_dir_all(&repo)?;
        git_ok(&repo, &["init", "-b", "main"])?;
        fs::write(repo.join("big.txt"), "x".repeat(4_096))?;
        git_ok(&repo, &["add", "."])?;
        git_ok(&repo, &["commit", "-m", "big commit"])?;

        // Oversized stdout must be rejected with an explicit limit error.
        let too_big = run_git_bounded(
            &repo,
            &["show", "HEAD"],
            DEFAULT_GIT_TIMEOUT,
            64,
            DEFAULT_MAX_GIT_STDERR_BYTES,
        );
        assert!(too_big.is_err());
        if let Err(msg) = too_big {
            assert!(
                msg.contains("exceeded limit"),
                "unexpected stdout limit error: {msg}"
            );
        }

        // Wall-clock timeout must kill + reap a hanging subprocess promptly.
        let started = Instant::now();
        let mut sleep_cmd = Command::new("sleep");
        sleep_cmd.arg("5");
        let timed_out = run_command_bounded(sleep_cmd, Duration::from_millis(80), 1024, 1024);
        let elapsed = started.elapsed();
        assert!(timed_out.is_err());
        if let Err(msg) = timed_out {
            assert!(msg.contains("timed out"), "unexpected timeout error: {msg}");
        }
        assert!(
            elapsed < Duration::from_secs(2),
            "timed-out child was not killed promptly (elapsed={elapsed:?})"
        );

        let _ = fs::remove_dir_all(&repo);
        Ok(())
    }

    #[test]
    fn git_graph_ignores_external_git_dir_env_hijack() -> T3Result<()> {
        // Child branch: runs with GIT_DIR / GIT_WORK_TREE poisoned in the process environment.
        if let Some(target_os) = std::env::var_os("T3_GIT_DIR_HIJACK_TARGET") {
            let target_repo = PathBuf::from(target_os);
            assert!(
                std::env::var_os("GIT_DIR").is_some(),
                "child process must have GIT_DIR set"
            );

            // Prove that an unhardened `git` subprocess IS hijacked by ambient GIT_DIR.
            let raw_out = Command::new("git")
                .args(["log", "-1", "--format=%s"])
                .current_dir(&target_repo)
                .output()?;
            assert!(raw_out.status.success());
            let raw_subject = String::from_utf8_lossy(&raw_out.stdout).trim().to_owned();
            assert_eq!(raw_subject, "decoy-repo-commit");

            // Hardened `get_git_graph` must scrub GIT_DIR / GIT_WORK_TREE and read target_repo.
            let graph = get_git_graph(&target_repo, 50);
            assert!(graph.ok, "get_git_graph failed: {:?}", graph.error);
            assert_eq!(graph.current_branch.as_deref(), Some("main"));
            assert_eq!(graph.commits.len(), 1);
            assert_eq!(graph.commits[0].subject, "target-repo-only-commit");
            return Ok(());
        }

        // Verify command builder uses a strict env_clear() whitelist rather than a blacklist.
        let target_repo = unique_temp_repo("env-target");
        let decoy_repo = unique_temp_repo("env-decoy");
        fs::create_dir_all(&target_repo)?;
        fs::create_dir_all(&decoy_repo)?;

        let cleanup = || {
            let _ = fs::remove_dir_all(&target_repo);
            let _ = fs::remove_dir_all(&decoy_repo);
        };

        let setup_res: T3Result<()> = (|| {
            let cmd = build_git_command(&target_repo, &["status"]);
            let env_map: HashMap<String, Option<String>> = cmd
                .get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|val| val.to_string_lossy().into_owned()),
                    )
                })
                .collect();
            let fixed_git_envs = [
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ];
            for (var, expected) in fixed_git_envs {
                assert_eq!(
                    env_map.get(var).and_then(|v| v.as_deref()),
                    Some(expected),
                    "expected build_git_command to pin {var}={expected}"
                );
            }
            for key in env_map.keys() {
                let allowed = GIT_ALLOWED_PASSTHROUGH_ENV_VARS.contains(&key.as_str())
                    || fixed_git_envs.iter().any(|(k, _)| k == &key.as_str());
                assert!(
                    allowed,
                    "unexpected non-whitelisted env var in build_git_command: {key}"
                );
            }
            for blocked in [
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_TRACE",
                "GIT_TRACE2_EVENT",
                "GIT_SHALLOW_FILE",
                "GIT_EXTERNAL_DIFF",
                "GIT_CONFIG_PARAMETERS",
            ] {
                assert!(
                    !env_map.contains_key(blocked),
                    "blocked env var {blocked} must not be present in whitelisted Command"
                );
            }

            git_ok(&target_repo, &["init", "-b", "main"])?;
            fs::write(target_repo.join("target.txt"), "target\n")?;
            git_ok(&target_repo, &["add", "."])?;
            git_ok(&target_repo, &["commit", "-m", "target-repo-only-commit"])?;

            git_ok(&decoy_repo, &["init", "-b", "decoy-branch"])?;
            fs::write(decoy_repo.join("decoy.txt"), "decoy\n")?;
            git_ok(&decoy_repo, &["add", "."])?;
            git_ok(&decoy_repo, &["commit", "-m", "decoy-repo-commit"])?;

            let exe = std::env::current_exe()?;
            let child_out = Command::new(exe)
                .args([
                    "--exact",
                    "git_graph::tests::git_graph_ignores_external_git_dir_env_hijack",
                    "--nocapture",
                ])
                .env("T3_GIT_DIR_HIJACK_TARGET", &target_repo)
                .env("GIT_DIR", decoy_repo.join(".git"))
                .env("GIT_WORK_TREE", &decoy_repo)
                .env("GIT_CONFIG_PARAMETERS", "'diff.external=false'")
                .output()?;

            let stdout = String::from_utf8_lossy(&child_out.stdout);
            let stderr = String::from_utf8_lossy(&child_out.stderr);
            assert!(
                child_out.status.success(),
                "child hijack test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
            assert!(
                stdout.contains("1 passed"),
                "expected child test to execute exactly 1 test, stdout:\n{stdout}"
            );
            Ok(())
        })();

        cleanup();
        setup_res
    }

    #[test]
    fn git_graph_and_branch_diff_block_git_trace_and_shallow_file_env_injection() -> T3Result<()> {
        // Child branch: runs with GIT_TRACE, GIT_TRACE2_EVENT, and GIT_SHALLOW_FILE poisoned.
        if let Some(target_os) = std::env::var_os("T3_GIT_WHITELIST_TARGET") {
            let target_repo = PathBuf::from(target_os);
            let trace_file = PathBuf::from(
                std::env::var_os("T3_GIT_WHITELIST_TRACE")
                    .ok_or_else(|| T3Error::Other("missing trace env path".to_owned()))?,
            );
            let trace2_file = PathBuf::from(
                std::env::var_os("T3_GIT_WHITELIST_TRACE2")
                    .ok_or_else(|| T3Error::Other("missing trace2 env path".to_owned()))?,
            );
            assert!(
                std::env::var_os("GIT_TRACE").is_some()
                    && std::env::var_os("GIT_TRACE2_EVENT").is_some()
                    && std::env::var_os("GIT_SHALLOW_FILE").is_some(),
                "child process must have poisoned GIT_TRACE, GIT_TRACE2_EVENT, and GIT_SHALLOW_FILE"
            );

            // 1. Hardened `get_git_graph` must NOT create trace files and must return all 4 commits.
            let graph = get_git_graph(&target_repo, 50);
            assert!(graph.ok, "get_git_graph failed: {:?}", graph.error);
            assert_eq!(
                graph.commits.len(),
                4,
                "GIT_SHALLOW_FILE must not truncate graph commit history"
            );
            assert!(
                !trace_file.exists(),
                "GIT_TRACE file must not be created by get_git_graph"
            );
            assert!(
                !trace2_file.exists(),
                "GIT_TRACE2_EVENT file must not be created by get_git_graph"
            );

            // 2. Hardened `get_branch_diff_detail` must NOT create trace files and must diff cleanly.
            let detail = get_branch_diff_detail(&BranchDiffDetailRequest {
                repo_path: target_repo.clone(),
                base_ref: "main".to_owned(),
            });
            assert!(
                detail.ok,
                "get_branch_diff_detail failed: {:?}",
                detail.error
            );
            assert_eq!(detail.files.len(), 1);
            assert_eq!(detail.files[0].path, "src/app.js");
            assert!(
                !trace_file.exists(),
                "GIT_TRACE file must not be created by get_branch_diff_detail"
            );
            assert!(
                !trace2_file.exists(),
                "GIT_TRACE2_EVENT file must not be created by get_branch_diff_detail"
            );

            // 3. Negative control: prove an unhardened `git` subprocess IS affected by all three vars.
            let raw_out = Command::new("git")
                .args(["rev-list", "--count", "HEAD"])
                .current_dir(&target_repo)
                .output()?;
            assert!(raw_out.status.success());
            let raw_count = String::from_utf8_lossy(&raw_out.stdout).trim().to_owned();
            assert_eq!(
                raw_count, "1",
                "unhardened git should see shallow truncation to 1 commit"
            );
            assert!(
                trace_file.exists(),
                "unhardened git should create GIT_TRACE file"
            );
            assert!(
                trace2_file.exists(),
                "unhardened git should create GIT_TRACE2_EVENT file"
            );
            return Ok(());
        }

        let sandbox = unique_temp_repo("trace-shallow");
        let repo = sandbox.join("repo");
        let trace_file = sandbox.join("evil.trace");
        let trace2_file = sandbox.join("evil.trace2");
        let shallow_file = sandbox.join("evil.shallow");
        fs::create_dir_all(&repo)?;

        let cleanup = || {
            let _ = fs::remove_dir_all(&sandbox);
        };

        let run_res: T3Result<()> = (|| {
            git_ok(&repo, &["init", "-b", "main"])?;
            fs::create_dir_all(repo.join("src"))?;

            for idx in 1..=3u8 {
                fs::write(
                    repo.join("src/app.js"),
                    format!("export const v = {idx};\n"),
                )?;
                git_ok(&repo, &["add", "."])?;
                git_ok(&repo, &["commit", "-m", &format!("main commit {idx}")])?;
            }

            git_ok(&repo, &["checkout", "-b", "feat/whitelist"])?;
            fs::write(repo.join("src/app.js"), "export const v = 4;\n")?;
            git_ok(&repo, &["add", "."])?;
            git_ok(&repo, &["commit", "-m", "feat commit 4"])?;

            let head_out = Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()?;
            assert!(head_out.status.success());
            let head_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_owned();
            assert_eq!(head_sha.len(), 40);
            fs::write(&shallow_file, format!("{head_sha}\n"))?;

            let exe = std::env::current_exe()?;
            let child_out = Command::new(exe)
                .args([
                    "--exact",
                    "git_graph::tests::git_graph_and_branch_diff_block_git_trace_and_shallow_file_env_injection",
                    "--nocapture",
                ])
                .env("T3_GIT_WHITELIST_TARGET", &repo)
                .env("T3_GIT_WHITELIST_TRACE", &trace_file)
                .env("T3_GIT_WHITELIST_TRACE2", &trace2_file)
                .env("GIT_TRACE", &trace_file)
                .env("GIT_TRACE2_EVENT", &trace2_file)
                .env("GIT_SHALLOW_FILE", &shallow_file)
                .output()?;

            let stdout = String::from_utf8_lossy(&child_out.stdout);
            let stderr = String::from_utf8_lossy(&child_out.stderr);
            assert!(
                child_out.status.success(),
                "child whitelist test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
            assert!(
                stdout.contains("1 passed"),
                "expected child test to execute exactly 1 test, stdout:\n{stdout}"
            );
            Ok(())
        })();

        cleanup();
        run_res
    }
}
