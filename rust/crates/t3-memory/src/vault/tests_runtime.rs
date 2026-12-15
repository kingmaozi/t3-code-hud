//! Cross-process refresh, strict read-only mode, lock discipline, and CAS embedding tests.

use super::helpers::embedding_text;
use super::tests_harness::{
    MockEmbedProvider, ObservedEmbed, TestEnv, TestResult, base_save, merge_requests,
    required_item, rollback_to_first,
};
use super::*;
use crate::embed_client::{EmbedBatch, EmbedHealth, EmbedProvider};
use crate::markdown::module_file_for;
use crate::schema::{delete_record_by_id, get_meta, put_vector, sqlite_err};
use crate::time::now_iso;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::sync::atomic::AtomicBool;
use t3_protocol::memory::{MemoryModule, SearchRequest};

#[test]
fn p1_13_14_15_cross_process_data_version_refresh_actual_model_tag_and_reindex_errors() {
    struct DivergentModelEmbed {
        health_model: Mutex<String>,
        actual_model: String,
    }

    impl EmbedProvider for DivergentModelEmbed {
        fn embed(&self, texts: &[String], _input_type: Option<&str>) -> T3Result<EmbedBatch> {
            Ok(EmbedBatch {
                vectors: texts
                    .iter()
                    .map(|t| {
                        if t.contains("quantum") {
                            vec![1.0, 0.0, 0.0, 0.0]
                        } else {
                            vec![0.0, 1.0, 0.0, 0.0]
                        }
                    })
                    .collect(),
                model_id: Some(self.actual_model.clone()),
            })
        }

        fn health(&self) -> Option<EmbedHealth> {
            let m = self.health_model.lock().ok()?.clone();
            Some(EmbedHealth {
                model_id: Some(m),
                dim: Some(4),
            })
        }
    }

    let env = TestEnv::new("p1-14-dv");
    let embed = Arc::new(DivergentModelEmbed {
        health_model: Mutex::new("health-reported-model".to_owned()),
        actual_model: "actual-response-model".to_owned(),
    });

    let vault_a = MemoryVault::open(&env.vault_dir, embed.clone()).unwrap();
    let vault_b = MemoryVault::open(&env.vault_dir, embed).unwrap();

    // Save via vault_b (simulating another process writing to index.sqlite).
    let saved = vault_b
        .save(&base_save(
            &env.primary_repo,
            "Quantum Cache",
            "Special quantum semantic entry",
        ))
        .unwrap()
        .item
        .unwrap();

    // 1. Actual response model_id MUST be persisted in memory_vectors (not health-reported fallback).
    {
        let db = vault_b.lock_db().unwrap();
        let stored_model: String = db
            .conn()
            .query_row(
                "SELECT model_id FROM memory_vectors WHERE id = ?1",
                params![saved.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored_model, "actual-response-model");
    }

    // 2. vault_a started with 0 vectors; searching on vault_a detects PRAGMA data_version bump
    //    and reloads VectorIndex automatically so semantic search succeeds!
    assert_eq!(vault_a.indexed_vector_count(), 0);
    let found = vault_a
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            query: Some("quantum".to_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].id, saved.id);
    assert_eq!(vault_a.indexed_vector_count(), 1);

    // 3. Reindex with offline/failing provider MUST NOT return silent ok: true!
    let offline_vault = MemoryVault::open_offline(&env.vault_dir).unwrap();
    let reindex = offline_vault
        .reindex_vectors(&ReindexRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            target_model_id: Some("offline-target-model".to_owned()),
            ..ReindexRequest::default()
        })
        .unwrap();
    assert!(!reindex.ok);
    assert!(reindex.degraded);
    assert_eq!(reindex.queued, 1);
    assert_eq!(reindex.failed_count, 1);
    assert!(reindex.error.is_some());
}

#[test]
fn p1_20_open_readonly_and_search_readonly_create_zero_files_and_perform_zero_writes() {
    let env = TestEnv::new("p1-20-ro");
    let saved_id: String;
    {
        let rw = MemoryVault::open_offline(&env.vault_dir).unwrap();
        saved_id = rw
            .save(&base_save(
                &env.primary_repo,
                "Readonly Target",
                "Visible in silent hook readonly mode.",
            ))
            .unwrap()
            .item
            .unwrap()
            .id;
    }

    // Remove `_state` directory completely to prove `open_readonly` + `search_readonly`
    // NEVER recreate `_state` or any lock file!
    let state_dir = env.vault_dir.join("_state");
    fs::remove_dir_all(&state_dir).unwrap();
    assert!(!state_dir.exists());

    let ro = MemoryVault::open_readonly_offline(&env.vault_dir).unwrap();
    assert!(ro.is_read_only());
    assert!(!state_dir.exists());

    // Even with track_hits=true and track_read=true, search_readonly executes ZERO SQLite writes!
    let res = ro
        .search_readonly(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            id: Some(saved_id),
            track_hits: Some(true),
            track_read: Some(true),
            ..SearchRequest::default()
        })
        .unwrap();
    assert!(res.ok);
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].hit_count, 0);
    assert!(!state_dir.exists());

    // Micro-index and consolidate(dry_run=true) also work 100% read-only.
    let micro = ro
        .build_micro_index(&MicroIndexRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            ..MicroIndexRequest::default()
        })
        .unwrap();
    assert!(micro.ok && !micro.empty);
    assert!(!state_dir.exists());

    let dry = ro
        .consolidate(&ConsolidateRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            dry_run: Some(true),
            ..ConsolidateRequest::default()
        })
        .unwrap();
    assert!(dry.ok && dry.dry_run);
    assert!(!state_dir.exists());

    // Any write call on a read-only vault MUST fail without creating `_state`.
    assert!(
        ro.save(&base_save(&env.primary_repo, "Nope", "Readonly"))
            .is_err()
    );
    assert!(!state_dir.exists());
}

#[test]
fn nit_2_precompute_embed_runs_before_write_locks_and_merged_reembed_runs_after_unlock()
-> TestResult {
    let env = TestEnv::new("nit-2-preembed");
    let (seed, incoming) = merge_requests(&env);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let embed = Arc::new(ObservedEmbed {
        vault_dir: env.vault_dir.clone(),
        vault: Arc::default(),
        inner: MockEmbedProvider::new("mock-lock-check", 8),
        after_compute: move |text: &str| {
            observed
                .lock()
                .map_err(|_| T3Error::Other("test calls poisoned".to_owned()))?
                .push(text.to_owned());
            Ok(())
        },
    });
    let vault = MemoryVault::open(&env.vault_dir, embed)?;
    let identity = vault.bind_identity(&env.primary_repo)?;
    let r1 = vault.save_detailed_with_identity(&identity, &seed, SaveOptions::default())?;
    assert!(r1.response.ok && r1.saved && !r1.markdown_pending);
    assert_eq!(vault.indexed_vector_count(), 1);

    let r2 = vault.save_detailed_with_identity(&identity, &incoming, SaveOptions::default())?;
    assert!(r2.response.ok && r2.saved);
    assert_eq!(r2.response.action.as_deref(), Some("merged"));
    let item = required_item(r2.response.item)?;
    assert_eq!(item.title, seed.title);
    assert_eq!(item.content, incoming.content);
    assert_eq!(
        *calls
            .lock()
            .map_err(|_| std::io::Error::other("test calls poisoned"))?,
        [
            embedding_text(&seed.title, &seed.content),
            embedding_text(&incoming.title, &incoming.content),
            embedding_text(&seed.title, &incoming.content),
        ]
    );
    assert_eq!(vault.indexed_vector_count(), 1);
    Ok(())
}

#[test]
fn merged_embedding_cas_skips_a_concurrent_version_change_or_delete() -> TestResult {
    for deleted in [false, true] {
        let env = TestEnv::new("merged-embed-cas");
        let (seed, incoming) = merge_requests(&env);
        let final_text = embedding_text(&seed.title, &incoming.content);
        let db_path = env.vault_dir.join("index.sqlite");
        let other_path = db_path.clone();
        let title = seed.title.clone();
        let ran = Arc::new(AtomicBool::new(false));
        let mutation_ran = Arc::clone(&ran);
        let embed = Arc::new(ObservedEmbed {
            vault_dir: env.vault_dir.clone(),
            vault: Arc::default(),
            inner: MockEmbedProvider::new("merge-model", 8),
            after_compute: move |text: &str| {
                if text != final_text {
                    return Ok(());
                }
                let mut conn = Connection::open(&other_path).map_err(sqlite_err)?;
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(sqlite_err)?;
                let id: String = tx
                    .query_row(
                        "SELECT id FROM memories WHERE title = ?1",
                        [&title],
                        |row| row.get(0),
                    )
                    .map_err(sqlite_err)?;
                if deleted {
                    delete_record_by_id(&tx, &id)?;
                } else {
                    // Keep identical text and hash to catch a comparison missing version.
                    tx.execute(
                        "UPDATE memories SET version = version + 1 WHERE id = ?1",
                        [&id],
                    )
                    .map_err(sqlite_err)?;
                    put_vector(&tx, &id, "concurrent-model", &[1.0, 0.0], &now_iso())?;
                }
                tx.commit().map_err(sqlite_err)?;
                mutation_ran.store(true, Ordering::SeqCst);
                Ok(())
            },
        });
        let vault = MemoryVault::open(&env.vault_dir, embed)?;
        assert!(vault.save(&seed)?.ok);
        let merged = vault.save(&incoming)?;
        assert_eq!(merged.action.as_deref(), Some("merged"));
        let item = required_item(merged.item)?;
        assert!(ran.load(Ordering::SeqCst));
        assert_eq!(vault.indexed_vector_count(), 0);
        let other = Connection::open(&db_path)?;
        let version: Option<u32> = other
            .query_row(
                "SELECT version FROM memories WHERE id = ?1",
                [&item.id],
                |row| row.get(0),
            )
            .optional()?;
        let model: Option<String> = other
            .query_row(
                "SELECT model_id FROM memory_vectors WHERE id = ?1",
                [&item.id],
                |row| row.get(0),
            )
            .optional()?;
        assert_eq!(version, (!deleted).then_some(item.version + 1));
        assert_eq!(model.as_deref(), (!deleted).then_some("concurrent-model"));
    }
    Ok(())
}

#[test]
fn precomputed_vector_failure_rolls_back_the_record_update() -> TestResult {
    let env = TestEnv::new("save-atomic-vector");
    let vault = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("save-model", 8))?;
    let original = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Seed", "First body"))?
            .item,
    )?;
    let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
    conn.execute_batch(
        "CREATE TRIGGER reject_vector BEFORE INSERT ON memory_vectors
         BEGIN SELECT RAISE(ABORT, 'test vector write failure'); END;",
    )?;
    let mut update = base_save(&env.primary_repo, "Seed", "Different body");
    update.id = Some(original.id.clone());
    assert!(vault.save(&update).is_err());

    let (version, content): (u32, String) = conn.query_row(
        "SELECT version, content FROM memories WHERE id = ?1",
        [&original.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!((version, content), (original.version, original.content));
    assert!(
        get_meta(
            &conn,
            &format!("{PENDING_PROJECTION_PREFIX}{}", original.project_slug)
        )?
        .is_none()
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM memory_vectors WHERE id = ?1",
            [&original.id],
            |row| row.get::<_, u32>(0),
        )?,
        1
    );
    assert_eq!(vault.indexed_vector_count(), 1);
    Ok(())
}

#[test]
fn rollback_reports_pending_markdown_and_reembeds_after_releasing_all_locks() -> TestResult {
    let env = TestEnv::new("rollback-pending");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let weak_vault = Arc::new(Mutex::new(std::sync::Weak::new()));
    let embed = Arc::new(ObservedEmbed {
        vault_dir: env.vault_dir.clone(),
        vault: Arc::clone(&weak_vault),
        inner: MockEmbedProvider::new("rollback-model", 8),
        after_compute: move |text: &str| {
            observed
                .lock()
                .map_err(|_| T3Error::Other("test calls poisoned".to_owned()))?
                .push(text.to_owned());
            Ok(())
        },
    });
    let vault = Arc::new(MemoryVault::open(&env.vault_dir, embed)?);
    *weak_vault
        .lock()
        .map_err(|_| std::io::Error::other("test vault reference poisoned"))? =
        Arc::downgrade(&vault);
    let original = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Seed", "Original body"))?
            .item,
    )?;
    let mut edit = base_save(&env.primary_repo, "Seed", "New body");
    edit.id = Some(original.id.clone());
    assert_eq!(required_item(vault.save(&edit)?.item)?.version, 2);
    calls
        .lock()
        .map_err(|_| std::io::Error::other("test calls poisoned"))?
        .clear();

    let md_path = module_file_for(
        &env.vault_dir,
        &original.project_slug,
        MemoryModule::Constraints,
    );
    fs::remove_file(&md_path)?;
    fs::create_dir(&md_path)?;
    fs::write(md_path.join("blocker"), b"block atomic rename")?;
    let rollback = vault.rollback(&rollback_to_first(&env, &original.id))?;
    assert!(rollback.ok);
    assert!(rollback.markdown_pending);
    assert!(
        rollback
            .error
            .as_deref()
            .is_some_and(|err| err.contains("sqlite committed, markdown pending publication"))
    );
    let wire = serde_json::to_value(&rollback)?;
    assert_eq!(wire["markdownPending"], true);
    assert!(
        !serde_json::from_value::<RollbackResponse>(serde_json::json!({"ok": true}))?
            .markdown_pending
    );
    let restored = required_item(rollback.item)?;
    assert_eq!(restored.version, 3);
    assert_eq!(restored.content, original.content);
    assert_eq!(
        *calls
            .lock()
            .map_err(|_| std::io::Error::other("test calls poisoned"))?,
        [embedding_text(&original.title, &original.content)]
    );
    assert_eq!(vault.indexed_vector_count(), 1);

    let outbox_key = format!("{PENDING_PROJECTION_PREFIX}{}", original.project_slug);
    assert!(get_meta(vault.lock_db()?.conn(), &outbox_key)?.is_some());
    drop(vault);
    fs::remove_dir_all(&md_path)?;
    let reopened = MemoryVault::open_offline(&env.vault_dir)?;
    let markdown = fs::read_to_string(&md_path)?;
    assert!(markdown.contains("Original body"));
    let db = reopened.lock_db()?;
    assert!(get_meta(db.conn(), &outbox_key)?.is_none());
    assert_eq!(
        db.conn().query_row(
            "SELECT version FROM memories WHERE id = ?1",
            [&original.id],
            |row| row.get::<_, u32>(0),
        )?,
        3
    );
    Ok(())
}

#[test]
fn model_sync_waits_for_busy_reindex_but_explicit_rpc_returns_immediately() -> TestResult {
    let env = TestEnv::new("switch-reindex");
    let old = MemoryVault::open_offline(&env.vault_dir)?;
    old.save(&base_save(
        &env.primary_repo,
        "Reindex coordination",
        "Queue this project for model synchronization.",
    ))?;
    drop(old);
    let vault = Arc::new(MemoryVault::open(
        &env.vault_dir,
        MockEmbedProvider::new("test/new", 4),
    )?);
    let id = vault.bind_identity(&env.primary_repo)?;
    let req = ReindexRequest {
        project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
        target_model_id: Some("test/new".into()),
        ..Default::default()
    };
    let lock = vault
        .reindexing
        .lock()
        .map_err(|_| std::io::Error::other("reindex lock"))?;
    assert!(vault.reindex_vectors(&req)?.already_reindexing);
    let worker = Arc::clone(&vault);
    let (tx, rx) = std::sync::mpsc::channel();
    let sync = std::thread::spawn(move || {
        let _ = tx.send(());
        worker.force_model_sync(&id, &req)
    });
    rx.recv_timeout(Duration::from_secs(2))?;
    assert!(!sync.is_finished());
    drop(lock);
    let result = sync
        .join()
        .map_err(|_| std::io::Error::other("worker failed"))??;
    assert!(result.ok && !result.already_reindexing);
    assert_eq!(result.indexed, 1);
    Ok(())
}
