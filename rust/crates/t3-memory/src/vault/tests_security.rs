//! P1 identity drift, global-row rejection, pin shield, consolidate dry-run, and outbox security tests.

use super::tests_harness::{TestEnv, base_save};
use super::*;
use crate::markdown::module_file_for;
use crate::schema::{delete_record_by_id, get_meta, upsert_record};
use crate::time::now_iso;
use rusqlite::params;
use t3_core::FlockGuard;
use t3_protocol::memory::{
    DeleteRequest, MemoryModule, MemoryScope, RollbackRequest, ScopeFilter, SearchRequest,
};

#[test]
fn p1_3_verified_identity_entries_work_and_detect_directory_swap_drift() {
    let env = TestEnv::new("p1-3-id");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    let identity = vault.bind_identity(&env.primary_repo).unwrap();
    let saved = vault
        .save_with_identity(
            &identity,
            &base_save(
                &env.primary_repo,
                "Bound Rule",
                "Saved via VerifiedProjectIdentity",
            ),
        )
        .unwrap();
    assert!(saved.ok);
    let id = saved.item.unwrap().id;

    let found = vault
        .search_with_identity(
            &identity,
            &SearchRequest {
                id: Some(id),
                ..SearchRequest::default()
            },
        )
        .unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].title, "Bound Rule");

    // Swap primary_repo directory to a brand-new inode -> verify_unchanged MUST fail!
    let backup = env.root.join("my-app-moved");
    fs::rename(&env.primary_repo, &backup).unwrap();
    fs::create_dir_all(&env.primary_repo).unwrap();

    let drifted = vault.search_with_identity(&identity, &SearchRequest::default());
    assert!(
        matches!(drifted, Err(T3Error::InvalidProjectScope(_))),
        "expected inode drift rejection, got {drifted:?}"
    );
}

#[test]
fn p1_5_id_mutations_reject_global_rows_in_sql_and_logic() {
    let env = TestEnv::new("p1-5-global");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    // Seed one valid project record first so project exists.
    let valid = vault
        .save(&base_save(&env.primary_repo, "Valid", "Valid content"))
        .unwrap()
        .item
        .unwrap();

    // Manually inject a forbidden global row into SQLite.
    {
        let db = vault.lock_db().unwrap();
        db.conn()
            .execute(
                "INSERT INTO memories(id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at, memory_scope, worktree_id)
                 VALUES ('mem_global_forbidden', ?1, ?2, 'constraints', 'constraint', 'G', 'Secret global', 'user', '[]', 'hg', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'global', '')",
                params![valid.project_slug, valid.project_root],
            )
            .unwrap();
    }

    // save by id targeting global row MUST fail.
    let mut edit_global = base_save(&env.primary_repo, "Hijack", "Hijack global");
    edit_global.id = Some("mem_global_forbidden".to_owned());
    assert!(matches!(
        vault.save(&edit_global),
        Err(T3Error::InvalidProjectScope(_))
    ));

    // delete targeting global row MUST fail and leave row untouched.
    assert!(matches!(
        vault.delete(&DeleteRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            project_slug: None,
            id: "mem_global_forbidden".to_owned(),
        }),
        Err(T3Error::InvalidProjectScope(_))
    ));

    // rollback targeting global row MUST fail.
    assert!(matches!(
        vault.rollback(&RollbackRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            project_slug: None,
            id: "mem_global_forbidden".to_owned(),
            revision_id: None,
            target_version: None,
            reject_protected_rollback: None,
        }),
        Err(T3Error::InvalidProjectScope(_))
    ));
}

#[test]
fn p1_6_pin_shield_blocks_id_edit_and_conflict_guard_and_auto_evolve_work() {
    let env = TestEnv::new("p1-6-shield");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    let mut pinned_req = base_save(
        &env.primary_repo,
        "Never Drop WAL",
        "Always keep SQLite WAL mode enabled in production.",
    );
    pinned_req.tags = vec!["core".to_owned()];
    let pinned = vault.save(&pinned_req).unwrap().item.unwrap();

    // 1. Pin Shield MUST block agent `req.id` in-place edit when reject_protected_supersedes == Some(true).
    let mut agent_id_edit = base_save(
        &env.primary_repo,
        "Disable WAL",
        "Turn off WAL mode everywhere.",
    );
    agent_id_edit.id = Some(pinned.id);
    agent_id_edit.reject_protected_supersedes = Some(true);
    let rejected = vault.save(&agent_id_edit).unwrap();
    assert!(!rejected.ok);
    assert_eq!(
        rejected.error.as_deref(),
        Some("protected memory requires a human edit")
    );

    // Human edit (reject_protected_supersedes: None) still succeeds.
    agent_id_edit.reject_protected_supersedes = None;
    let human_edit = vault.save(&agent_id_edit).unwrap();
    assert!(human_edit.ok);

    // 2. conflict_guard == Some(true) blocks automatic merge/evolution and returns structured conflict info.
    let mut base = base_save(
        &env.primary_repo,
        "SQLite 连接池规范",
        "允许在多线程后台任务中复用持久 SQLite 连接池执行读写查询",
    );
    base.tags = Vec::new();
    let created = vault.save(&base).unwrap().item.unwrap();

    let mut conflicting = base_save(
        &env.primary_repo,
        "SQLite 连接池规范",
        "禁止在多线程后台任务中复用持久 SQLite 连接池执行读写查询",
    );
    conflicting.conflict_guard = Some(true);
    let detailed = vault
        .save_detailed(&conflicting, SaveOptions::default())
        .unwrap();
    assert!(!detailed.response.ok);
    assert!(detailed.conflict);
    assert!(!detailed.saved);
    assert_eq!(detailed.existing_id.as_deref(), Some(created.id.as_str()));
    assert_eq!(
        detailed.conflict_reason.as_deref(),
        Some("polarity-flip-conflict")
    );
    assert!(!detailed.candidates.is_empty());

    // 3. req.auto_evolve == Some(false) disables auto-evolution even through default `vault.save()`.
    let mut no_evolve = base_save(
        &env.primary_repo,
        "SQLite 连接池规范",
        "允许在多线程后台任务中复用持久 SQLite 连接池执行读写查询并开启缓存",
    );
    no_evolve.auto_evolve = Some(false);
    let separate = vault.save(&no_evolve).unwrap();
    assert!(separate.ok);
    assert_eq!(separate.action.as_deref(), Some("created"));
    assert_ne!(separate.item.unwrap().id, created.id);
}

#[test]
fn p1_7_consolidate_dry_run_is_pure_readonly_respects_scope_filter_and_retains_referenced() {
    let env = TestEnv::new("p1-7-cons");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    // Create two identical Shared records, plus a third record referencing one via [[id]].
    let mut s1 = base_save(
        &env.worktree_a,
        "Exact Dup Shared",
        "Identical body text for exact consolidation.",
    );
    s1.auto_evolve = Some(false);
    let r1 = vault.save(&s1).unwrap().item.unwrap();

    // Bypass exact content_hash dedup by inserting a second exact duplicate row directly in SQLite.
    let r2_id = "mem_exact_dup_shared_0002";
    {
        let db = vault.lock_db().unwrap();
        let mut r2 = r1;
        r2.id = r2_id.to_owned();
        upsert_record(db.conn(), &r2).unwrap();
    }

    // Create two overlapping Worktree-private records in worktree_a.
    let mut w1 = base_save(
        &env.worktree_a,
        "Worktree Private Cache",
        "Worktree private cache note for feat-a branch.",
    );
    w1.scope = Some(MemoryScope::Worktree);
    w1.auto_evolve = Some(false);
    vault.save(&w1).unwrap();

    let mut w2 = base_save(
        &env.worktree_a,
        "Worktree Private Cache",
        "Worktree private cache note for feat-a branch extended explanation.",
    );
    w2.scope = Some(MemoryScope::Worktree);
    w2.auto_evolve = Some(false);
    vault.save(&w2).unwrap();

    // 1. dry_run == Some(true) MUST succeed with ZERO write locks even while holding BOTH locks!
    {
        let _vlock = FlockGuard::try_lock_exclusive(vault.lock_path()).unwrap();
        let _dlock =
            FlockGuard::try_lock_exclusive(env.vault_dir.join("_state/dream-tx.lock")).unwrap();
        let dry = vault
            .consolidate(&ConsolidateRequest {
                project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
                scope_filter: Some(ScopeFilter::Shared),
                dry_run: Some(true),
                exact_only: Some(true),
                ..ConsolidateRequest::default()
            })
            .unwrap();
        assert!(dry.ok);
        assert!(dry.dry_run);
        assert_eq!(dry.merged_count, 0);
        assert_eq!(dry.pairs.len(), 1);
    }

    // 2. Add a record referencing `r2_id` via `[[...]]`: exact_only MUST retain the pair!
    let mut ref_rec = base_save(
        &env.worktree_a,
        "Referencing Note",
        &format!("Depends on [[{r2_id}]] for auditability."),
    );
    ref_rec.auto_evolve = Some(false);
    vault.save(&ref_rec).unwrap();

    let retained = vault
        .consolidate(&ConsolidateRequest {
            project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
            scope_filter: Some(ScopeFilter::Shared),
            dry_run: Some(false),
            exact_only: Some(true),
            ..ConsolidateRequest::default()
        })
        .unwrap();
    assert!(retained.ok);
    assert_eq!(retained.merged_count, 0);
    assert_eq!(retained.retained_referenced_duplicates, 1);

    // 3. Consolidating with ScopeFilter::Shared MUST NOT touch Worktree duplicates!
    let wt_before = vault
        .search(&SearchRequest {
            project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
            scope_filter: Some(ScopeFilter::Worktree),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(wt_before.items.len(), 2);

    let shared_only = vault
        .consolidate(&ConsolidateRequest {
            project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
            scope_filter: Some(ScopeFilter::Shared),
            dry_run: Some(false),
            exact_only: Some(false),
            ..ConsolidateRequest::default()
        })
        .unwrap();
    assert!(shared_only.ok);

    let wt_after = vault
        .search(&SearchRequest {
            project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
            scope_filter: Some(ScopeFilter::Worktree),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(
        wt_after.items.len(),
        2,
        "ScopeFilter::Shared consolidation must never merge Worktree records"
    );
}

#[test]
fn p1_9_legacy_dream_journal_and_active_node_lock_block_writes() {
    let env = TestEnv::new("p1-9-locks");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    // 1. Planting `_state/dream-tx.json` blocks writes with clear error.
    let journal = env.vault_dir.join("_state/dream-tx.json");
    fs::write(&journal, r#"{"version":2,"kind":"dream"}"#).unwrap();

    let err = vault
        .save(&base_save(&env.primary_repo, "Blocked", "Should fail"))
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("pending legacy memory transaction requires review"),
        "unexpected error: {err}"
    );
    fs::remove_file(&journal).unwrap();

    // 2. Planting `_state/dream-tx-journal.json` also blocks writes.
    let legacy_journal = env.vault_dir.join("_state/dream-tx-journal.json");
    fs::write(&legacy_journal, r#"{"version":2}"#).unwrap();
    assert!(
        vault
            .save(&base_save(&env.primary_repo, "Blocked 2", "Should fail"))
            .is_err()
    );
    fs::remove_file(&legacy_journal).unwrap();

    // 3. Planting Node-style live PID JSON in `_state/dream-tx.lock` (using parent PID) blocks writes with LockBusy!
    let dream_lock = env.vault_dir.join("_state/dream-tx.lock");
    let other_live_pid = 1_u32; // PID 1 is always alive on Unix (launchd / init)
    assert_ne!(other_live_pid, std::process::id());
    fs::write(
        &dream_lock,
        format!(
            r#"{{"pid":{other_live_pid},"token":"node-tok-1","createdAt":"2026-12-09T00:00:00.000Z"}}"#
        ),
    )
    .unwrap();
    let busy = vault
        .save(&base_save(&env.primary_repo, "Busy", "Node holds lock"))
        .unwrap_err();
    assert!(
        matches!(busy, T3Error::LockBusy { .. }),
        "expected LockBusy, got {busy:?}"
    );

    // Clearing lock restores normal writes.
    fs::write(&dream_lock, b"").unwrap();
    assert!(
        vault
            .save(&base_save(&env.primary_repo, "Now OK", "Write succeeds"))
            .unwrap()
            .ok
    );
}

#[test]
fn p1_10_outbox_recovers_unpublished_delete_without_resurrection_and_writes_index_md() {
    let env = TestEnv::new("p1-10-outbox");
    let slug: String;
    let deleted_id: String;

    {
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();
        let s1 = vault
            .save(&base_save(
                &env.primary_repo,
                "Survivor Rule",
                "Keep this rule in INDEX.md",
            ))
            .unwrap()
            .item
            .unwrap();
        let s2 = vault
            .save(&base_save(
                &env.primary_repo,
                "To Delete",
                "Must never resurrect from stale Markdown",
            ))
            .unwrap()
            .item
            .unwrap();
        slug = s1.project_slug;
        deleted_id = s2.id;

        // Verify INDEX.md was automatically created and contains Survivor Rule.
        let index_path = project_dir_for(vault.vault_dir(), &slug).join("INDEX.md");
        assert!(index_path.is_file());
        let idx_text = fs::read_to_string(&index_path).unwrap();
        assert!(idx_text.contains("Survivor Rule"));

        // Simulate a crash right after SQLite COMMIT of a deletion (before Markdown rewrite):
        // 1. Delete s2 from SQLite + record pending_projection:<slug> in meta.
        // 2. Leave constraints.md STILL containing s2!
        let db = vault.lock_db().unwrap();
        delete_record_by_id(db.conn(), &deleted_id).unwrap();
        let proj = PendingProjection {
            slug: slug.clone(),
            project_root: fs::canonicalize(&env.primary_repo)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            modules: vec![MemoryModule::Constraints],
            worktree_id: String::new(),
            deleted_worktree_hints: Vec::new(),
            updated_at: now_iso(),
        };
        MemoryVault::record_pending_projection_in_tx(db.conn(), &proj).unwrap();
        let md_before = fs::read_to_string(module_file_for(
            vault.vault_dir(),
            &slug,
            MemoryModule::Constraints,
        ))
        .unwrap();
        assert!(md_before.contains(&deleted_id));
    }

    // Reopening vault MUST flush pending_projection FIRST, updating Markdown and NEVER resurrecting s2!
    let recovered = MemoryVault::open_offline(&env.vault_dir).unwrap();
    let after = recovered
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(after.items.len(), 1);
    assert_eq!(after.items[0].title, "Survivor Rule");

    let md_after = fs::read_to_string(module_file_for(
        recovered.vault_dir(),
        &slug,
        MemoryModule::Constraints,
    ))
    .unwrap();
    assert!(!md_after.contains(&deleted_id));
    let db = recovered.lock_db().unwrap();
    assert!(
        get_meta(db.conn(), &format!("{PENDING_PROJECTION_PREFIX}{slug}"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn p1_11_markdown_full_field_secret_blocks_delta_delete_and_same_mtime_sync_works() {
    let env = TestEnv::new("p1-11-md");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    let saved = vault
        .save(&base_save(
            &env.primary_repo,
            "Existing Safe Rule",
            "Safe body content.",
        ))
        .unwrap()
        .item
        .unwrap();
    let md_path = module_file_for(
        vault.vault_dir(),
        &saved.project_slug,
        MemoryModule::Constraints,
    );

    // 1. Secret hidden inside `tags` in Markdown MUST fail sync and MUST NOT delete existing SQLite row!
    let bad_md = format!(
        "# 📌 项目铁律与约束\n\n## Forged Tag Secret\n<!-- mem:{{\"id\":\"{}\",\"kind\":\"constraint\",\"agent\":\"user\",\"tags\":[\"api_key=sk-1234567890abcdef\"],\"scope\":\"shared\"}} -->\nClean body\n",
        saved.id
    );
    fs::write(&md_path, bad_md).unwrap();
    let err = vault
        .sync_from_markdown_if_changed(&env.primary_repo, None)
        .unwrap_err();
    assert!(matches!(err, T3Error::SecretDetected { .. }));

    // Restore valid file and verify original row was NEVER deleted.
    let clean_md = format!(
        "# 📌 项目铁律与约束\n\n## Existing Safe Rule\n<!-- mem:{{\"id\":\"{}\",\"kind\":\"constraint\",\"agent\":\"user\",\"tags\":[],\"scope\":\"shared\"}} -->\nSafe body content.\n",
        saved.id
    );
    fs::write(&md_path, &clean_md).unwrap();
    let _ = vault
        .sync_from_markdown_if_changed(&env.primary_repo, None)
        .unwrap();

    // 2. Touching mtime WITHOUT changing content acquires ZERO write locks and returns synced=false.
    let orig_mtime = fs::metadata(&md_path).unwrap().modified().unwrap();
    let later = orig_mtime + Duration::from_secs(5);
    fs::File::options()
        .write(true)
        .open(&md_path)
        .unwrap()
        .set_modified(later)
        .unwrap();
    {
        let _held = FlockGuard::try_lock_exclusive(vault.lock_path()).unwrap();
        let touched = vault
            .sync_from_markdown_if_changed(&env.primary_repo, None)
            .unwrap();
        assert!(!touched.synced);
    }

    // 3. Same-mtime replacement (overwrite content, restore exact recorded mtime) MUST still sync!
    let synced_mtime = fs::metadata(&md_path).unwrap().modified().unwrap();
    let updated_md = clean_md.replace("Safe body content.", "Updated body text!");
    fs::write(&md_path, updated_md).unwrap();
    fs::File::options()
        .write(true)
        .open(&md_path)
        .unwrap()
        .set_modified(synced_mtime)
        .unwrap();

    let synced = vault
        .sync_from_markdown_if_changed(&env.primary_repo, None)
        .unwrap();
    assert!(synced.synced);
    assert_eq!(synced.upserted, 1);

    let after = vault
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            id: Some(saved.id),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(after.items[0].content, "Updated body text!");
}
