//! Local Git Graph loader, working-tree status parser, commit log parser, and branch-diff probe.

use super::cache::Status;
use super::diff::{compute_diff_stats, parse_numstat_lines};
use super::runner::{check_deadline, run_git_with_deadline, verify_with_options};
use super::swimlanes::{build_swimlanes, parse_refs};
use super::types::{BranchDiffSummary, GitCommit, GitGraphResponse, WorkingTreeStatus};
use std::path::Path;
use std::time::Instant;

const BRANCH_DIFF_CANDIDATES: [&str; 4] = ["origin/main", "origin/master", "main", "master"];

/// Loads Git Graph history, swimlane geometry, working-tree status, and probed branch diff for `repo_path`.
#[must_use]
pub fn get_git_graph(repo_path: impl AsRef<Path>, max_commits: usize) -> GitGraphResponse {
    get_git_graph_with_options(repo_path, max_commits, false, None)
}

/// Loads a graph with one shared wall-clock deadline. A verified caller can skip
/// the redundant work-tree check. Status must still succeed for verified paths.
#[must_use]
pub fn get_git_graph_with_options(
    repo_path: impl AsRef<Path>,
    max_commits: usize,
    already_verified: bool,
    deadline: Option<Instant>,
) -> GitGraphResponse {
    let path = repo_path.as_ref();
    let canonical = match verify_with_options(path, already_verified, deadline) {
        Ok(root) => root,
        Err(msg) => return failure(path, msg, false),
    };
    let limit = if max_commits == 0 {
        100
    } else {
        max_commits.clamp(20, 250)
    };
    load_graph(&canonical, limit, deadline).unwrap_or_else(|msg| failure(&canonical, msg, true))
}

fn failure(path: &Path, message: String, degraded: bool) -> GitGraphResponse {
    GitGraphResponse {
        ok: false,
        repo_path: Some(path.to_string_lossy().into_owned()),
        project_title: None,
        current_branch: None,
        working_tree: None,
        branch_diff: None,
        stats_degraded: degraded,
        max_lanes: 1,
        commits: Vec::new(),
        error: Some(message),
    }
}

fn load_graph(
    root: &Path,
    limit: usize,
    deadline: Option<Instant>,
) -> Result<GitGraphResponse, String> {
    let git = |args: &[&str]| run_git_with_deadline(root, args, deadline);
    // Porcelain paths are relative to the checkout, even for subdirectory callers.
    let checkout = root
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(root);
    let raw = git(&[
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--no-ahead-behind",
    ]);
    let status = match raw {
        Ok(raw) => Status::parse(checkout, &raw, deadline)?,
        Err(err) if err.contains("exceeded limit") => {
            // v2 includes object IDs and may exceed the cap even when v1 fits.
            let tree =
                parse_working_tree_status(&git(&["status", "--porcelain"]).unwrap_or_default());
            let branch = git(&["branch", "--show-current"]).unwrap_or_default();
            let oid = git(&["rev-parse", "--verify", "--quiet", "HEAD"])?
                .trim()
                .to_owned();
            Status {
                tree,
                oid,
                branch: if branch.trim().is_empty() {
                    "HEAD".to_owned()
                } else {
                    branch.trim().to_owned()
                },
                dirty_hash: None,
            }
        }
        Err(err) => return Err(err),
    };
    // One ref enumeration also invalidates decorations and diffs on non-HEAD updates.
    let refs = git(&["for-each-ref", "--format=%(objectname) %(refname)"]).ok();
    let key = refs
        .as_deref()
        .and_then(|r| status.fingerprint(checkout, root, limit, r));
    check_deadline(deadline)?;
    if let Some(hit) = key.as_ref().and_then(|key| key.lookup()) {
        check_deadline(deadline)?;
        return Ok(hit);
    }

    let limit_str = limit.to_string();
    let format_arg = "--pretty=format:\x1e%H\x1f%h\x1f%P\x1f%D\x1f%an\x1f%ar\x1f%ct\x1f%s\x1f";
    let mut log_args = vec![
        "log",
        "--branches",
        "--remotes",
        "--tags",
        "HEAD",
        "--topo-order",
        "-n",
        &limit_str,
        format_arg,
        "--numstat",
    ];
    let (log_stdout, stats_degraded) = match git(&log_args) {
        Ok(out) => (out, false),
        Err(_) => {
            log_args.pop();
            (git(&log_args)?, true)
        }
    };
    let base = if let Some(refs) = refs {
        resolve_base(&refs)
    } else {
        BRANCH_DIFF_CANDIDATES.into_iter().find_map(|candidate| {
            let sha = git(&["rev-parse", "--verify", "--quiet", candidate]).ok()?;
            Some((candidate, sha.trim().to_owned()))
        })
    };

    let diff = |base: &str, kind: &str| -> Result<Option<BranchDiffSummary>, String> {
        let out = git(&["diff", "--numstat", base, "--"])?;
        let stats = compute_diff_stats(&parse_numstat_lines(&out));
        Ok((stats.total.files > 0).then(|| BranchDiffSummary {
            base_ref: base.to_owned(),
            kind: kind.to_owned(),
            diff_stats: stats,
        }))
    };
    let mut cacheable = !stats_degraded;
    let mut branch_diff = None;
    if let Some((name, sha)) = base
        && sha != status.oid
    {
        match diff(name, "branch") {
            Ok(summary) => branch_diff = summary,
            Err(_) => cacheable = false,
        }
    }
    if branch_diff.is_none() {
        match diff("HEAD", "worktree") {
            Ok(summary) => branch_diff = summary,
            Err(_) => cacheable = false,
        }
    }
    check_deadline(deadline)?;
    let layout = build_swimlanes(parse_git_log_records(&log_stdout, stats_degraded));
    let graph = GitGraphResponse {
        ok: true,
        repo_path: Some(root.to_string_lossy().into_owned()),
        project_title: Some(
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        current_branch: Some(status.branch),
        working_tree: Some(status.tree),
        branch_diff,
        stats_degraded,
        max_lanes: layout.max_lanes,
        commits: layout.commits,
        error: None,
    };
    check_deadline(deadline)?;
    if cacheable && let Some(key) = key {
        key.publish(&graph);
    }
    Ok(graph)
}

fn resolve_base(refs: &str) -> Option<(&'static str, String)> {
    // Match Git's short ref precedence, including an origin/main local branch.
    let by_name: std::collections::HashMap<_, _> = refs
        .lines()
        .filter_map(|line| {
            let (oid, name) = line.split_once(' ')?;
            Some((name, oid))
        })
        .collect();
    for candidate in BRANCH_DIFF_CANDIDATES {
        for name in [
            format!("refs/{candidate}"),
            format!("refs/tags/{candidate}"),
            format!("refs/heads/{candidate}"),
            format!("refs/remotes/{candidate}"),
            format!("refs/remotes/{candidate}/HEAD"),
        ] {
            if let Some(oid) = by_name.get(name.as_str()) {
                return Some((candidate, (*oid).to_owned()));
            }
        }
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
