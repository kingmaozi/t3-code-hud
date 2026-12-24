//! Unit and integration tests for `t3-codegraph`.

use crate::query::extract_prompt_code_tokens;
use crate::{CodeGraph, Language, codegraph_dir_for};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use t3_core::{FlockGuard, SafePathGuard, T3Result, VerifiedProjectIdentity};

struct TempWorkspace {
    root: PathBuf,
    hub: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> T3Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let base =
            std::env::temp_dir().join(format!("t3-codegraph-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("repo");
        let hub = base.join("hub");
        fs::create_dir_all(&root)?;
        fs::create_dir_all(&hub)?;
        Ok(Self { root, hub })
    }

    fn write(&self, rel: &str, content: &str) -> T3Result<()> {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full, content)?;
        Ok(())
    }

    fn git(&self, args: &[&str]) -> T3Result<()> {
        let status = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .status()?;
        assert!(status.success(), "git {args:?} failed");
        Ok(())
    }

    fn init_git(&self) -> T3Result<()> {
        self.git(&["init", "-q"])?;
        self.git(&["config", "user.email", "test@local.invalid"])?;
        self.git(&["config", "user.name", "Test User"])?;
        Ok(())
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        if let Some(parent) = self.root.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
}

#[test]
fn multi_language_index_search_callers_callees_and_impact() -> T3Result<()> {
    let ws = TempWorkspace::new("multilang")?;
    ws.write(
        "src/core/engine.rs",
        r#"
pub struct BillingEngine;

pub trait Settlement {
    fn settle(&self, amount: u64) -> bool;
}

impl Settlement for BillingEngine {
    fn settle(&self, amount: u64) -> bool {
        verify_balance(amount)
    }
}

pub fn verify_balance(amount: u64) -> bool {
    let _rpc = "companion:tab:predict";
    let _sql = "SELECT id FROM ledger_entries WHERE amount > 0";
    amount > 0
}
"#,
    )?;
    ws.write(
        "src/api/handler.rs",
        r#"
use crate::core::engine::verify_balance;

pub fn handle_checkout(amount: u64) -> bool {
    verify_balance(amount)
}
"#,
    )?;
    ws.write(
        "src/web/client.ts",
        r#"
import { BillingEngine } from "../core/engine";

export class CheckoutPanel {
    submitOrder(amount: number) {
        return validateCheckout(amount);
    }
}

export function validateCheckout(amount: number): boolean {
    return amount > 0;
}
"#,
    )?;
    ws.write(
        "src/scripts/worker.py",
        r#"
class SyncWorker:
    def run_sync(self, batch):
        return dispatch_job(batch)

def dispatch_job(batch):
    return len(batch)
"#,
    )?;
    ws.write(
        "src/go/service.go",
        r#"
package service

type Runner struct{}

func StartRunner(limit int) int {
    return computeQuota(limit)
}

func computeQuota(limit int) int {
    return limit * 2
}
"#,
    )?;
    ws.write(
        "src/schema/init.sql",
        "CREATE TABLE IF NOT EXISTS ledger_entries (id TEXT PRIMARY KEY);\n",
    )?;

    let identity = VerifiedProjectIdentity::bind(&ws.root)?;
    let (graph, report) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    assert!(!report.skipped_lock_busy);
    assert_eq!(report.indexed_files, 6);

    let status = graph.status()?;
    assert!(status.ok && status.available);
    assert_eq!(status.file_count, 6);
    assert_eq!(status.languages.get(Language::Rust.as_str()), Some(&2));
    assert_eq!(
        status.languages.get(Language::TypeScript.as_str()),
        Some(&1)
    );
    assert_eq!(status.languages.get(Language::Python.as_str()), Some(&1));
    assert_eq!(status.languages.get(Language::Go.as_str()), Some(&1));
    assert_eq!(status.languages.get(Language::Sql.as_str()), Some(&1));

    // Exact symbol search
    let hits = graph.search("verify_balance", Some("rust"), None, 5)?;
    assert!(!hits.is_empty());
    assert_eq!(hits[0].name, "verify_balance");
    assert!(hits[0].caller_count >= 2);

    // Callers & impact traversal
    let callers = graph.callers("verify_balance", 2, 20)?;
    assert!(
        callers
            .iter()
            .any(|e| e.src_name.contains("handle_checkout")),
        "expected handle_checkout in callers: {callers:?}"
    );
    let impact = graph.impact("verify_balance", 2)?;
    assert!(
        impact
            .affected_files
            .contains(&"src/api/handler.rs".to_owned())
    );
    assert!(impact.affected_modules.contains(&"src/api".to_owned()));

    // Callees include RPC & SQL table edges
    let callees = graph.callees("verify_balance", 1, 20)?;
    assert!(
        callees
            .iter()
            .any(|e| e.edge_kind == "rpc_dispatch" && e.dst_name == "companion:tab:predict")
    );
    assert!(
        callees
            .iter()
            .any(|e| e.edge_kind == "sql_table" && e.dst_name == "ledger_entries")
    );

    // Incremental re-sync does zero re-indexing when unchanged
    let (_, report2) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    assert_eq!(report2.indexed_files, 0);
    assert_eq!(report2.unchanged_files, 6);

    Ok(())
}

#[test]
fn tarjan_cycle_and_duplicate_wheel_bloat_detection() -> T3Result<()> {
    let ws = TempWorkspace::new("bloat")?;
    let dup_body = r#"
    let step_one = input.saturating_add(10);
    let step_two = step_one.saturating_mul(2);
    let step_three = step_two.saturating_sub(5);
    let step_four = step_three.saturating_add(1);
    let step_five = step_four.saturating_mul(3);
    let step_six = step_five.saturating_sub(7);
    let step_seven = step_six.saturating_add(4);
    step_seven
"#;
    ws.write(
        "src/mod_a/a.rs",
        &format!(
            "use crate::mod_b::b::beta_fn;\npub fn alpha_fn(input: u64) -> u64 {{\n    let _ = beta_fn(input);\n{dup_body}\n}}\n"
        ),
    )?;
    ws.write(
        "src/mod_b/b.rs",
        &format!(
            "use crate::mod_a::a::alpha_fn;\npub fn beta_fn(input: u64) -> u64 {{\n    let _ = alpha_fn(input);\n{dup_body}\n}}\n"
        ),
    )?;
    ws.write(
        "src/mod_c/c.rs",
        &format!(
            "pub fn wheel_one(input: u64) -> u64 {{\n{dup_body}\n}}\npub fn wheel_two(input: u64) -> u64 {{\n{dup_body}\n}}\npub fn many_params(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32, g: u32) -> u32 {{ a + b + c + d + e + f + g }}\n"
        ),
    )?;

    let identity = VerifiedProjectIdentity::bind(&ws.root)?;
    let (graph, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;

    let cycles = graph.detect_cycles()?;
    assert!(
        cycles.iter().any(|c| {
            c.modules.contains(&"src/mod_a".to_owned())
                && c.modules.contains(&"src/mod_b".to_owned())
        }),
        "expected cycle between src/mod_a and src/mod_b, got {cycles:?}"
    );

    let bloat = graph.bloat_signals()?;
    assert!(
        !bloat.duplicate_wheels.is_empty(),
        "expected duplicate wheel detection"
    );
    assert!(
        bloat
            .high_param_functions
            .iter()
            .any(|f| f.qualified_name == "many_params" && f.param_count == 7)
    );
    Ok(())
}

#[test]
fn worktree_overlay_isolates_edits_and_deletions_from_base() -> T3Result<()> {
    let ws = TempWorkspace::new("worktree")?;
    ws.init_git()?;
    ws.write("src/shared.rs", "pub fn shared_base_fn() -> u32 { 1 }\n")?;
    ws.write("src/legacy.rs", "pub fn legacy_removed_fn() -> u32 { 2 }\n")?;
    ws.git(&["add", "."])?;
    ws.git(&["commit", "-q", "-m", "initial"])?;

    let wt_path = ws
        .root
        .parent()
        .map(|p| p.join("wt-feature"))
        .unwrap_or_else(|| ws.root.join("../wt-feature"));
    let wt_str = wt_path.to_string_lossy().into_owned();
    ws.git(&["worktree", "add", "-q", "-b", "feat-overlay", &wt_str])?;

    // Modify one file, delete another, add a new worktree-only file.
    fs::write(
        wt_path.join("src/wt_only.rs"),
        "pub fn worktree_only_symbol() -> u32 { 42 }\n",
    )?;
    fs::remove_file(wt_path.join("src/legacy.rs"))?;

    let base_id = VerifiedProjectIdentity::bind(&ws.root)?;
    let wt_id = VerifiedProjectIdentity::bind(&wt_path)?;
    assert!(wt_id.worktree().is_linked_worktree);

    let (base_graph, _) = CodeGraph::open_or_sync(&ws.hub, &base_id)?;
    let (wt_graph, wt_sync) = CodeGraph::open_or_sync(&ws.hub, &wt_id)?;
    assert!(wt_sync.is_worktree_overlay);

    // Worktree sees worktree_only_symbol and shared_base_fn, but NOT deleted legacy_removed_fn.
    assert!(
        !wt_graph
            .search("worktree_only_symbol", None, None, 5)?
            .is_empty()
    );
    assert!(!wt_graph.search("shared_base_fn", None, None, 5)?.is_empty());
    assert!(
        wt_graph
            .search("legacy_removed_fn", None, None, 5)?
            .is_empty(),
        "tombstone must hide deleted file in linked worktree"
    );

    // Base checkout still sees legacy_removed_fn and MUST NOT see worktree_only_symbol.
    assert!(
        !base_graph
            .search("legacy_removed_fn", None, None, 5)?
            .is_empty()
    );
    assert!(
        base_graph
            .search("worktree_only_symbol", None, None, 5)?
            .is_empty(),
        "base checkout must remain isolated from worktree overlay"
    );

    let _ = ws.git(&["worktree", "remove", "--force", &wt_str]);
    Ok(())
}

#[test]
fn readonly_offline_and_busy_lock_fail_open() -> T3Result<()> {
    let ws = TempWorkspace::new("readonly")?;
    ws.write("src/app.rs", "pub fn boot_system() -> bool { true }\n")?;
    let identity = VerifiedProjectIdentity::bind(&ws.root)?;

    // Before first index, open_readonly_offline returns Ok(None) with zero directory creation.
    assert!(CodeGraph::open_readonly_offline(&ws.hub, &identity)?.is_none());
    assert!(!codegraph_dir_for(&ws.hub, &identity).exists());

    // Build index once.
    let (_rw, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;

    // Read-only offline query works cleanly via t3_strict_ro.
    let ro = CodeGraph::open_readonly_offline(&ws.hub, &identity)?;
    assert!(ro.is_some());
    if let Some(ro_graph) = ro {
        assert!(ro_graph.is_read_only());
        let hits = ro_graph.search("boot_system", None, None, 5)?;
        assert_eq!(hits.len(), 1);
    }

    // Hold exclusive flock externally -> open_or_sync falls back non-blocking to stale RO handle.
    let state_dir = codegraph_dir_for(&ws.hub, &identity).join("_state");
    let guard = SafePathGuard::open_existing_dir_no_follow(&state_dir)?;
    let _held = FlockGuard::lock_exclusive_in_guard(&guard, Path::new("codegraph.lock"))?;
    let (stale_graph, report) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    assert!(report.skipped_lock_busy);
    assert!(stale_graph.is_stale());
    assert!(stale_graph.is_read_only());
    assert_eq!(stale_graph.search("boot_system", None, None, 5)?.len(), 1);

    Ok(())
}

#[test]
fn prompt_code_token_extraction_filters_natural_language() {
    let tokens = extract_prompt_code_tokens(
        "请帮我排查 verify_and_finalize 在 wiki_compiler.rs 里是否调用 MemoryVault",
    );
    assert!(tokens.contains(&"verify_and_finalize".to_owned()));
    assert!(tokens.contains(&"wiki_compiler".to_owned()));
    assert!(tokens.contains(&"MemoryVault".to_owned()));
}

#[test]
fn ambiguous_common_names_and_cross_language_calls_do_not_fabricate_cycles() -> T3Result<()> {
    let ws = TempWorkspace::new("disambiguate")?;
    ws.write(
        "src/mod_a/a.rs",
        "pub struct A;\nimpl A { pub fn new() -> Self { Self } pub fn run() { let _ = B::new(); } }\n",
    )?;
    ws.write(
        "src/mod_b/b.rs",
        "pub struct B;\nimpl B { pub fn new() -> Self { Self } pub fn run() { let _ = Self::new(); } }\n",
    )?;
    ws.write(
        "src/web/app.ts",
        "export function run() { return new Date(); }\n",
    )?;
    ws.write(
        "tests/cycle_test.rs",
        "pub fn test_bridge() { alpha_only(); }\n",
    )?;

    let identity = VerifiedProjectIdentity::bind(&ws.root)?;
    let (graph, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    let cycles = graph.detect_cycles()?;
    assert!(
        cycles.is_empty(),
        "ambiguous bare names like new()/run() must not fabricate false module cycles: {cycles:?}"
    );
    Ok(())
}

#[test]
fn external_crate_same_type_name_does_not_create_false_rust_crate_cycle() -> T3Result<()> {
    let ws = TempWorkspace::new("rust-external-thiserror")?;
    // Mirrors the real workspace case: `t3-core` imports `thiserror::Error` while
    // downstream `t3-companion` defines `pub enum Error` and imports `t3_core`.
    ws.write("rust/crates/crate-core/src/lib.rs", "pub mod error;\n")?;
    ws.write(
        "rust/crates/crate-core/src/error.rs",
        "use thiserror::Error;\npub enum CoreErr { Io }\n",
    )?;
    ws.write("rust/crates/crate-app/src/lib.rs", "pub mod error;\n")?;
    ws.write(
        "rust/crates/crate-app/src/error.rs",
        "use crate_core::error::CoreErr;\npub enum Error { Core(CoreErr) }\n",
    )?;

    let identity = VerifiedProjectIdentity::bind(&ws.root)?;
    let (graph, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    let cycles = graph.detect_cycles()?;
    assert!(
        cycles.is_empty(),
        "external crate `use thiserror::Error` must never resolve to downstream `crate-app::Error` and form a fake cycle: {cycles:?}"
    );
    Ok(())
}

#[test]
fn racy_same_second_equal_length_rewrite_is_not_skipped_by_fast_path() -> T3Result<()> {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let ws = TempWorkspace::new("racy-same-sec")?;
    let body_v1 = "pub fn alpha_one() -> i32 { 1 }\n";
    let body_v2 = "pub fn beta_two_() -> i32 { 2 }\n";
    assert_eq!(body_v1.len(), body_v2.len());

    ws.write("src/racy.rs", body_v1)?;
    let racy_path = ws.root.join("src/racy.rs");
    let t0 = SystemTime::now()
        .checked_sub(Duration::from_secs(5))
        .unwrap_or(UNIX_EPOCH);
    let t0_ms =
        i64::try_from(t0.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())).unwrap_or(0);
    fs::File::options()
        .write(true)
        .open(&racy_path)?
        .set_modified(t0)?;

    let identity = VerifiedProjectIdentity::bind(&ws.root)?;
    let (graph, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    assert_eq!(graph.search("alpha_one", None, None, 5)?.len(), 1);
    let db_path = graph.db_path().to_path_buf();
    drop(graph);

    // Simulate the row having been indexed at `t0 + 100ms` (inside the same-second racy window),
    // while `now` is 5 seconds later (`now - indexed_at_ms > 4s`).
    {
        let conn = crate::schema::open_rw(&db_path)?;
        conn.execute(
            "UPDATE cg_files SET indexed_at_ms = ?1 WHERE rel_path = 'src/racy.rs'",
            [t0_ms + 100],
        )
        .map_err(|e| t3_core::T3Error::Sqlite(e.to_string()))?;
    }

    // Overwrite with equal-length content while keeping exact same mtime `t0`.
    ws.write("src/racy.rs", body_v2)?;
    fs::File::options()
        .write(true)
        .open(&racy_path)?
        .set_modified(t0)?;

    let (graph2, report2) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    assert_eq!(
        report2.indexed_files, 1,
        "racy index row must re-verify SHA-256 and detect same-mtime equal-length rewrite"
    );
    assert_eq!(graph2.search("beta_two_", None, None, 5)?.len(), 1);
    assert!(graph2.search("alpha_one", None, None, 5)?.is_empty());
    Ok(())
}

#[test]
fn linked_worktree_same_mtime_and_size_different_content_is_not_skipped_against_base()
-> T3Result<()> {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let ws = TempWorkspace::new("wt-same-meta")?;
    let base_body = "pub fn base_only_fn() -> i32 { 1 }\n";
    let wt_body = "pub fn wt_diff_fn__() -> i32 { 2 }\n";
    assert_eq!(base_body.len(), wt_body.len());

    ws.write("src/lib.rs", base_body)?;
    ws.git(&["init", "-q"])?;
    ws.git(&["config", "user.email", "test@example.com"])?;
    ws.git(&["config", "user.name", "Tester"])?;
    ws.git(&["add", "."])?;
    ws.git(&["commit", "-q", "-m", "init"])?;

    let t0 = SystemTime::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or(UNIX_EPOCH);
    fs::File::options()
        .write(true)
        .open(ws.root.join("src/lib.rs"))?
        .set_modified(t0)?;

    let base_id = VerifiedProjectIdentity::bind(&ws.root)?;
    let (base_graph, _) = CodeGraph::open_or_sync(&ws.hub, &base_id)?;
    let db_path = base_graph.db_path().to_path_buf();
    drop(base_graph);

    // Ensure base row is strictly outside any grace window (`indexed_at_ms` 5s ago, `mtime` 10s ago).
    let five_s_ago_ms = i64::try_from(
        SystemTime::now()
            .checked_sub(Duration::from_secs(5))
            .unwrap_or(UNIX_EPOCH)
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
    )
    .unwrap_or(0);
    {
        let conn = crate::schema::open_rw(&db_path)?;
        conn.execute(
            "UPDATE cg_files SET indexed_at_ms = ?1 WHERE worktree_id = '' AND rel_path = 'src/lib.rs'",
            [five_s_ago_ms],
        )
        .map_err(|e| t3_core::T3Error::Sqlite(e.to_string()))?;
    }

    let wt_dir = ws
        .root
        .parent()
        .ok_or_else(|| t3_core::T3Error::Other("missing parent dir".to_owned()))?
        .join(format!("wt-same-meta-linked-{}", std::process::id()));
    let _ = fs::remove_dir_all(&wt_dir);
    let wt_str = wt_dir.to_string_lossy().into_owned();
    ws.git(&["worktree", "add", "-q", "-b", "feat-meta", &wt_str])?;

    // Write different content of identical length and stamp identical `t0` mtime in linked worktree.
    fs::write(wt_dir.join("src/lib.rs"), wt_body)?;
    fs::File::options()
        .write(true)
        .open(wt_dir.join("src/lib.rs"))?
        .set_modified(t0)?;

    let wt_id = VerifiedProjectIdentity::bind(&wt_dir)?;
    let (wt_graph, _) = CodeGraph::open_or_sync(&ws.hub, &wt_id)?;
    let found_wt = wt_graph.search("wt_diff_fn__", None, None, 5)?;
    let _ = ws.git(&["worktree", "remove", "--force", &wt_str]);
    assert_eq!(
        found_wt.len(),
        1,
        "linked worktree must never skip SHA-256 verification solely because (mtime, size) matches base"
    );
    Ok(())
}

#[test]
fn readonly_offline_succeeds_after_writer_closes_and_removes_wal_shm() -> T3Result<()> {
    let ws = TempWorkspace::new("ro-closed-wal")?;
    ws.write(
        "src/lib.rs",
        "pub fn closed_wal_symbol() -> bool { true }\n",
    )?;
    let identity = VerifiedProjectIdentity::bind(&ws.root)?;

    let db_path = {
        let (rw, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
        rw.db_path().to_path_buf()
    };
    // Writer handle is now dropped: SQLite has checkpointed and deleted `-wal` / `-shm`.
    let wal_path = std::ffi::OsString::from(format!("{}-wal", db_path.display()));
    let shm_path = std::ffi::OsString::from(format!("{}-shm", db_path.display()));
    assert!(
        !Path::new(&wal_path).exists() && !Path::new(&shm_path).exists(),
        "cleanly closed writer should leave no -wal/-shm sidecars"
    );

    let ro = CodeGraph::open_readonly_offline(&ws.hub, &identity)?;
    assert!(
        ro.is_some(),
        "open_readonly_offline must succeed on cleanly closed graph.sqlite with no -wal/-shm"
    );
    if let Some(ro_graph) = ro {
        let skel = ro_graph.project_skeleton(6, 5)?;
        assert_eq!(skel.total_files, 1);
        assert_eq!(
            ro_graph.search("closed_wal_symbol", None, None, 5)?.len(),
            1
        );
    }
    assert!(
        !Path::new(&wal_path).exists() && !Path::new(&shm_path).exists(),
        "open_readonly_offline must create zero -wal/-shm sidecar files"
    );
    Ok(())
}

#[test]
fn readonly_offline_stays_consistent_across_concurrent_writer_commit_and_close() -> T3Result<()> {
    let ws = TempWorkspace::new("ro-live-commit")?;
    ws.write("src/v1.rs", "pub fn sym_v1() -> i32 { 1 }\n")?;
    let identity = VerifiedProjectIdentity::bind(&ws.root)?;

    // Initial index, then close writer completely.
    {
        let (_rw1, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    }

    // Open long-lived read-only handle BEFORE the writer modifies, commits, and closes.
    let ro = CodeGraph::open_readonly_offline(&ws.hub, &identity)?
        .ok_or_else(|| t3_core::T3Error::Other("expected readonly graph".to_owned()))?;
    assert_eq!(ro.search("sym_v1", None, None, 5)?.len(), 1);
    assert!(ro.search("sym_v2", None, None, 5)?.is_empty());

    // Writer updates existing file + adds a new file, commits, and closes while `ro` stays open.
    ws.write("src/v1.rs", "pub fn sym_renamed_v3() -> i32 { 3 }\n")?;
    ws.write("src/v2.rs", "pub fn sym_v2() -> i32 { 2 }\n")?;
    {
        let (_rw2, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    }

    // Existing `ro` handle must NOT serve stale/corrupt pages (which `immutable=1` would do).
    assert_eq!(
        ro.search("sym_v2", None, None, 5)?.len(),
        1,
        "open readonly handle must observe freshly committed writer pages without immutable=1 staleness"
    );
    assert_eq!(ro.search("sym_renamed_v3", None, None, 5)?.len(), 1);
    assert!(ro.search("sym_v1", None, None, 5)?.is_empty());
    Ok(())
}

#[test]
fn readonly_offline_project_skeleton_succeeds_when_group_by_spills_temp_btree() -> T3Result<()> {
    let ws = TempWorkspace::new("ro-temp-btree")?;
    // Generate enough distinct `cg_symbols` + `cg_edges` rows (with realistic long
    // signatures) that SQLite's `USE TEMP B-TREE FOR GROUP BY / ORDER BY` exceeds the
    // default 2 MiB page cache and would spill a temp file via `t3_strict_ro` unless
    // `open_readonly_offline` configures `PRAGMA temp_store = MEMORY`.
    let pad = "_".repeat(180);
    for file_idx in 0..16 {
        let mut src = String::new();
        for i in 0..150 {
            src.push_str(&format!(
                "pub fn f_{file_idx}_{i}(arg_{pad}: i32) -> i32 {{ f_{file_idx}_0(arg_{pad}) + {i} }}\n"
            ));
        }
        ws.write(&format!("src/m_{file_idx}.rs"), &src)?;
    }
    let identity = VerifiedProjectIdentity::bind(&ws.root)?;
    {
        let (_rw, _) = CodeGraph::open_or_sync(&ws.hub, &identity)?;
    }

    let ro = CodeGraph::open_readonly_offline(&ws.hub, &identity)?
        .ok_or_else(|| t3_core::T3Error::Other("expected readonly graph".to_owned()))?;
    let temp_store: i64 = ro
        .conn
        .query_row("PRAGMA temp_store;", [], |r| r.get(0))
        .map_err(|e| t3_core::T3Error::Sqlite(e.to_string()))?;
    assert_eq!(
        temp_store, 2,
        "readonly_offline must keep PRAGMA temp_store = MEMORY (2) so large GROUP BY/ORDER BY never spills to t3_strict_ro"
    );
    let skel = ro.project_skeleton(8, 6)?;
    assert_eq!(skel.total_files, 16);
    assert!(skel.total_symbols >= 2400);
    assert!(!skel.hub_symbols.is_empty());
    Ok(())
}
