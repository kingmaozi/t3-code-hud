//! Pure Connect remote Git graph & commit detail assemblers
//! (`git:remoteGraph`, `git:remoteCommitDetail`).

use crate::git_detail::is_valid_commit_sha;
use crate::git_graph::{GitCommit, GitRef, GitRefKind, WorkingTreeStatus, build_swimlanes};
use crate::jsonl_tail::parse_iso8601_ms;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()) && !s.bytes().all(|b| b == b'0')
}

fn parse_remote_git_head(raw: Option<&str>) -> (Option<String>, Option<String>) {
    let text = raw.unwrap_or("").trim();
    if let Some(rest) = text.strip_prefix("ref:") {
        let r = rest.trim();
        let branch = r
            .strip_prefix("refs/heads/")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        return (branch, None);
    }
    if is_full_sha(text) {
        return (None, Some(text.to_ascii_lowercase()));
    }
    (None, None)
}

fn parse_packed_refs(raw: Option<&str>) -> Vec<(String, String, GitRefKind)> {
    let mut out = Vec::new();
    let Some(text) = raw else {
        return out;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(sha_raw), Some(refname)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !is_full_sha(sha_raw) {
            continue;
        }
        let sha = sha_raw.to_ascii_lowercase();
        if let Some(label) = refname.strip_prefix("refs/heads/") {
            if !label.starts_with("t3/") {
                out.push((sha, label.to_owned(), GitRefKind::Branch));
            }
        } else if let Some(label) = refname.strip_prefix("refs/tags/") {
            out.push((sha, label.to_owned(), GitRefKind::Tag));
        } else if let Some(label) = refname.strip_prefix("refs/remotes/")
            && !label.ends_with("/HEAD")
        {
            out.push((sha, label.to_owned(), GitRefKind::Remote));
        }
    }
    out
}

fn parse_head_log(raw: Option<&str>) -> Vec<GitCommit> {
    let mut out = Vec::new();
    let Some(text) = raw else {
        return out;
    };
    let mut seen = HashSet::new();
    for line in text.lines().rev() {
        let Some((left, msg)) = line.split_once('\t') else {
            continue;
        };
        let Some((action, subject)) = msg.trim().split_once(':') else {
            continue;
        };
        let commit =
            action == "commit" || (action.starts_with("commit (") && action.ends_with(')'));
        let merge = action == "merge" || action.starts_with("merge ");
        if !(commit || merge) || subject.trim().is_empty() {
            continue;
        }
        let tokens: Vec<&str> = left.split_whitespace().collect();
        if tokens.len() < 4 {
            continue;
        }
        let new_sha = tokens[1].to_ascii_lowercase();
        if !is_full_sha(&new_sha) || !seen.insert(new_sha.clone()) {
            continue;
        }
        let ts = tokens
            .get(tokens.len().saturating_sub(2))
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let author = tokens[2..tokens.len().saturating_sub(2)]
            .iter()
            .copied()
            .take_while(|t| !t.starts_with('<'))
            .collect::<Vec<_>>()
            .join(" ");
        let subject = subject.trim().to_owned();
        out.push(GitCommit {
            short_hash: new_sha.chars().take(7).collect(),
            hash: new_sha,
            parents: Vec::new(),
            refs: Vec::new(),
            author,
            rel_time: String::new(),
            timestamp: ts,
            subject,
            diff_stats: None,
            lane: 0,
            incoming_lanes: Vec::new(),
            pass_through_lanes: Vec::new(),
            parent_connections: Vec::new(),
        });
    }
    out
}

fn normalize_remote_commit_list(val: Option<&Value>) -> Vec<GitCommit> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let raw_hash = obj
            .get("hash")
            .or_else(|| obj.get("sha"))
            .or_else(|| obj.get("oid"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !is_valid_commit_sha(raw_hash) {
            continue;
        }
        let hash = raw_hash.to_ascii_lowercase();
        if !seen.insert(hash.clone()) {
            continue;
        }
        let short_hash = obj
            .get("shortHash")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| hash.chars().take(7).collect());
        let parents = obj
            .get("parents")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|p| {
                        p.as_str()
                            .or_else(|| p.get("sha").and_then(Value::as_str))
                            .or_else(|| p.get("hash").and_then(Value::as_str))
                    })
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| is_valid_commit_sha(s))
                    .collect()
            })
            .unwrap_or_default();
        let author = obj
            .get("author")
            .or_else(|| obj.get("authorName"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let rel_time = ["relTime", "date", "committedAt", "authoredAt", "authorDate"]
            .iter()
            .filter_map(|key| obj.get(*key)?.as_str().map(str::trim))
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_owned();
        let timestamp = obj
            .get("timestamp")
            .and_then(Value::as_i64)
            .filter(|ts| *ts != 0)
            .or_else(|| {
                ["date", "committedAt", "authoredAt", "authorDate"]
                    .iter()
                    .find_map(|key| {
                        parse_iso8601_ms(obj.get(*key)?.as_str()?)
                            .map(|ms| (ms / 1000.0).floor() as i64)
                    })
            })
            .unwrap_or(0);
        let subject = obj
            .get("subject")
            .or_else(|| obj.get("message"))
            .and_then(Value::as_str)
            .and_then(|s| s.lines().next())
            .unwrap_or("(no message)")
            .trim()
            .to_owned();
        out.push(GitCommit {
            hash,
            short_hash,
            parents,
            refs: Vec::new(),
            author,
            rel_time,
            timestamp,
            subject,
            diff_stats: None,
            lane: 0,
            incoming_lanes: Vec::new(),
            pass_through_lanes: Vec::new(),
            parent_connections: Vec::new(),
        });
    }
    out
}

fn parse_vcs_refs(val: Option<&Value>) -> Vec<(String, String, GitRefKind)> {
    let mut out = Vec::new();
    let Some(arr) = val
        .and_then(|v| v.get("refs").or(Some(v)))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(sha_raw) = obj
            .get("commitSha")
            .or_else(|| obj.get("sha"))
            .or_else(|| obj.get("hash"))
            .and_then(Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        if name.is_empty() || !is_full_sha(sha_raw) {
            continue;
        }
        let kind = match obj.get("kind").and_then(Value::as_str) {
            Some("tag") => GitRefKind::Tag,
            Some("remote") => GitRefKind::Remote,
            _ if name.contains('/') => GitRefKind::Remote,
            _ => GitRefKind::Branch,
        };
        out.push((sha_raw.to_ascii_lowercase(), name.to_owned(), kind));
    }
    out
}

fn parse_dirty_count(vcs_status: Option<&Value>) -> Option<usize> {
    let status = vcs_status?;
    if let Some(n) = status.as_u64() {
        return usize::try_from(n).ok();
    }
    if let Some(lines) = status.as_str() {
        return Some(lines.lines().filter(|s| !s.trim().is_empty()).count());
    }
    let obj = status.as_object()?;
    let tree = obj.get("workingTree");
    if let Some(count) = ["dirtyCount", "total", "count", "changed"]
        .into_iter()
        .find_map(|key| {
            obj.get(key)
                .and_then(Value::as_u64)
                .or_else(|| tree?.get(key)?.as_u64())
        })
        .and_then(|n| usize::try_from(n).ok())
    {
        return Some(count);
    }
    if let Some(files) = obj
        .get("files")
        .and_then(Value::as_array)
        .or_else(|| tree?.get("files")?.as_array())
    {
        return Some(files.len());
    }
    if let Some(entries) = obj.get("entries").and_then(Value::as_array) {
        return Some(entries.len());
    }
    let mut counts = ["staged", "modified", "untracked"]
        .into_iter()
        .filter_map(|key| obj.get(key)?.as_u64());
    let first = counts.next()?;
    usize::try_from(counts.try_fold(first, u64::checked_add)?).ok()
}

fn attach_remote_badges(
    commits: &mut [GitCommit],
    refs: &[(String, String, GitRefKind)],
    head_sha: Option<&str>,
    branch: Option<&str>,
) {
    let mut by_sha: HashMap<String, Vec<GitRef>> = HashMap::new();
    let mut push = |sha: &str, r: GitRef| {
        let entry = by_sha.entry(sha.to_owned()).or_default();
        if !entry.iter().any(|x| x.kind == r.kind && x.label == r.label) {
            entry.push(r);
        }
    };
    if let Some(h) = head_sha {
        push(
            h,
            GitRef {
                kind: GitRefKind::Head,
                label: "HEAD".to_owned(),
                is_head: true,
            },
        );
        if let Some(br) = branch {
            push(
                h,
                GitRef {
                    kind: GitRefKind::Branch,
                    label: br.to_owned(),
                    is_head: false,
                },
            );
        }
    }
    for (sha, label, kind) in refs {
        if let Some(br) = branch
            && *kind == GitRefKind::Branch
            && label == br
            && head_sha.is_some_and(|h| h != sha)
        {
            continue;
        }
        push(
            sha,
            GitRef {
                kind: *kind,
                label: label.clone(),
                is_head: false,
            },
        );
    }
    for commit in commits {
        if let Some(badges) = by_sha.get(&commit.hash) {
            commit.refs = badges.clone();
        }
    }
}

/// Pure swimlane graph assembler for Connect remote repositories (`git:remoteGraph`).
#[must_use]
pub fn build_remote_git_graph(bundle: &Value) -> Value {
    let Some(obj) = bundle.as_object() else {
        return json!({ "ok": false, "error": "Remote repo path missing" });
    };
    let cwd = obj
        .get("cwd")
        .or_else(|| obj.get("repoPath"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if cwd.is_empty() {
        return json!({ "ok": false, "error": "Remote repo path missing" });
    }

    let (head_branch, detached_sha) =
        parse_remote_git_head(obj.get("gitHead").and_then(Value::as_str));
    let branch = if detached_sha.is_some() {
        None
    } else {
        head_branch
            .or_else(|| {
                obj.get("vcsStatus")
                    .and_then(|v| v.get("refName"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .or_else(|| {
                obj.get("branch")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
    };

    let head_sha = obj
        .get("resolvedHeadSha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| is_full_sha(s))
        .map(str::to_ascii_lowercase)
        .or(detached_sha);

    let mut all_refs = parse_packed_refs(obj.get("packedRefs").and_then(Value::as_str));
    all_refs.extend(parse_vcs_refs(obj.get("vcsRefs")));
    let dirty_count = parse_dirty_count(obj.get("vcsStatus"));
    let head_log = parse_head_log(obj.get("headLog").and_then(Value::as_str));
    let branch_commits = normalize_remote_commit_list(obj.get("branchCommits"));
    let native_commits = normalize_remote_commit_list(obj.get("nativeCommits"));
    let direct_commits = normalize_remote_commit_list(obj.get("commits"));

    let (mut commits, partial_history, first_parent_only, parents_unavailable) =
        if !native_commits.is_empty() {
            let mut known: HashMap<String, GitCommit> = HashMap::new();
            for c in branch_commits.into_iter().chain(head_log) {
                known.entry(c.hash.clone()).or_insert(c);
            }
            let mut merged = native_commits;
            for c in &mut merged {
                if let Some(meta) = known.get(&c.hash) {
                    if c.author.is_empty() {
                        c.author = meta.author.clone();
                    }
                    if c.timestamp == 0 {
                        c.timestamp = meta.timestamp;
                    }
                    if c.rel_time.is_empty() {
                        c.rel_time = meta.rel_time.clone();
                    }
                }
            }
            let truncated = obj
                .get("nativeHistoryTruncated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            (merged, truncated, true, false)
        } else if !direct_commits.is_empty() {
            let has_parents = direct_commits.iter().any(|c| !c.parents.is_empty());
            (direct_commits, false, false, !has_parents)
        } else {
            let mut by_hash: HashMap<String, GitCommit> = HashMap::new();
            let mut order: Vec<String> = Vec::new();
            for c in head_log.into_iter().chain(branch_commits) {
                if let Some(prior) = by_hash.get_mut(&c.hash) {
                    if prior.parents.is_empty() && !c.parents.is_empty() {
                        prior.parents = c.parents;
                    }
                    if prior.author.is_empty() && !c.author.is_empty() {
                        prior.author = c.author;
                    }
                    if prior.subject.is_empty() && !c.subject.is_empty() {
                        prior.subject = c.subject;
                    }
                } else {
                    order.push(c.hash.clone());
                    by_hash.insert(c.hash.clone(), c);
                }
            }
            let mut merged: Vec<GitCommit> = order
                .into_iter()
                .filter_map(|h| by_hash.remove(&h))
                .collect();
            if let Some(ref hsha) = head_sha
                && let Some(pos) = merged.iter().position(|c| &c.hash == hsha)
                && pos > 0
            {
                let head_commit = merged.remove(pos);
                merged.insert(0, head_commit);
            }
            let has_parents = merged.iter().any(|c| !c.parents.is_empty());
            (merged, true, false, !has_parents)
        };

    if commits.is_empty() {
        return json!({
            "ok": false,
            "error": "Remote Git history unavailable through the authorized connection",
        });
    }

    attach_remote_badges(
        &mut commits,
        &all_refs,
        head_sha.as_deref(),
        branch.as_deref(),
    );
    let layout = build_swimlanes(commits);
    let project_title = Path::new(cwd)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| cwd.to_owned());
    let current_branch = branch.clone().unwrap_or_else(|| "HEAD".to_owned());
    let working_tree = dirty_count.map(|dirty_count| WorkingTreeStatus {
        clean: dirty_count == 0,
        total: dirty_count,
        staged: 0,
        modified: dirty_count,
        untracked: 0,
    });

    json!({
        "ok": true,
        "isRemoteGit": true,
        "remoteSource": "t3-connect",
        "repoPath": cwd,
        "projectTitle": project_title,
        "currentBranch": current_branch,
        "branch": branch,
        "workingTree": working_tree,
        "branchDiff": Value::Null,
        "maxLanes": layout.max_lanes,
        "commits": layout.commits,
        "githubRepo": obj.get("githubRepo").and_then(Value::as_str),
        "partialHistory": partial_history,
        "firstParentOnly": first_parent_only,
        "parentsUnavailable": parents_unavailable,
    })
}

/// Pure remote commit detail response assembler (`git:remoteCommitDetail`).
#[must_use]
pub fn build_remote_commit_detail(req: &Value) -> Value {
    let hash = req
        .get("hash")
        .or_else(|| req.get("commitSha"))
        .or_else(|| req.get("sha"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !is_valid_commit_sha(hash) {
        return json!({ "ok": false, "error": "非法 Commit SHA" });
    }
    let meta = req.get("commitMeta").and_then(Value::as_object);
    let author = meta
        .and_then(|m| m.get("author"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let rel_time = meta
        .and_then(|m| m.get("relTime"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let subject = meta
        .and_then(|m| m.get("subject"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let short_hash: String = hash.chars().take(7).collect();

    json!({
        "ok": true,
        "diffUnavailable": true,
        "insightsUnavailable": true,
        "hash": hash,
        "shortHash": short_hash,
        "author": author,
        "authorName": author,
        "authorEmail": "",
        "date": rel_time,
        "authorDate": rel_time,
        "subject": subject,
        "body": "",
        "message": subject,
        "files": [],
        "diff": "",
        "patch": "",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflog_ignores_non_commits_before_sha_dedup_and_keeps_unknown_status() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let c = "c".repeat(40);
        let log = format!(
            "{a} {b} A <a@b> 100 +0000\tcommit (initial): first: title\n{b} {c} B <b@c> 200 +0000\tmerge topic: merge title\n{c} {a} C <c@d> 300 +0000\treset: skip\n{a} {b} D <d@e> 400 +0000\tcheckout: skip\n{b} {a} E <e@f> 500 +0000\trebase (pick): skip"
        );
        let graph = build_remote_git_graph(
            &json!({"cwd":"/remote","headLog":log,"vcsStatus":{"refName":"main"}}),
        );
        assert_eq!(graph["commits"].as_array().map(Vec::len), Some(2));
        assert_eq!(graph["commits"][0]["subject"], "merge title");
        assert_eq!(graph["commits"][1]["subject"], "first: title");
        assert_eq!(graph["workingTree"], Value::Null);
        assert_eq!(parse_dirty_count(None), None);
        assert_eq!(parse_dirty_count(Some(&json!({"files":[]}))), Some(0));
        let dated = normalize_remote_commit_list(Some(
            &json!([{"sha":a,"date":"1970-01-01T01:00:42+01:00"}]),
        ));
        assert_eq!(dated[0].timestamp, 42);
    }

    #[test]
    fn connect_worktree_status_and_iso_dates_without_git_files() {
        for (status, total) in [
            (json!(0), 0),
            (json!(" M a\n\n?? b"), 2),
            (json!({"changed": 2}), 2),
            (json!({"workingTree": {"total": 0}}), 0),
            (json!({"dirtyCount": 3, "files": []}), 3),
            (json!({"workingTree": {"dirtyCount": 2}}), 2),
            (json!({"workingTree": {"files": [{"path": "a"}]}}), 1),
        ] {
            assert_eq!(parse_dirty_count(Some(&status)), Some(total));
        }
        for field in ["committedAt", "authoredAt", "authorDate"] {
            let date = "2026-12-12T10:11:12Z";
            let graph = build_remote_git_graph(&json!({
                "cwd": "/srv/worktree",
                "vcsStatus": {"refName": "feature", "dirtyCount": 4},
                "branchCommits": [{
                    "sha": "1111111111111111111111111111111111111111",
                    "relTime": "", "date": " ", (field): date
                }]
            }));
            assert_eq!(graph["ok"], true);
            assert_eq!(graph["currentBranch"], "feature");
            assert_eq!(graph["workingTree"]["total"], 4);
            assert_eq!(graph["commits"][0]["relTime"], date);
            assert_eq!(graph["commits"][0]["timestamp"], 1797070272);
        }
    }

    #[test]
    fn build_remote_git_graph_assembles_swimlanes_and_badges() {
        let h1 = "1111111111111111111111111111111111111111";
        let h2 = "2222222222222222222222222222222222222222";
        let h3 = "3333333333333333333333333333333333333333";
        let bundle = json!({
            "cwd": "/srv/workspace/demo-repo",
            "gitHead": "ref: refs/heads/main\n",
            "resolvedHeadSha": h1,
            "nativeCommits": [
                { "hash": h1, "parents": [h2, h3], "subject": "merge feature", "author": "Alice" },
                { "hash": h2, "parents": [], "subject": "base commit", "author": "Bob" },
                { "hash": h3, "parents": [h2], "subject": "feature work", "author": "Alice" }
            ],
            "vcsStatus": { "modified": 2 }
        });
        let graph = build_remote_git_graph(&bundle);
        assert_eq!(graph["ok"], true);
        assert_eq!(graph["isRemoteGit"], true);
        assert_eq!(graph["currentBranch"], "main");
        assert_eq!(graph["workingTree"]["total"], 2);
        assert!(graph["maxLanes"].as_u64().unwrap_or(0) >= 2);
        assert_eq!(graph["commits"].as_array().map(Vec::len), Some(3));

        let detail = build_remote_commit_detail(&json!({
            "hash": h1,
            "commitMeta": { "author": "Alice", "subject": "merge feature", "relTime": "2m ago" }
        }));
        assert_eq!(detail["ok"], true);
        assert_eq!(detail["hash"], h1);
        assert_eq!(detail["diffUnavailable"], true);
    }
}
