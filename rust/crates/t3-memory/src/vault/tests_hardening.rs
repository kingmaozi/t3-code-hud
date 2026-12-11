//! Secret-branch gates, outbox self-healing, stale vector invalidation, and vault backup tests.

use super::tests_harness::{TestEnv, TestResult, base_save, required_item, rollback_to_first};
use super::*;
use crate::embed_client::{EmbedBatch, EmbedHealth, EmbedProvider};
use crate::markdown::module_file_for;
use crate::schema::get_meta;
use rusqlite::{Connection, params};
use t3_protocol::memory::{MemoryModule, SearchRequest};

#[test]
fn save_rejects_secret_branch_names_from_the_request_git_and_existing_record() -> TestResult {
    let env = TestEnv::new("save-secret-branch");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let mut request = base_save(&env.primary_repo, "Seed", "Safe body");
    let github = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
    let openai = "sk-1234567890abcdef";
    for secret in [github, openai] {
        request.branch_name = Some(format!("feature/{secret}"));
        assert!(matches!(
            vault.save(&request),
            Err(T3Error::SecretDetected { .. })
        ));
    }
    request.branch_name = None;
    let head_path = env.primary_repo.join(".git/HEAD");
    fs::write(&head_path, format!("ref: refs/heads/feature/{github}\n"))?;
    assert!(matches!(
        vault.save(&request),
        Err(T3Error::SecretDetected { .. })
    ));
    let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row
            .get::<_, u32>(0))?,
        0
    );

    fs::write(&head_path, "ref: refs/heads/main\n")?;
    let saved = required_item(vault.save(&request)?.item)?;
    conn.execute(
        "UPDATE memories SET branch_name = ?1 WHERE id = ?2",
        params![openai, saved.id],
    )?;
    fs::write(head_path, "ref: refs/tags/fixture\n")?;
    assert!(
        vault
            .bind_identity(&env.primary_repo)?
            .worktree()
            .branch_name
            .is_empty()
    );
    request.id = Some(saved.id.clone());
    request.content = "Updated body".to_owned();
    assert!(matches!(
        vault.save(&request),
        Err(T3Error::SecretDetected { .. })
    ));
    assert_eq!(
        conn.query_row(
            "SELECT content FROM memories WHERE id = ?1",
            [&saved.id],
            |row| row.get::<_, String>(0),
        )?,
        saved.content
    );
    Ok(())
}

#[test]
fn rollback_rejects_legacy_secret_branches_on_the_record_and_its_history() -> TestResult {
    let env = TestEnv::new("rollback-secret-branch");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let original = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Seed", "First body"))?
            .item,
    )?;
    let mut edit = base_save(&env.primary_repo, "Seed", "Second body");
    edit.id = Some(original.id.clone());
    assert_eq!(required_item(vault.save(&edit)?.item)?.version, 2);
    let rollback = rollback_to_first(&env, &original.id);
    let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
    let secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
    conn.execute(
        "UPDATE memories SET branch_name = ?1 WHERE id = ?2",
        params![secret, original.id],
    )?;
    assert!(matches!(
        vault.rollback(&rollback),
        Err(T3Error::SecretDetected { .. })
    ));
    conn.execute(
        "UPDATE memories SET branch_name = 'main', history_json = json_set(history_json, '$[0].branch_name', ?1)
         WHERE id = ?2",
        params![secret, original.id],
    )?;
    assert!(matches!(
        vault.rollback(&rollback),
        Err(T3Error::SecretDetected { .. })
    ));
    assert_eq!(
        conn.query_row(
            "SELECT version FROM memories WHERE id = ?1",
            [&original.id],
            |row| row.get::<_, u32>(0),
        )?,
        2
    );
    Ok(())
}

#[test]
fn markdown_sync_rejects_secret_branch_metadata_before_writing_any_rows() -> TestResult {
    let env = TestEnv::new("markdown-secret-branch");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;
    let original = required_item(
        vault
            .save(&base_save(&env.primary_repo, "Seed", "First body"))?
            .item,
    )?;
    let md_path = module_file_for(
        &env.vault_dir,
        &original.project_slug,
        MemoryModule::Constraints,
    );
    let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
    let secret = "sk-1234567890abcdef";
    for history_only in [false, true] {
        let marker = serde_json::json!({
            "branch": if history_only { "main" } else { secret },
            "history": [{ "version": 1, "branchName": if history_only { secret } else { "main" } }]
        });
        fs::write(
            &md_path,
            format!("## Forged Rule\n<!-- mem:{marker} -->\nClean body\n"),
        )?;
        assert!(matches!(
            vault.sync_from_markdown_if_changed(&env.primary_repo, None),
            Err(T3Error::SecretDetected { .. })
        ));
        let rows: Vec<String> = conn
            .prepare("SELECT id FROM memories")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        assert_eq!(rows, std::slice::from_ref(&original.id));
    }
    Ok(())
}

#[test]
fn nit_3_markdown_publish_failure_returns_markdown_pending_and_self_heals_on_reopen() {
    let env = TestEnv::new("nit-3-md-pending");
    let slug: String;
    let pending_id: String;

    {
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();
        let identity = vault.bind_identity(&env.primary_repo).unwrap();

        // Seed initial record so project directory exists.
        let seed = vault
            .save_detailed_with_identity(
                &identity,
                &base_save(&env.primary_repo, "Seed Rule", "Initial safe content."),
                SaveOptions::default(),
            )
            .unwrap();
        assert!(seed.response.ok && seed.saved && !seed.markdown_pending);
        slug = seed.response.item.unwrap().project_slug;

        // Replace `constraints.md` with a non-empty directory so Markdown projection fails
        // deterministically after SQLite COMMIT while read-only sync pre-check skips it.
        let md_path = module_file_for(vault.vault_dir(), &slug, MemoryModule::Constraints);
        fs::remove_file(&md_path).unwrap();
        fs::create_dir_all(&md_path).unwrap();
        fs::write(md_path.join("blocker"), b"block atomic rename").unwrap();

        let mut req2 = base_save(
            &env.primary_repo,
            "Committed Pending Rule",
            "Committed in SQLite while Markdown publication fails.",
        );
        req2.auto_evolve = Some(false);
        let detailed = vault
            .save_detailed_with_identity(&identity, &req2, SaveOptions::default())
            .unwrap();
        assert!(detailed.response.ok);
        assert!(detailed.saved);
        assert!(detailed.markdown_pending);
        assert!(
            detailed
                .response
                .error
                .as_deref()
                .is_some_and(|e| e.contains("sqlite committed, markdown pending publication")),
            "unexpected publish warning: {:?}",
            detailed.response.error
        );
        pending_id = detailed.response.item.unwrap().id;

        // Outbox marker MUST remain intact in SQLite `meta`.
        let db = vault.lock_db().unwrap();
        assert!(
            get_meta(db.conn(), &format!("{PENDING_PROJECTION_PREFIX}{slug}"))
                .unwrap()
                .is_some()
        );
    }

    // Remove the blocking directory and reopen vault -> startup MUST self-heal outbox!
    let md_path = module_file_for(&env.vault_dir, &slug, MemoryModule::Constraints);
    fs::remove_dir_all(&md_path).unwrap();

    let reopened = MemoryVault::open_offline(&env.vault_dir).unwrap();
    assert!(md_path.is_file());
    let md_text = fs::read_to_string(&md_path).unwrap();
    assert!(md_text.contains(&pending_id));
    assert!(md_text.contains("Committed Pending Rule"));

    let index_text =
        fs::read_to_string(project_dir_for(reopened.vault_dir(), &slug).join("INDEX.md")).unwrap();
    assert!(index_text.contains("Committed Pending Rule"));

    let db = reopened.lock_db().unwrap();
    assert!(
        get_meta(db.conn(), &format!("{PENDING_PROJECTION_PREFIX}{slug}"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn nit_4_embed_failure_on_content_update_deletes_stale_sqlite_vector_for_cross_process_refresh() {
    use std::sync::atomic::AtomicBool;

    struct ToggleEmbed {
        fail_embed: AtomicBool,
    }

    impl EmbedProvider for ToggleEmbed {
        fn embed(&self, texts: &[String], _input_type: Option<&str>) -> T3Result<EmbedBatch> {
            if self.fail_embed.load(Ordering::SeqCst) {
                return Err(T3Error::Other("simulated embed outage".to_owned()));
            }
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
                model_id: Some("toggle-model-v1".to_owned()),
            })
        }

        fn health(&self) -> Option<EmbedHealth> {
            Some(EmbedHealth {
                model_id: Some("toggle-model-v1".to_owned()),
                dim: Some(4),
            })
        }
    }

    let env = TestEnv::new("nit-4-stale-vec");
    let embed = Arc::new(ToggleEmbed {
        fail_embed: AtomicBool::new(false),
    });
    let vault_a = MemoryVault::open(&env.vault_dir, embed.clone()).unwrap();
    let vault_b = MemoryVault::open(&env.vault_dir, embed.clone()).unwrap();

    // 1. Save record via vault_b while embedding works.
    let saved = vault_b
        .save(&base_save(
            &env.primary_repo,
            "Quantum Cache",
            "Special quantum semantic entry",
        ))
        .unwrap()
        .item
        .unwrap();

    // vault_a caches the old vector via PRAGMA data_version refresh.
    let initial_hits = vault_a
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            query: Some("quantum".to_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(initial_hits.items.len(), 1);
    assert_eq!(vault_a.indexed_vector_count(), 1);

    // 2. Simulate embed outage and update the record's content via vault_b.
    embed.fail_embed.store(true, Ordering::SeqCst);
    let mut update = base_save(
        &env.primary_repo,
        "Ordinary Note",
        "Completely unrelated plain text after update",
    );
    update.id = Some(saved.id.clone());
    let updated = vault_b.save(&update).unwrap();
    assert!(updated.ok);
    assert_eq!(vault_b.indexed_vector_count(), 0);

    // SQLite `memory_vectors` MUST have zero rows for the updated ID!
    {
        let db = vault_b.lock_db().unwrap();
        let vec_count: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM memory_vectors WHERE id = ?1",
                params![&saved.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(vec_count, 0);
    }

    // 3. Re-enable embed provider for query encoding on vault_a; PRAGMA data_version refresh
    //    MUST drop the stale vector and NEVER resurrect the old "quantum" hit!
    embed.fail_embed.store(false, Ordering::SeqCst);
    let after_hits = vault_a
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            query: Some("quantum".to_owned()),
            min_cosine: Some(0.5),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(vault_a.indexed_vector_count(), 0);
    assert!(
        after_hits.items.is_empty(),
        "stale vector must never resurrect across processes: {:?}",
        after_hits.items
    );
}

#[test]
fn nit_5_secret_gate_blocks_secrets_in_kind_and_agent_fields() {
    let env = TestEnv::new("nit-5-secret-fields");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    let mut bad_kind = base_save(
        &env.primary_repo,
        "Clean Title",
        "Completely clean body content.",
    );
    bad_kind.kind = Some("api_key=sk-1234567890abcdef".to_owned());
    assert!(matches!(
        vault.save(&bad_kind),
        Err(T3Error::SecretDetected { .. })
    ));

    let mut bad_agent = base_save(
        &env.primary_repo,
        "Clean Title",
        "Completely clean body content.",
    );
    bad_agent.agent = Some("ghp_1234567890abcdefghijklmnopqrstuvwxyz".to_owned());
    assert!(matches!(
        vault.save(&bad_agent),
        Err(T3Error::SecretDetected { .. })
    ));

    let listed = vault
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert!(listed.items.is_empty());
}

#[test]
fn memory_vault_backup_vacuum_into_creates_valid_backup_and_rejects_symlinks_and_readonly()
-> TestResult {
    let env = TestEnv::new("vault-backup");
    let vault = MemoryVault::open_offline(&env.vault_dir)?;

    let saved = vault.save(&base_save(
        &env.primary_repo,
        "Backup Verification Rule",
        "Verify VACUUM INTO preserves all committed memory rows and passes integrity_check.",
    ))?;
    assert!(saved.ok);

    let dest = env.root.join("backups").join("vault-snapshot.sqlite");
    let receipt = vault.backup_vacuum_into(&dest)?;
    assert!(receipt.id.starts_with("bak_"));
    assert!(receipt.size_bytes > 0);
    assert_eq!(receipt.sha256.len(), 64);

    let backup_conn = Connection::open(&receipt.backup_path)?;
    let integrity: String = backup_conn.query_row("PRAGMA integrity_check;", [], |r| r.get(0))?;
    assert_eq!(integrity, "ok");

    let count: i64 = backup_conn.query_row(
        "SELECT COUNT(*) FROM memories WHERE title = 'Backup Verification Rule'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 1);

    // Reject read-only MemoryVault backup attempts.
    let ro_vault = MemoryVault::open_readonly_offline(&env.vault_dir)?;
    assert!(
        ro_vault
            .backup_vacuum_into(&env.root.join("backups").join("ro-fail.sqlite"))
            .is_err()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_dest = env.root.join("backups").join("sym-target.sqlite");
        symlink(env.root.join("escaped.sqlite"), &sym_dest)?;
        assert!(matches!(
            vault.backup_vacuum_into(&sym_dest),
            Err(T3Error::SymlinkEscape { .. })
        ));
    }

    Ok(())
}
