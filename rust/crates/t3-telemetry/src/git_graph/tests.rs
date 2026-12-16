//! Unit and integration tests for Git Graph swimlanes, ref parsing, branch diff, and subprocess hardening.

use super::diff::MAX_PATCH_CHARS;
use super::runner::{GIT_ALLOWED_PASSTHROUGH_ENV_VARS, build_git_command, run_command_bounded};
use super::*;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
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

    // Keep feat/demo checked out, add one untracked file to test workingTree.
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

fn take_commands() -> Vec<String> {
    super::runner::COMMANDS.with_borrow_mut(std::mem::take)
}

#[test]
fn graph_cache_skips_log_and_diff_and_tracks_dirty_edits_and_refs() -> T3Result<()> {
    let repo = unique_temp_repo("cache");
    fs::create_dir_all(&repo)?;
    git_ok(&repo, &["init", "-b", "main"])?;
    assert!(!get_git_graph(&repo, 50).ok); // preserve the unborn HEAD error
    let name = "a file\t中\n.txt";
    fs::write(repo.join(name), "base\n")?;
    git_ok(&repo, &["add", "."])?;
    git_ok(&repo, &["commit", "-m", "initial"])?;
    git_ok(&repo, &["pack-refs", "--all"])?;
    take_commands();
    let cold = get_git_graph(&repo, 50);
    assert!(cold.ok, "{:?}", cold.error);
    assert_eq!(cold.current_branch.as_deref(), Some("main"));
    let commands = take_commands();
    assert_eq!(commands.len(), 5, "{commands:?}");
    assert!(
        commands
            .iter()
            .any(|c| c == "rev-parse --is-inside-work-tree")
    );
    assert_eq!(get_git_graph(&repo, 50), cold);
    let warm = take_commands();
    assert_eq!(warm.len(), 3);
    assert!(!warm.iter().any(|c| c.contains("--numstat")));
    assert_eq!(get_git_graph_with_options(&repo, 50, true, None), cold);
    let verified = take_commands();
    assert_eq!(verified.len(), 2);
    assert!(
        verified
            .iter()
            .all(|s| s.starts_with("status ") || s.starts_with("for-each-ref "))
    );

    fs::write(repo.join(name), "one\n")?;
    let dirty = get_git_graph(&repo, 50);
    assert_eq!(dirty.working_tree.map(|s| s.modified), Some(1));
    assert!(take_commands().iter().any(|s| s.starts_with("log ")));
    assert_eq!(get_git_graph(&repo, 50), dirty);
    assert_eq!(take_commands().len(), 3);
    fs::write(repo.join(name), "two\nthree\n")?;
    let changed = get_git_graph(&repo, 50);
    assert_ne!(changed.branch_diff, dirty.branch_diff);
    git_ok(&repo, &["mv", name, "new\nname"])?;
    let renamed = get_git_graph(&repo, 50);
    assert_eq!(
        renamed
            .working_tree
            .map(|s| (s.total, s.staged, s.modified)),
        Some((1, 1, 1))
    );
    git_ok(&repo, &["commit", "-am", "new commit"])?;
    let updated = get_git_graph(&repo, 50);
    assert_eq!(updated.commits[0].subject, "new commit");
    git_ok(&repo, &["checkout", "-b", "other"])?;
    assert_eq!(
        get_git_graph(&repo, 50).current_branch.as_deref(),
        Some("other")
    );
    git_ok(&repo, &["checkout", "--detach"])?;
    assert_eq!(
        get_git_graph(&repo, 50).current_branch.as_deref(),
        Some("HEAD")
    );
    fs::remove_dir_all(repo)?;
    Ok(())
}

#[test]
fn graph_cache_supports_linked_worktrees_and_packed_refs() -> T3Result<()> {
    let sandbox = unique_temp_repo("linked");
    let repo = sandbox.join("primary");
    let linked = sandbox.join("linked checkout");
    fs::create_dir_all(&repo)?;
    git_ok(&repo, &["init", "-b", "main"])?;
    fs::write(repo.join("file"), "initial\n")?;
    git_ok(&repo, &["add", "."])?;
    git_ok(&repo, &["commit", "-m", "initial"])?;
    git_ok(
        &repo,
        &["worktree", "add", "-b", "linked", "../linked checkout"],
    )?;
    git_ok(&repo, &["pack-refs", "--all"])?;
    assert!(linked.join(".git").is_file());
    let first = get_git_graph(&linked, 20);
    assert_eq!(first.current_branch.as_deref(), Some("linked"));
    take_commands();
    assert_eq!(get_git_graph(&linked, 20), first);
    assert_eq!(take_commands().len(), 3);
    fs::write(repo.join("file"), "primary\n")?;
    git_ok(&repo, &["commit", "-am", "base moved"])?;
    let moved = get_git_graph(&linked, 20);
    assert_eq!(
        moved.branch_diff.as_ref().map(|d| d.base_ref.as_str()),
        Some("main")
    );
    fs::write(linked.join("file"), "linked\n")?;
    let dirty = get_git_graph(&linked, 20);
    assert_eq!(dirty.working_tree.map(|s| s.modified), Some(1));
    fs::remove_dir_all(sandbox)?;
    Ok(())
}

#[test]
fn verified_path_still_rejects_non_repos_and_expired_deadline_never_spawns() -> T3Result<()> {
    let dir = unique_temp_repo("deadline");
    fs::create_dir_all(&dir)?;
    let file = dir.join("file");
    fs::write(&file, "")?;
    for path in [dir.as_path(), file.as_path(), Path::new("")] {
        assert!(!get_git_graph_with_options(path, 20, true, None).ok);
    }
    take_commands();
    let start = Instant::now();
    for verified in [true, false] {
        let graph = get_git_graph_with_options(&dir, 20, verified, Some(start));
        assert!(!graph.ok);
        assert!(graph.error.is_some_and(|msg| msg.contains("timed out")));
    }
    assert!(super::runner::run_git_with_deadline(&dir, &["status"], Some(start)).is_err());
    assert!(take_commands().is_empty());
    assert!(start.elapsed() < Duration::from_millis(100));
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn graph_preserves_submodule_status_and_nested_checkout_paths() -> T3Result<()> {
    let sandbox = unique_temp_repo("submodule");
    let repo = sandbox.join("outer");
    let child = sandbox.join("child");
    for dir in [&repo, &child] {
        fs::create_dir_all(dir)?;
        git_ok(dir, &["init", "-b", "main"])?;
        fs::write(dir.join("tracked"), "initial\n")?;
        git_ok(dir, &["add", "."])?;
        git_ok(dir, &["commit", "-m", "initial"])?;
    }
    git_ok(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "../child",
            "sub module",
        ],
    )?;
    git_ok(&repo, &["commit", "-am", "submodule"])?;
    let module = repo.join("sub module");
    let nested = module.join("nested");
    fs::create_dir_all(&nested)?;
    assert!(
        get_git_graph(&repo, 20)
            .working_tree
            .is_some_and(|tree| tree.clean)
    );
    fs::write(module.join("tracked"), "edited\n")?;
    assert_eq!(
        get_git_graph(&repo, 20)
            .working_tree
            .map(|tree| tree.modified),
        Some(1)
    );
    let graph = get_git_graph(&nested, 20);
    assert_eq!(graph.project_title.as_deref(), Some("nested"));
    assert_eq!(graph.working_tree.map(|tree| tree.modified), Some(1));
    take_commands();
    assert_eq!(get_git_graph(&nested, 20), graph);
    assert_eq!(take_commands().len(), 3);
    fs::write(module.join("tracked"), "edited\nmore\n")?;
    assert_ne!(get_git_graph(&nested, 20).branch_diff, graph.branch_diff);
    fs::remove_dir_all(sandbox)?;
    Ok(())
}
