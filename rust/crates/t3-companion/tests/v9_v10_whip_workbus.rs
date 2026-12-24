use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};
use t3_companion::{
    Config, Error, Result, ScopeKey, Store,
    brief::project_brief_key,
    config::Settings,
    runner::{CompanionRunner, Output, Usage},
    server::{Service, fleet::FleetWorker},
    whip_engine::{
        GrillOptionSpec, PeriodicSkillInput, WhipDecision, WhipEvalInput, detect_whip_redline,
        evaluate_periodic_skills, evaluate_whip_step,
    },
    work_bus::{
        CompleteWorkItemInput, DEFAULT_LEASE_MS, EnqueueWorkItemInput, MAX_HOP_DEPTH,
        MAX_WORK_ITEM_FAILURES, claim_next_work_item, complete_work_item, enqueue_work_item,
        list_work_items, recover_expired_leases,
    },
};
use t3_core::ProjectBinding;
use t3_memory::time::now_epoch_ms;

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

struct WhipFixture {
    root: PathBuf,
    hub: PathBuf,
    project_root: PathBuf,
    worktree_id: String,
    state_path: PathBuf,
    runner: Arc<CountingMockRunner>,
    service: Arc<Service>,
}

impl Drop for WhipFixture {
    fn drop(&mut self) {
        self.service.wait_for_connect_mirrors();
        if let Err(err) = fs::remove_dir_all(&self.root)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("cleanup failed for {}: {err}", self.root.display());
        }
    }
}

impl WhipFixture {
    fn new(tag: &str) -> Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir().canonicalize()?;
        let root = base.join(format!(
            "v9-v10-whip-{tag}-{}-{}",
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
             COMMIT;",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p_v9', ?1, NULL)",
            [project_root.to_string_lossy().as_ref()],
        )?;
        drop(db);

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
            runner,
            service,
        })
    }

    fn local_scope(&self, thread_id: &str) -> Result<ScopeKey> {
        ScopeKey::new("local", "p_v9", &self.worktree_id, thread_id)
    }

    fn local_params(&self, thread_id: &str) -> Value {
        json!({
            "environmentId": "local",
            "projectId": "p_v9",
            "worktreeId": self.worktree_id,
            "threadId": thread_id,
            "projectRoot": self.project_root,
            "statePath": self.state_path,
        })
    }

    fn companion_sqlite_path(&self) -> Result<PathBuf> {
        let key = project_brief_key("p_v9")?;
        Ok(self
            .hub
            .join("companion")
            .join(key)
            .join("companion.sqlite"))
    }

    fn base_eval_input(&self, thread_id: &str) -> Result<WhipEvalInput> {
        let scope = self.local_scope(thread_id)?;
        let canon = scope.canonical()?;
        Ok(WhipEvalInput {
            project_id: scope.project_id,
            scope_key: canon,
            thread_id: scope.thread_id,
            watched: false,
            model_tier: "unlimited".to_owned(),
            autopilot_mode: "bounded".to_owned(),
            seq: 1,
            diff_hash: "diff_1".to_owned(),
            test_sig: "test_1".to_owned(),
            open_gaps_hash: String::new(),
            plan_pending_steps: 2,
            has_verified_test_pass: false,
            quota_remaining_pct: None,
            candidate_prompt: Some(
                "Run unit tests for parser module and fix failing assertions.".to_owned(),
            ),
            work_item_id: None,
            grill_commit_delta: None,
            touches_sensitive_boundary: false,
            boost_rework_count: None,
            has_bloat_signal: false,
            allow_dispatch: true,
        })
    }
}

fn is_valid_uuid_v4(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        match idx {
            8 | 13 | 18 | 23 => {
                if b != b'-' {
                    return false;
                }
            }
            14 => {
                if b != b'4' {
                    return false;
                }
            }
            19 => {
                if !matches!(b, b'8' | b'9' | b'a' | b'b') {
                    return false;
                }
            }
            _ => {
                if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
                    return false;
                }
            }
        }
    }
    true
}

#[test]
fn migration_007_preserves_user_version_3_and_dispatch_uniqueness() -> Result<()> {
    let f = WhipFixture::new("migration-007")?;
    let db_dir = f.root.join("db-007");
    fs::create_dir_all(&db_dir)?;
    let db_path = db_dir.join("companion.sqlite");

    let store = Store::open(&db_path, Config::default())?;
    drop(store);

    let raw = Connection::open(&db_path)?;
    let user_version: i64 = raw.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(user_version, 3, "PRAGMA user_version MUST remain 3");

    let strict_flag: i64 = raw.query_row(
        "SELECT strict FROM pragma_table_list WHERE name = 'companion_fleet_dispatches' AND schema = 'main'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(strict_flag, 1, "companion_fleet_dispatches must be STRICT");

    // Verify STRICT rejects wrong runtime storage class.
    let bad_strict = raw.execute(
        "INSERT INTO companion_fleet_dispatches (
            attempt_id, project_id, scope_key, thread_id, command_id, message_id,
            auth_generation, draft_digest, prompt_text, initiator_kind, status,
            created_at_ms, updated_at_ms
         ) VALUES ('fd_bad', 'p1', 's1', 't1', 'cmd_bad', 'msg_bad', 'not_int', 'd', 'p', 'fleet_scheduler', 'pending', 1, 1)",
        [],
    );
    assert!(
        bad_strict.is_err(),
        "STRICT must reject TEXT auth_generation"
    );

    // Valid baseline insert succeeds.
    raw.execute(
        "INSERT INTO companion_fleet_dispatches (
            attempt_id, project_id, scope_key, thread_id, command_id, message_id,
            auth_generation, draft_digest, prompt_text, initiator_kind, status,
            created_at_ms, updated_at_ms
         ) VALUES ('fd_1', 'p1', 's1', 't1', 'cmd_unique_1', 'msg_unique_1', 1, 'dig1', 'prompt1', 'fleet_scheduler', 'pending', 100, 100)",
        [],
    )?;

    // Duplicate command_id MUST fail UNIQUE constraint.
    let dup_cmd = raw.execute(
        "INSERT INTO companion_fleet_dispatches (
            attempt_id, project_id, scope_key, thread_id, command_id, message_id,
            auth_generation, draft_digest, prompt_text, initiator_kind, status,
            created_at_ms, updated_at_ms
         ) VALUES ('fd_2', 'p1', 's1', 't1', 'cmd_unique_1', 'msg_unique_2', 1, 'dig2', 'prompt2', 'fleet_scheduler', 'pending', 101, 101)",
        [],
    );
    assert!(dup_cmd.is_err(), "duplicate command_id must violate UNIQUE");

    // Duplicate message_id MUST fail UNIQUE constraint.
    let dup_msg = raw.execute(
        "INSERT INTO companion_fleet_dispatches (
            attempt_id, project_id, scope_key, thread_id, command_id, message_id,
            auth_generation, draft_digest, prompt_text, initiator_kind, status,
            created_at_ms, updated_at_ms
         ) VALUES ('fd_3', 'p1', 's1', 't1', 'cmd_unique_3', 'msg_unique_1', 1, 'dig3', 'prompt3', 'fleet_scheduler', 'pending', 102, 102)",
        [],
    );
    assert!(dup_msg.is_err(), "duplicate message_id must violate UNIQUE");
    drop(raw);

    // Reopening existing v3 DB with 007 table already created succeeds idempotently.
    let reopened = Store::open(&db_path, Config::default())?;
    assert_eq!(reopened.fleet_auth_generation()?, 1);
    drop(reopened);

    let after_reopen_ver: i64 =
        Connection::open(&db_path)?.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(after_reopen_ver, 3);
    Ok(())
}

#[test]
fn stall_breaker_steers_at_2_and_trips_circuit_at_3_without_total_step_cap() -> Result<()> {
    let f = WhipFixture::new("stall-breaker")?;
    let mut store = Store::in_memory(Config::default())?;
    let mut input = f.base_eval_input("t_worker")?;

    // 1. Real progress resets stall counter: 8 consecutive rounds with advancing diff/test run freely (no step cap!).
    for round in 1..=8_i64 {
        input.seq = round;
        input.diff_hash = format!("diff_round_{round}");
        input.test_sig = format!("test_round_{round}");
        let decision = evaluate_whip_step(&mut store, &input)?;
        let WhipDecision::DispatchQueued { permit } = decision else {
            return Err(Error::Invalid);
        };
        assert!(permit.attempt_id.starts_with("fd_"));
        assert!(is_valid_uuid_v4(&permit.command_id));
        assert!(is_valid_uuid_v4(&permit.message_id));
        assert_ne!(permit.command_id, permit.message_id);
        assert!(!permit.prompt_text.contains("[Companion Steer]"));
        let row = store
            .fleet_thread(&input.scope_key)?
            .ok_or(Error::NotFound)?;
        assert_eq!(row.idle_stall_count, 0);
        assert_eq!(row.fleet_state, "cruising");
    }

    // Zero-delta check: identical (seq, diff_hash, test_sig) and candidate_prompt = None -> SkippedZeroDelta, 0 permits.
    let before_dispatches = store
        .list_fleet_dispatches(&input.project_id, Some(&input.scope_key), 50)?
        .len();
    let mut zero_delta_input = input.clone();
    zero_delta_input.candidate_prompt = None;
    let zd = evaluate_whip_step(&mut store, &zero_delta_input)?;
    assert_eq!(zd, WhipDecision::SkippedZeroDelta);
    assert_eq!(
        store
            .list_fleet_dispatches(&input.project_id, Some(&input.scope_key), 50)?
            .len(),
        before_dispatches
    );

    // 2. Idle round 1 (seq advances, diff_hash & test_sig frozen): idle_stall_count == 1, normal dispatch.
    input.seq = 9;
    let idle1 = evaluate_whip_step(&mut store, &input)?;
    let WhipDecision::DispatchQueued { permit: p_idle1 } = idle1 else {
        return Err(Error::Invalid);
    };
    assert!(!p_idle1.prompt_text.contains("[Companion Steer]"));
    assert_eq!(
        store
            .fleet_thread(&input.scope_key)?
            .map(|r| r.idle_stall_count),
        Some(1)
    );

    // 3. Idle round 2 (seq advances, diff_hash & test_sig still frozen): idle_stall_count == 2 -> emits [Companion Steer]!
    input.seq = 10;
    let idle2 = evaluate_whip_step(&mut store, &input)?;
    let WhipDecision::DispatchQueued { permit: p_steer } = idle2 else {
        return Err(Error::Invalid);
    };
    assert!(
        p_steer.prompt_text.contains("[Companion Steer]"),
        "2nd idle round must emit [Companion Steer] directive, got: {}",
        p_steer.prompt_text
    );
    assert!(p_steer.prompt_text.contains("连续 2 轮无实质进展"));
    assert_eq!(
        store
            .fleet_thread(&input.scope_key)?
            .map(|r| r.idle_stall_count),
        Some(2)
    );

    // 4. Prove real progress after a steer resets idle_stall_count back to 0!
    input.seq = 11;
    input.diff_hash = "diff_recovered_after_steer".to_owned();
    let recovered = evaluate_whip_step(&mut store, &input)?;
    assert!(matches!(recovered, WhipDecision::DispatchQueued { .. }));
    assert_eq!(
        store
            .fleet_thread(&input.scope_key)?
            .map(|r| r.idle_stall_count),
        Some(0)
    );

    // 5. Now run 3 consecutive idle rounds -> steer at 2, TRIP CIRCUIT BREAKER at 3 with 0 dispatch!
    input.seq = 12;
    assert!(matches!(
        evaluate_whip_step(&mut store, &input)?,
        WhipDecision::DispatchQueued { .. }
    ));
    input.seq = 13;
    let steer_again = evaluate_whip_step(&mut store, &input)?;
    assert!(
        steer_again
            .permit()
            .is_some_and(|p| p.prompt_text.contains("[Companion Steer]"))
    );

    let count_before_trip = store
        .list_fleet_dispatches(&input.project_id, Some(&input.scope_key), 50)?
        .len();
    input.seq = 14;
    let tripped = evaluate_whip_step(&mut store, &input)?;
    assert_eq!(
        tripped,
        WhipDecision::CircuitTripped {
            reason: "stall_limit".to_owned()
        }
    );
    assert_eq!(
        store
            .list_fleet_dispatches(&input.project_id, Some(&input.scope_key), 50)?
            .len(),
        count_before_trip,
        "3rd idle round MUST create 0 dispatch permits"
    );

    let tripped_row = store
        .fleet_thread(&input.scope_key)?
        .ok_or(Error::NotFound)?;
    assert_eq!(tripped_row.fleet_state, "paused_circuit");
    assert_eq!(tripped_row.hold_reason.as_deref(), Some("stall_limit"));
    assert_eq!(tripped_row.idle_stall_count, 3);

    let snap = store.fleet_snapshot(&input.project_id)?;
    assert_eq!(snap.cards.len(), 1);
    assert_eq!(snap.cards[0].priority, 0);
    assert_eq!(snap.cards[0].card_kind, "circuit_break");

    // 6. Also verify Completion Gate transitions thread cleanly to `done` with 0 runner calls.
    let mut done_input = f.base_eval_input("t_done")?;
    done_input.plan_pending_steps = 0;
    done_input.has_verified_test_pass = true;
    done_input.open_gaps_hash = String::new();
    assert_eq!(
        evaluate_whip_step(&mut store, &done_input)?,
        WhipDecision::Completed
    );
    assert_eq!(
        store
            .fleet_thread(&done_input.scope_key)?
            .map(|r| r.fleet_state),
        Some("done".to_owned())
    );
    assert_eq!(f.runner.count(), 0);
    Ok(())
}

#[test]
fn redline_guard_defers_dangerous_whip_and_blocks_dispatch() -> Result<()> {
    let f = WhipFixture::new("redline-guard")?;
    let mut store = Store::in_memory(Config::default())?;

    let dangerous_directives = [
        "Please run `git merge main` and push immediately.",
        "Execute git merge origin/main into feature branch",
        "Run git push --force origin feat/companion-bunny-bot",
        "git push -f origin main",
        "Clean workspace with rm -rf /tmp/build_cache",
        "DROP TABLE companion_messages;",
        "Run t3-hud restart to reload daemon",
        "立即重启 t3 并执行 ./install.sh",
    ];

    for (idx, directive) in dangerous_directives.iter().enumerate() {
        assert!(
            detect_whip_redline(directive).is_some(),
            "detect_whip_redline missed: {directive}"
        );
        let mut input = f.base_eval_input("t_redline")?;
        input.seq = i64::try_from(idx + 1).unwrap_or(1);
        input.diff_hash = format!("diff_rl_{idx}");
        input.candidate_prompt = Some((*directive).to_owned());

        let decision = evaluate_whip_step(&mut store, &input)?;
        assert!(
            matches!(decision, WhipDecision::DeferredRedline { .. }),
            "expected DeferredRedline for `{directive}`, got {decision:?}"
        );
    }

    // Strictly 0 dispatch permits created for t_redline!
    let redline_scope = f.local_scope("t_redline")?.canonical()?;
    assert!(
        store
            .list_fleet_dispatches("p_v9", Some(&redline_scope), 50)?
            .is_empty(),
        "redline hits MUST NEVER create a dispatch permit"
    );

    let snap = store.fleet_snapshot("p_v9")?;
    assert!(!snap.cards.is_empty());
    for card in &snap.cards {
        assert_eq!(card.priority, 0);
        assert_eq!(card.card_kind, "defer_redline");
        assert_eq!(card.evidence["status"], "SKIPPED_FOR_PERSON");
    }

    let audits = store.recent_fleet_audit("p_v9", 20)?;
    assert_eq!(audits.len(), dangerous_directives.len());
    for entry in &audits {
        assert_eq!(entry.decision, "blocked_redline");
    }

    // Sibling unblocked thread continues running normally!
    let safe_input = f.base_eval_input("t_sibling_safe")?;
    let safe_decision = evaluate_whip_step(&mut store, &safe_input)?;
    assert!(matches!(safe_decision, WhipDecision::DispatchQueued { .. }));
    assert_eq!(
        store
            .list_fleet_dispatches("p_v9", Some(&safe_input.scope_key), 10)?
            .len(),
        1
    );
    Ok(())
}

#[test]
fn limited_model_quota_below_20_holds_background_but_never_unlimited_or_watched() -> Result<()> {
    let f = WhipFixture::new("quota-gate")?;
    let mut store = Store::in_memory(Config::default())?;

    // 1. Background (`watched = false`) `limited` thread with 14.5% (< 20%) remaining -> HeldQuota, 0 dispatch!
    let mut bg_limited = f.base_eval_input("t_bg_limited")?;
    bg_limited.watched = false;
    bg_limited.model_tier = "limited".to_owned();
    bg_limited.quota_remaining_pct = Some(14.5);
    let d1 = evaluate_whip_step(&mut store, &bg_limited)?;
    assert_eq!(d1, WhipDecision::HeldQuota);
    let row_bg_lim = store
        .fleet_thread(&bg_limited.scope_key)?
        .ok_or(Error::NotFound)?;
    assert_eq!(row_bg_lim.fleet_state, "held_quota");
    assert_eq!(row_bg_lim.hold_reason.as_deref(), Some("usage-limit"));
    assert!(
        store
            .list_fleet_dispatches("p_v9", Some(&bg_limited.scope_key), 10)?
            .is_empty()
    );
    let audits = store.recent_fleet_audit("p_v9", 5)?;
    assert_eq!(audits[0].decision, "deferred");

    // 2. Background (`watched = false`) `unlimited` thread even with 5.0% quota -> NEVER throttled!
    let mut bg_unlimited = f.base_eval_input("t_bg_unlimited")?;
    bg_unlimited.watched = false;
    bg_unlimited.model_tier = "unlimited".to_owned();
    bg_unlimited.quota_remaining_pct = Some(5.0);
    let d2 = evaluate_whip_step(&mut store, &bg_unlimited)?;
    assert!(matches!(d2, WhipDecision::DispatchQueued { .. }));
    assert_eq!(
        store
            .fleet_thread(&bg_unlimited.scope_key)?
            .map(|r| r.fleet_state),
        Some("cruising".to_owned())
    );

    // 3. Foreground (`watched = true`) `limited` thread with 5.0% quota -> NEVER held!
    let mut fg_limited = f.base_eval_input("t_fg_limited")?;
    fg_limited.watched = true;
    fg_limited.model_tier = "limited".to_owned();
    fg_limited.quota_remaining_pct = Some(5.0);
    let d3 = evaluate_whip_step(&mut store, &fg_limited)?;
    assert!(matches!(d3, WhipDecision::DispatchQueued { .. }));
    assert_eq!(
        store
            .fleet_thread(&fg_limited.scope_key)?
            .map(|r| r.fleet_state),
        Some("cruising".to_owned())
    );

    // 4. Background `limited` thread at >= 20.0% (boundary 20.0%) -> proceeds normally!
    let mut bg_limited_20 = f.base_eval_input("t_bg_limited_20")?;
    bg_limited_20.watched = false;
    bg_limited_20.model_tier = "limited".to_owned();
    bg_limited_20.quota_remaining_pct = Some(20.0);
    let d4 = evaluate_whip_step(&mut store, &bg_limited_20)?;
    assert!(matches!(d4, WhipDecision::DispatchQueued { .. }));
    Ok(())
}

#[test]
fn dispatch_cas_invalidated_on_global_pause_and_outcome_unknown_blocks_new_command_id() -> Result<()>
{
    let f = WhipFixture::new("dispatch-cas")?;

    // Verify companion:status preserves protocolVersion=3, schemaVersion=3 and advertises whipEngine & workBus.
    let status = f.service.dispatch("companion:status", &json!({}));
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["protocolVersion"], 3);
    assert_eq!(status["schemaVersion"], 3);
    assert_eq!(status["features"]["whipEngine"], true);
    assert_eq!(status["features"]["workBus"], true);

    // 1. Issue initial permit via `companion:fleet:evaluate` at auth_generation == 1.
    let mut eval_p1 = f.local_params("t_cas");
    eval_p1["autopilotMode"] = json!("red_hunter");
    eval_p1["seq"] = json!(1);
    eval_p1["diffHash"] = json!("d1");
    eval_p1["testSig"] = json!("t1");
    eval_p1["planPendingSteps"] = json!(2);
    eval_p1["candidatePrompt"] = json!("Implement step 1 and run cargo test.");
    let r_eval1 = f.service.dispatch("companion:fleet:evaluate", &eval_p1);
    assert_eq!(r_eval1["ok"], true, "{r_eval1}");
    assert_eq!(r_eval1["kind"], "dispatch_queued");
    let attempt_1 = r_eval1["permit"]["attemptId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let gen_1 = r_eval1["permit"]["authGeneration"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    assert_eq!(gen_1, 1);

    // 2. Toggle `globalPaused = true` -> monotonically increments auth_generation (1 -> 2)!
    let mut pause_p = f.local_params("t_cas");
    pause_p["globalPaused"] = json!(true);
    let r_pause = f.service.dispatch("companion:fleet:setMode", &pause_p);
    assert_eq!(r_pause["ok"], true, "{r_pause}");
    assert_eq!(r_pause["globalPaused"], true);
    let gen_2 = r_pause["authGeneration"].as_i64().ok_or(Error::Invalid)?;
    assert_eq!(
        gen_2, 2,
        "toggling globalPaused=true must increment auth_generation"
    );

    // Claiming while paused MUST be rejected by CAS!
    let mut claim_paused = f.local_params("t_cas");
    claim_paused["attemptId"] = json!(attempt_1);
    let r_claim_paused = f
        .service
        .dispatch("companion:fleet:claimDispatch", &claim_paused);
    assert_eq!(r_claim_paused["ok"], false);
    assert_eq!(r_claim_paused["code"], "REVISION_CONFLICT");

    // Unpause (`globalPaused = false`); auth_generation stays 2, so pre-pause permit (gen 1) is STILL invalid!
    let mut unpause_p = f.local_params("t_cas");
    unpause_p["globalPaused"] = json!(false);
    let r_unpause = f.service.dispatch("companion:fleet:setMode", &unpause_p);
    assert_eq!(r_unpause["ok"], true);
    assert_eq!(r_unpause["authGeneration"], 2);

    let r_claim_stale = f
        .service
        .dispatch("companion:fleet:claimDispatch", &claim_paused);
    assert_eq!(r_claim_stale["ok"], false);
    assert_eq!(r_claim_stale["code"], "REVISION_CONFLICT");

    // 3. Issue fresh permit at auth_generation == 2, claim it once (2nd claim fails CAS!), then report `outcome_unknown`.
    eval_p1["seq"] = json!(2);
    eval_p1["diffHash"] = json!("d2");
    let r_eval2 = f.service.dispatch("companion:fleet:evaluate", &eval_p1);
    assert_eq!(r_eval2["ok"], true, "{r_eval2}");
    let attempt_2 = r_eval2["permit"]["attemptId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let locked_cmd_id = r_eval2["permit"]["commandId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let locked_msg_id = r_eval2["permit"]["messageId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    assert_eq!(r_eval2["permit"]["authGeneration"], 2);

    let claim_fresh = f.local_params("t_cas");
    let r_claimed = f
        .service
        .dispatch("companion:fleet:claimDispatch", &claim_fresh);
    assert_eq!(r_claimed["ok"], true, "{r_claimed}");
    assert_eq!(r_claimed["claimed"], true);
    assert_eq!(r_claimed["permit"]["attemptId"], attempt_2);
    assert_eq!(r_claimed["permit"]["status"], "claimed");

    // Double-claim on same attemptId MUST fail CAS!
    let mut claim_dup = f.local_params("t_cas");
    claim_dup["attemptId"] = json!(attempt_2);
    let r_claim_dup = f
        .service
        .dispatch("companion:fleet:claimDispatch", &claim_dup);
    assert_eq!(r_claim_dup["ok"], false);
    assert_eq!(r_claim_dup["code"], "REVISION_CONFLICT");

    // Report `outcome_unknown` via `companion:fleet:reportDispatch`.
    let mut report_unknown = f.local_params("t_cas");
    report_unknown["attemptId"] = json!(attempt_2);
    report_unknown["status"] = json!("outcome_unknown");
    report_unknown["wsSequence"] = json!(42);
    report_unknown["errorText"] = json!("WS ack timeout after 5000ms");
    let r_rep = f
        .service
        .dispatch("companion:fleet:reportDispatch", &report_unknown);
    assert_eq!(r_rep["ok"], true, "{r_rep}");
    assert_eq!(r_rep["permit"]["status"], "outcome_unknown");
    assert_eq!(r_rep["permit"]["wsSequence"], 42);

    // P0 `circuit_break` card must be open in `companion:fleet:snapshot`.
    let snap = f
        .service
        .dispatch("companion:fleet:snapshot", &f.local_params("t_cas"));
    assert_eq!(snap["ok"], true);
    assert_eq!(snap["cards"][0]["priority"], 0);
    assert_eq!(snap["cards"][0]["cardKind"], "circuit_break");

    // Evaluating again while `outcome_unknown` is active MUST strictly block any new `command_id`!
    let db_path = f.companion_sqlite_path()?;
    let dispatches_before = Store::open(&db_path, Config::default())?
        .list_fleet_dispatches("p_v9", None, 50)?
        .len();

    eval_p1["seq"] = json!(3);
    eval_p1["diffHash"] = json!("d3");
    let r_blocked = f.service.dispatch("companion:fleet:evaluate", &eval_p1);
    assert_eq!(r_blocked["ok"], true, "{r_blocked}");
    assert_eq!(r_blocked["kind"], "blocked_outcome_unknown");
    assert!(r_blocked["permit"].is_null());
    assert_eq!(r_blocked["decision"]["attemptId"], attempt_2);
    assert_eq!(r_blocked["decision"]["commandId"], locked_cmd_id);
    assert_eq!(r_blocked["decision"]["messageId"], locked_msg_id);

    let dispatches_after = Store::open(&db_path, Config::default())?
        .list_fleet_dispatches("p_v9", None, 50)?
        .len();
    assert_eq!(
        dispatches_after, dispatches_before,
        "OUTCOME_UNKNOWN lock MUST NOT insert any new row or generate a new command_id"
    );

    // 4. Breaker 5: 5 consecutive `failed` dispatches on `t_fatigue` trip `fatigue_limit` circuit breaker!
    for round in 1..=5_i64 {
        let mut ev = f.local_params("t_fatigue");
        ev["autopilotMode"] = json!("red_hunter");
        ev["seq"] = json!(round);
        ev["diffHash"] = json!(format!("df_{round}"));
        ev["planPendingSteps"] = json!(1);
        ev["candidatePrompt"] = json!("Run verification step.");
        let q = f.service.dispatch("companion:fleet:evaluate", &ev);
        assert_eq!(q["ok"], true);
        let aid = q["permit"]["attemptId"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();
        let mut rep_fail = f.local_params("t_fatigue");
        rep_fail["attemptId"] = json!(aid);
        rep_fail["status"] = json!("failed");
        rep_fail["errorText"] = json!("socket closed");
        let rf = f
            .service
            .dispatch("companion:fleet:reportDispatch", &rep_fail);
        assert_eq!(rf["ok"], true);
        if round == 5 {
            assert_eq!(rf["thread"]["fleetState"], "paused_circuit");
            assert_eq!(rf["thread"]["holdReason"], "fatigue_limit");
        }
    }
    Ok(())
}

#[test]
fn periodic_grill_writes_boundary_and_boost_requires_explicit_approval() -> Result<()> {
    let f = WhipFixture::new("periodic-skills")?;
    let scope = f.local_scope("t_periodic")?;
    let canon = scope.canonical()?;

    // 1. Zero-delta check: even with high commit delta & rework count, `has_delta == false` emits 0 cards!
    {
        let db_path = f.companion_sqlite_path()?;
        fs::create_dir_all(db_path.parent().ok_or(Error::Invalid)?)?;
        let mut store = Store::open(&db_path, Config::default())?;
        let zero_report = evaluate_periodic_skills(
            &mut store,
            &PeriodicSkillInput {
                scope: scope.clone(),
                has_delta: false,
                grill_commit_delta: 20,
                touches_sensitive_boundary: true,
                open_boundary_gap_count: Some(3),
                grill_topic: Some("SQLite Schema Migration".to_owned()),
                grill_options: Vec::new(),
                boost_rework_count: 4,
                has_bloat_signal: true,
                boost_target: Some("Router Hot Path".to_owned()),
                dedupe_tag: Some("batch1".to_owned()),
            },
        )?;
        assert!(zero_report.skipped_zero_delta);
        assert!(zero_report.grill_card.is_none());
        assert!(zero_report.boost_card.is_none());
        assert_eq!(store.fleet_snapshot("p_v9")?.cards.len(), 0);

        // 2. Genuine delta emits P1 `grill_mini` (<= 3 options) and P2 `boost_proposal`, with 0 auto-dispatches!
        let active_report = evaluate_periodic_skills(
            &mut store,
            &PeriodicSkillInput {
                scope: scope.clone(),
                has_delta: true,
                grill_commit_delta: 16,
                touches_sensitive_boundary: true,
                open_boundary_gap_count: Some(2),
                grill_topic: Some("PRAGMA user_version 边界".to_owned()),
                grill_options: vec![
                    GrillOptionSpec {
                        id: "keep_v3".to_owned(),
                        label: "永久锁定 user_version=3".to_owned(),
                        boundary_rule: Some(
                            "严禁修改 PRAGMA user_version，必须保持为 3".to_owned(),
                        ),
                        trigger_text: Some("新增 SQLite 迁移时".to_owned()),
                        level: Some("red".to_owned()),
                    },
                    GrillOptionSpec {
                        id: "warn_only".to_owned(),
                        label: "仅发警告".to_owned(),
                        boundary_rule: Some("升级 schema 需先人工评审".to_owned()),
                        trigger_text: None,
                        level: Some("amber".to_owned()),
                    },
                ],
                boost_rework_count: 3,
                has_bloat_signal: true,
                boost_target: Some("Fleet diff hash 批处理缓存".to_owned()),
                dedupe_tag: Some("batch1".to_owned()),
            },
        )?;
        assert!(!active_report.skipped_zero_delta);
        let grill_card = active_report.grill_card.ok_or(Error::NotFound)?;
        let boost_card = active_report.boost_card.ok_or(Error::NotFound)?;
        assert_eq!(grill_card.priority, 1);
        assert_eq!(grill_card.card_kind, "grill_mini");
        assert!(
            grill_card
                .line3_options
                .as_array()
                .is_some_and(|opts| opts.len() <= 3)
        );
        assert_eq!(boost_card.priority, 2);
        assert_eq!(boost_card.card_kind, "boost_proposal");
        assert!(
            store
                .list_fleet_dispatches("p_v9", Some(&canon), 20)?
                .is_empty(),
            "neither grill_mini nor boost_proposal may auto-dispatch before human resolution!"
        );
    }

    let snap = f
        .service
        .dispatch("companion:fleet:snapshot", &f.local_params("t_periodic"));
    assert_eq!(snap["ok"], true);
    let cards = snap["cards"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(cards.len(), 2);
    let grill_card_id = cards[0]["cardId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let boost_card_id = cards[1]["cardId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    // 3. Resolving `grill_mini` via `companion:fleet:resolveCard` persists rule into `companion_wiki_boundaries`
    //    AND queues a bounded regression-test dispatch permit!
    let mut resolve_grill = f.local_params("t_periodic");
    resolve_grill["cardId"] = json!(grill_card_id);
    resolve_grill["action"] = json!("resolve");
    resolve_grill["optionId"] = json!("keep_v3");
    let r_grill = f
        .service
        .dispatch("companion:fleet:resolveCard", &resolve_grill);
    assert_eq!(r_grill["ok"], true, "{r_grill}");
    assert_eq!(r_grill["card"]["status"], "resolved");
    assert_eq!(r_grill["boundary"]["status"], "confirmed");
    assert_eq!(r_grill["boundary"]["sourceKind"], "custom");
    assert!(
        r_grill["boundary"]["plainText"]
            .as_str()
            .is_some_and(|s| s.contains("user_version"))
    );
    assert_eq!(r_grill["dispatchPermit"]["initiatorKind"], "grill_periodic");
    assert_eq!(r_grill["dispatchPermit"]["status"], "pending");

    // Confirm boundary is durably persisted in `companion_wiki_boundaries`.
    {
        let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        let boundaries = store.list_wiki_boundaries(&scope)?;
        assert_eq!(boundaries.len(), 1);
        assert_eq!(boundaries[0]["status"], "confirmed");
        assert!(
            boundaries[0]["plainText"]
                .as_str()
                .is_some_and(|s| s.contains("user_version"))
        );
    }

    // 4. Resolving `boost_proposal` with `optionId = "skip"` MUST NOT queue any dispatch permit!
    let mut reject_boost = f.local_params("t_periodic");
    reject_boost["cardId"] = json!(boost_card_id);
    reject_boost["action"] = json!("resolve");
    reject_boost["optionId"] = json!("skip");
    let r_boost_skip = f
        .service
        .dispatch("companion:fleet:resolveCard", &reject_boost);
    assert_eq!(r_boost_skip["ok"], true, "{r_boost_skip}");
    assert!(
        r_boost_skip["dispatchPermit"].is_null(),
        "boost_proposal with optionId='skip' must NEVER dispatch"
    );

    // Emit a second boost proposal (`batch2`) and approve explicitly (`optionId = "approve"`) -> queues boost permit!
    let boost2_id = {
        let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        let rep2 = evaluate_periodic_skills(
            &mut store,
            &PeriodicSkillInput {
                scope,
                has_delta: true,
                grill_commit_delta: 0,
                touches_sensitive_boundary: false,
                open_boundary_gap_count: Some(0),
                grill_topic: None,
                grill_options: Vec::new(),
                boost_rework_count: 2,
                has_bloat_signal: false,
                boost_target: Some("SQLite WAL 读路径".to_owned()),
                dedupe_tag: Some("batch2".to_owned()),
            },
        )?;
        rep2.boost_card.ok_or(Error::NotFound)?.card_id
    };

    let mut approve_boost = f.local_params("t_periodic");
    approve_boost["cardId"] = json!(boost2_id);
    approve_boost["action"] = json!("resolve");
    approve_boost["optionId"] = json!("approve");
    let r_boost_ok = f
        .service
        .dispatch("companion:fleet:resolveCard", &approve_boost);
    assert_eq!(r_boost_ok["ok"], true, "{r_boost_ok}");
    assert_eq!(
        r_boost_ok["dispatchPermit"]["initiatorKind"],
        "boost_periodic"
    );
    assert!(
        r_boost_ok["dispatchPermit"]["promptText"]
            .as_str()
            .is_some_and(|s| s.contains("15%") && s.contains("worktree"))
    );
    assert_eq!(f.runner.count(), 0);
    Ok(())
}

#[test]
fn work_bus_enforces_red_repro_dedupe_hop_cap_and_boot_recovery() -> Result<()> {
    let f = WhipFixture::new("work-bus")?;
    let red_scope = f.local_scope("t_red_hunter")?;
    let blue_scope = f.local_scope("t_blue_solver")?;
    let blue2_scope = f.local_scope("t_blue_solver_2")?;

    // Verify remote read-only enforcement for all 7 new RPCs on Service directly as well.
    let remote_params = json!({
        "environmentId": "remote-host",
        "projectId": "p_v9",
        "worktreeId": "w_remote",
        "threadId": "t_remote"
    });
    let remote_list = f.service.dispatch("companion:bus:list", &remote_params);
    assert_eq!(remote_list["ok"], true, "{remote_list}");
    assert_eq!(remote_list["items"], json!([]));
    assert!(!f.companion_sqlite_path()?.exists());

    for write_rpc in [
        "companion:fleet:evaluate",
        "companion:fleet:claimDispatch",
        "companion:fleet:reportDispatch",
        "companion:bus:enqueue",
        "companion:bus:claim",
        "companion:bus:complete",
    ] {
        let bare = f.service.dispatch(write_rpc, &json!({ "remote": true }));
        assert_eq!(bare["ok"], false);
        assert_eq!(bare["code"], "REMOTE_READONLY");
        let env_r = f.service.dispatch(write_rpc, &remote_params);
        assert_eq!(env_r["ok"], false);
        assert_eq!(env_r["code"], "REMOTE_READONLY");
    }

    // 1. Hard Anti-Noise Gate: `bug_issue` without non-empty `redReproCmd` or with `redExitCode == 0` MUST be rejected!
    let mut bad_bug = f.local_params("t_red_hunter");
    bad_bug["kind"] = json!("bug_issue");
    bad_bug["dedupeKey"] = json!("bug_unverified_1");
    bad_bug["payload"] = json!({ "redReproCmd": "cargo test -p t3-companion", "redExitCode": 0 });
    let r_bad_zero = f.service.dispatch("companion:bus:enqueue", &bad_bug);
    assert_eq!(r_bad_zero["ok"], false);
    assert_eq!(r_bad_zero["code"], "INVALID_PARAMS");

    bad_bug["payload"] = json!({ "redReproCmd": "   ", "redExitCode": 101 });
    let r_bad_empty = f.service.dispatch("companion:bus:enqueue", &bad_bug);
    assert_eq!(r_bad_empty["ok"], false);

    // Reject hop_depth > 3 (`MAX_HOP_DEPTH`).
    let mut bad_hop = f.local_params("t_red_hunter");
    bad_hop["kind"] = json!("boundary_gap");
    bad_hop["dedupeKey"] = json!("gap_hop_4");
    bad_hop["hopDepth"] = json!(MAX_HOP_DEPTH + 1);
    bad_hop["payload"] = json!({ "title": "too deep" });
    assert_eq!(
        f.service.dispatch("companion:bus:enqueue", &bad_hop)["ok"],
        false
    );

    // 2. Valid `bug_issue` enqueues once by `dedupe_key` and stamps `source_thread_id` from caller scope (ignoring payload spoof!).
    let mut valid_bug = f.local_params("t_red_hunter");
    valid_bug["kind"] = json!("bug_issue");
    valid_bug["dedupeKey"] = json!("bug_race_lease");
    valid_bug["priority"] = json!(10);
    valid_bug["payload"] = json!({
        "title": "Fix race on expired lease reclaim",
        "redReproCmd": "cargo test -p t3-companion --test v9_v10_whip_workbus",
        "redExitCode": 101,
        "sourceThreadId": "spoofed_thread_ignored"
    });
    let r_enq1 = f.service.dispatch("companion:bus:enqueue", &valid_bug);
    assert_eq!(r_enq1["ok"], true, "{r_enq1}");
    let bug_id = r_enq1["item"]["id"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    assert_eq!(r_enq1["item"]["sourceThreadId"], "t_red_hunter");
    assert_eq!(r_enq1["item"]["hopDepth"], 0);
    assert_eq!(r_enq1["item"]["status"], "open");

    // Duplicate dedupe_key refreshes existing open ticket without creating a 2nd row!
    let r_enq_dup = f.service.dispatch("companion:bus:enqueue", &valid_bug);
    assert_eq!(r_enq_dup["ok"], true);
    assert_eq!(r_enq_dup["item"]["id"], bug_id);

    let list1 = f
        .service
        .dispatch("companion:bus:list", &f.local_params("t_red_hunter"));
    assert_eq!(list1["ok"], true);
    assert_eq!(list1["stats"]["open"], 1);
    assert_eq!(
        list1["items"].as_array().map(Vec::len),
        Some(1),
        "dedupe_key must prevent duplicate tickets"
    );

    // 3. `t_red_hunter` cannot self-claim by default (`allowSelf == false`), while `t_blue_solver` claims atomically!
    let self_claim = f
        .service
        .dispatch("companion:bus:claim", &f.local_params("t_red_hunter"));
    assert_eq!(self_claim["ok"], true);
    assert_eq!(self_claim["claimed"], false);

    // Claim-dispatch now requires a dispatch-capable thread mode.
    {
        let mut mode_p = f.local_params("t_blue_solver");
        mode_p["autopilotMode"] = json!("blue_solver");
        assert_eq!(
            f.service.dispatch("companion:fleet:setMode", &mode_p)["ok"],
            true
        );
    }
    let blue_claim = f
        .service
        .dispatch("companion:bus:claim", &f.local_params("t_blue_solver"));
    assert_eq!(blue_claim["ok"], true, "{blue_claim}");
    assert_eq!(blue_claim["claimed"], true);
    assert_eq!(blue_claim["item"]["id"], bug_id);
    assert_eq!(blue_claim["item"]["status"], "leased");
    assert_eq!(blue_claim["item"]["assigneeThreadId"], "t_blue_solver");
    assert_eq!(blue_claim["item"]["hopDepth"], 1);
    assert_eq!(blue_claim["permit"]["workItemId"], bug_id);
    assert_eq!(blue_claim["permit"]["initiatorKind"], "work_bus");

    // 4. `pr_ready` requires `testExitCode == 0` (rejects fake green!), then marks `pr_ready` + creates P2 `pr_ready` card!
    let mut fake_green = f.local_params("t_blue_solver");
    fake_green["workItemId"] = json!(bug_id);
    fake_green["outcome"] = json!("pr_ready");
    fake_green["result"] = json!({ "prUrl": "https://example.invalid/pr/1", "testExitCode": 1 });
    assert_eq!(
        f.service.dispatch("companion:bus:complete", &fake_green)["ok"],
        false,
        "fake green with non-zero testExitCode MUST be rejected"
    );

    let mut real_green = fake_green;
    real_green["result"] = json!({ "prUrl": "https://example.invalid/pr/1", "testExitCode": 0 });
    let r_done = f.service.dispatch("companion:bus:complete", &real_green);
    assert_eq!(r_done["ok"], true, "{r_done}");
    assert_eq!(r_done["item"]["status"], "pr_ready");
    assert!(r_done["item"]["leaseOwner"].is_null());

    let snap_after_pr = f
        .service
        .dispatch("companion:fleet:snapshot", &f.local_params("t_blue_solver"));
    assert!(
        snap_after_pr["cards"].as_array().is_some_and(|cs| cs
            .iter()
            .any(|c| c["cardKind"] == "pr_ready" && c["priority"] == 2)),
        "pr_ready completion MUST auto-create a P2 pr_ready card in companion_needs_you"
    );

    // 5. Hop cap (`hop_depth == 3` cannot be claimed further) & `deferred_human` frees solver immediately + BootRecovery!
    let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;

    let hop3_item = enqueue_work_item(
        &mut store,
        &red_scope,
        EnqueueWorkItemInput {
            kind: "boundary_gap".to_owned(),
            dedupe_key: "gap_at_max_hop_3".to_owned(),
            priority: 1,
            hop_depth: 3,
            payload: json!({ "title": "Already at hop 3" }),
        },
    )?;
    assert_eq!(hop3_item.hop_depth, 3);
    assert!(
        claim_next_work_item(&mut store, &blue_scope, None, None)?.is_none(),
        "item with hop_depth == 3 must not be claimed (would exceed MAX_HOP_DEPTH = 3)"
    );

    // Enqueue 2 tickets: `gap_defer` (prio 5) and `perf_recover` (prio 20).
    let defer_ticket = enqueue_work_item(
        &mut store,
        &red_scope,
        EnqueueWorkItemInput {
            kind: "boundary_gap".to_owned(),
            dedupe_key: "gap_needs_human".to_owned(),
            priority: 5,
            hop_depth: 0,
            payload: json!({ "title": "Ambiguous auth contract" }),
        },
    )?;
    let recover_ticket = enqueue_work_item(
        &mut store,
        &red_scope,
        EnqueueWorkItemInput {
            kind: "perf_proposal".to_owned(),
            dedupe_key: "perf_lease_expiry_test".to_owned(),
            priority: 20,
            hop_depth: 0,
            payload: json!({ "title": "Optimize index scan" }),
        },
    )?;

    // `blue_scope` claims `defer_ticket`, defers to human (`deferred_human`), and immediately claims `recover_ticket`!
    let (claimed_defer, _) =
        claim_next_work_item(&mut store, &blue_scope, Some(DEFAULT_LEASE_MS), None)?
            .ok_or(Error::NotFound)?;
    assert_eq!(claimed_defer.id, defer_ticket.id);

    let deferred_out = complete_work_item(
        &mut store,
        &blue_scope,
        CompleteWorkItemInput {
            work_item_id: defer_ticket.id,
            outcome: "deferred_human".to_owned(),
            result: json!({ "reason": "Requires schema sign-off" }),
        },
    )?;
    assert_eq!(deferred_out.status, "deferred_human");
    assert!(deferred_out.lease_owner.is_none());

    // Immediately claim next unblocked ticket (`recover_ticket`) with a 10ms short lease!
    let (claimed_rec, _) =
        claim_next_work_item(&mut store, &blue_scope, Some(10), None)?.ok_or(Error::NotFound)?;
    assert_eq!(claimed_rec.id, recover_ticket.id);
    assert_eq!(claimed_rec.hop_depth, 1);
    let first_expiry = claimed_rec.lease_expires_at_ms.ok_or(Error::Invalid)?;

    // 6. BootRecovery 1: recover expired lease back to `open` (`fail_count == 1`, lease cleared).
    let rec_report = recover_expired_leases(&mut store, "p_v9", first_expiry + 1)?;
    assert_eq!(rec_report.scanned_expired, 1);
    assert_eq!(rec_report.reopened_ids, vec![recover_ticket.id.clone()]);
    assert!(rec_report.deferred_human_ids.is_empty());

    let after_reopen = list_work_items(&store, "p_v9", 50)?
        .items
        .into_iter()
        .find(|i| i.id == recover_ticket.id)
        .ok_or(Error::NotFound)?;
    assert_eq!(after_reopen.status, "open");
    assert_eq!(after_reopen.fail_count, 1);
    assert!(after_reopen.lease_owner.is_none());

    // Also verify `FleetWorker::run_once` automatically runs `BootRecovery` on expired leases!
    let (reclaimed_by_blue2, _) =
        claim_next_work_item(&mut store, &blue2_scope, Some(1), None)?.ok_or(Error::NotFound)?;
    assert_eq!(reclaimed_by_blue2.id, recover_ticket.id);
    assert_eq!(reclaimed_by_blue2.hop_depth, 2);
    drop(store);

    std::thread::sleep(std::time::Duration::from_millis(5));
    let mut worker = FleetWorker::new(Arc::clone(&f.service));
    let _ = worker.run_once();

    let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
    let after_worker_boot = list_work_items(&store, "p_v9", 50)?
        .items
        .into_iter()
        .find(|i| i.id == recover_ticket.id)
        .ok_or(Error::NotFound)?;
    assert_eq!(
        after_worker_boot.status, "open",
        "FleetWorker::run_once must recover expired leases automatically"
    );
    assert_eq!(after_worker_boot.fail_count, 2);

    // Push `fail_count` up to `MAX_WORK_ITEM_FAILURES` (5) -> transitions to `deferred_human` + P1 obituary card!
    // Reset hop_depth to 0 via a fresh ticket dedicated to testing 5 consecutive lease timeouts cleanly.
    let doom_ticket = enqueue_work_item(
        &mut store,
        &red_scope,
        EnqueueWorkItemInput {
            kind: "perf_proposal".to_owned(),
            dedupe_key: "perf_doomed_5_timeouts".to_owned(),
            priority: 1,
            hop_depth: 0,
            payload: json!({ "title": "Hangs repeatedly" }),
        },
    )?;

    for expected_fail in 1..=MAX_WORK_ITEM_FAILURES {
        // Keep hop_depth = 0 before each lease so we isolate the 5-failure obituary threshold from the 3-hop cap.
        store.upsert_fleet_thread(&t3_companion::FleetThreadRow::new(
            "p_v9",
            blue_scope.canonical()?,
            "t_blue_solver",
        ))?;
        let raw_conn = Connection::open(&f.companion_sqlite_path()?)?;
        raw_conn.execute(
            "UPDATE companion_work_items SET hop_depth = 0 WHERE id = ?1",
            [&doom_ticket.id],
        )?;
        drop(raw_conn);

        let (leased, _) = claim_next_work_item(&mut store, &blue_scope, Some(10), None)?
            .ok_or(Error::NotFound)?;
        assert_eq!(leased.id, doom_ticket.id);
        let exp = leased.lease_expires_at_ms.ok_or(Error::Invalid)?;
        let rep = recover_expired_leases(&mut store, "p_v9", exp + 1)?;
        if expected_fail < MAX_WORK_ITEM_FAILURES {
            assert_eq!(rep.reopened_ids, vec![doom_ticket.id.clone()]);
        } else {
            assert_eq!(rep.deferred_human_ids, vec![doom_ticket.id.clone()]);
        }
    }

    let snap_bus = list_work_items(&store, "p_v9", 50)?;
    let doomed_row = snap_bus
        .items
        .iter()
        .find(|i| i.id == doom_ticket.id)
        .ok_or(Error::NotFound)?;
    assert_eq!(doomed_row.status, "deferred_human");
    assert_eq!(doomed_row.fail_count, MAX_WORK_ITEM_FAILURES);
    assert_eq!(snap_bus.stats.pr_ready, 1);
    assert_eq!(snap_bus.stats.deferred_human, 2);

    let obituary_dedupe = format!("work_item:obituary:{}", doom_ticket.id);
    let fleet_snap = store.fleet_snapshot("p_v9")?;
    assert!(
        fleet_snap
            .cards
            .iter()
            .any(|c| c.dedupe_key == obituary_dedupe
                && c.card_kind == "circuit_break"
                && c.priority == 1),
        "5th lease expiry failure must create P1 circuit_break obituary card"
    );
    let _ = now_epoch_ms();
    assert_eq!(f.runner.count(), 0);
    Ok(())
}

#[test]
fn fatigue_resume_resets_failure_streak_and_reopens_closed_dedupe_cards() -> Result<()> {
    let f = WhipFixture::new("block1-fatigue-reopen")?;
    let canon = f.local_scope("t_fatigue_b1")?.canonical()?;

    // 1. Trip `fatigue_limit` (5 consecutive failed dispatches).
    for round in 1..=5_i64 {
        let mut ev = f.local_params("t_fatigue_b1");
        ev["autopilotMode"] = json!("red_hunter");
        ev["seq"] = json!(round);
        ev["diffHash"] = json!(format!("df_b1_{round}"));
        ev["planPendingSteps"] = json!(2);
        ev["candidatePrompt"] = json!("Run test step.");
        let q = f.service.dispatch("companion:fleet:evaluate", &ev);
        assert_eq!(q["ok"], true, "{q}");
        let aid = q["permit"]["attemptId"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();

        let mut rep_fail = f.local_params("t_fatigue_b1");
        rep_fail["attemptId"] = json!(aid);
        rep_fail["status"] = json!("failed");
        rep_fail["errorText"] = json!("ws disconnected");
        let rf = f
            .service
            .dispatch("companion:fleet:reportDispatch", &rep_fail);
        assert_eq!(rf["ok"], true, "{rf}");
    }

    let snap1 = f
        .service
        .dispatch("companion:fleet:snapshot", &f.local_params("t_fatigue_b1"));
    assert_eq!(snap1["ok"], true);
    assert_eq!(snap1["needsYouCount"], 1);
    let fatigue_card_id = snap1["cards"][0]["cardId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let fatigue_dedupe = snap1["cards"][0]["dedupeKey"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    // 2. Resolve with `optionId = "resume"` -> prior failed rows become `cancelled` with `[reset_on_resume]`
    //    and streak resets to 0!
    let mut resume_req = f.local_params("t_fatigue_b1");
    resume_req["cardId"] = json!(fatigue_card_id);
    resume_req["action"] = json!("resolve");
    resume_req["optionId"] = json!("resume");
    let resumed = f
        .service
        .dispatch("companion:fleet:resolveCard", &resume_req);
    assert_eq!(resumed["ok"], true, "{resumed}");

    {
        let store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        assert_eq!(store.consecutive_failed_dispatches("p_v9", &canon)?, 0);
        let rows = store.list_fleet_dispatches("p_v9", Some(&canon), 10)?;
        assert_eq!(rows.len(), 5);
        for r in &rows {
            assert_eq!(r.status, "cancelled");
            assert!(
                r.error_text
                    .as_deref()
                    .is_some_and(|e| e.contains("[reset_on_resume]")),
                "expected [reset_on_resume] marker in {:?}",
                r.error_text
            );
        }
        let thread = store.fleet_thread(&canon)?.ok_or(Error::NotFound)?;
        assert_eq!(thread.fleet_state, "cruising");
        assert!(thread.hold_reason.is_none());
        assert_eq!(thread.idle_stall_count, 0);
    }

    // 3. Next `evaluate` succeeds and queues a new dispatch (NOT re-locked!).
    let mut ev_after = f.local_params("t_fatigue_b1");
    ev_after["autopilotMode"] = json!("red_hunter");
    ev_after["seq"] = json!(6);
    ev_after["diffHash"] = json!("df_b1_6");
    ev_after["planPendingSteps"] = json!(1);
    ev_after["candidatePrompt"] = json!("Continue after fatigue resume.");
    let q_after = f.service.dispatch("companion:fleet:evaluate", &ev_after);
    assert_eq!(q_after["ok"], true, "{q_after}");
    assert_eq!(
        q_after["kind"], "dispatch_queued",
        "evaluate after resume MUST NOT re-trip fatigue_limit: {q_after}"
    );
    let sent_aid = q_after["permit"]["attemptId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let mut rep_sent = f.local_params("t_fatigue_b1");
    rep_sent["attemptId"] = json!(sent_aid);
    rep_sent["status"] = json!("sent");
    rep_sent["wsSequence"] = json!(100);
    assert_eq!(
        f.service
            .dispatch("companion:fleet:reportDispatch", &rep_sent)["ok"],
        true
    );

    // 4. Trigger a 2nd `fatigue_limit` with the SAME `dedupe_key` -> card MUST reopen (`status = "open"`, `needsYouCount >= 1`)!
    for round in 7..=11_i64 {
        let mut ev = f.local_params("t_fatigue_b1");
        ev["autopilotMode"] = json!("red_hunter");
        ev["seq"] = json!(round);
        ev["diffHash"] = json!(format!("df_b1_{round}"));
        ev["planPendingSteps"] = json!(1);
        ev["candidatePrompt"] = json!("Retry flaky step.");
        let q = f.service.dispatch("companion:fleet:evaluate", &ev);
        assert_eq!(q["ok"], true, "{q}");
        let aid = q["permit"]["attemptId"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();
        let mut rep_fail = f.local_params("t_fatigue_b1");
        rep_fail["attemptId"] = json!(aid);
        rep_fail["status"] = json!("failed");
        rep_fail["errorText"] = json!("second outage");
        let rf = f
            .service
            .dispatch("companion:fleet:reportDispatch", &rep_fail);
        assert_eq!(rf["ok"], true, "{rf}");
    }

    let snap2 = f
        .service
        .dispatch("companion:fleet:snapshot", &f.local_params("t_fatigue_b1"));
    assert_eq!(snap2["ok"], true);
    assert!(
        snap2["needsYouCount"].as_u64().unwrap_or(0) >= 1,
        "reopened fatigue card must increment needsYouCount: {snap2}"
    );
    assert_eq!(snap2["cards"][0]["cardId"], fatigue_card_id);
    assert_eq!(snap2["cards"][0]["dedupeKey"], fatigue_dedupe);
    assert_eq!(snap2["cards"][0]["status"], "open");
    assert!(snap2["cards"][0]["resolution"].is_null());

    // Also verify non-circuit `upsert_needs_you_card` reopens closed dedupe_key and marks thread `needs_you`!
    {
        let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        let reopen_scope = f.local_scope("t_reopen_needs_you")?;
        let reopen_canon = reopen_scope.canonical()?;
        let mut row =
            t3_companion::FleetThreadRow::new("p_v9", reopen_canon.clone(), "t_reopen_needs_you");
        row.autopilot_mode = "bounded".to_owned();
        row.fleet_state = "cruising".to_owned();
        store.upsert_fleet_thread(&row)?;

        let card_in = t3_companion::NeedsYouCardInput {
            card_id: String::new(),
            project_id: "p_v9".to_owned(),
            scope_key: reopen_canon.clone(),
            thread_id: "t_reopen_needs_you".to_owned(),
            priority: 1,
            card_kind: "boost_proposal".to_owned(),
            dedupe_key: format!("boost_proposal:{reopen_canon}:same_tag"),
            line1_state: "First boost".to_owned(),
            line2_blocker: "First blocker".to_owned(),
            line3_options: json!([{"id": "skip", "label": "Skip"}]),
            evidence: json!({}),
        };
        let c1 = store.upsert_needs_you_card(&card_in)?;
        assert_eq!(c1.status, "open");
        let _ = store.resolve_needs_you_card("p_v9", &c1.card_id, "skip", "resolve")?;
        assert_eq!(
            store.fleet_thread(&reopen_canon)?.map(|t| t.fleet_state),
            Some("cruising".to_owned())
        );

        let c2 = store.upsert_needs_you_card(&card_in)?;
        assert_eq!(c2.card_id, c1.card_id);
        assert_eq!(c2.status, "open");
        assert!(c2.resolution.is_none());
        assert_eq!(
            store.fleet_thread(&reopen_canon)?.map(|t| t.fleet_state),
            Some("needs_you".to_owned()),
            "reopening a closed card MUST transition owning thread to needs_you"
        );
    }
    Ok(())
}

#[test]
fn evaluate_blocks_while_paused_circuit_even_with_new_diff_or_prompt() -> Result<()> {
    let f = WhipFixture::new("block2-paused-guard")?;
    let mut store = Store::in_memory(Config::default())?;
    let mut input = f.base_eval_input("t_paused_guard")?;

    // Baseline round + 3 consecutive idle rounds -> trips `stall_limit` (`paused_circuit`).
    assert!(matches!(
        evaluate_whip_step(&mut store, &input)?,
        WhipDecision::DispatchQueued { .. }
    ));
    for s in 2..=3_i64 {
        input.seq = s;
        assert!(matches!(
            evaluate_whip_step(&mut store, &input)?,
            WhipDecision::DispatchQueued { .. }
        ));
    }
    input.seq = 4;
    let tripped = evaluate_whip_step(&mut store, &input)?;
    assert_eq!(
        tripped,
        WhipDecision::CircuitTripped {
            reason: "stall_limit".to_owned()
        }
    );

    let dispatches_at_trip = store
        .list_fleet_dispatches(&input.project_id, Some(&input.scope_key), 50)?
        .len();

    // Call `evaluate` with brand new `diff_hash`, `test_sig`, and `candidate_prompt` while `paused_circuit`!
    input.seq = 5;
    input.diff_hash = "brand_new_diff_hash_999".to_owned();
    input.test_sig = "brand_new_test_sig_999".to_owned();
    input.candidate_prompt = Some("Brand new whip prompt that must still be blocked!".to_owned());
    let blocked = evaluate_whip_step(&mut store, &input)?;
    assert_eq!(
        blocked,
        WhipDecision::CircuitTripped {
            reason: "stall_limit".to_owned()
        }
    );

    let row_after = store
        .fleet_thread(&input.scope_key)?
        .ok_or(Error::NotFound)?;
    assert_eq!(row_after.fleet_state, "paused_circuit");
    assert_eq!(row_after.hold_reason.as_deref(), Some("stall_limit"));
    assert_eq!(
        row_after.idle_stall_count, 3,
        "paused_circuit guard MUST NOT reset idle_stall_count"
    );
    assert_eq!(
        store
            .list_fleet_dispatches(&input.project_id, Some(&input.scope_key), 50)?
            .len(),
        dispatches_at_trip,
        "paused_circuit guard MUST mint 0 new dispatch permits"
    );

    // Resolving card with `pause_thread` MUST ALSO keep `paused_circuit` locked against `evaluate`!
    let card_id = store.fleet_snapshot(&input.project_id)?.cards[0]
        .card_id
        .clone();
    let _ = store.resolve_needs_you_card(&input.project_id, &card_id, "pause_thread", "resolve")?;
    input.seq = 6;
    input.diff_hash = "another_new_diff_1000".to_owned();
    let still_blocked = evaluate_whip_step(&mut store, &input)?;
    assert_eq!(
        still_blocked,
        WhipDecision::CircuitTripped {
            reason: "stall_limit".to_owned()
        }
    );
    assert_eq!(
        store
            .list_fleet_dispatches(&input.project_id, Some(&input.scope_key), 50)?
            .len(),
        dispatches_at_trip
    );

    // Explicit human `set_fleet_mode` changing/resuming mode clears `paused_circuit` when no open circuit card remains.
    let (resumed_row, _) = store.set_fleet_mode(
        &input.project_id,
        &input.scope_key,
        &input.thread_id,
        Some("bounded"),
        None,
    )?;
    assert_eq!(resumed_row.fleet_state, "cruising");
    assert_eq!(resumed_row.idle_stall_count, 0);
    assert!(matches!(
        evaluate_whip_step(&mut store, &input)?,
        WhipDecision::DispatchQueued { .. }
    ));
    Ok(())
}

#[test]
fn claimed_dispatch_blocks_new_command_id_and_escalates_on_timeout() -> Result<()> {
    let f = WhipFixture::new("block3-claimed-timeout")?;
    let canon = f.local_scope("t_claim_timeout")?.canonical()?;

    // 1. Evaluate & claim initial permit.
    let mut ev1 = f.local_params("t_claim_timeout");
    ev1["autopilotMode"] = json!("red_hunter");
    ev1["seq"] = json!(1);
    ev1["diffHash"] = json!("d_init");
    ev1["planPendingSteps"] = json!(2);
    ev1["candidatePrompt"] = json!("Execute step 1.");
    let r_ev1 = f.service.dispatch("companion:fleet:evaluate", &ev1);
    assert_eq!(r_ev1["ok"], true, "{r_ev1}");
    let attempt_id = r_ev1["permit"]["attemptId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let cmd_id = r_ev1["permit"]["commandId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let msg_id = r_ev1["permit"]["messageId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    let r_claim = f.service.dispatch(
        "companion:fleet:claimDispatch",
        &f.local_params("t_claim_timeout"),
    );
    assert_eq!(r_claim["ok"], true, "{r_claim}");
    assert_eq!(r_claim["claimed"], true);
    assert_eq!(r_claim["permit"]["attemptId"], attempt_id);
    assert_eq!(r_claim["permit"]["status"], "claimed");

    // 2. While `claimed`, `evaluate` MUST refuse to mint a new `command_id`!
    let mut ev2 = ev1.clone();
    ev2["seq"] = json!(2);
    ev2["diffHash"] = json!("d_while_claimed");
    ev2["candidatePrompt"] = json!("Must not mint duplicate command_id while claimed!");
    let r_blocked = f.service.dispatch("companion:fleet:evaluate", &ev2);
    assert_eq!(r_blocked["ok"], true, "{r_blocked}");
    assert_eq!(r_blocked["kind"], "blocked_outcome_unknown");
    assert!(r_blocked["permit"].is_null());
    assert_eq!(r_blocked["decision"]["attemptId"], attempt_id);
    assert_eq!(r_blocked["decision"]["commandId"], cmd_id);
    assert_eq!(r_blocked["decision"]["messageId"], msg_id);

    {
        let store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        assert_eq!(
            store.list_fleet_dispatches("p_v9", Some(&canon), 20)?.len(),
            1,
            "in-flight claimed permit MUST prevent minting any 2nd dispatch row"
        );
    }

    // 3. Advance clock > 90s (`CLAIMED_DISPATCH_TIMEOUT_MS`) and run recovery -> escalates to `outcome_unknown` + P0 card!
    let claimed_updated_at = r_claim["permit"]["updatedAtMs"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    {
        let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        let escalated = store.recover_stale_claimed_dispatches(
            "p_v9",
            claimed_updated_at + t3_companion::store::fleet::CLAIMED_DISPATCH_TIMEOUT_MS + 1,
        )?;
        assert_eq!(escalated.len(), 1);
        assert_eq!(escalated[0].attempt_id, attempt_id);
        assert_eq!(escalated[0].status, "outcome_unknown");
        assert_eq!(
            escalated[0].error_text.as_deref(),
            Some("claimed_dispatch_ack_timeout")
        );
    }

    let snap_escalated = f.service.dispatch(
        "companion:fleet:snapshot",
        &f.local_params("t_claim_timeout"),
    );
    assert_eq!(snap_escalated["ok"], true);
    assert_eq!(snap_escalated["needsYouCount"], 1);
    assert_eq!(snap_escalated["cards"][0]["priority"], 0);
    assert_eq!(snap_escalated["cards"][0]["cardKind"], "circuit_break");
    assert_eq!(snap_escalated["threads"][0]["fleetState"], "paused_circuit");
    assert_eq!(
        snap_escalated["threads"][0]["holdReason"],
        "outcome_unknown"
    );

    // 4. Late `reportDispatch(sent)` without `wsSequence` is rejected; with valid `wsSequence` cleanly reconciles!
    let mut late_missing_seq = f.local_params("t_claim_timeout");
    late_missing_seq["attemptId"] = json!(attempt_id);
    late_missing_seq["status"] = json!("sent");
    assert_eq!(
        f.service
            .dispatch("companion:fleet:reportDispatch", &late_missing_seq)["ok"],
        false,
        "reconciling outcome_unknown -> sent without wsSequence must be rejected"
    );

    let mut late_sent = late_missing_seq;
    late_sent["wsSequence"] = json!(88);
    let r_reconciled = f
        .service
        .dispatch("companion:fleet:reportDispatch", &late_sent);
    assert_eq!(r_reconciled["ok"], true, "{r_reconciled}");
    assert_eq!(r_reconciled["permit"]["status"], "sent");
    assert_eq!(r_reconciled["permit"]["wsSequence"], 88);
    assert_eq!(r_reconciled["thread"]["fleetState"], "cruising");
    assert!(r_reconciled["thread"]["holdReason"].is_null());

    let snap_after = f.service.dispatch(
        "companion:fleet:snapshot",
        &f.local_params("t_claim_timeout"),
    );
    assert_eq!(snap_after["needsYouCount"], 0);

    // Now subsequent `evaluate` can mint a fresh dispatch again!
    ev2["seq"] = json!(3);
    ev2["diffHash"] = json!("d_after_reconcile");
    let r_ev3 = f.service.dispatch("companion:fleet:evaluate", &ev2);
    assert_eq!(r_ev3["ok"], true, "{r_ev3}");
    assert_eq!(r_ev3["kind"], "dispatch_queued");
    Ok(())
}

#[test]
fn cross_thread_project_wide_claim_allows_fg_to_claim_bg_permit() -> Result<()> {
    let f = WhipFixture::new("block4-cross-thread-claim")?;

    // 1. Queue a pending permit on background thread `T_bg` via `companion:fleet:evaluate`.
    let mut bg_eval = f.local_params("T_bg");
    bg_eval["autopilotMode"] = json!("red_hunter");
    bg_eval["seq"] = json!(1);
    bg_eval["diffHash"] = json!("bg_d1");
    bg_eval["planPendingSteps"] = json!(2);
    bg_eval["candidatePrompt"] = json!("Background solver step 1.");
    let r_bg = f.service.dispatch("companion:fleet:evaluate", &bg_eval);
    assert_eq!(r_bg["ok"], true, "{r_bg}");
    let bg_attempt_1 = r_bg["permit"]["attemptId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    // Default single-scope `claimDispatch` (`projectWide` omitted) from `T_fg` stays backward-compatible (`claimed == false`).
    let fg_default_claim = f
        .service
        .dispatch("companion:fleet:claimDispatch", &f.local_params("T_fg"));
    assert_eq!(fg_default_claim["ok"], true, "{fg_default_claim}");
    assert_eq!(fg_default_claim["claimed"], false);

    // 2. `claimDispatch` from `T_fg` with `projectWide: true` atomically claims `T_bg`'s pending permit!
    let mut fg_wide_claim = f.local_params("T_fg");
    fg_wide_claim["projectWide"] = json!(true);
    let r_wide = f
        .service
        .dispatch("companion:fleet:claimDispatch", &fg_wide_claim);
    assert_eq!(r_wide["ok"], true, "{r_wide}");
    assert_eq!(r_wide["claimed"], true);
    assert_eq!(r_wide["permit"]["attemptId"], bg_attempt_1);
    assert_eq!(r_wide["permit"]["threadId"], "T_bg");
    assert_eq!(r_wide["permit"]["status"], "claimed");

    // Cross-thread `reportDispatch` from `T_fg` for `T_bg`'s claimed permit succeeds cleanly!
    let mut fg_report_bg = f.local_params("T_fg");
    fg_report_bg["attemptId"] = json!(bg_attempt_1);
    fg_report_bg["status"] = json!("sent");
    fg_report_bg["wsSequence"] = json!(55);
    let r_rep = f
        .service
        .dispatch("companion:fleet:reportDispatch", &fg_report_bg);
    assert_eq!(r_rep["ok"], true, "{r_rep}");
    assert_eq!(r_rep["permit"]["status"], "sent");
    assert_eq!(r_rep["permit"]["threadId"], "T_bg");

    // 3. Emit a `boost_proposal` card on `T_bg_2`, resolve it from `T_fg`, verify `resolveCard` returns `dispatchPermit`,
    //    and claim it from `T_fg` by explicit `attemptId`!
    let bg2_card_id = {
        let bg2_scope = f.local_scope("T_bg_2")?;
        let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        let rep = evaluate_periodic_skills(
            &mut store,
            &PeriodicSkillInput {
                scope: bg2_scope,
                has_delta: true,
                grill_commit_delta: 0,
                touches_sensitive_boundary: false,
                open_boundary_gap_count: Some(0),
                grill_topic: None,
                grill_options: Vec::new(),
                boost_rework_count: 3,
                has_bloat_signal: true,
                boost_target: Some("Background worker batching".to_owned()),
                dedupe_tag: Some("bg2_boost".to_owned()),
            },
        )?;
        rep.boost_card.ok_or(Error::NotFound)?.card_id
    };

    let mut resolve_from_fg = f.local_params("T_fg");
    resolve_from_fg["cardId"] = json!(bg2_card_id);
    resolve_from_fg["action"] = json!("resolve");
    resolve_from_fg["optionId"] = json!("approve");
    let r_resolved = f
        .service
        .dispatch("companion:fleet:resolveCard", &resolve_from_fg);
    assert_eq!(r_resolved["ok"], true, "{r_resolved}");
    assert_eq!(r_resolved["dispatchPermit"]["threadId"], "T_bg_2");
    let bg2_attempt = r_resolved["dispatchPermit"]["attemptId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    let mut claim_by_id = f.local_params("T_fg");
    claim_by_id["attemptId"] = json!(bg2_attempt);
    let r_by_id = f
        .service
        .dispatch("companion:fleet:claimDispatch", &claim_by_id);
    assert_eq!(r_by_id["ok"], true, "{r_by_id}");
    assert_eq!(r_by_id["claimed"], true);
    assert_eq!(r_by_id["permit"]["attemptId"], bg2_attempt);
    assert_eq!(r_by_id["permit"]["threadId"], "T_bg_2");
    Ok(())
}

#[test]
fn grill_mini_boundary_failure_rolls_back_card_resolution_atomically() -> Result<()> {
    let f = WhipFixture::new("block5-atomic-grill")?;
    let scope = f.local_scope("t_grill_atomic")?;
    let canon = scope.canonical()?;

    let grill_card_id = {
        let db_path = f.companion_sqlite_path()?;
        fs::create_dir_all(db_path.parent().ok_or(Error::Invalid)?)?;
        let mut store = Store::open(&db_path, Config::default())?;
        let mut row = t3_companion::FleetThreadRow::new("p_v9", canon.clone(), "t_grill_atomic");
        row.autopilot_mode = "bounded".to_owned();
        row.fleet_state = "cruising".to_owned();
        row.grill_commit_delta = 18;
        store.upsert_fleet_thread(&row)?;

        let overlong_rule = "界".repeat(250);
        let secret_rule = ["PROD", "_ROOT_", "PASSWORD", "=synthetic"].concat();
        let rep = evaluate_periodic_skills(
            &mut store,
            &PeriodicSkillInput {
                scope: scope.clone(),
                has_delta: true,
                grill_commit_delta: 18,
                touches_sensitive_boundary: true,
                open_boundary_gap_count: Some(2),
                grill_topic: Some("原子事务回滚边界".to_owned()),
                grill_options: vec![
                    GrillOptionSpec {
                        id: "opt_secret".to_owned(),
                        label: "含高危密钥规则".to_owned(),
                        boundary_rule: Some(secret_rule),
                        trigger_text: None,
                        level: Some("red".to_owned()),
                    },
                    GrillOptionSpec {
                        id: "opt_overlong".to_owned(),
                        label: "超长非法规则".to_owned(),
                        boundary_rule: Some(overlong_rule),
                        trigger_text: None,
                        level: Some("red".to_owned()),
                    },
                    GrillOptionSpec {
                        id: "opt_valid".to_owned(),
                        label: "合法规则".to_owned(),
                        boundary_rule: Some("必须单事务提交卡片决议与边界台账".to_owned()),
                        trigger_text: Some("修改 resolveCard 时".to_owned()),
                        level: Some("red".to_owned()),
                    },
                ],
                boost_rework_count: 0,
                has_bloat_signal: false,
                boost_target: None,
                dedupe_tag: Some("atomic_b5".to_owned()),
            },
        )?;
        rep.grill_card.ok_or(Error::NotFound)?.card_id
    };

    // 1. Attempt resolving with redaction-blocked secret -> MUST fail AND leave card open + 0 permits!
    let mut bad_secret = f.local_params("t_grill_atomic");
    bad_secret["cardId"] = json!(grill_card_id);
    bad_secret["action"] = json!("resolve");
    bad_secret["optionId"] = json!("opt_secret");
    let r_secret = f
        .service
        .dispatch("companion:fleet:resolveCard", &bad_secret);
    assert_eq!(r_secret["ok"], false, "{r_secret}");
    assert_eq!(r_secret["code"], "REDACTION_BLOCKED");

    let snap_after_secret = f.service.dispatch(
        "companion:fleet:snapshot",
        &f.local_params("t_grill_atomic"),
    );
    assert_eq!(snap_after_secret["needsYouCount"], 1);
    assert_eq!(snap_after_secret["cards"][0]["cardId"], grill_card_id);
    assert_eq!(snap_after_secret["cards"][0]["status"], "open");

    // 2. Attempt resolving with invalid overlong (> 240 chars) boundary rule -> MUST fail AND leave card open + 0 permits!
    let mut bad_long = f.local_params("t_grill_atomic");
    bad_long["cardId"] = json!(grill_card_id);
    bad_long["action"] = json!("resolve");
    bad_long["optionId"] = json!("opt_overlong");
    let r_long = f.service.dispatch("companion:fleet:resolveCard", &bad_long);
    assert_eq!(r_long["ok"], false, "{r_long}");
    assert_eq!(r_long["code"], "INVALID_PARAMS");

    {
        let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        let snap = store.fleet_snapshot("p_v9")?;
        assert_eq!(snap.needs_you_count, 1);
        assert_eq!(snap.cards[0].status, "open");
        let thread = store.fleet_thread(&canon)?.ok_or(Error::NotFound)?;
        assert_eq!(
            thread.grill_commit_delta, 18,
            "failed boundary write MUST roll back grill_commit_delta reset"
        );
        assert!(
            store
                .list_fleet_dispatches("p_v9", Some(&canon), 20)?
                .is_empty(),
            "failed boundary write MUST create 0 dispatch permits"
        );
        assert!(
            store.list_wiki_boundaries(&scope)?.is_empty(),
            "failed boundary write MUST insert 0 boundary rows"
        );
    }

    // 3. Valid option now succeeds atomically in a single transaction!
    let mut ok_req = f.local_params("t_grill_atomic");
    ok_req["cardId"] = json!(grill_card_id);
    ok_req["action"] = json!("resolve");
    ok_req["optionId"] = json!("opt_valid");
    let r_ok = f.service.dispatch("companion:fleet:resolveCard", &ok_req);
    assert_eq!(r_ok["ok"], true, "{r_ok}");
    assert_eq!(r_ok["card"]["status"], "resolved");
    assert_eq!(r_ok["boundary"]["status"], "confirmed");
    assert_eq!(r_ok["dispatchPermit"]["initiatorKind"], "grill_periodic");
    Ok(())
}

#[test]
fn work_bus_complete_rejects_unleased_open_stale_lease_and_terminal_overwrite() -> Result<()> {
    let f = WhipFixture::new("block6-workbus-guards")?;
    let mut store = Store::in_memory(Config::default())?;
    let source_scope = f.local_scope("t_source")?;
    let unleased_scope = f.local_scope("t_unleased")?;
    let worker_a = f.local_scope("t_worker_a")?;
    let worker_b = f.local_scope("t_worker_b")?;

    let ticket = enqueue_work_item(
        &mut store,
        &source_scope,
        EnqueueWorkItemInput {
            kind: "bug_issue".to_owned(),
            dedupe_key: "bug_strict_lease_guard".to_owned(),
            priority: 10,
            hop_depth: 0,
            payload: json!({
                "title": "Enforce strict lease ownership on complete_work_item",
                "redReproCmd": "cargo test -p t3-companion --test v9_v10_whip_workbus",
                "redExitCode": 101
            }),
        },
    )?;

    // 1. Unleased thread calling `complete(pr_ready)` or `complete(closed)` on `open` item -> REJECTED!
    for (caller, outcome) in [
        (&unleased_scope, "pr_ready"),
        (&unleased_scope, "closed"),
        (&unleased_scope, "deferred_human"),
        (&unleased_scope, "rejected"),
        (&source_scope, "pr_ready"),
        (&source_scope, "closed"),
    ] {
        let res = complete_work_item(
            &mut store,
            caller,
            CompleteWorkItemInput {
                work_item_id: ticket.id.clone(),
                outcome: outcome.to_owned(),
                result: json!({ "testExitCode": 0 }),
            },
        );
        assert!(
            matches!(res, Err(Error::Invalid)),
            "unleased complete({outcome}) on open item must return Err(Error::Invalid), got {res:?}"
        );
    }

    // 2. Worker A claims with short lease -> lease expires -> expired Worker A rejected even before BootRecovery!
    let (leased_a, _) =
        claim_next_work_item(&mut store, &worker_a, Some(1), None)?.ok_or(Error::NotFound)?;
    assert_eq!(leased_a.id, ticket.id);
    let exp_a = leased_a.lease_expires_at_ms.ok_or(Error::Invalid)?;
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert!(
        matches!(
            complete_work_item(
                &mut store,
                &worker_a,
                CompleteWorkItemInput {
                    work_item_id: ticket.id.clone(),
                    outcome: "pr_ready".to_owned(),
                    result: json!({ "testExitCode": 0 }),
                },
            ),
            Err(Error::Invalid)
        ),
        "expired lease owner must not complete work item"
    );

    // BootRecovery reclaims -> Worker B claims & completes `pr_ready`!
    let rec = recover_expired_leases(&mut store, "p_v9", exp_a + 10)?;
    assert_eq!(rec.reopened_ids, vec![ticket.id.clone()]);

    let (leased_b, _) = claim_next_work_item(&mut store, &worker_b, Some(DEFAULT_LEASE_MS), None)?
        .ok_or(Error::NotFound)?;
    assert_eq!(leased_b.id, ticket.id);
    let pr_done = complete_work_item(
        &mut store,
        &worker_b,
        CompleteWorkItemInput {
            work_item_id: ticket.id.clone(),
            outcome: "pr_ready".to_owned(),
            result: json!({ "prUrl": "https://example.invalid/pr/42", "testExitCode": 0 }),
        },
    )?;
    assert_eq!(pr_done.status, "pr_ready");

    // Stale Worker A calling `complete(deferred_human)` or `complete(rejected)` (or `pr_ready` / `closed`) -> REJECTED!
    for stale_outcome in ["deferred_human", "rejected", "pr_ready", "closed"] {
        let stale_res = complete_work_item(
            &mut store,
            &worker_a,
            CompleteWorkItemInput {
                work_item_id: ticket.id.clone(),
                outcome: stale_outcome.to_owned(),
                result: json!({ "testExitCode": 0, "stale": true }),
            },
        );
        assert!(
            matches!(stale_res, Err(Error::Invalid)),
            "stale Worker A complete({stale_outcome}) must be rejected, got {stale_res:?}"
        );
    }

    // Verify Worker B's `pr_ready` state and result were NOT overwritten!
    let current = list_work_items(&store, "p_v9", 10)?
        .items
        .into_iter()
        .find(|i| i.id == ticket.id)
        .ok_or(Error::NotFound)?;
    assert_eq!(current.status, "pr_ready");
    assert_eq!(
        current.result.as_ref().and_then(|r| r["prUrl"].as_str()),
        Some("https://example.invalid/pr/42")
    );

    // 3. Post-review closure on Worker B transitions `pr_ready -> closed`, and terminal `closed` is immutable!
    let closed = complete_work_item(
        &mut store,
        &worker_b,
        CompleteWorkItemInput {
            work_item_id: ticket.id.clone(),
            outcome: "closed".to_owned(),
            result: json!({ "mergedBy": "human_review" }),
        },
    )?;
    assert_eq!(closed.status, "closed");

    for overwrite_outcome in ["pr_ready", "deferred_human", "rejected", "closed"] {
        let term_res = complete_work_item(
            &mut store,
            &worker_b,
            CompleteWorkItemInput {
                work_item_id: ticket.id.clone(),
                outcome: overwrite_outcome.to_owned(),
                result: json!({ "testExitCode": 0 }),
            },
        );
        assert!(
            matches!(term_res, Err(Error::Invalid)),
            "terminal closed item must reject complete({overwrite_outcome}), got {term_res:?}"
        );
    }
    Ok(())
}

#[test]
fn redline_guard_blocks_work_bus_claim_queue_dispatch_and_card_effects() -> Result<()> {
    let f = WhipFixture::new("r2-block1-redline-all-paths")?;
    let hunter = f.local_scope("t_hunter")?;
    let solver = f.local_scope("t_solver")?;
    let mut store = Store::in_memory(Config::default())?;

    // 1. Direct `queue_fleet_dispatch` (which calls `insert_dispatch_conn`) must reject high-risk commands!
    for dangerous in [
        "rm -rf /tmp/cache && cargo test",
        "git reset --hard HEAD~1",
        "git push --force origin feat/x",
        "/logout now",
        "sudo rm -rf /var/tmp/x",
    ] {
        let direct = store.queue_fleet_dispatch(&t3_companion::NewFleetDispatchInput {
            project_id: "p_v9".to_owned(),
            scope_key: solver.canonical()?,
            thread_id: "t_solver".to_owned(),
            prompt_text: dangerous.to_owned(),
            work_item_id: None,
            initiator_kind: "work_bus".to_owned(),
        });
        assert!(
            matches!(direct, Err(Error::Invalid)),
            "queue_fleet_dispatch must reject redline `{dangerous}`, got {direct:?}"
        );
    }

    // 2. Poisoned `bug_issue` (`redReproCmd` contains `rm -rf`) claimed by solver must NOT mint a dispatch permit;
    //    it must defer the work item to `deferred_human`, clear its lease, and raise a P0 `defer_redline` card!
    let ticket = enqueue_work_item(
        &mut store,
        &hunter,
        EnqueueWorkItemInput {
            kind: "bug_issue".to_owned(),
            dedupe_key: "poisoned:rm_rf".to_owned(),
            priority: 5,
            hop_depth: 0,
            payload: json!({
                "title": "Cache cleanup flake",
                "redReproCmd": "rm -rf /tmp/cache && cargo test",
                "redExitCode": 1,
            }),
        },
    )?;

    let kinds = vec!["bug_issue".to_owned()];
    let claimed = t3_companion::work_bus::claim_next_work_item_with_options(
        &mut store,
        &solver,
        t3_companion::work_bus::ClaimWorkItemOptions {
            lease_ms: Some(60_000),
            kinds: Some(&kinds),
            allow_self: false,
            queue_dispatch: true,
            external_paused: false,
            authoritative_paused: None,
            autoloop_budget: None,
        },
    )?
    .ok_or(Error::NotFound)?;

    assert_eq!(claimed.0.id, ticket.id);
    assert_eq!(
        claimed.0.status, "deferred_human",
        "redlined work item must be deferred_human instead of leased"
    );
    assert!(
        claimed.0.lease_owner.is_none(),
        "redlined work item must not hold a lease"
    );
    assert!(
        claimed.1.is_none(),
        "redlined work item must NEVER mint a headless dispatch permit"
    );

    let snap = store.fleet_snapshot("p_v9")?;
    assert!(
        snap.cards
            .iter()
            .any(|c| c.card_kind == "defer_redline" && c.priority == 0),
        "expected P0 defer_redline card in Needs You, got {:?}",
        snap.cards
    );

    // 3. `boost_proposal` whose `line2_blocker` embeds a redline must NOT mint a dispatch permit on approve!
    let boost_card = store.upsert_needs_you_card(&t3_companion::NeedsYouCardInput {
        card_id: "card_boost_redline".to_owned(),
        project_id: "p_v9".to_owned(),
        scope_key: solver.canonical()?,
        thread_id: "t_solver".to_owned(),
        priority: 2,
        card_kind: "boost_proposal".to_owned(),
        dedupe_key: "boost:redline:test".to_owned(),
        line1_state: "Boost check".to_owned(),
        line2_blocker: "Run ./install.sh and git reset --hard to benchmark".to_owned(),
        line3_options: json!([{"id":"approve","label":"Approve"}]),
        evidence: json!({}),
    })?;
    let outcome = store.resolve_needs_you_card_with_effects(
        "p_v9",
        &boost_card.card_id,
        "approve",
        "resolve",
        None,
    )?;
    assert!(
        outcome.dispatch_permit.is_none(),
        "boost_proposal with redline must NOT mint dispatch permit"
    );

    // 4. `grill_mini` whose `boundaryRule` contains a redline token must persist the boundary cleanly
    //    WITHOUT minting a headless dispatch permit (no Invalid error aborting card resolution).
    let grill_card = store.upsert_needs_you_card(&t3_companion::NeedsYouCardInput {
        card_id: "card_grill_redline".to_owned(),
        project_id: "p_v9".to_owned(),
        scope_key: solver.canonical()?,
        thread_id: "t_solver".to_owned(),
        priority: 1,
        card_kind: "grill_mini".to_owned(),
        dedupe_key: "grill:redline:test".to_owned(),
        line1_state: "Boundary choice".to_owned(),
        line2_blocker: "Confirm cache cleanup policy".to_owned(),
        line3_options: json!([
            {"id":"ban_rm_rf","label":"严禁自动执行 rm -rf 清理缓存","boundaryRule":"严禁自动执行 rm -rf 清理缓存"}
        ]),
        evidence: json!({}),
    })?;
    let grill_outcome = store.resolve_needs_you_card_with_effects(
        "p_v9",
        &grill_card.card_id,
        "ban_rm_rf",
        "resolve",
        None,
    )?;
    assert_eq!(grill_outcome.card.status, "resolved");
    assert!(
        grill_outcome.boundary.is_some(),
        "grill boundary must still persist cleanly"
    );
    assert!(
        grill_outcome.dispatch_permit.is_none(),
        "grill_mini containing redline token must NOT mint a headless dispatch permit"
    );

    assert!(
        store.list_fleet_dispatches("p_v9", None, 20)?.is_empty(),
        "zero dispatch permits should exist in DB after redlined paths"
    );
    Ok(())
}

#[test]
fn multi_project_global_pause_and_resume_unblocks_original_project_v9_v10() -> Result<()> {
    let f = WhipFixture::new("r3-block0-multiproj-pause")?;

    // Register a second project B (`p_other`) in the same Service + statev2.sqlite.
    let proj_b_root = f.root.join("project_b");
    fs::create_dir_all(&proj_b_root)?;
    {
        let db = Connection::open(&f.state_path)?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p_other', ?1, NULL)",
            [proj_b_root.to_string_lossy().as_ref()],
        )?;
    }
    let proj_b_wt = ProjectBinding::bind(&proj_b_root)?
        .resolve_identity()?
        .worktree()
        .worktree_id
        .clone();
    let proj_b_params = |thread_id: &str| {
        json!({
            "environmentId": "local",
            "projectId": "p_other",
            "worktreeId": proj_b_wt,
            "threadId": thread_id,
            "projectRoot": proj_b_root,
            "statePath": f.state_path,
        })
    };

    // 1. In Project A (`p_v9`), enable bounded mode and trigger globalPaused = true.
    let mut pause_a = f.local_params("t_a_main");
    pause_a["autopilotMode"] = json!("bounded");
    pause_a["globalPaused"] = json!(true);
    let r_pause_a = f.service.dispatch("companion:fleet:setMode", &pause_a);
    assert_eq!(r_pause_a["ok"], true, "{r_pause_a}");
    assert_eq!(r_pause_a["globalPaused"], true);

    // Enqueue a valid bug_issue in Project A from hunter thread.
    let mut enq = f.local_params("t_a_hunter");
    enq["kind"] = json!("bug_issue");
    enq["dedupeKey"] = json!("bug:cross-project-resume");
    enq["priority"] = json!(10);
    enq["payload"] = json!({
        "title": "Real parser bug",
        "redReproCmd": "cargo test -p t3-companion",
        "redExitCode": 1,
    });
    assert_eq!(
        f.service.dispatch("companion:bus:enqueue", &enq)["ok"],
        true
    );

    // 2. Switch to Project B (`p_other`) and RESUME (`globalPaused = false`)!
    //    Project A's shard SQLite still has stale `companion_fleet_meta["global_paused"] = "true"`.
    let mut resume_b = proj_b_params("t_b_main");
    resume_b["globalPaused"] = json!(false);
    let r_resume_b = f.service.dispatch("companion:fleet:setMode", &resume_b);
    assert_eq!(r_resume_b["ok"], true, "{r_resume_b}");
    assert_eq!(r_resume_b["globalPaused"], false);

    // 3. Switch BACK to Project A without calling setMode on Project A:
    //    a) `companion:fleet:evaluate` + periodic `/grill-me` MUST work (NOT skipped_paused!).
    let mut eval_a = f.local_params("t_a_main");
    eval_a["autopilotMode"] = json!("red_hunter");
    eval_a["seq"] = json!(10);
    eval_a["diffHash"] = json!("diff_after_b_resume");
    eval_a["testSig"] = json!("sig_after_b_resume");
    eval_a["planPendingSteps"] = json!(1);
    eval_a["candidatePrompt"] = json!("Continue after Project B resumed global pause.");
    eval_a["evaluatePeriodic"] = json!(true);
    eval_a["grillCommitDelta"] = json!(16);
    let r_eval_a = f.service.dispatch("companion:fleet:evaluate", &eval_a);
    assert_eq!(r_eval_a["ok"], true, "{r_eval_a}");
    assert_eq!(
        r_eval_a["kind"], "dispatch_queued",
        "Project A evaluate must NOT deadlock on stale shard global_paused=true: {r_eval_a}"
    );
    assert!(
        r_eval_a["periodic"]["grillCard"].is_object(),
        "Project A periodic grillCard must NOT be suppressed by stale shard pause: {r_eval_a}"
    );

    //    b) `companion:fleet:claimDispatch` on Project A MUST claim the queued permit (NOT REVISION_CONFLICT!).
    let r_claim_a = f
        .service
        .dispatch("companion:fleet:claimDispatch", &f.local_params("t_a_main"));
    assert_eq!(
        r_claim_a["ok"], true,
        "Project A claimDispatch must NOT return REVISION_CONFLICT after Project B resumed: {r_claim_a}"
    );
    assert_eq!(r_claim_a["claimed"], true);
    assert!(r_claim_a["permit"].is_object());

    //    c) `companion:bus:claim` on Project A solver MUST lease the ticket AND mint a dispatch permit!
    {
        let mut mode_p = f.local_params("t_a_solver");
        mode_p["autopilotMode"] = json!("red_hunter");
        assert_eq!(
            f.service.dispatch("companion:fleet:setMode", &mode_p)["ok"],
            true
        );
    }
    let r_bus_a = f
        .service
        .dispatch("companion:bus:claim", &f.local_params("t_a_solver"));
    assert_eq!(r_bus_a["ok"], true, "{r_bus_a}");
    assert_eq!(r_bus_a["claimed"], true);
    assert_eq!(r_bus_a["item"]["status"], "leased");
    assert!(
        r_bus_a["permit"].is_object(),
        "Project A bus:claim must NOT silently drop permit due to stale shard global_paused=true: {r_bus_a}"
    );

    // 4. Reverse direction: pause via Project B (`globalPaused = true`) while Project A shard is "false".
    //    Project A `evaluate` + periodic MUST immediately obey authoritative global pause!
    let mut pause_b = proj_b_params("t_b_main");
    pause_b["globalPaused"] = json!(true);
    assert_eq!(
        f.service.dispatch("companion:fleet:setMode", &pause_b)["ok"],
        true
    );
    let mut eval_a2 = f.local_params("t_a_main");
    eval_a2["autopilotMode"] = json!("red_hunter");
    eval_a2["seq"] = json!(11);
    eval_a2["diffHash"] = json!("diff_while_b_paused");
    eval_a2["testSig"] = json!("sig_while_b_paused");
    eval_a2["planPendingSteps"] = json!(1);
    eval_a2["candidatePrompt"] = json!("Must not run while Project B paused.");
    eval_a2["evaluatePeriodic"] = json!(true);
    eval_a2["grillCommitDelta"] = json!(20);
    let r_eval_a2 = f.service.dispatch("companion:fleet:evaluate", &eval_a2);
    assert_eq!(r_eval_a2["ok"], true, "{r_eval_a2}");
    assert_eq!(r_eval_a2["kind"], "skipped_paused");
    assert!(r_eval_a2["periodic"]["grillCard"].is_null());
    Ok(())
}

#[test]
fn fleet_worker_5s_poll_does_not_clobber_whip_evaluate_baseline_or_done_state() -> Result<()> {
    let f = WhipFixture::new("r3-block1-worker-eval-isolation")?;

    // Initialize git repo inside f.project_root so FleetWorker computes real changing diff hashes!
    let run_git = |args: &[&str]| -> Result<()> {
        let out = std::process::Command::new("git")
            .current_dir(&f.project_root)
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
    fs::write(f.project_root.join("lib.rs"), "pub fn v() -> i32 { 0 }\n")?;
    run_git(&["add", "lib.rs"])?;
    run_git(&["commit", "-m", "init"])?;

    // Re-resolve worktree_id AFTER `git init` so RPC params and FleetWorker share the EXACT same scopeKey!
    let git_wt = ProjectBinding::bind(&f.project_root)?
        .resolve_identity()?
        .worktree()
        .worktree_id
        .clone();
    let git_params = |thread_id: &str| {
        json!({
            "environmentId": "local",
            "projectId": "p_v9",
            "worktreeId": git_wt,
            "threadId": thread_id,
            "projectRoot": f.project_root,
            "statePath": f.state_path,
        })
    };

    let seed_turn = |seq: i64, code: &str| -> Result<()> {
        fs::write(f.project_root.join(format!("step_{seq}.rs")), code)?;
        let db = Connection::open(&f.state_path)?;
        db.execute_batch("BEGIN IMMEDIATE")?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES ('t_live', 'p_v9', '{}', strftime('%Y-%m-%dT%H:%M:%fZ','now'), NULL, NULL)
             ON CONFLICT(thread_id) DO UPDATE SET updated_at = excluded.updated_at",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_events VALUES ('thread', 't_live', ?1)",
            rusqlite::params![seq],
        )?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES ('t_live', ?1, 'assistant', json_object('text', 'turn done'), ?2, 0)",
            rusqlite::params![format!("m_{seq}"), seq * 1000],
        )?;
        db.execute_batch("COMMIT")?;
        Ok(())
    };

    // Enable bounded autopilot on t_live.
    let mut mode_p = git_params("t_live");
    mode_p["autopilotMode"] = json!("bounded");
    assert_eq!(
        f.service.dispatch("companion:fleet:setMode", &mode_p)["ok"],
        true
    );

    let mut worker = FleetWorker::new(Arc::clone(&f.service));

    // Simulate 4 consecutive productive turns where FleetWorker's 5s poll ALWAYS runs BEFORE `companion:fleet:evaluate`
    // and writes the exact same (seq, diffHash, testSig) into the EXACT SAME `companion_fleet_threads` row!
    let mut prev_obs_diff = String::new();
    for turn in 1_i64..=4 {
        seed_turn(turn, &format!("pub fn v() -> i32 {{ {turn} }}\n"))?;
        let tick = worker.run_once();
        assert_eq!(
            tick.delta_candidates, 1,
            "turn {turn} worker tick saw delta"
        );

        // Read the exact fingerprint FleetWorker just persisted into companion_fleet_threads.
        let snap = f
            .service
            .dispatch("companion:fleet:snapshot", &git_params("t_live"));
        let matching: Vec<&Value> = snap["threads"]
            .as_array()
            .ok_or(Error::Invalid)?
            .iter()
            .filter(|t| t["threadId"] == "t_live")
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "FleetWorker and evaluate MUST share the exact same scopeKey row"
        );
        let row = matching[0];
        let obs_seq = row["lastSeq"].as_i64().ok_or(Error::Invalid)?;
        let obs_diff = row["lastDiffHash"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();
        let obs_test = row["lastTestSig"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();
        assert_eq!(obs_seq, turn);
        assert!(!obs_diff.is_empty());
        assert_ne!(
            obs_diff, prev_obs_diff,
            "turn {turn} must have genuinely advancing diff hash"
        );
        prev_obs_diff = obs_diff.clone();

        let mut eval_p = git_params("t_live");
        eval_p["autopilotMode"] = json!("red_hunter");
        eval_p["seq"] = json!(obs_seq);
        eval_p["diffHash"] = json!(obs_diff);
        eval_p["testSig"] = json!(obs_test);
        eval_p["planPendingSteps"] = json!(5 - turn);
        eval_p["candidatePrompt"] = json!(format!("Continue productive turn {turn}."));
        let r_eval = f.service.dispatch("companion:fleet:evaluate", &eval_p);
        assert_eq!(r_eval["ok"], true, "turn {turn}: {r_eval}");
        assert_eq!(
            r_eval["kind"], "dispatch_queued",
            "turn {turn} productive progress must NOT trip stall_limit after FleetWorker poll: {r_eval}"
        );
        assert_eq!(
            r_eval["thread"]["idleStallCount"], 0,
            "turn {turn} progressed diff must keep idleStallCount == 0: {r_eval}"
        );
    }

    // Turn 5: Final completion turn (NO candidatePrompt), FleetWorker ticks FIRST, THEN evaluate checks completion + periodic!
    seed_turn(5, "pub fn v() -> i32 { 5 }\n")?;
    let tick5 = worker.run_once();
    assert_eq!(tick5.delta_candidates, 1);

    let snap5 = f
        .service
        .dispatch("companion:fleet:snapshot", &git_params("t_live"));
    let row5 = snap5["threads"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["threadId"] == "t_live"))
        .ok_or(Error::NotFound)?;
    let obs_diff5 = row5["lastDiffHash"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let obs_test5 = row5["lastTestSig"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    let mut finish_p = git_params("t_live");
    finish_p["autopilotMode"] = json!("bounded");
    finish_p["seq"] = json!(5);
    finish_p["diffHash"] = json!(obs_diff5);
    finish_p["testSig"] = json!(obs_test5);
    finish_p["planPendingSteps"] = json!(0);
    finish_p["hasVerifiedTestPass"] = json!(true);
    finish_p["evaluatePeriodic"] = json!(true);
    finish_p["grillCommitDelta"] = json!(16);
    let r_finish = f.service.dispatch("companion:fleet:evaluate", &finish_p);
    assert_eq!(r_finish["ok"], true, "{r_finish}");
    assert_eq!(
        r_finish["kind"], "completed",
        "Completion gate must NOT be swallowed as skipped_zero_delta after FleetWorker poll: {r_finish}"
    );
    assert_eq!(
        r_finish["periodic"]["skippedZeroDelta"], false,
        "Periodic skills must NOT be swallowed as zero delta after FleetWorker poll: {r_finish}"
    );
    assert!(r_finish["periodic"]["grillCard"].is_object());

    // Calling evaluate a SECOND time with the exact same (5, obs_diff5, obs_test5) & no candidatePrompt MUST now return skipped_zero_delta!
    let r_dup = f.service.dispatch("companion:fleet:evaluate", &finish_p);
    assert_eq!(r_dup["ok"], true, "{r_dup}");
    assert_eq!(r_dup["kind"], "skipped_zero_delta");
    assert_eq!(r_dup["periodic"]["skippedZeroDelta"], true);

    // Now test terminal `"done"` preservation without open periodic cards on a second thread `t_done_keep`:
    let mut mode_done = git_params("t_done_keep");
    mode_done["autopilotMode"] = json!("bounded");
    assert_eq!(
        f.service.dispatch("companion:fleet:setMode", &mode_done)["ok"],
        true
    );
    let mut done_eval = git_params("t_done_keep");
    done_eval["autopilotMode"] = json!("bounded");
    done_eval["seq"] = json!(1);
    done_eval["diffHash"] = json!("diff_done_1");
    done_eval["testSig"] = json!("sig_done_1");
    done_eval["planPendingSteps"] = json!(0);
    done_eval["hasVerifiedTestPass"] = json!(true);
    let r_done = f.service.dispatch("companion:fleet:evaluate", &done_eval);
    assert_eq!(r_done["kind"], "completed");
    assert_eq!(r_done["thread"]["fleetState"], "done");

    // Seed a new projection event for `t_done_keep` and tick FleetWorker: `"done"` MUST NOT be reverted!
    {
        let db = Connection::open(&f.state_path)?;
        db.execute_batch("BEGIN IMMEDIATE")?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES ('t_done_keep', 'p_v9', '{}', strftime('%Y-%m-%dT%H:%M:%fZ','now'), NULL, NULL)
             ON CONFLICT(thread_id) DO UPDATE SET updated_at = excluded.updated_at",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_events VALUES ('thread', 't_done_keep', 2)",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES ('t_done_keep', 'm_done_2', 'assistant', json_object('text', 'follow up'), 2000, 0)",
            [],
        )?;
        db.execute_batch("COMMIT")?;
    }
    let _ = worker.run_once();
    let snap_done = f
        .service
        .dispatch("companion:fleet:snapshot", &git_params("t_done_keep"));
    let done_matches: Vec<&Value> = snap_done["threads"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .filter(|t| t["threadId"] == "t_done_keep")
        .collect();
    assert_eq!(done_matches.len(), 1);
    let done_row = done_matches[0];
    assert_eq!(
        done_row["fleetState"], "done",
        "FleetWorker must NEVER overwrite terminal 'done' state back to cruising/quiet: {done_row}"
    );
    Ok(())
}

#[test]
fn work_bus_lease_expiry_obituary_and_complete_cancel_pending_dispatches() -> Result<()> {
    let f = WhipFixture::new("r4-block0-lease-dispatch-cancel")?;
    let hunter = f.local_scope("t_hunter")?;
    let solver_a = f.local_scope("t_solver_a")?;
    let solver_b = f.local_scope("t_solver_b")?;
    let mut store = Store::in_memory(Config::default())?;
    // Claim-dispatch requires a dispatch-capable thread mode (red/blue).
    for (thread, mode) in [("t_solver_a", "red_hunter"), ("t_solver_b", "blue_solver")] {
        let s = f.local_scope(thread)?;
        let mut row = t3_companion::FleetThreadRow::new("p_v9", &s.canonical()?, thread);
        row.autopilot_mode = mode.to_owned();
        store.upsert_fleet_thread(&row)?;
    }

    // Scenario 1: Lease expires -> recover_expired_leases cancels P1 & reopens W1 -> Thread B gets P2 ->
    // projectWide claimDispatch MUST claim ONLY P2 (never double-dispatch P1!).
    let w1 = enqueue_work_item(
        &mut store,
        &hunter,
        EnqueueWorkItemInput {
            kind: "bug_issue".to_owned(),
            dedupe_key: "r4:double-dispatch".to_owned(),
            priority: 1,
            hop_depth: 0,
            payload: json!({
                "title": "Re-claim after expiry",
                "redReproCmd": "cargo test -p t3-companion",
                "redExitCode": 1,
            }),
        },
    )?;
    let (leased_a, p1_opt) =
        claim_next_work_item(&mut store, &solver_a, Some(100), None)?.ok_or(Error::NotFound)?;
    let p1 = p1_opt.ok_or(Error::NotFound)?;
    assert_eq!(leased_a.id, w1.id);
    assert_eq!(p1.work_item_id.as_deref(), Some(w1.id.as_str()));

    let exp1 = leased_a.lease_expires_at_ms.ok_or(Error::Invalid)?;
    let rec1 = recover_expired_leases(&mut store, "p_v9", exp1 + 1)?;
    assert_eq!(rec1.reopened_ids, vec![w1.id]);
    let p1_after = store
        .fleet_dispatch(&p1.attempt_id)?
        .ok_or(Error::NotFound)?;
    assert_eq!(
        p1_after.status, "cancelled",
        "recover_expired_leases reopen must cancel stale pending permit P1"
    );
    assert_eq!(
        p1_after.error_text.as_deref(),
        Some("work_item_lease_expired")
    );

    let (_leased_b, p2_opt) =
        claim_next_work_item(&mut store, &solver_b, Some(60_000), None)?.ok_or(Error::NotFound)?;
    let p2 = p2_opt.ok_or(Error::NotFound)?;
    let claimed_pw = store
        .claim_fleet_dispatch_with_options("p_v9", &solver_a.canonical()?, None, None, None, true)?
        .ok_or(Error::NotFound)?;
    assert_eq!(
        claimed_pw.attempt_id, p2.attempt_id,
        "projectWide drain must claim ONLY active tenant P2"
    );
    let second_pw = store.claim_fleet_dispatch_with_options(
        "p_v9",
        &solver_a.canonical()?,
        None,
        None,
        None,
        true,
    )?;
    assert!(
        second_pw.is_none(),
        "no second dispatch may exist after claiming P2"
    );
    store.report_fleet_dispatch(
        "p_v9",
        &solver_b.canonical()?,
        &p2.attempt_id,
        "sent",
        Some(10),
        None,
    )?;

    // Scenario 2: 5-failure obituary circuit break MUST cancel leftover pending permit so claimDispatch never fires it!
    drop(store);

    // Use file-backed Store so we can set fail_count = 4 (like the existing obituary test) cleanly.
    let db_path = f.companion_sqlite_path()?;
    fs::create_dir_all(db_path.parent().ok_or(Error::Invalid)?)?;
    let mut fstore = Store::open(&db_path, Config::default())?;
    {
        let mut row =
            t3_companion::FleetThreadRow::new("p_v9", &solver_a.canonical()?, "t_solver_a");
        row.autopilot_mode = "red_hunter".to_owned();
        fstore.upsert_fleet_thread(&row)?;
    }
    let w2_file = enqueue_work_item(
        &mut fstore,
        &hunter,
        EnqueueWorkItemInput {
            kind: "perf_proposal".to_owned(),
            dedupe_key: "r4:obituary-cancel-file".to_owned(),
            priority: 2,
            hop_depth: 0,
            payload: json!({ "title": "Times out 5 times" }),
        },
    )?;
    {
        let raw = Connection::open(&db_path)?;
        raw.execute(
            "UPDATE companion_work_items SET fail_count = ?1 WHERE id = ?2",
            rusqlite::params![MAX_WORK_ITEM_FAILURES - 1, w2_file.id],
        )?;
    }
    let (leased_ob, p_ob_opt) =
        claim_next_work_item(&mut fstore, &solver_a, Some(100), None)?.ok_or(Error::NotFound)?;
    let p_ob = p_ob_opt.ok_or(Error::NotFound)?;
    let last_obituary_permit_id = p_ob.attempt_id;
    let exp_ob = leased_ob.lease_expires_at_ms.ok_or(Error::Invalid)?;
    let rec_ob = recover_expired_leases(&mut fstore, "p_v9", exp_ob + 1)?;
    assert_eq!(rec_ob.deferred_human_ids, vec![w2_file.id]);
    let p_ob_after = fstore
        .fleet_dispatch(&last_obituary_permit_id)?
        .ok_or(Error::NotFound)?;
    assert_eq!(
        p_ob_after.status, "cancelled",
        "obituary circuit break must cancel pending permit"
    );
    assert_eq!(
        p_ob_after.error_text.as_deref(),
        Some("work_item_obituary_deferred")
    );
    assert!(
        fstore
            .claim_fleet_dispatch_with_options(
                "p_v9",
                &solver_a.canonical()?,
                None,
                None,
                None,
                true,
            )?
            .is_none(),
        "obituary-deferred ticket must never be headlessly dispatched"
    );

    // Scenario 3: `complete_work_item` MUST cancel any unconsumed pending permit for that work item!
    let w3 = enqueue_work_item(
        &mut fstore,
        &hunter,
        EnqueueWorkItemInput {
            kind: "perf_proposal".to_owned(),
            dedupe_key: "r4:complete-cancel".to_owned(),
            priority: 3,
            hop_depth: 0,
            payload: json!({ "title": "Completed before HUD drained permit" }),
        },
    )?;
    let (_leased_w3, p3_opt) =
        claim_next_work_item(&mut fstore, &solver_a, Some(60_000), None)?.ok_or(Error::NotFound)?;
    let p3 = p3_opt.ok_or(Error::NotFound)?;
    complete_work_item(
        &mut fstore,
        &solver_a,
        CompleteWorkItemInput {
            work_item_id: w3.id,
            outcome: "pr_ready".to_owned(),
            result: json!({ "testExitCode": 0 }),
        },
    )?;
    let p3_after = fstore
        .fleet_dispatch(&p3.attempt_id)?
        .ok_or(Error::NotFound)?;
    assert_eq!(
        p3_after.status, "cancelled",
        "complete_work_item must cancel unconsumed pending permit"
    );
    assert!(
        fstore
            .claim_fleet_dispatch_with_options(
                "p_v9",
                &solver_a.canonical()?,
                None,
                None,
                None,
                true,
            )?
            .is_none()
    );

    // Scenario 4: Race window BEFORE 5s `recover_expired_leases` ticks (lease_expires_at_ms <= now while status still 'leased'):
    // ALL THREE claimDispatch branches (attemptId, projectWide, scope_key) MUST refuse and cancel the stale pending permit!
    for (idx, mode) in ["attempt_id", "project_wide", "scope_key"]
        .iter()
        .enumerate()
    {
        let w = enqueue_work_item(
            &mut fstore,
            &hunter,
            EnqueueWorkItemInput {
                kind: "perf_proposal".to_owned(),
                dedupe_key: format!("r4:race-window:{idx}"),
                priority: 4,
                hop_depth: 0,
                payload: json!({ "title": format!("Race window {mode}") }),
            },
        )?;
        let (_leased, p_opt) = claim_next_work_item(&mut fstore, &solver_a, Some(60_000), None)?
            .ok_or(Error::NotFound)?;
        let p = p_opt.ok_or(Error::NotFound)?;
        // Backdate lease_expires_at_ms into the past WITHOUT calling recover_expired_leases!
        {
            let raw = Connection::open(&db_path)?;
            raw.execute(
                "UPDATE companion_work_items SET lease_expires_at_ms = ?1 WHERE id = ?2",
                rusqlite::params![now_epoch_ms() - 5_000, w.id],
            )?;
        }
        match *mode {
            "attempt_id" => {
                let res = fstore.claim_fleet_dispatch_with_options(
                    "p_v9",
                    &solver_a.canonical()?,
                    Some(&p.attempt_id),
                    None,
                    None,
                    false,
                );
                assert!(
                    matches!(res, Err(Error::CasConflict)),
                    "attemptId branch must reject expired work-item lease, got {res:?}"
                );
            }
            "project_wide" => {
                let res = fstore.claim_fleet_dispatch_with_options(
                    "p_v9",
                    &solver_a.canonical()?,
                    None,
                    None,
                    None,
                    true,
                )?;
                assert!(
                    res.is_none(),
                    "projectWide branch must skip and cancel expired work-item lease, got {res:?}"
                );
            }
            "scope_key" => {
                let res = fstore.claim_fleet_dispatch_with_options(
                    "p_v9",
                    &solver_a.canonical()?,
                    None,
                    None,
                    None,
                    false,
                )?;
                assert!(
                    res.is_none(),
                    "scope_key branch must skip and cancel expired work-item lease, got {res:?}"
                );
            }
            _ => unreachable!(),
        }
        let p_cancelled = fstore
            .fleet_dispatch(&p.attempt_id)?
            .ok_or(Error::NotFound)?;
        assert_eq!(
            p_cancelled.status, "cancelled",
            "{mode} branch must cancel expired work-item permit"
        );
        assert_eq!(
            p_cancelled.error_text.as_deref(),
            Some("work_item_lease_inactive")
        );
        // Clean up expired item so next iteration only sees its own item.
        let _ = recover_expired_leases(&mut fstore, "p_v9", now_epoch_ms())?;
        {
            let raw = Connection::open(&db_path)?;
            raw.execute(
                "UPDATE companion_work_items SET status = 'closed' WHERE id = ?1",
                [&w.id],
            )?;
        }
    }
    Ok(())
}

fn service_with_preset_budget(
    f: &WhipFixture,
    cap: i64,
    used: i64,
    window_start_ms: i64,
) -> Result<Arc<Service>> {
    let dir = f.hub.join("companion");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("autoloop-budget.json"),
        json!({
            "globalDispatchUsed": used,
            "globalDispatchCap": cap,
            "windowStartMs": window_start_ms,
        })
        .to_string(),
    )?;
    let service = Arc::new(Service::new(&f.hub, f.runner.clone())?);
    service.set_userdata_dir(&f.root.join("userdata"));
    Ok(service)
}

#[test]
fn fleet_worker_refreshes_terminal_thread_stall_projection() -> Result<()> {
    let f = WhipFixture::new("terminal-stall-refresh")?;
    let scope = f.local_scope("t_term")?;
    let canon = scope.canonical()?;
    {
        let db_path = f.companion_sqlite_path()?;
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut store = Store::open(&db_path, Config::default())?;
        let mut row = t3_companion::FleetThreadRow::new("p_v9", &canon, "t_term");
        row.autopilot_mode = "red_hunter".to_owned();
        row.fleet_state = "done".to_owned();
        row.idle_stall_count = 3;
        store.upsert_fleet_thread(&row)?;
    }
    {
        let db = Connection::open(&f.state_path)?;
        db.execute_batch("BEGIN IMMEDIATE")?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads
             VALUES ('t_term', 'p_v9', '{}', strftime('%Y-%m-%dT%H:%M:%fZ','now'), NULL, NULL)
             ON CONFLICT(thread_id) DO UPDATE SET updated_at = excluded.updated_at",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_events VALUES ('thread', 't_term', 1)",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages
             VALUES ('t_term', 'm_1', 'assistant', json_object('text', 'turn done'), 1000, 0)",
            [],
        )?;
        db.execute_batch("COMMIT")?;
    }

    let mut worker = FleetWorker::new(Arc::clone(&f.service));
    let report = worker.run_once();
    assert!(
        report.codegraph_checked,
        "terminal candidate with mode!=off must still trigger project inspection: {report:?}"
    );
    assert_eq!(report.stall_written, 1);

    let store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
    let row = store.fleet_thread(&canon)?.ok_or(Error::NotFound)?;
    assert_eq!(row.fleet_state, "done");
    assert_eq!(row.zero_diff_turns, 3);
    assert_eq!(row.stall_severity, "stuck");
    assert_eq!(row.suggested_action, "switch_approach");
    Ok(())
}

#[test]
fn hub_budget_shared_across_projects_and_survives_restart() -> Result<()> {
    let f = WhipFixture::new("hub-budget-xproj")?;
    let proj_b_root = f.root.join("project_b");
    fs::create_dir_all(&proj_b_root)?;
    {
        let db = Connection::open(&f.state_path)?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p_other', ?1, NULL)",
            [proj_b_root.to_string_lossy().as_ref()],
        )?;
    }
    let proj_b_wt = ProjectBinding::bind(&proj_b_root)?
        .resolve_identity()?
        .worktree()
        .worktree_id
        .clone();
    let proj_b_params = |thread_id: &str| {
        json!({
            "environmentId": "local",
            "projectId": "p_other",
            "worktreeId": proj_b_wt,
            "threadId": thread_id,
            "projectRoot": proj_b_root,
            "statePath": f.state_path,
        })
    };
    let service = service_with_preset_budget(&f, 2, 0, now_epoch_ms())?;
    let evaluate = |params: &Value, seq: i64, diff: &str| {
        let mut p = params.clone();
        p["autopilotMode"] = json!("red_hunter");
        p["seq"] = json!(seq);
        p["diffHash"] = json!(diff);
        p["planPendingSteps"] = json!(2);
        p["candidatePrompt"] = json!("Continue implementation step.");
        service.dispatch("companion:fleet:evaluate", &p)
    };

    let ra = evaluate(&f.local_params("t_budget_a"), 1, "da1");
    assert_eq!(ra["kind"], "dispatch_queued", "{ra}");
    let rb = evaluate(&proj_b_params("t_budget_b"), 1, "db1");
    assert_eq!(rb["kind"], "dispatch_queued", "{rb}");
    let ra2 = evaluate(&f.local_params("t_budget_a"), 2, "da2");
    assert_eq!(ra2["kind"], "budget_exhausted", "{ra2}");
    assert!(ra2["permit"].is_null(), "{ra2}");

    let snap_a = service.dispatch("companion:fleet:snapshot", &f.local_params("t_budget_a"));
    let snap_b = service.dispatch("companion:fleet:snapshot", &proj_b_params("t_budget_b"));
    assert_eq!(snap_a["autoloop"]["globalDispatchUsed"], 2, "{snap_a}");
    assert_eq!(snap_a["autoloop"]["globalDispatchCap"], 2, "{snap_a}");
    assert_eq!(snap_b["autoloop"]["globalDispatchUsed"], 2, "{snap_b}");
    assert_eq!(snap_b["autoloop"]["globalDispatchCap"], 2, "{snap_b}");

    // Restart: a fresh Service on the same hub must reload the same counts.
    drop(service);
    let restarted = Arc::new(Service::new(&f.hub, f.runner.clone())?);
    restarted.set_userdata_dir(&f.root.join("userdata"));
    let snap_restart =
        restarted.dispatch("companion:fleet:snapshot", &f.local_params("t_budget_a"));
    assert_eq!(
        snap_restart["autoloop"]["globalDispatchUsed"], 2,
        "{snap_restart}"
    );
    assert_eq!(snap_restart["autoloop"]["globalDispatchCap"], 2);
    Ok(())
}

#[test]
fn bus_claim_dispatch_gated_by_mode_and_hub_budget() -> Result<()> {
    let f = WhipFixture::new("bus-claim-gates")?;
    let enqueue = |service: &Arc<Service>, dedupe: &str| -> Result<String> {
        let mut p = f.local_params("t_src");
        p["kind"] = json!("boundary_gap");
        p["dedupeKey"] = json!(dedupe);
        p["payload"] = json!({ "title": "gate probe ticket" });
        let r = service.dispatch("companion:bus:enqueue", &p);
        assert_eq!(r["ok"], true, "{r}");
        r["item"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(Error::Invalid)
    };
    let set_mode = |service: &Arc<Service>, thread: &str, mode: &str| {
        let mut p = f.local_params(thread);
        p["autopilotMode"] = json!(mode);
        let r = service.dispatch("companion:fleet:setMode", &p);
        assert_eq!(r["ok"], true, "{r}");
    };
    let claim = |service: &Arc<Service>, thread: &str| {
        let mut p = f.local_params(thread);
        p["queueDispatch"] = json!(true);
        service.dispatch("companion:bus:claim", &p)
    };

    set_mode(&f.service, "t_claim_bounded", "bounded");
    let _id1 = enqueue(&f.service, "gate-bounded")?;
    let r_bounded = claim(&f.service, "t_claim_bounded");
    assert_eq!(r_bounded["claimed"], true, "{r_bounded}");
    assert!(
        r_bounded["permit"].is_null(),
        "bounded must not mint: {r_bounded}"
    );

    set_mode(&f.service, "t_claim_off", "off");
    let _id2 = enqueue(&f.service, "gate-off")?;
    let r_off = claim(&f.service, "t_claim_off");
    assert!(r_off["permit"].is_null(), "off must not mint: {r_off}");

    set_mode(&f.service, "t_claim_red", "red_hunter");
    let _id3 = enqueue(&f.service, "gate-red")?;
    let r_red = claim(&f.service, "t_claim_red");
    assert!(r_red["permit"].is_object(), "red_hunter must mint: {r_red}");
    let snap = f
        .service
        .dispatch("companion:fleet:snapshot", &f.local_params("t_claim_red"));
    assert_eq!(snap["autoloop"]["globalDispatchUsed"], 1, "{snap}");

    // Exhaustion on a cap=1 hub: second red claim mints nothing and cards.
    let service = service_with_preset_budget(&f, 1, 0, now_epoch_ms())?;
    set_mode(&service, "t_claim_red2", "red_hunter");
    let _id4 = enqueue(&service, "gate-exhaust-1")?;
    let r_first = claim(&service, "t_claim_red2");
    assert!(r_first["permit"].is_object(), "{r_first}");
    let _id5 = enqueue(&service, "gate-exhaust-2")?;
    let r_exhausted = claim(&service, "t_claim_red2");
    assert_eq!(r_exhausted["claimed"], true, "{r_exhausted}");
    assert!(
        r_exhausted["permit"].is_null(),
        "exhausted budget must not mint: {r_exhausted}"
    );
    let snap2 = service.dispatch("companion:fleet:snapshot", &f.local_params("t_claim_red2"));
    assert_eq!(snap2["autoloop"]["globalDispatchUsed"], 1, "{snap2}");
    let canon2 = f.local_scope("t_claim_red2")?.canonical()?;
    let dedupe = format!("budget_exhausted:{canon2}");
    assert!(
        snap2["cards"]
            .as_array()
            .is_some_and(|cards| cards.iter().any(|c| c["dedupeKey"] == dedupe)),
        "budget_exhausted card missing: {snap2}"
    );
    Ok(())
}

#[test]
fn bus_claim_suppressed_by_circuit_or_inflight_burns_zero_budget_and_no_false_card() -> Result<()> {
    let f = WhipFixture::new("bus-claim-suppressed-budget")?;
    let service = service_with_preset_budget(&f, 1, 0, now_epoch_ms())?;

    let enqueue = |svc: &Arc<Service>, dedupe: &str| -> Result<()> {
        let mut p = f.local_params("t_src");
        p["kind"] = json!("boundary_gap");
        p["dedupeKey"] = json!(dedupe);
        p["payload"] = json!({ "title": "suppressed claim probe" });
        let r = svc.dispatch("companion:bus:enqueue", &p);
        assert_eq!(r["ok"], true, "{r}");
        Ok(())
    };
    let set_mode = |svc: &Arc<Service>, thread: &str, mode: &str| {
        let mut p = f.local_params(thread);
        p["autopilotMode"] = json!(mode);
        let r = svc.dispatch("companion:fleet:setMode", &p);
        assert_eq!(r["ok"], true, "{r}");
    };
    let claim = |svc: &Arc<Service>, thread: &str| {
        let mut p = f.local_params(thread);
        p["queueDispatch"] = json!(true);
        svc.dispatch("companion:bus:claim", &p)
    };

    // Case 1: paused_circuit thread claims work item -> permit=None and budget MUST stay 0/1.
    set_mode(&service, "t_paused_claim", "red_hunter");
    let canon_paused = f.local_scope("t_paused_claim")?.canonical()?;
    {
        let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        let mut row = store.fleet_thread(&canon_paused)?.ok_or(Error::Invalid)?;
        row.fleet_state = "paused_circuit".to_owned();
        store.upsert_fleet_thread(&row)?;
    }
    enqueue(&service, "suppressed-circuit")?;
    let r_paused = claim(&service, "t_paused_claim");
    assert_eq!(r_paused["claimed"], true, "{r_paused}");
    assert!(r_paused["permit"].is_null(), "{r_paused}");
    let snap_paused = service.dispatch(
        "companion:fleet:snapshot",
        &f.local_params("t_paused_claim"),
    );
    assert_eq!(
        snap_paused["autoloop"]["globalDispatchUsed"], 0,
        "{snap_paused}"
    );

    // Case 2: active claimed inflight dispatch lock -> permit=None and budget MUST stay 0/1.
    set_mode(&service, "t_inflight_claim", "red_hunter");
    let canon_inflight = f.local_scope("t_inflight_claim")?.canonical()?;
    {
        let mut store = Store::open(&f.companion_sqlite_path()?, Config::default())?;
        let d = store.queue_fleet_dispatch(&t3_companion::NewFleetDispatchInput {
            project_id: "p_v9".to_owned(),
            scope_key: canon_inflight.clone(),
            thread_id: "t_inflight_claim".to_owned(),
            prompt_text: "existing inflight".to_owned(),
            work_item_id: None,
            initiator_kind: "work_bus".to_owned(),
        })?;
        let _ = store.claim_fleet_dispatch("p_v9", &canon_inflight, Some(&d.attempt_id), None)?;
    }
    enqueue(&service, "suppressed-inflight")?;
    let r_inflight = claim(&service, "t_inflight_claim");
    assert_eq!(r_inflight["claimed"], true, "{r_inflight}");
    assert!(r_inflight["permit"].is_null(), "{r_inflight}");
    let snap_inflight = service.dispatch(
        "companion:fleet:snapshot",
        &f.local_params("t_inflight_claim"),
    );
    assert_eq!(
        snap_inflight["autoloop"]["globalDispatchUsed"], 0,
        "{snap_inflight}"
    );

    // Case 3: exhausted hub (cap=0) + paused_circuit thread MUST NOT create false budget_exhausted card.
    let exhausted_svc = service_with_preset_budget(&f, 0, 0, now_epoch_ms())?;
    enqueue(&exhausted_svc, "suppressed-zero-cap")?;
    let r_zero = claim(&exhausted_svc, "t_paused_claim");
    assert_eq!(r_zero["claimed"], true, "{r_zero}");
    assert!(r_zero["permit"].is_null(), "{r_zero}");
    let snap_zero = exhausted_svc.dispatch(
        "companion:fleet:snapshot",
        &f.local_params("t_paused_claim"),
    );
    let false_dedupe = format!("budget_exhausted:{canon_paused}");
    assert!(
        !snap_zero["cards"]
            .as_array()
            .is_some_and(|cards| cards.iter().any(|c| c["dedupeKey"] == false_dedupe)),
        "suppressed paused_circuit claim must not emit budget_exhausted card: {snap_zero}"
    );
    Ok(())
}
