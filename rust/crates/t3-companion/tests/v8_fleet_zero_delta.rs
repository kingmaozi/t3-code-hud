use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};
use t3_companion::{
    Config, Error, FleetThreadRow, NeedsYouCardInput, Result, ScopeKey, Store,
    brief::project_brief_key,
    config::Settings,
    runner::{CompanionRunner, Output, Usage},
    server::{
        Service,
        fleet::{BoundedSemaphore, FLEET_GLOBAL_FILE, FleetWorker, InflightScopes},
    },
};
use t3_core::ProjectBinding;

#[derive(Default)]
struct CountingMockRunner {
    calls: AtomicUsize,
}

impl CountingMockRunner {
    fn count(&self) -> usize {
        self.calls.load(Ordering::Acquire)
    }
}

impl CompanionRunner for CountingMockRunner {
    fn run(&self, _settings: &Settings, _prompt: &str, _cancel: &AtomicBool) -> Result<Output> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        Ok(Output {
            text: json!({
                "schema_version": 3,
                "type": "Final",
                "verdict": "complete",
                "text": "ok",
                "locked_Updates": [],
                "execution_intent": null
            })
            .to_string(),
            usage: Usage::default(),
        })
    }
}

struct FleetFixture {
    root: PathBuf,
    hub: PathBuf,
    project_root: PathBuf,
    worktree_id: String,
    state_path: PathBuf,
    db: Connection,
    runner: Arc<CountingMockRunner>,
    service: Arc<Service>,
}

impl Drop for FleetFixture {
    fn drop(&mut self) {
        self.service.wait_for_connect_mirrors();
        if let Err(err) = fs::remove_dir_all(&self.root)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("cleanup failed for {}: {err}", self.root.display());
        }
    }
}

impl FleetFixture {
    fn new(tag: &str) -> Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir().canonicalize()?;
        let root = base.join(format!(
            "v8-fleet-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let hub = root.join("hub");
        let userdata = root.join("userdata");
        let project_root = root.join("project");
        fs::create_dir_all(&hub)?;
        fs::create_dir_all(&userdata)?;
        fs::create_dir_all(&project_root)?;

        let state_path = userdata.join("statev2.sqlite");
        let db = Connection::open(&state_path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             BEGIN IMMEDIATE;
             CREATE TABLE projection_projects(
                 project_id TEXT PRIMARY KEY,
                 workspace_root TEXT,
                 deleted_at TEXT
             ) STRICT;
             CREATE TABLE orchestration_events(
                 aggregate_kind TEXT,
                 stream_id TEXT,
                 sequence INTEGER
             ) STRICT;
             CREATE TABLE orchestration_v2_projection_threads(
                 thread_id TEXT PRIMARY KEY,
                 project_id TEXT,
                 payload_json TEXT,
                 updated_at TEXT,
                 deleted_at TEXT,
                 archived_at TEXT
             ) STRICT;
             CREATE TABLE orchestration_v2_projection_messages(
                 thread_id TEXT,
                 message_id TEXT,
                 role TEXT,
                 payload_json TEXT,
                 created_at INTEGER,
                 streaming INTEGER
             ) STRICT;
             CREATE TABLE orchestration_v2_projection_runs(
                 thread_id TEXT,
                 status TEXT
             ) STRICT;
             CREATE TABLE orchestration_v2_projection_runtime_requests(
                 thread_id TEXT,
                 status TEXT
             ) STRICT;
             CREATE TABLE orchestration_v2_projection_turn_items(
                 thread_id TEXT,
                 turn_item_id TEXT,
                 type TEXT,
                 status TEXT,
                 payload_json TEXT,
                 ordinal INTEGER
             ) STRICT;
             CREATE TABLE orchestration_v2_projection_subagents(
                 thread_id TEXT,
                 status TEXT
             ) STRICT;
             CREATE INDEX idx_threads_updated
                 ON orchestration_v2_projection_threads(updated_at DESC)
                 WHERE deleted_at IS NULL AND archived_at IS NULL;
             CREATE INDEX idx_messages_thread_created
                 ON orchestration_v2_projection_messages(thread_id, created_at DESC, message_id DESC);
             CREATE INDEX idx_events_stream_seq
                 ON orchestration_events(aggregate_kind, stream_id, sequence);
             COMMIT;",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p_v8', ?1, NULL)",
            [project_root.to_string_lossy().as_ref()],
        )?;

        let identity = ProjectBinding::bind(&project_root)?.resolve_identity()?;
        let worktree_id = identity.worktree().worktree_id.clone();

        let runner = Arc::new(CountingMockRunner::default());
        let service = Arc::new(Service::new(&hub, runner.clone())?);
        service.set_userdata_dir(&userdata);

        Ok(Self {
            root,
            hub,
            project_root,
            worktree_id,
            state_path,
            db,
            runner,
            service,
        })
    }

    fn seed_completed_thread(&self, thread_id: &str, seq: i64) -> Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES (?1, 'p_v8', '{}', strftime('%Y-%m-%dT%H:%M:%fZ','now'), NULL, NULL)
             ON CONFLICT(thread_id) DO UPDATE SET
                 updated_at = excluded.updated_at",
            [thread_id],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_events VALUES ('thread', ?1, ?2)",
            rusqlite::params![thread_id, seq],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES (?1, ?2, 'assistant', json_object('text', 'completed turn'), ?3, 0)",
            rusqlite::params![thread_id, format!("msg_{thread_id}_{seq}"), seq * 1000],
        )?;
        self.db.execute_batch("COMMIT")?;
        Ok(())
    }

    fn local_scope_key(&self, thread_id: &str) -> Result<ScopeKey> {
        ScopeKey::new("local", "p_v8", &self.worktree_id, thread_id)
    }

    fn local_params(&self, thread_id: &str) -> Value {
        json!({
            "environmentId": "local",
            "projectId": "p_v8",
            "worktreeId": self.worktree_id,
            "threadId": thread_id,
            "projectRoot": self.project_root,
            "statePath": self.state_path,
        })
    }

    fn companion_sqlite_path(&self) -> Result<PathBuf> {
        let key = project_brief_key("p_v8")?;
        Ok(self
            .hub
            .join("companion")
            .join(key)
            .join("companion.sqlite"))
    }

    fn register_project(&self, project_id: &str, name: &str) -> Result<(PathBuf, String)> {
        let proj_root = self.root.join(name);
        fs::create_dir_all(&proj_root)?;
        self.db.execute(
            "INSERT INTO projection_projects VALUES (?1, ?2, NULL)
             ON CONFLICT(project_id) DO UPDATE SET workspace_root = excluded.workspace_root",
            rusqlite::params![project_id, proj_root.to_string_lossy().as_ref()],
        )?;
        let identity = ProjectBinding::bind(&proj_root)?.resolve_identity()?;
        let worktree_id = identity.worktree().worktree_id.clone();
        Ok((proj_root, worktree_id))
    }

    fn seed_completed_thread_for_project(
        &self,
        project_id: &str,
        thread_id: &str,
        seq: i64,
    ) -> Result<()> {
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES (?1, ?2, '{}', strftime('%Y-%m-%dT%H:%M:%fZ','now'), NULL, NULL)
             ON CONFLICT(thread_id) DO UPDATE SET
                 project_id = excluded.project_id,
                 updated_at = excluded.updated_at",
            rusqlite::params![thread_id, project_id],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_events VALUES ('thread', ?1, ?2)",
            rusqlite::params![thread_id, seq],
        )?;
        self.db.execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES (?1, ?2, 'assistant', json_object('text', 'completed turn'), ?3, 0)",
            rusqlite::params![thread_id, format!("msg_{thread_id}_{seq}"), seq * 1000],
        )?;
        self.db.execute_batch("COMMIT")?;
        Ok(())
    }

    fn project_params(
        &self,
        project_id: &str,
        worktree_id: &str,
        project_root: &Path,
        thread_id: &str,
    ) -> Value {
        json!({
            "environmentId": "local",
            "projectId": project_id,
            "worktreeId": worktree_id,
            "threadId": thread_id,
            "projectRoot": project_root,
            "statePath": self.state_path,
        })
    }
}

fn init_git_repo_with_commit(home: &Path, repo_root: &Path, initial_file: &str) -> Result<()> {
    let run_git = |args: &[&str]| -> Result<()> {
        let mut cmd = Command::new("git");
        cmd.current_dir(repo_root)
            .env_clear()
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1");
        if let Some(path) = std::env::var_os("PATH") {
            cmd.env("PATH", path);
        }
        let out = cmd
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()?;
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    run_git(&["init"])?;
    fs::write(repo_root.join(initial_file), "initial\n")?;
    run_git(&["add", initial_file])?;
    run_git(&["commit", "-m", "init"])?;
    Ok(())
}

#[test]
fn migration_006_preserves_user_version_3_and_creates_strict_tables() -> Result<()> {
    let f = FleetFixture::new("migration-006")?;
    let db_dir = f.root.join("db-check");
    fs::create_dir_all(&db_dir)?;
    let db_path = db_dir.join("companion.sqlite");

    let store = Store::open(&db_path, Config::default())?;
    drop(store);

    // Reopen raw SQLite connection to verify user_version == 3, STRICT tables, and CHECK constraints.
    let raw = Connection::open(&db_path)?;
    let user_version: i64 = raw.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(user_version, 3, "PRAGMA user_version MUST remain 3");

    let expected_tables = [
        "companion_fleet_threads",
        "companion_needs_you",
        "companion_work_items",
        "companion_audit_log",
        "companion_fleet_meta",
    ];
    for table in expected_tables {
        let strict_flag: i64 = raw.query_row(
            "SELECT strict FROM pragma_table_list WHERE name = ?1 AND schema = 'main'",
            [table],
            |r| r.get(0),
        )?;
        assert_eq!(strict_flag, 1, "table {table} must be STRICT");
    }

    // Counterexample 1: STRICT table rejects wrong runtime storage class (TEXT into INTEGER column).
    let bad_strict = raw.execute(
        "INSERT INTO companion_fleet_meta (key, value, updated_at_ms) VALUES ('k', 'v', 'not_int')",
        [],
    );
    assert!(
        bad_strict.is_err(),
        "STRICT table must reject non-integer updated_at_ms"
    );

    // Counterexample 2: companion_work_items enforces CHECK (hop_depth >= 0 AND hop_depth <= 3).
    raw.execute(
        "INSERT INTO companion_work_items (
            id, project_id, kind, dedupe_key, priority, status,
            source_thread_id, hop_depth, payload_json, created_at_ms, updated_at_ms
        ) VALUES ('w_ok', 'p1', 'bug_issue', 'dk_ok', 50, 'open', 't1', 3, '{}', 1, 1)",
        [],
    )?;
    let hop_too_deep = raw.execute(
        "INSERT INTO companion_work_items (
            id, project_id, kind, dedupe_key, priority, status,
            source_thread_id, hop_depth, payload_json, created_at_ms, updated_at_ms
        ) VALUES ('w_bad', 'p1', 'bug_issue', 'dk_bad', 50, 'open', 't1', 4, '{}', 1, 1)",
        [],
    );
    assert!(
        hop_too_deep.is_err(),
        "hop_depth = 4 must violate CHECK constraint"
    );
    let hop_negative = raw.execute(
        "INSERT INTO companion_work_items (
            id, project_id, kind, dedupe_key, priority, status,
            source_thread_id, hop_depth, payload_json, created_at_ms, updated_at_ms
        ) VALUES ('w_neg', 'p1', 'bug_issue', 'dk_neg', 50, 'open', 't1', -1, '{}', 1, 1)",
        [],
    );
    assert!(
        hop_negative.is_err(),
        "hop_depth = -1 must violate CHECK constraint"
    );

    // Counterexample 3: companion_needs_you enforces CHECK (priority >= 0 AND priority <= 2).
    raw.execute(
        "INSERT INTO companion_needs_you (
            card_id, project_id, scope_key, thread_id, priority, card_kind, dedupe_key,
            status, line1_state, line2_blocker, line3_options_json, evidence_json,
            created_at_ms, updated_at_ms
        ) VALUES ('c_ok', 'p1', 's1', 't1', 2, 'pr_ready', 'ny_ok', 'open', 's', 'b', '[]', '{}', 1, 1)",
        [],
    )?;
    let prio_too_high = raw.execute(
        "INSERT INTO companion_needs_you (
            card_id, project_id, scope_key, thread_id, priority, card_kind, dedupe_key,
            status, line1_state, line2_blocker, line3_options_json, evidence_json,
            created_at_ms, updated_at_ms
        ) VALUES ('c_bad', 'p1', 's1', 't1', 3, 'pr_ready', 'ny_bad', 'open', 's', 'b', '[]', '{}', 1, 1)",
        [],
    );
    assert!(
        prio_too_high.is_err(),
        "priority = 3 must violate CHECK constraint"
    );
    drop(raw);

    // Reopening existing v3 DB succeeds idempotently and keeps user_version == 3.
    let reopened = Store::open(&db_path, Config::default())?;
    drop(reopened);

    // Future user_version == 4 rejection MUST remain intact.
    Connection::open(&db_path)?.execute_batch("PRAGMA user_version = 4;")?;
    assert!(
        Store::open(&db_path, Config::default()).is_err(),
        "user_version = 4 must be rejected"
    );
    Ok(())
}

#[test]
fn zero_delta_produces_zero_runner_calls() -> Result<()> {
    let f = FleetFixture::new("zero-delta")?;
    f.seed_completed_thread("t_alpha", 1)?;

    // Mute an auxiliary thread so we can later touch statev2.sqlite-wal without adding a new eligible candidate.
    let mute_res = f.service.dispatch(
        "companion:config:set",
        &json!({ "config": { "mutedThreads": ["t_muted"] } }),
    );
    assert_eq!(mute_res["ok"], true, "{mute_res}");

    let mut worker = FleetWorker::new(Arc::clone(&f.service));

    // Pass 1: genuine initial delta records thread fingerprint with 0 LLM runner calls.
    let first = worker.run_once();
    assert!(!first.paused);
    assert_eq!(first.scanned, 1);
    assert_eq!(first.delta_candidates, 1);
    assert_eq!(first.skipped_zero_delta, 0);
    assert_eq!(f.runner.count(), 0);

    // Tier-1 file-stamp gate: unchanged statev2.sqlite + -wal returns immediately with 0 scans & 0 runner calls.
    let tier1 = worker.run_once();
    assert!(!tier1.paused);
    assert_eq!(tier1.scanned, 0);
    assert_eq!(tier1.delta_candidates, 0);
    assert_eq!(tier1.skipped_zero_delta, 0);
    assert_eq!(f.runner.count(), 0);

    // Touch statev2.sqlite via muted thread event so Tier-1 file stamp advances while t_alpha's
    // (seq, diff_hash, test_sig) fingerprint is completely unchanged -> Tier-3 skips with skipped_zero_delta == 1.
    f.seed_completed_thread("t_muted", 1)?;
    let second = worker.run_once();
    assert!(!second.paused);
    assert_eq!(second.scanned, 1);
    assert_eq!(second.delta_candidates, 0);
    assert_eq!(second.skipped_zero_delta, 1);
    assert_eq!(
        f.runner.count(),
        0,
        "zero-delta pass MUST make 0 runner calls"
    );

    // Genuine sequence advance on t_alpha updates last_seq in companion_fleet_threads.
    f.seed_completed_thread("t_alpha", 2)?;
    let third = worker.run_once();
    assert_eq!(third.scanned, 1);
    assert_eq!(third.delta_candidates, 1);
    assert_eq!(third.skipped_zero_delta, 0);
    assert_eq!(f.runner.count(), 0);

    let snap = f
        .service
        .dispatch("companion:fleet:snapshot", &f.local_params("t_alpha"));
    assert_eq!(snap["ok"], true, "{snap}");
    assert_eq!(snap["threads"][0]["threadId"], "t_alpha");
    assert_eq!(snap["threads"][0]["lastSeq"], 2);
    Ok(())
}

#[test]
fn global_pause_blocks_fleet_scans_and_persists() -> Result<()> {
    let f = FleetFixture::new("global-pause")?;
    f.seed_completed_thread("t_pause", 1)?;

    let mut set_mode_params = f.local_params("t_pause");
    set_mode_params["autopilotMode"] = json!("bounded");
    set_mode_params["globalPaused"] = json!(true);
    let res = f
        .service
        .dispatch("companion:fleet:setMode", &set_mode_params);
    assert_eq!(res["ok"], true, "{res}");
    assert_eq!(res["globalPaused"], true);
    assert!(f.service.is_fleet_paused());

    let mut worker = FleetWorker::new(Arc::clone(&f.service));
    let paused_report = worker.run_once();
    assert!(paused_report.paused);
    assert_eq!(paused_report.scanned, 0);
    assert_eq!(paused_report.delta_candidates, 0);
    assert_eq!(paused_report.skipped_zero_delta, 0);
    assert_eq!(f.runner.count(), 0);

    // Verify persistence across reopening Store directly from disk.
    let db_path = f.companion_sqlite_path()?;
    let reopened_store = Store::open(&db_path, Config::default())?;
    assert!(reopened_store.fleet_global_paused()?);
    drop(reopened_store);

    // Verify a freshly constructed Service loads global_paused = true from disk on startup.
    let restarted_service = Arc::new(Service::new(&f.hub, f.runner.clone())?);
    restarted_service.set_userdata_dir(&f.root.join("userdata"));
    assert!(restarted_service.is_fleet_paused());
    let mut restarted_worker = FleetWorker::new(Arc::clone(&restarted_service));
    let restarted_report = restarted_worker.run_once();
    assert!(restarted_report.paused);
    assert_eq!(restarted_report.scanned, 0);

    // Unpausing restores scanning of the pending delta that occurred while paused.
    set_mode_params["globalPaused"] = json!(false);
    let unpause_res = f
        .service
        .dispatch("companion:fleet:setMode", &set_mode_params);
    assert_eq!(unpause_res["ok"], true);
    assert_eq!(unpause_res["globalPaused"], false);
    let resumed_report = worker.run_once();
    assert!(!resumed_report.paused);
    assert_eq!(resumed_report.scanned, 1);
    assert_eq!(resumed_report.delta_candidates, 1);
    Ok(())
}

#[test]
fn bounded_semaphore_enforces_hard_concurrency_cap() -> Result<()> {
    // Also verify clamping invariants and InflightScopes RAII guard.
    assert_eq!(BoundedSemaphore::new(0).capacity(), 1);
    assert_eq!(BoundedSemaphore::new(99).capacity(), 6);

    let scopes = InflightScopes::new();
    let g1 = scopes.try_enter("scope_a").ok_or(Error::Invalid)?;
    assert!(scopes.contains("scope_a"));
    assert!(scopes.try_enter("scope_a").is_none());
    drop(g1);
    assert!(!scopes.contains("scope_a"));
    assert!(scopes.try_enter("scope_a").is_some());

    let sem = Arc::new(BoundedSemaphore::new(4));
    let stop = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(12);
    for _ in 0..12 {
        let sem_cl = Arc::clone(&sem);
        let stop_cl = Arc::clone(&stop);
        let active_cl = Arc::clone(&active);
        let peak_cl = Arc::clone(&peak);
        let completed_cl = Arc::clone(&completed);
        handles.push(thread::spawn(move || -> bool {
            let Some(_permit) = sem_cl.acquire(&stop_cl) else {
                return false;
            };
            let current = active_cl.fetch_add(1, Ordering::AcqRel) + 1;
            peak_cl.fetch_max(current, Ordering::AcqRel);
            thread::sleep(Duration::from_millis(20));
            active_cl.fetch_sub(1, Ordering::AcqRel);
            completed_cl.fetch_add(1, Ordering::AcqRel);
            true
        }));
    }

    for h in handles {
        let ok = h.join().map_err(|_| Error::Unavailable)?;
        assert!(ok, "worker thread failed to acquire permit");
    }

    let observed_peak = peak.load(Ordering::Acquire);
    assert!(
        observed_peak <= 4,
        "peak concurrent active permits {observed_peak} exceeded cap 4"
    );
    assert!(
        observed_peak >= 2,
        "expected genuine contention across 12 threads, got peak {observed_peak}"
    );
    assert_eq!(completed.load(Ordering::Acquire), 12);
    assert_eq!(active.load(Ordering::Acquire), 0);
    assert_eq!(sem.available_permits(), 4);
    Ok(())
}

#[test]
fn needs_you_priority_sort_dedupe_and_resolve_audit() -> Result<()> {
    let f = FleetFixture::new("needs-you")?;
    let scope_a = f.local_scope_key("t_cruising")?.canonical()?;
    let scope_b = f.local_scope_key("t_quiet")?.canonical()?;

    // Configure t_cruising as watched + autopilotMode = bounded -> fleet_state = cruising.
    let mut watch_a = f.local_params("t_cruising");
    watch_a["watched"] = json!(true);
    watch_a["modelTier"] = json!("unlimited");
    let w_res = f.service.dispatch("companion:fleet:watched", &watch_a);
    assert_eq!(w_res["ok"], true, "{w_res}");
    assert_eq!(w_res["watched"], true);

    // Configure t_quiet as watched afterwards to verify atomic single-watched invariant per project,
    // then switch watched back to t_cruising.
    let mut watch_b = f.local_params("t_quiet");
    watch_b["watched"] = json!(true);
    assert_eq!(
        f.service.dispatch("companion:fleet:watched", &watch_b)["ok"],
        true
    );
    assert_eq!(
        f.service.dispatch("companion:fleet:watched", &watch_a)["ok"],
        true
    );

    let mut mode_a = f.local_params("t_cruising");
    mode_a["autopilotMode"] = json!("bounded");
    let m_res = f.service.dispatch("companion:fleet:setMode", &mode_a);
    assert_eq!(m_res["ok"], true, "{m_res}");
    assert_eq!(m_res["thread"]["fleetState"], "cruising");

    // Open project Store to insert P2, P0, P1 cards plus a duplicate dedupe_key.
    let db_path = f.companion_sqlite_path()?;
    let mut store = Store::open(&db_path, Config::default())?;

    // Verify only t_cruising has watched == true.
    assert_eq!(store.fleet_thread(&scope_a)?.map(|r| r.watched), Some(true));
    assert_eq!(
        store.fleet_thread(&scope_b)?.map(|r| r.watched),
        Some(false)
    );

    store.upsert_needs_you_card(&NeedsYouCardInput {
        card_id: "card_p2".to_owned(),
        project_id: "p_v8".to_owned(),
        scope_key: scope_a.clone(),
        thread_id: "t_cruising".to_owned(),
        priority: 2,
        card_kind: "pr_ready".to_owned(),
        dedupe_key: "dk_p2".to_owned(),
        line1_state: "All checks green".to_owned(),
        line2_blocker: "Awaiting PR sign-off".to_owned(),
        line3_options: json!([{"id": "ship", "label": "Ship PR"}]),
        evidence: json!({"commits": 3}),
    })?;

    store.upsert_needs_you_card(&NeedsYouCardInput {
        card_id: "card_p0".to_owned(),
        project_id: "p_v8".to_owned(),
        scope_key: scope_a.clone(),
        thread_id: "t_cruising".to_owned(),
        priority: 0,
        card_kind: "circuit_break".to_owned(),
        dedupe_key: "dk_p0".to_owned(),
        line1_state: "Circuit breaker tripped".to_owned(),
        line2_blocker: "Repeated test failure loop".to_owned(),
        line3_options: json!([{"id": "abort", "label": "Pause & inspect"}]),
        evidence: json!({"failCount": 3}),
    })?;

    store.upsert_needs_you_card(&NeedsYouCardInput {
        card_id: "card_p1".to_owned(),
        project_id: "p_v8".to_owned(),
        scope_key: scope_b.clone(),
        thread_id: "t_quiet".to_owned(),
        priority: 1,
        card_kind: "grill_mini".to_owned(),
        dedupe_key: "dk_p1".to_owned(),
        line1_state: "Boundary question".to_owned(),
        line2_blocker: "Confirm public API surface".to_owned(),
        line3_options: json!([{"id": "keep_private", "label": "Keep pub(crate)"}]),
        evidence: json!({"module": "fleet"}),
    })?;

    // Duplicate dedupe_key updates existing card_p0 idempotently instead of creating a 4th card.
    let deduped = store.upsert_needs_you_card(&NeedsYouCardInput {
        card_id: "card_p0_dup_ignored".to_owned(),
        project_id: "p_v8".to_owned(),
        scope_key: scope_a.clone(),
        thread_id: "t_cruising".to_owned(),
        priority: 0,
        card_kind: "circuit_break".to_owned(),
        dedupe_key: "dk_p0".to_owned(),
        line1_state: "Circuit breaker tripped (updated)".to_owned(),
        line2_blocker: "Repeated test failure loop".to_owned(),
        line3_options: json!([{"id": "abort", "label": "Pause & inspect"}]),
        evidence: json!({"failCount": 4}),
    })?;
    assert_eq!(deduped.card_id, "card_p0");

    // Cross-project or missing card_id must return Error::NotFound.
    assert!(matches!(
        store.resolve_needs_you_card("other_proj", "card_p0", "abort", "resolve"),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        store.resolve_needs_you_card("p_v8", "nonexistent_card", "abort", "resolve"),
        Err(Error::NotFound)
    ));
    drop(store);

    // Snapshot via RPC returns [P0, P1, P2] with needsYouCount == 3.
    let snap = f
        .service
        .dispatch("companion:fleet:snapshot", &f.local_params("t_cruising"));
    assert_eq!(snap["ok"], true, "{snap}");
    assert_eq!(snap["needsYouCount"], 3);
    let cards = snap["cards"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(cards.len(), 3);
    assert_eq!(cards[0]["cardId"], "card_p0");
    assert_eq!(cards[0]["priority"], 0);
    assert_eq!(cards[0]["line1State"], "Circuit breaker tripped (updated)");
    assert_eq!(cards[1]["cardId"], "card_p1");
    assert_eq!(cards[1]["priority"], 1);
    assert_eq!(cards[2]["cardId"], "card_p2");
    assert_eq!(cards[2]["priority"], 2);
    assert_eq!(snap["stats"]["needsYou"], 2);

    // Resolve P0 via RPC; t_cruising still has card_p2 open so it stays needs_you, then resolving P2 transitions it back to cruising.
    let mut resolve_p0 = f.local_params("t_cruising");
    resolve_p0["cardId"] = json!("card_p0");
    resolve_p0["optionId"] = json!("abort");
    resolve_p0["action"] = json!("resolve");
    let r0 = f
        .service
        .dispatch("companion:fleet:resolveCard", &resolve_p0);
    assert_eq!(r0["ok"], true, "{r0}");
    assert_eq!(r0["card"]["status"], "resolved");

    let mut resolve_p2 = f.local_params("t_cruising");
    resolve_p2["cardId"] = json!("card_p2");
    resolve_p2["optionId"] = json!("ship");
    resolve_p2["action"] = json!("resolve");
    let r2 = f
        .service
        .dispatch("companion:fleet:resolveCard", &resolve_p2);
    assert_eq!(r2["ok"], true, "{r2}");

    // Resolve P1 on t_quiet (autopilot_mode == "off") -> transitions back to "quiet".
    let mut resolve_p1 = f.local_params("t_quiet");
    resolve_p1["cardId"] = json!("card_p1");
    resolve_p1["optionId"] = json!("keep_private");
    resolve_p1["action"] = json!("defer_digest");
    let r1 = f
        .service
        .dispatch("companion:fleet:resolveCard", &resolve_p1);
    assert_eq!(r1["ok"], true, "{r1}");
    assert_eq!(r1["card"]["status"], "deferred_digest");

    let reopened = Store::open(&db_path, Config::default())?;
    assert_eq!(
        reopened.fleet_thread(&scope_a)?.map(|r| r.fleet_state),
        Some("cruising".to_owned()),
        "thread with autopilot_mode != 'off' must return to cruising when all cards close"
    );
    assert_eq!(
        reopened.fleet_thread(&scope_b)?.map(|r| r.fleet_state),
        Some("quiet".to_owned()),
        "thread with autopilot_mode == 'off' must return to quiet when all cards close"
    );

    let audits = reopened.recent_fleet_audit("p_v8", 20)?;
    let card_audits: Vec<_> = audits
        .iter()
        .filter(|a| a.action_kind.starts_with("resolve_card:"))
        .collect();
    assert_eq!(card_audits.len(), 3);
    for entry in card_audits {
        assert_eq!(entry.initiator_kind, "person");
        assert_eq!(entry.actor_kind, "human_card_action");
    }

    // Verify upsert_fleet_thread roundtrip as well.
    let mut store_mut = reopened;
    let mut manual_row = FleetThreadRow::new("p_v8", "manual_scope", "t_manual");
    manual_row.fleet_state = "done".to_owned();
    store_mut.upsert_fleet_thread(&manual_row)?;
    assert_eq!(
        store_mut
            .fleet_thread("manual_scope")?
            .map(|r| r.fleet_state),
        Some("done".to_owned())
    );
    Ok(())
}

#[test]
fn remote_readonly_rejects_fleet_writes_and_allows_snapshot() -> Result<()> {
    let f = FleetFixture::new("remote-readonly")?;

    let status = f.service.dispatch("companion:status", &json!({}));
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["protocolVersion"], 3);
    assert_eq!(status["schemaVersion"], 3);
    assert_eq!(status["features"]["fleet"], true);
    assert_eq!(status["features"]["privateWiki"], true);
    assert_eq!(status["features"]["promptEnrich"], true);

    let remote_env_params = json!({
        "environmentId": "remote-host",
        "projectId": "p_remote_isolated",
        "worktreeId": "w_remote",
        "threadId": "t_remote"
    });
    let snap = f
        .service
        .dispatch("companion:fleet:snapshot", &remote_env_params);
    assert_eq!(snap["ok"], true, "{snap}");
    assert_eq!(snap["needsYouCount"], 0);
    assert_eq!(snap["cards"], json!([]));
    assert_eq!(snap["threads"], json!([]));

    let mut flagged_remote = f.local_params("t_local_flagged_remote");
    flagged_remote["remote"] = json!(true);
    let flagged_snap = f
        .service
        .dispatch("companion:fleet:snapshot", &flagged_remote);
    assert_eq!(flagged_snap["ok"], true, "{flagged_snap}");
    assert_eq!(flagged_snap["needsYouCount"], 0);

    // Neither remote snapshot may materialize a local companion.sqlite shard.
    assert!(!f.companion_sqlite_path()?.exists());

    for (action, extra) in [
        ("companion:fleet:watched", json!({ "watched": true })),
        (
            "companion:fleet:resolveCard",
            json!({ "cardId": "c1", "optionId": "o1", "action": "resolve" }),
        ),
        (
            "companion:fleet:setMode",
            json!({ "autopilotMode": "bounded" }),
        ),
    ] {
        // Bare remote: true rejection
        let bare = f.service.dispatch(action, &json!({ "remote": true }));
        assert_eq!(bare["ok"], false, "{action} bare -> {bare}");
        assert_eq!(bare["code"], "REMOTE_READONLY", "{action} bare");

        // Remote environmentId rejection
        let mut env_payload = remote_env_params.clone();
        if let (Some(dst), Some(src)) = (env_payload.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let env_res = f.service.dispatch(action, &env_payload);
        assert_eq!(env_res["ok"], false, "{action} remote env -> {env_res}");
        assert_eq!(env_res["code"], "REMOTE_READONLY", "{action} remote env");
    }

    assert!(!f.companion_sqlite_path()?.exists());
    Ok(())
}

#[test]
fn global_paused_consistent_across_multiple_projects_and_restarts() -> Result<()> {
    let f = FleetFixture::new("b3-multi-proj")?;
    let (root_a, wt_a) = f.register_project("proj-a", "proj_a_dir")?;
    let (root_b, wt_b) = f.register_project("proj-b", "proj_b_dir")?;
    let params_a = f.project_params("proj-a", &wt_a, &root_a, "t_proj_a");
    let params_b = f.project_params("proj-b", &wt_b, &root_b, "t_proj_b");

    // 1. Pause globally via Project A -> both Project A and Project B snapshots report globalPaused == true.
    let mut pause_a = params_a.clone();
    pause_a["globalPaused"] = json!(true);
    let res_pause_a = f.service.dispatch("companion:fleet:setMode", &pause_a);
    assert_eq!(res_pause_a["ok"], true, "{res_pause_a}");
    assert_eq!(res_pause_a["globalPaused"], true);
    assert!(f.service.is_fleet_paused());

    let global_file = f.hub.join("companion").join(FLEET_GLOBAL_FILE);
    assert!(global_file.is_file(), "fleet-global.json must exist");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(&global_file)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "fleet-global.json must be mode 0600");
    }
    let persisted: Value = serde_json::from_slice(&fs::read(&global_file)?)?;
    assert_eq!(persisted["globalPaused"], true);
    assert!(persisted["updatedAtMs"].as_i64().is_some_and(|ts| ts > 0));

    let snap_a1 = f.service.dispatch("companion:fleet:snapshot", &params_a);
    let snap_b1 = f.service.dispatch("companion:fleet:snapshot", &params_b);
    assert_eq!(snap_a1["ok"], true, "{snap_a1}");
    assert_eq!(snap_b1["ok"], true, "{snap_b1}");
    assert_eq!(snap_a1["globalPaused"], true);
    assert_eq!(snap_b1["globalPaused"], true);

    // 2. Resume globally via Project B -> Project A snapshot IMMEDIATELY reports globalPaused == false
    //    (must NOT return Project A's stale SQLite shard value!).
    let mut resume_b = params_b.clone();
    resume_b["globalPaused"] = json!(false);
    let res_resume_b = f.service.dispatch("companion:fleet:setMode", &resume_b);
    assert_eq!(res_resume_b["ok"], true, "{res_resume_b}");
    assert_eq!(res_resume_b["globalPaused"], false);
    assert!(!f.service.is_fleet_paused());

    let snap_a2 = f.service.dispatch("companion:fleet:snapshot", &params_a);
    let snap_b2 = f.service.dispatch("companion:fleet:snapshot", &params_b);
    assert_eq!(
        snap_a2["globalPaused"], false,
        "Project A snapshot must not read stale per-project global_paused=true"
    );
    assert_eq!(snap_b2["globalPaused"], false);

    // 3. setMode { autopilotMode: "bounded" } (globalPaused omitted) on Project A returns globalPaused == false.
    let mut bounded_a = params_a.clone();
    bounded_a["autopilotMode"] = json!("bounded");
    let res_bounded_a = f.service.dispatch("companion:fleet:setMode", &bounded_a);
    assert_eq!(res_bounded_a["ok"], true, "{res_bounded_a}");
    assert_eq!(res_bounded_a["autopilotMode"], "bounded");
    assert_eq!(
        res_bounded_a["globalPaused"], false,
        "setMode with globalPaused omitted on Project A must return authoritative false"
    );

    // Re-pause on Project B, then call setMode { autopilotMode: "off" } (globalPaused omitted) on Project A -> globalPaused == true.
    let mut repause_b = params_b.clone();
    repause_b["globalPaused"] = json!(true);
    let res_repause_b = f.service.dispatch("companion:fleet:setMode", &repause_b);
    assert_eq!(res_repause_b["ok"], true, "{res_repause_b}");
    assert_eq!(res_repause_b["globalPaused"], true);

    let mut off_a = params_a.clone();
    off_a["autopilotMode"] = json!("off");
    let res_off_a = f.service.dispatch("companion:fleet:setMode", &off_a);
    assert_eq!(res_off_a["ok"], true, "{res_off_a}");
    assert_eq!(res_off_a["autopilotMode"], "off");
    assert_eq!(
        res_off_a["globalPaused"], true,
        "setMode with globalPaused omitted on Project A must return authoritative true"
    );

    // 4. Restart recovery from fleet-global.json after dropping the active Service reference.
    f.service.wait_for_connect_mirrors();
    let restarted = Service::new(&f.hub, f.runner.clone())?;
    restarted.set_userdata_dir(&f.root.join("userdata"));
    assert!(restarted.is_fleet_paused());
    let restart_snap_a = restarted.dispatch("companion:fleet:snapshot", &params_a);
    let restart_snap_b = restarted.dispatch("companion:fleet:snapshot", &params_b);
    assert_eq!(restart_snap_a["globalPaused"], true);
    assert_eq!(restart_snap_b["globalPaused"], true);
    restarted.wait_for_connect_mirrors();
    drop(restarted);

    // 5. Also verify legacy one-time fallback when fleet-global.json does not exist yet and
    //    >64 non-directory files exist in <hub_dir>/companion/ (no .take(64) truncation).
    let legacy_hub = f.root.join("legacy-hub");
    let legacy_comp = legacy_hub.join("companion");
    fs::create_dir_all(&legacy_comp)?;
    for idx in 0..80 {
        fs::write(legacy_comp.join(format!("000_junk_{idx:03}.tmp")), b"x")?;
    }
    let old_dir = legacy_comp.join("aaa_old_proj");
    let new_dir = legacy_comp.join("zzz_latest_proj");
    fs::create_dir_all(&old_dir)?;
    fs::create_dir_all(&new_dir)?;
    {
        let old_store = Store::open(&old_dir.join("companion.sqlite"), Config::default())?;
        drop(old_store);
        let raw_old = Connection::open(old_dir.join("companion.sqlite"))?;
        raw_old.execute(
            "INSERT INTO companion_fleet_meta (key, value, updated_at_ms) VALUES ('global_paused', 'false', 100)",
            [],
        )?;
    }
    {
        let new_store = Store::open(&new_dir.join("companion.sqlite"), Config::default())?;
        drop(new_store);
        let raw_new = Connection::open(new_dir.join("companion.sqlite"))?;
        raw_new.execute(
            "INSERT INTO companion_fleet_meta (key, value, updated_at_ms) VALUES ('global_paused', 'true', 200)",
            [],
        )?;
    }
    let legacy_recovered = Service::new(&legacy_hub, f.runner.clone())?;
    assert!(
        legacy_recovered.is_fleet_paused(),
        "legacy fallback must scan all subdirectories without .take(64) truncation"
    );
    Ok(())
}

#[test]
fn fleet_worker_reuses_diff_hash_per_root_within_single_tick() -> Result<()> {
    let f = FleetFixture::new("n1-diff-cache")?;
    let (root_a, wt_a) = f.register_project("proj-a", "git_proj_a")?;
    let (root_b, wt_b) = f.register_project("proj-b", "git_proj_b")?;
    init_git_repo_with_commit(&f.root, &root_a, "a.txt")?;
    init_git_repo_with_commit(&f.root, &root_b, "b.txt")?;

    let mute_res = f.service.dispatch(
        "companion:config:set",
        &json!({ "config": { "mutedThreads": ["t_muted_touch"] } }),
    );
    assert_eq!(mute_res["ok"], true, "{mute_res}");

    // Seed 4 completed threads sharing root_a and 3 completed threads sharing root_b (7 total across 2 roots).
    for tid in ["t_a1", "t_a2", "t_a3", "t_a4"] {
        f.seed_completed_thread_for_project("proj-a", tid, 1)?;
    }
    for tid in ["t_b1", "t_b2", "t_b3"] {
        f.seed_completed_thread_for_project("proj-b", tid, 1)?;
    }

    let mut worker = FleetWorker::new(Arc::clone(&f.service));
    let first = worker.run_once();
    assert!(!first.paused);
    assert_eq!(first.scanned, 7);
    assert_eq!(first.delta_candidates, 7);
    assert_eq!(first.skipped_zero_delta, 0);
    assert_eq!(
        worker.last_tick_diff_hash_computations(),
        2,
        "7 threads sharing 2 unique worktree roots must compute fleet_diff_hash at most once per root (2, not 7)"
    );

    let snap_a1 = f.service.dispatch(
        "companion:fleet:snapshot",
        &f.project_params("proj-a", &wt_a, &root_a, "t_a1"),
    );
    let snap_b1 = f.service.dispatch(
        "companion:fleet:snapshot",
        &f.project_params("proj-b", &wt_b, &root_b, "t_b1"),
    );
    let threads_a1 = snap_a1["threads"].as_array().ok_or(Error::Invalid)?;
    let threads_b1 = snap_b1["threads"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(threads_a1.len(), 4);
    assert_eq!(threads_b1.len(), 3);
    let hash_a1 = threads_a1[0]["lastDiffHash"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let hash_b1 = threads_b1[0]["lastDiffHash"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    assert!(
        !hash_a1.is_empty(),
        "git repo root_a must yield non-empty diff hash"
    );
    assert!(
        !hash_b1.is_empty(),
        "git repo root_b must yield non-empty diff hash"
    );
    assert_ne!(hash_a1, hash_b1);
    for row in threads_a1 {
        assert_eq!(row["lastDiffHash"], hash_a1);
    }

    // Dirty root_a and touch statev2.sqlite via muted thread -> Tick 2 must recompute fresh per-tick
    // diff hashes (2 computations, not cached from Tick 1), updating root_a's 4 threads while skipping root_b's 3 threads.
    fs::write(root_a.join("a.txt"), "modified in tick 2\n")?;
    f.seed_completed_thread_for_project("proj-a", "t_muted_touch", 1)?;

    let second = worker.run_once();
    assert!(!second.paused);
    assert_eq!(second.scanned, 7);
    assert_eq!(second.delta_candidates, 4);
    assert_eq!(second.skipped_zero_delta, 3);
    assert_eq!(worker.last_tick_diff_hash_computations(), 2);

    let snap_a2 = f.service.dispatch(
        "companion:fleet:snapshot",
        &f.project_params("proj-a", &wt_a, &root_a, "t_a1"),
    );
    let threads_a2 = snap_a2["threads"].as_array().ok_or(Error::Invalid)?;
    let hash_a2 = threads_a2[0]["lastDiffHash"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert_ne!(
        hash_a2, hash_a1,
        "dirty worktree must advance diff_hash on next tick"
    );
    for row in threads_a2 {
        assert_eq!(row["lastDiffHash"], hash_a2);
    }
    Ok(())
}
