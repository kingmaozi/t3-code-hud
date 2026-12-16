//! Git Graph swimlane layout engine, working-tree status parser, and `git:branchDiffDetail` analyzer.
//!
//! Aligns with `buildSwimlanes`, `parseRefs`, `getGitGraph`, `analyzeCommitDiff`,
//! and `getBranchDiffDetail` in `src/backend.cjs`.

mod cache;
mod diff;
mod graph;
mod insights;
mod patterns;
mod runner;
mod swimlanes;
mod types;

#[cfg(test)]
mod tests;

pub use crate::git_detail::{CommitDetailResponse, get_commit_detail, is_valid_commit_sha};
pub use crate::git_remote::{build_remote_commit_detail, build_remote_git_graph};

pub(crate) use diff::truncate_patch_chars;
pub use diff::{
    compute_diff_stats, get_branch_diff_detail, is_test_file_path, normalize_git_diff_path,
    parse_numstat_lines,
};
pub use graph::{get_git_graph, get_git_graph_with_options};
pub use insights::analyze_commit_diff;
pub use runner::{
    DEFAULT_GIT_TIMEOUT, DEFAULT_MAX_GIT_STDERR_BYTES, DEFAULT_MAX_GIT_STDOUT_BYTES,
    run_git_bounded,
};
pub(crate) use runner::{run_git, verify_git_repo};
pub use swimlanes::{build_swimlanes, parse_refs};
pub use types::{
    ALLOWED_BASE_REFS, BranchDiffDetailRequest, BranchDiffDetailResponse, BranchDiffSummary,
    DiffAnalysis, DiffFileEntry, DiffInsight, DiffStatBucket, DiffStats, FileCategory, GitCommit,
    GitGraphResponse, GitRef, GitRefKind, InsightLocation, NumstatFile, ParentConnection,
    ParentConnectionKind, SwimlaneLayout, WorkingTreeStatus, is_allowed_base_ref,
};
