//! Regression cases for project storage, controlled import and consolidation.
use super::tests_harness::{
    MockEmbedProvider, ObservedEmbed, TestEnv, TestResult, base_save, required_item,
};
use super::*;
use crate::markdown::{module_file_for, serialize_entries};
use crate::schema::{get_meta, get_vault_sync, put_meta, put_vector, upsert_record};
use std::sync::atomic::AtomicBool;
use t3_protocol::memory::{DeleteRequest, MemoryModule, MemoryRecord, MemoryScope, SearchRequest};

fn listing(root: &Path) -> SearchRequest {
    SearchRequest {
        project_root: Some(root.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

fn merge_request(root: &Path) -> ConsolidateRequest {
    ConsolidateRequest {
        project_root: listing(root).project_root,
        dry_run: Some(false),
        ..Default::default()
    }
}

fn duplicate(vault: &MemoryVault, seed: &MemoryRecord, id: &str) -> T3Result<()> {
    let mut second = seed.clone();
    second.id = id.to_owned();
    upsert_record(vault.lock_db()?.conn(), &second)
}

#[test]
fn ordinary_search_ignores_external_files_and_explicit_import_guards_deletions() -> TestResult {
    let env = TestEnv::new("guard");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let mut rows = Vec::new();
    for n in 0..10 {
        let mut req = base_save(
            &env.primary_repo,
            &format!("title {n}"),
            &format!("body {n}"),
        );
        req.auto_evolve = Some(false);
        if n < 2 {
            req.tags
                .push(if n == 0 { "core" } else { "pinned" }.to_owned());
        }
        rows.push(required_item(vault.save(&req)?.item)?);
    }
    let module = MemoryModule::Constraints;
    let path = module_file_for(vault.vault_dir(), &rows[0].project_slug, module);
    let initial = fs::read_to_string(&path)?;
    let changes = vault.lock_db()?.conn().total_changes();
    for bad in [
        String::new(),
        initial.replace("## ", "### "),
        initial.replace("## title 9", "### title 9"),
        serialize_entries(module, &rows[1..]),
        serialize_entries(module, &rows[..7]),
        serialize_entries(
            module,
            &rows
                .iter()
                .filter(|r| r.title != "title 1")
                .cloned()
                .collect::<Vec<_>>(),
        ),
    ] {
        fs::write(&path, &bad)?;
        assert_eq!(vault.search(&listing(&env.primary_repo))?.items.len(), 10);
        assert_eq!(vault.lock_db()?.conn().total_changes(), changes);
        assert!(
            vault
                .sync_from_markdown_if_changed(&env.primary_repo, None)
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path)?, bad);
        assert!(vault.lock_db()?.conn().is_autocommit());
    }
    fs::write(&path, serialize_entries(module, &rows[..8]))?;
    assert_eq!(
        vault
            .sync_from_markdown_if_changed(&env.primary_repo, None)?
            .deleted,
        2
    );
    assert_eq!(vault.search(&listing(&env.primary_repo))?.items.len(), 8);
    Ok(())
}

#[test]
fn multiple_small_deletions_are_checked_as_one_import() -> TestResult {
    let env = TestEnv::new("batch-deletes");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let mut files = Vec::new();
    for module in [MemoryModule::Constraints, MemoryModule::Pitfalls] {
        let mut req = base_save(&env.primary_repo, "First", "One");
        req.auto_evolve = Some(false);
        req.module = Some(module);
        let first = required_item(vault.save(&req)?.item)?;
        req.content = "Two".into();
        assert!(vault.save(&req)?.ok);
        files.push((
            module_file_for(vault.vault_dir(), &first.project_slug, module),
            serialize_entries(module, &[first]),
        ));
    }
    for (path, body) in files {
        fs::write(path, body)?;
    }
    assert!(
        vault
            .sync_from_markdown_if_changed(&env.primary_repo, None)
            .is_err()
    );
    assert_eq!(vault.search(&listing(&env.primary_repo))?.items.len(), 4);
    Ok(())
}

#[test]
fn oversize_projection_reopens_and_failed_project_does_not_block_recovery() -> TestResult {
    let env = TestEnv::new("oversize");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let seed = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Large", "Seed"))?
            .item,
    )?;
    let key = format!("{PENDING_PROJECTION_PREFIX}{}", seed.project_slug);
    let bad_key = format!("{PENDING_PROJECTION_PREFIX}aaa-bad");
    let proj = PendingProjection {
        slug: seed.project_slug.clone(),
        project_root: seed.project_root.clone().unwrap_or_default(),
        modules: vec![seed.module],
        worktree_id: String::new(),
        deleted_worktree_hints: vec![],
        updated_at: now_iso(),
    };
    {
        let db = vault.lock_db()?;
        // Avoid executing any external model, even for this large fixture.
        db.conn().execute(
            "UPDATE records SET statement = ?1 WHERE id = ?2",
            rusqlite::params!["x".repeat(16 * 1024 * 1024), seed.id],
        )?;
        put_meta(db.conn(), &bad_key, "{")?;
        MemoryVault::record_pending_projection_in_tx(db.conn(), &proj)?;
    }
    drop(vault);
    let reopened = MemoryVault::open_offline(&env.vault_dir)?;
    let path = module_file_for(reopened.vault_dir(), &seed.project_slug, seed.module);
    let size = fs::metadata(&path)?.len();
    assert!(size > 16 * 1024 * 1024);
    {
        let db = reopened.lock_db()?;
        assert!(get_meta(db.conn(), &key)?.is_none());
        assert!(get_meta(db.conn(), &bad_key)?.is_some());
        let snap =
            get_vault_sync(db.conn(), &path.to_string_lossy())?.ok_or("missing sync state")?;
        assert_eq!(snap.file_size, Some(size));
        assert_eq!(snap.content_hash, t3_core::sha256_hex(&fs::read(&path)?));
    }
    assert!(
        !reopened
            .sync_from_markdown_if_changed(&env.primary_repo, None)?
            .synced
    );
    fs::write(&path, "y".repeat(size as usize))?;
    assert!(
        reopened
            .sync_from_markdown_if_changed(&env.primary_repo, None)
            .is_err()
    );
    Ok(())
}

#[test]
fn direct_edit_and_supersession_cannot_change_visibility_or_create_cycles() -> TestResult {
    let env = TestEnv::new("scope");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let mut req = base_save(&env.worktree_a, "Private", "Original");
    req.scope = Some(MemoryScope::Worktree);
    let private = required_item(vault.save(&req)?.item)?;
    req.id = Some(private.id.clone());
    req.scope = Some(MemoryScope::Shared);
    let message = "cannot change memory scope on direct edit; use promote";
    assert_eq!(vault.save(&req)?.error.as_deref(), Some(message));
    req.scope = None;
    req.worktree_id = Some(String::new());
    assert_eq!(vault.save(&req)?.error.as_deref(), Some(message));
    assert!(vault.search(&listing(&env.worktree_b))?.items.is_empty());

    let mut a = base_save(&env.worktree_a, "Rule A", "First");
    let aid = required_item(vault.save(&a)?.item)?.id;
    a.id = Some(aid.clone());
    a.scope = Some(MemoryScope::Worktree);
    assert_eq!(vault.save(&a)?.error.as_deref(), Some(message));
    a.scope = None;
    a.supersedes_id = Some(aid.clone());
    assert!(!vault.save(&a)?.ok);
    a.id = None;
    a.content = "Revised".into();
    let revised = required_item(vault.save(&a)?.item)?;
    assert_eq!(revised.id, aid);
    assert_eq!(revised.version, 2);
    assert_eq!(revised.supersedes_id, None);

    let mut b = base_save(&env.worktree_a, "Rule B", "Another note");
    let bid = required_item(vault.save(&b)?.item)?.id;
    b.id = Some(bid.clone());
    b.supersedes_id = Some(aid.clone());
    assert_eq!(
        required_item(vault.save(&b)?.item)?.supersedes_id.as_ref(),
        Some(&aid)
    );
    a.id = Some(aid);
    a.supersedes_id = Some(bid);
    assert!(vault.save(&a)?.error.is_some_and(|e| e.contains("cycle")));
    a.supersedes_id = Some(private.id);
    assert!(!vault.save(&a)?.ok);
    let mut pinned = base_save(&env.worktree_a, "Pinned", "Do not change");
    pinned.tags.push("core".into());
    a.supersedes_id = Some(required_item(vault.save(&pinned)?.item)?.id);
    assert!(!vault.save(&a)?.ok);
    a.id = None;
    assert!(!vault.save(&a)?.ok);
    a.supersedes_id = Some("missing".into());
    assert!(!vault.save(&a)?.ok);
    Ok(())
}

#[test]
fn exact_dedup_scans_all_collisions_and_preserves_significant_whitespace() -> TestResult {
    let env = TestEnv::new("dedup");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    for (title, content) in [
        ("A", "block\n  run"),
        ("B", "block\n  run"),
        ("B", "block\n    run"),
        ("B", "  block\n    run"),
    ] {
        let req = base_save(&env.primary_repo, title, content);
        assert_eq!(vault.save(&req)?.action.as_deref(), Some("created"));
    }
    let same = base_save(&env.primary_repo, "  B ", "block\r\n    run");
    let result = vault.save(&same)?;
    assert_eq!(result.action.as_deref(), Some("deduplicated"));
    assert_eq!(required_item(result.item)?.content, "block\n    run");
    assert_eq!(vault.search(&listing(&env.primary_repo))?.items.len(), 4);
    Ok(())
}

#[test]
fn default_preview_and_unrelated_suggestions_do_not_mutate_records() -> TestResult {
    let env = TestEnv::new("preview");
    let vault = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("collision", 1))?;
    let mut seed = base_save(
        &env.primary_repo,
        "Procedure",
        "Run nightly database backups",
    );
    seed.auto_evolve = Some(false);
    let first = required_item(vault.save(&seed)?.item)?;
    duplicate(&vault, &first, "mem_copy")?;
    let mut req = merge_request(&env.primary_repo);
    req.dry_run = None;
    let preview = vault.consolidate(&req)?;
    assert!(preview.dry_run && preview.merged_count == 0 && preview.pairs.len() == 1);
    req.dry_run = Some(false);
    assert_eq!(vault.consolidate(&req)?.merged_count, 1);
    for (module, kind, body) in [
        (
            MemoryModule::Constraints,
            "constraint",
            "Inspect network logs",
        ),
        (
            MemoryModule::Pitfalls,
            "constraint",
            "Run nightly database backups",
        ),
        (
            MemoryModule::Constraints,
            "decision",
            "Run nightly database backups now",
        ),
    ] {
        seed.module = Some(module);
        seed.kind = Some(kind.into());
        seed.content = body.into();
        assert!(vault.save(&seed)?.ok);
    }
    let apply = vault.consolidate(&req)?;
    assert!(!apply.pairs.is_empty());
    assert_eq!(apply.merged_count, 0);
    assert_eq!(vault.search(&listing(&env.primary_repo))?.items.len(), 4);
    Ok(())
}

#[test]
fn changed_parameter_values_are_only_suggestions_even_with_identical_vectors() -> TestResult {
    let env = TestEnv::new("parameter-conflict");
    let vault = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("collision", 1))?;
    for value in [5, 50] {
        let mut req = base_save(
            &env.primary_repo,
            "Database timeout",
            &format!("Set the default database connection timeout value in seconds to {value}"),
        );
        req.auto_evolve = Some(false);
        assert!(vault.save(&req)?.ok);
    }
    let result = vault.consolidate(&merge_request(&env.primary_repo))?;
    assert_eq!(result.pairs.len(), 1);
    assert_eq!(result.merged_count, 0);
    assert_eq!(vault.search(&listing(&env.primary_repo))?.items.len(), 2);
    Ok(())
}

#[test]
fn private_links_in_another_checkout_protect_shared_targets_without_disclosure() -> TestResult {
    let env = TestEnv::new("private-links");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let first = required_item(
        vault
            .save(&base_save(&env.worktree_a, "Shared Rule", "Shared body"))?
            .item,
    )?;
    duplicate(&vault, &first, "mem_other")?;
    let mut req = merge_request(&env.worktree_a);
    req.exact_only = Some(true);
    for link in [
        "[[#mem_other]]",
        "[[Shared Rule]]",
        "[[mem_other]]",
        "supersedes",
    ] {
        let mut b = base_save(
            &env.worktree_b,
            "Private B",
            &format!("private-only marker {link}"),
        );
        b.scope = Some(MemoryScope::Worktree);
        b.id = Some("mem_private".into());
        assert!(vault.save(&b)?.ok);
        if link == "supersedes" {
            vault.lock_db()?.conn().execute(
                "UPDATE records SET supersedes_id='mem_other' WHERE id='mem_private'",
                [],
            )?;
        }
        let result = vault.consolidate(&req)?;
        assert_eq!(result.retained_referenced_duplicates, 1);
        assert_eq!(result.merged_count, 0);
        assert!(!serde_json::to_string(&result)?.contains("private-only"));
        assert_eq!(vault.search(&listing(&env.worktree_a))?.items.len(), 2);
    }
    Ok(())
}

#[test]
fn publication_failures_report_committed_delete_promote_and_merge() -> TestResult {
    for operation in ["delete", "promote", "merge"] {
        let env = TestEnv::new(operation);
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let mut seed = base_save(&env.worktree_a, "Seed", "Original");
        if operation == "promote" {
            seed.scope = Some(MemoryScope::Worktree);
        }
        let row = required_item(vault.save(&seed)?.item)?;
        let path = module_file_for(vault.vault_dir(), &row.project_slug, row.module);
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        let root = listing(&env.worktree_a).project_root;
        let warning = match operation {
            "delete" => {
                let res = vault.delete(&DeleteRequest {
                    id: row.id,
                    project_root: root,
                    project_slug: None,
                })?;
                assert!(res.ok && res.markdown_pending && res.deleted == Some(true));
                assert!(vault.search(&listing(&env.worktree_a))?.items.is_empty());
                res.error
            }
            "promote" => {
                let res = vault.promote_worktree_memory(&PromoteRequest {
                    id: row.id,
                    project_root: root,
                    project_slug: None,
                })?;
                assert!(res.ok && res.markdown_pending && res.promoted);
                assert_eq!(required_item(res.item)?.scope, MemoryScope::Shared);
                assert_eq!(vault.search(&listing(&env.worktree_b))?.items.len(), 1);
                res.error
            }
            _ => {
                duplicate(&vault, &row, "mem_another")?;
                let res = vault.consolidate(&merge_request(&env.worktree_a))?;
                assert!(res.ok && res.markdown_pending && res.merged_count == 1);
                assert_eq!(vault.search(&listing(&env.worktree_a))?.items.len(), 1);
                res.error
            }
        };
        assert!(warning.is_some_and(|e| e.contains("sqlite committed, markdown pending")));
        let key = format!("{PENDING_PROJECTION_PREFIX}{}", row.project_slug);
        assert!(get_meta(vault.lock_db()?.conn(), &key)?.is_some());
        drop(vault);
        let blocked = MemoryVault::open_offline(&env.vault_dir)?;
        assert!(get_meta(blocked.lock_db()?.conn(), &key)?.is_some());
        fs::remove_dir(path)?;
        blocked.recover_all_pending_projections()?;
        assert!(get_meta(blocked.lock_db()?.conn(), &key)?.is_none());
    }
    Ok(())
}

#[test]
fn late_merge_invalidation_wins_over_previous_cached_vector_update() -> TestResult {
    let env = TestEnv::new("merge-vectors");
    let vault = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("test", 8))?;
    let mut req = base_save(
        &env.primary_repo,
        "Repeated note",
        "one two three four five six seven eight nine ten eleven twelve",
    );
    req.auto_evolve = Some(false);
    for (id, suffix) in [
        ("mem_a", ""),
        ("mem_b", " thirteen"),
        ("mem_c", " fourteen"),
    ] {
        req.id = Some(id.to_owned());
        req.content.push_str(suffix);
        assert!(vault.save(&req)?.ok);
    }
    let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
    conn.execute("DELETE FROM memory_vectors WHERE id = 'mem_c'", [])?;
    let merge = vault.consolidate(&merge_request(&env.primary_repo))?;
    assert_eq!(merge.merged_count, 2);
    assert_eq!(merge.items[0].content, req.content);
    assert_eq!(
        conn.query_row("SELECT count(*) FROM memory_vectors", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    assert_eq!(vault.indexed_vector_count(), 0);
    Ok(())
}

#[test]
fn query_embedding_is_unlocked_and_module_filter_precedes_top_k_and_recall_boost() -> TestResult {
    let env = TestEnv::new("pre-rank");
    let called = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&called);
    let mock = MockEmbedProvider::new("test", 2);
    let embed = Arc::new(ObservedEmbed {
        vault_dir: env.vault_dir.clone(),
        vault: Arc::default(),
        inner: Arc::clone(&mock),
        after_compute: move |text: &str| {
            if text == "quasar" {
                observed.store(true, Ordering::Release);
            }
            Ok(())
        },
    });
    let vault = Arc::new(MemoryVault::open(&env.vault_dir, embed.clone())?);
    *embed.vault.lock().map_err(|_| "poisoned fixture")? = Arc::downgrade(&vault);
    let mut req = base_save(&env.primary_repo, "Rule", "body");
    req.module = Some(MemoryModule::Pitfalls);
    let mut seed = required_item(vault.save(&req)?.item)?;
    let target_id = seed.id.clone();
    let query = mock.embed_one("quasar");
    let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
    run_in_immediate_tx(&conn, |conn| {
        seed.hit_count = 1_000_000;
        upsert_record(conn, &seed)?;
        put_vector(conn, &seed.id, "test", &[1., 1.], &seed.updated_at)?;
        seed.module = MemoryModule::Constraints;
        for n in 0..205 {
            seed.id = format!("mem_other_{n}");
            upsert_record(conn, &seed)?;
            put_vector(conn, &seed.id, "test", &query, &seed.updated_at)?;
        }
        Ok(())
    })?;
    let result = vault.search(&SearchRequest {
        query: Some("quasar".into()),
        module: Some("pitfalls".into()),
        limit: Some(1),
        ..listing(&env.primary_repo)
    })?;
    assert!(called.load(Ordering::Acquire));
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].id, target_id);
    assert!((result.items[0].score.ok_or("missing score")? - 1.2 / 61.0 * 1.05).abs() < 1e-10);
    Ok(())
}

#[test]
fn deferred_commit_failure_rolls_back_delete_and_releases_connection() -> TestResult {
    let env = TestEnv::new("commit-failure");
    let vault = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("test", 8))?;
    let row = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Seed", "Original"))?
            .item,
    )?;
    vault.lock_db()?.conn().execute_batch(
        "CREATE TABLE parent (id INTEGER PRIMARY KEY) STRICT;
         CREATE TABLE child (id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED) STRICT;
         CREATE TRIGGER fail_commit AFTER UPDATE OF deleted ON records WHEN NEW.deleted=1 BEGIN INSERT INTO child VALUES (1); END;"
    )?;
    let req = DeleteRequest {
        id: row.id,
        project_root: listing(&env.primary_repo).project_root,
        project_slug: None,
    };
    assert!(vault.delete(&req).is_err());
    assert!(vault.lock_db()?.conn().is_autocommit());
    assert_eq!(vault.indexed_vector_count(), 1);
    assert_eq!(vault.search(&listing(&env.primary_repo))?.items.len(), 1);
    vault
        .lock_db()?
        .conn()
        .execute_batch("DROP TRIGGER fail_commit")?;
    assert_eq!(vault.delete(&req)?.deleted, Some(true));
    Ok(())
}

#[test]
fn lock_probe_treats_unknown_pids_conservatively() {
    assert!(pid_is_alive(0));
    assert!(pid_is_alive(u32::MAX));
    assert!(pid_is_alive(std::process::id()));
}

#[test]
fn concurrent_commit_cannot_stamp_stale_vectors_with_fresh_version() -> TestResult {
    let env = TestEnv::new("snapshot");
    let vault = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("test", 4))?;
    let row = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Seed", "Original"))?
            .item,
    )?;
    let writer = Connection::open(env.vault_dir.join("index.sqlite"))?;
    let db = vault.lock_db()?;
    let tx = db.conn().unchecked_transaction()?;
    let version = crate::schema::vector_generation(&tx, &row.project_slug)?;
    assert!(vault.refresh_vector_index_if_stale(&tx, &row.project_slug)?);
    let index = VectorIndex::load_from_db(&tx)?;
    writer
        .execute("DELETE FROM memory_vectors WHERE id=?1", [&row.id])
        .map_err(sqlite_err)?;
    assert_eq!(VectorIndex::load_from_db(&tx)?.total_vectors(), 1);
    assert_eq!(vault.indexed_vector_count(), 1);
    tx.commit()?;
    assert_eq!(index.total_vectors(), 1);
    assert_ne!(
        version,
        crate::schema::vector_generation(db.conn(), &row.project_slug)?
    );
    assert!(vault.refresh_vector_index_if_stale(db.conn(), &row.project_slug)?);
    assert_eq!(vault.indexed_vector_count(), 0);
    Ok(())
}

#[test]
fn offline_hook_loads_zero_vectors_even_with_other_projects_vectors() -> TestResult {
    let env = TestEnv::new("offline-zero");
    let writer = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("test", 8))?;
    let seed = required_item(
        writer
            .save(&base_save(&env.primary_repo, "事务锁", "回滚操作"))?
            .item,
    )?;
    let other = env.root.join("other");
    fs::create_dir(&other)?;
    let mut b = required_item(writer.save(&base_save(&other, "Other", "external"))?.item)?;
    run_in_immediate_tx(writer.lock_db()?.conn(), |conn| {
        for i in 0..128 {
            b.id = format!("mem_external_{i}");
            upsert_record(conn, &b)?;
            put_vector(conn, &b.id, "test", &[1.; 128], &b.updated_at)?;
        }
        Ok(())
    })?;
    let reader = MemoryVault::open_readonly_offline(&env.vault_dir)?;
    let identity = reader.bind_identity(&env.primary_repo)?;
    assert_eq!(reader.indexed_vector_count(), 0);
    assert_eq!(reader.indexed_vector_count_for_identity(&identity)?, 1);
    assert_eq!(
        reader
            .session_start_with_identity(&identity, 20)?
            .items
            .len(),
        1
    );
    for (id, query) in [(Some(seed.id), None), (None, Some("回滚".into()))] {
        assert_eq!(
            reader
                .search_readonly_with_identity(
                    &identity,
                    &SearchRequest {
                        id,
                        query,
                        ..Default::default()
                    }
                )?
                .items
                .len(),
            1
        );
    }
    assert_eq!(reader.indexed_vector_count(), 0);
    assert!(
        reader
            .vector_index
            .read()
            .map_err(|_| "index")?
            .generations
            .is_empty()
    );
    Ok(())
}

#[test]
fn project_vector_gen_avoids_cross_project_vector_reload() -> TestResult {
    let env = TestEnv::new("project-gen");
    let writer = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("test", 4))?;
    let row = required_item(
        writer
            .save(&base_save(&env.primary_repo, "Alpha", "transaction"))?
            .item,
    )?;
    let reader = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("test", 4))?;
    let db = reader.lock_db()?;
    assert!(reader.refresh_vector_index_if_stale(db.conn(), &row.project_slug)?);
    let other = env.root.join("other");
    fs::create_dir(&other)?;
    let other = required_item(writer.save(&base_save(&other, "Beta", "transaction"))?.item)?;
    assert!(!reader.refresh_vector_index_if_stale(db.conn(), &row.project_slug)?);
    assert_eq!(reader.indexed_vector_count(), 1);
    assert!(reader.refresh_vector_index_if_stale(db.conn(), &other.project_slug)?);
    assert_eq!(reader.indexed_vector_count(), 2);
    let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
    let generation = crate::schema::vector_generation(&conn, &row.project_slug)?;
    {
        let tx = conn.unchecked_transaction()?;
        crate::schema::delete_vector(&tx, &row.id)?;
        assert_ne!(
            generation,
            crate::schema::vector_generation(&tx, &row.project_slug)?
        );
        tx.rollback()?;
    }
    assert!(!reader.refresh_vector_index_if_stale(db.conn(), &row.project_slug)?);
    crate::schema::delete_vector(&conn, &row.id)?;
    assert!(reader.refresh_vector_index_if_stale(db.conn(), &row.project_slug)?);
    assert!(!reader.refresh_vector_index_if_stale(db.conn(), &other.project_slug)?);
    assert_eq!(reader.indexed_vector_count(), 1);
    Ok(())
}

#[test]
fn cjk_single_char_bigram_symbol_search_without_like_scan_and_cross_project_bm25_isolated()
-> TestResult {
    let env = TestEnv::new("cjk-bm25");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let seed = required_item(
        vault
            .save(&base_save(
                &env.primary_repo,
                "数据库事务锁",
                "回滚发布 src/store.rs E_BUSY foo::bar",
            ))?
            .item,
    )?;
    let mut row = seed.clone();
    row.id = "mem_drift".into();
    row.title = "配置漂移检测".into();
    row.content = "漂移检测 回到 滚动".into();
    upsert_record(vault.lock_db()?.conn(), &row)?;
    let search = |q: &str| {
        vault.search_readonly(&SearchRequest {
            query: Some(q.into()),
            ..listing(&env.primary_repo)
        })
    };
    for q in ["锁", "回滚", "src/store.rs", "E_BUSY", "::", "foo::bar"] {
        let result = search(q)?;
        assert_eq!(result.items.len(), 1, "{q}");
        assert_eq!(result.items[0].id, seed.id);
    }
    assert_eq!(search("漂移检测")?.items[0].id, row.id);
    let before = search("回滚 漂移")?;
    assert_eq!(before.items.len(), 2);
    let other = env.root.join("other");
    fs::create_dir(&other)?;
    let mut b = required_item(vault.save(&base_save(&other, "Noise", "unrelated"))?.item)?;
    b.content = "回滚 回滚 回滚".into();
    run_in_immediate_tx(vault.lock_db()?.conn(), |conn| {
        for i in 0..100 {
            b.id = format!("mem_noise_{i}");
            upsert_record(conn, &b)?;
        }
        Ok(())
    })?;
    assert_eq!(before, search("回滚 漂移")?);
    Ok(())
}

#[test]
fn unicode61_terms_are_bounded_ascii_and_escape_literal_encodings() {
    use crate::lexical::terms;

    let ascii = "a".repeat(1024);
    let long = "b".repeat(1025);
    let unicode = "é".repeat(256);
    let sample = format!("锁 回滚 𬀀 café ⓐ src/a.rs E_TIMEOUT {ascii} {long} {unicode}");
    for query in [true, false] {
        let tokens = terms(&sample, query);
        assert!(tokens.contains(&ascii));
        for token in &tokens {
            assert!((1..=1024).contains(&token.len()));
            assert!(
                token
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            );
        }
    }
    for word in ["锁", "回滚", "𬀀", "café", "ⓐ"] {
        let encoded = terms(word, true);
        assert_eq!(encoded.len(), 1);
        assert!(encoded[0].starts_with('u'));
        assert_ne!(terms(&encoded[0], true), encoded);
    }
    for word in ["src/a.rs", "E_TIMEOUT", &long, &unicode] {
        let digest = format!("x{}", t3_core::sha256_hex(word.to_lowercase().as_bytes()));
        assert!(terms(word, true).contains(&digest));
        assert!(!terms(&digest, true).contains(&digest));
    }
}

#[test]
fn unicode61_mixed_separator_and_new_ideograph_match_only_their_document() -> TestResult {
    let env = TestEnv::new("unicode61-phrases");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let row = required_item(
        vault
            .save(&base_save(
                &env.primary_repo,
                "rust sqlite",
                "𬀀 café src/a.rs E_TIMEOUT",
            ))?
            .item,
    )?;
    let mut other = row.clone();
    other.id = "mem_noise".into();
    other.title = "unrelated".into();
    other.content = "cafe 𬀁".into();
    upsert_record(vault.lock_db()?.conn(), &other)?;
    for q in [
        "rust・sqlite",
        "rust゠sqlite",
        "𬀀",
        "café",
        "src/a.rs",
        "E_TIMEOUT",
    ] {
        let result = vault.search_readonly(&SearchRequest {
            query: Some(q.into()),
            ..listing(&env.primary_repo)
        })?;
        assert_eq!(result.items.len(), 1, "{q}");
        assert_eq!(result.items[0].id, row.id, "{q}");
    }
    Ok(())
}

#[test]
fn unicode61_punctuation_has_no_lexical_hits_but_keeps_vector_recall() -> TestResult {
    let env = TestEnv::new("unicode61-vector");
    let mock = MockEmbedProvider::new("test", 8);
    let vault = MemoryVault::open(&env.vault_dir, mock.clone())?;
    let row = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Vector target", "・ ゠ ..."))?
            .item,
    )?;
    put_vector(
        vault.lock_db()?.conn(),
        &row.id,
        "test",
        &mock.embed_one("..."),
        &row.updated_at,
    )?;
    let offline = MemoryVault::open_readonly_offline(&env.vault_dir)?;
    for q in ["・", "゠", "..."] {
        let req = SearchRequest {
            query: Some(q.into()),
            min_cosine: Some(0.99),
            ..listing(&env.primary_repo)
        };
        assert!(offline.search_readonly(&req)?.items.is_empty(), "{q}");
        assert!(crate::lexical::terms(q, true).is_empty(), "{q}");
        let result = vault.search(&req)?;
        assert_eq!(result.items.len(), 1, "{q}");
        assert_eq!(result.items[0].id, row.id, "{q}");
    }
    Ok(())
}

#[test]
fn unicode61_v2_readonly_fallback_then_writable_rebuild() -> TestResult {
    let env = TestEnv::new("unicode61-v2");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let row = required_item(
        vault
            .save(&base_save(&env.primary_repo, "旧索引", "𬀀"))?
            .item,
    )?;
    {
        let db = vault.lock_db()?;
        put_meta(db.conn(), "lexical_version", "2")?;
        db.conn().execute(
            "UPDATE memories_fts SET content='旧 旧索 索 索引 引 𬀀'",
            [],
        )?;
    }
    drop(vault);
    let req = SearchRequest {
        query: Some("𬀀".into()),
        ..listing(&env.primary_repo)
    };
    let ro = MemoryVault::open_readonly_offline(&env.vault_dir)?;
    assert_eq!(ro.search_readonly(&req)?.items[0].id, row.id);
    assert_eq!(
        get_meta(ro.lock_db()?.conn(), "lexical_version")?.as_deref(),
        Some("2")
    );
    drop(ro);
    for _ in 0..2 {
        let upgraded = MemoryVault::open_offline(&env.vault_dir)?;
        assert_eq!(
            get_meta(upgraded.lock_db()?.conn(), "lexical_version")?.as_deref(),
            Some("4")
        );
        let result = upgraded.search(&req)?;
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].id, row.id);
    }
    Ok(())
}

#[test]
fn legacy_readonly_lexical_fallback_and_idempotent_writable_backfill() -> TestResult {
    let env = TestEnv::new("lexical-migration");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let row = required_item(
        vault
            .save(&base_save(&env.primary_repo, "事务锁", "执行回滚操作"))?
            .item,
    )?;
    vault.lock_db()?.conn().execute_batch("DELETE FROM meta WHERE key='lexical_version'; DELETE FROM memories_fts; DELETE FROM memories_fts_map;")?;
    drop(vault);
    let req = SearchRequest {
        query: Some("回滚".into()),
        ..listing(&env.primary_repo)
    };
    let ro = MemoryVault::open_readonly_offline(&env.vault_dir)?;
    assert_eq!(ro.search_readonly(&req)?.items[0].id, row.id);
    assert!(!crate::schema::lexical_index_ready(ro.lock_db()?.conn())?);
    drop(ro);
    for _ in 0..2 {
        let upgraded = MemoryVault::open_offline(&env.vault_dir)?;
        assert!(crate::schema::lexical_index_ready(
            upgraded.lock_db()?.conn()
        )?);
        assert_eq!(upgraded.search(&req)?.items.len(), 1);
    }
    Ok(())
}

#[test]
fn exact_consolidate_linear_hash_grouping_parity() -> TestResult {
    let env = TestEnv::new("exact-linear");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let seed = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Exact", "one\ntwo"))?
            .item,
    )?;
    let mut row = seed.clone();
    row.content = "one\r\ntwo".into();
    run_in_immediate_tx(vault.lock_db()?.conn(), |conn| {
        for i in 0..119 {
            row.id = format!("mem_duplicate_{i:03}");
            upsert_record(conn, &row)?;
        }
        row.branch_name = "different".into();
        row.id = "mem_other_branch".into();
        upsert_record(conn, &row)?;
        row.branch_name = seed.branch_name.clone();
        row.id = "mem_core".into();
        row.tags = vec!["core".into()];
        upsert_record(conn, &row)
    })?;
    let req = ConsolidateRequest {
        exact_only: Some(true),
        dry_run: Some(true),
        ..merge_request(&env.primary_repo)
    };
    let plan = vault.consolidate(&req)?;
    // A keeper has room for five two-revision merges.
    assert_eq!(plan.pairs.len(), 100);
    let mut removed = std::collections::HashSet::new();
    for pair in plan.pairs {
        assert!(removed.insert(pair.merge_id.clone()));
        assert!(!removed.contains(&pair.id));
        assert_ne!(pair.merge_id, "mem_other_branch");
        assert_ne!(pair.merge_id, "mem_core");
        assert!(pair.cosine.is_none());
    }
    let result = vault.consolidate(&ConsolidateRequest {
        dry_run: Some(false),
        ..req
    })?;
    assert_eq!(result.merged_count, 100);
    assert_eq!(vault.search(&listing(&env.primary_repo))?.items.len(), 22);
    Ok(())
}
