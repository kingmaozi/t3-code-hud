//! Real subprocess CLI integration tests for P0-1: release defect gate path parity
//! (`$T3_HUB_DIR/memory`) and strict fail-closed behavior on corrupt/symlink/non-file vaults.

use serde_json::Value;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("t3-rel-gate-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_t3-hub")
}

fn init_dirty_repo(repo: &Path) -> TestResult {
    fs::create_dir_all(repo)?;
    let git = |args: &[&str]| -> TestResult {
        let st = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()?;
        assert!(st.success(), "git {args:?} failed");
        Ok(())
    };
    git(&["init", "-q"])?;
    git(&["config", "user.email", "test@local.invalid"])?;
    git(&["config", "user.name", "Test User"])?;
    fs::write(repo.join("pay.rs"), "pub fn charge() {}\n")?;
    git(&["add", "."])?;
    git(&["commit", "-q", "-m", "init"])?;
    fs::write(repo.join("pay.rs"), "pub fn charge() { let _ = 1; }\n")?;
    Ok(())
}

fn run_hub(args: &[&str], hub_dir: &Path, extra_env: &[(&str, &str)]) -> TestResult<Output> {
    let mut cmd = Command::new(bin_path());
    cmd.args(args)
        .env_remove("T3_MEMORY_VAULT_DIR")
        .env_remove("T3_HUB_MEMORY_DIR")
        .env("T3_HUB_DIR", hub_dir);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    Ok(cmd.output()?)
}

#[test]
fn release_gate_honors_t3_hub_dir_memory_blocks_exit_3_and_unblocks_after_fix() -> TestResult {
    let tmp = TempDir::new("hub-dir")?;
    let repo = tmp.path().join("repo");
    let hub = tmp.path().join("hub");
    init_dirty_repo(&repo)?;
    fs::create_dir_all(&hub)?;

    let repo_s = repo.to_string_lossy().into_owned();

    // Clean hub with no vault yet -> release gate passes cleanly (exit 0).
    let clean_out = run_hub(
        &["gate", "--cwd", &repo_s, "--author", "neon", "--release"],
        &hub,
        &[],
    )?;
    assert_eq!(
        clean_out.status.code(),
        Some(0),
        "clean repo with no vault should pass: stderr={}",
        String::from_utf8_lossy(&clean_out.stderr)
    );

    // Save a pitfall and mark as deferred critical release blocker using ONLY T3_HUB_DIR.
    let save_out = run_hub(
        &[
            "memory",
            "save",
            "--project-root",
            &repo_s,
            "--module",
            "pitfalls",
            "--kind",
            "pitfall",
            "--title",
            "并发扣款缺行锁",
            "--content",
            "支付扣款路径未加行锁，先跳过修复",
            "--json",
        ],
        &hub,
        &[],
    )?;
    assert!(
        save_out.status.success(),
        "memory save failed: {}",
        String::from_utf8_lossy(&save_out.stderr)
    );
    let saved: Value = serde_json::from_slice(&save_out.stdout)?;
    let mem_id = saved["item"]["id"]
        .as_str()
        .ok_or("missing item.id in save response")?
        .to_owned();

    let mark_out = run_hub(
        &[
            "defect",
            "mark",
            "--project-root",
            &repo_s,
            "--id",
            &mem_id,
            "--state",
            "deferred",
            "--severity",
            "critical",
            "--blocker",
            "--json",
        ],
        &hub,
        &[],
    )?;
    assert!(
        mark_out.status.success(),
        "defect mark failed: {}",
        String::from_utf8_lossy(&mark_out.stderr)
    );

    // Release gate using ONLY T3_HUB_DIR must find $T3_HUB_DIR/memory and hard-block with exit 3!
    let blocked_out = run_hub(
        &["gate", "--cwd", &repo_s, "--author", "neon", "--release"],
        &hub,
        &[],
    )?;
    assert_eq!(
        blocked_out.status.code(),
        Some(3),
        "expected exit 3 when blocker lives in $T3_HUB_DIR/memory; stdout={} stderr={}",
        String::from_utf8_lossy(&blocked_out.stdout),
        String::from_utf8_lossy(&blocked_out.stderr)
    );
    let blocked_json: Value = serde_json::from_slice(&blocked_out.stdout)?;
    assert_eq!(blocked_json["lane"], "BLOCKED_RELEASE_DEFECT");
    assert_eq!(
        blocked_json["releaseBlockers"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(blocked_json["releaseBlockers"][0]["id"], mem_id);

    // Fix defect -> release gate must unblock (exit 0).
    let fix_out = run_hub(
        &[
            "defect",
            "mark",
            "--project-root",
            &repo_s,
            "--id",
            &mem_id,
            "--state",
            "fixed",
            "--no-blocker",
            "--json",
        ],
        &hub,
        &[],
    )?;
    assert!(fix_out.status.success());

    let unblocked_out = run_hub(
        &["gate", "--cwd", &repo_s, "--author", "neon", "--release"],
        &hub,
        &[],
    )?;
    assert_eq!(
        unblocked_out.status.code(),
        Some(0),
        "expected exit 0 after fixing blocker; stderr={}",
        String::from_utf8_lossy(&unblocked_out.stderr)
    );
    Ok(())
}

#[test]
fn release_gate_fails_closed_on_corrupt_symlink_or_non_file_vault() -> TestResult {
    let tmp = TempDir::new("fail-closed")?;
    let repo = tmp.path().join("repo");
    let hub = tmp.path().join("hub");
    let mem_dir = hub.join("memory");
    init_dirty_repo(&repo)?;
    fs::create_dir_all(&mem_dir)?;
    let repo_s = repo.to_string_lossy().into_owned();

    // 1. Corrupt SQLite file -> must fail closed (exit 3), never silently pass!
    let db_path = mem_dir.join("index.sqlite");
    fs::write(&db_path, b"corrupted-not-a-sqlite-database")?;
    let corrupt_out = run_hub(
        &["gate", "--cwd", &repo_s, "--author", "neon", "--release"],
        &hub,
        &[],
    )?;
    assert_eq!(
        corrupt_out.status.code(),
        Some(3),
        "corrupt vault must fail closed with exit 3; stdout={} stderr={}",
        String::from_utf8_lossy(&corrupt_out.stdout),
        String::from_utf8_lossy(&corrupt_out.stderr)
    );
    let corrupt_json: Value = serde_json::from_slice(&corrupt_out.stdout)?;
    assert_eq!(corrupt_json["lane"], "BLOCKED_RELEASE_DEFECT_CHECK_FAILED");
    assert!(
        corrupt_json["releaseCheckError"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "expected releaseCheckError in {corrupt_json}"
    );
    assert!(
        String::from_utf8_lossy(&corrupt_out.stderr).contains("RELEASE_BLOCKED_CHECK_FAILED"),
        "expected RELEASE_BLOCKED_CHECK_FAILED on stderr"
    );

    // 2. Symlinked index.sqlite -> must fail closed (exit 3)!
    #[cfg(unix)]
    {
        let _ = fs::remove_file(&db_path);
        let decoy = tmp.path().join("decoy.sqlite");
        fs::write(&decoy, b"")?;
        std::os::unix::fs::symlink(&decoy, &db_path)?;
        let sym_out = run_hub(
            &["gate", "--cwd", &repo_s, "--author", "neon", "--release"],
            &hub,
            &[],
        )?;
        assert_eq!(
            sym_out.status.code(),
            Some(3),
            "symlink vault must fail closed with exit 3; stdout={} stderr={}",
            String::from_utf8_lossy(&sym_out.stdout),
            String::from_utf8_lossy(&sym_out.stderr)
        );
        let sym_json: Value = serde_json::from_slice(&sym_out.stdout)?;
        assert_eq!(sym_json["lane"], "BLOCKED_RELEASE_DEFECT_CHECK_FAILED");
        let _ = fs::remove_file(&db_path);
    }

    // 3. Directory masquerading as index.sqlite -> must fail closed (exit 3)!
    fs::create_dir_all(&db_path)?;
    let dir_out = run_hub(
        &["gate", "--cwd", &repo_s, "--author", "neon", "--release"],
        &hub,
        &[],
    )?;
    assert_eq!(
        dir_out.status.code(),
        Some(3),
        "non-regular index.sqlite must fail closed with exit 3; stdout={} stderr={}",
        String::from_utf8_lossy(&dir_out.stdout),
        String::from_utf8_lossy(&dir_out.stderr)
    );
    let dir_json: Value = serde_json::from_slice(&dir_out.stdout)?;
    assert_eq!(dir_json["lane"], "BLOCKED_RELEASE_DEFECT_CHECK_FAILED");
    Ok(())
}
