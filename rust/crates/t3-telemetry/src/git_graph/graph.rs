//! Local Git Graph loader, working-tree status parser, commit log parser, and branch-diff probe.

use super::diff::{compute_diff_stats, parse_numstat_lines};
use super::runner::{run_git, verify_git_repo};
use super::swimlanes::{build_swimlanes, parse_refs};
use super::types::{BranchDiffSummary, GitCommit, GitGraphResponse, WorkingTreeStatus};
use std::path::Path;

const BRANCH_DIFF_CANDIDATES: [&str; 4] = ["origin/main", "origin/master", "main", "master"];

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
