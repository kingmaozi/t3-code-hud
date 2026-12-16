//! Core CRUD, worktree isolation, anti-pollution, sync, and hybrid search tests.

use super::tests_harness::{MockEmbedProvider, TestEnv, base_save};
use super::*;
use crate::markdown::module_file_for;
use t3_protocol::memory::{
    DeleteRequest, MemoryModule, MemoryScope, RollbackRequest, SearchRequest,
};

#[test]
fn strictly_rejects_global_and_missing_project_root() {
    let env = TestEnv::new("project-only");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    // Missing project_root
    let err = vault.search(&SearchRequest::default()).unwrap_err();
    assert!(matches!(err, T3Error::InvalidProjectScope(_)));

    // _global slug
    let err_global = vault
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            project_slug: Some("_global".to_owned()),
            ..SearchRequest::default()
        })
        .unwrap_err();
    assert!(matches!(err_global, T3Error::InvalidProjectScope(_)));

    // global slug (case-insensitive)
    let mut save_global = base_save(&env.primary_repo, "Title", "Content");
    save_global.project_slug = Some("GLOBAL".to_owned());
    let err_save = vault.save(&save_global).unwrap_err();
    assert!(matches!(err_save, T3Error::InvalidProjectScope(_)));
}

#[test]
fn blocks_secret_writes_with_secret_detected_error() {
    let env = TestEnv::new("secret");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    let req = base_save(
        &env.primary_repo,
        "Deploy key",
        "Use api_key=sk-1234567890abcdef for production",
    );
    let err = vault.save(&req).unwrap_err();
    assert!(matches!(err, T3Error::SecretDetected { .. }));

    let listed = vault
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert!(listed.items.is_empty());
}

#[test]
fn enforces_linked_worktree_isolation_and_shared_visibility() {
    let env = TestEnv::new("wt-iso");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    // Shared memory written from primary repo.
    let shared = vault
        .save(&base_save(
            &env.primary_repo,
            "Shared WAL Rule",
            "Always enable SQLite WAL mode.",
        ))
        .unwrap();
    assert!(shared.ok);

    // Worktree-private memory written from worktree A.
    let mut wt_a_req = base_save(
        &env.worktree_a,
        "WIP Debug A",
        "Investigating worktree A private state.",
    );
    wt_a_req.scope = Some(MemoryScope::Worktree);
    wt_a_req.module = Some(MemoryModule::Topics);
    let wt_a = vault.save(&wt_a_req).unwrap();
    assert!(wt_a.ok);
    let wt_a_item = wt_a.item.unwrap();
    assert_eq!(wt_a_item.scope, MemoryScope::Worktree);

    // Verify worktree A sees both shared + wt_a; worktree B sees ONLY shared!
    let from_a = vault
        .search(&SearchRequest {
            project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(from_a.items.len(), 2);

    let from_b = vault
        .search(&SearchRequest {
            project_root: Some(env.worktree_b.to_string_lossy().into_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(from_b.items.len(), 1);
    assert_eq!(from_b.items[0].title, "Shared WAL Rule");

    // Worktree B cannot supersede worktree A's private record.
    let mut cross_sup = base_save(&env.worktree_b, "Hijack", "Cross worktree attempt");
    cross_sup.supersedes_id = Some(wt_a_item.id.clone());
    let err = vault.save(&cross_sup).unwrap_err();
    assert!(matches!(err, T3Error::InvalidProjectScope(_)));

    // Worktree private Markdown file lives under _worktrees/<worktree_id>/topics.md.
    let wt_md = crate::markdown::worktree_module_file_for(
        vault.vault_dir(),
        &wt_a_item.project_slug,
        &wt_a_item.worktree_id,
        MemoryModule::Topics,
    );
    assert!(wt_md.is_file());
}

#[test]
fn anti_pollution_polarity_flip_blocks_merge_and_triggers_evolution_and_rollback() {
    let env = TestEnv::new("polarity");
    let embed = MockEmbedProvider::new("mock-embed-v1", 64);
    let vault = MemoryVault::open(&env.vault_dir, embed).unwrap();

    let first = vault
        .save(&base_save(
            &env.primary_repo,
            "SQLite 日志模式",
            "使用 SQLite DELETE 日志模式运行所有本地测试",
        ))
        .unwrap();
    assert_eq!(first.action.as_deref(), Some("created"));
    let first_id = first.item.unwrap().id;

    // Opposite polarity ("改用" / "不要") on near-identical topic MUST evolve instead of merge!
    let flipped = vault
        .save(&base_save(
            &env.primary_repo,
            "SQLite 日志模式",
            "不要使用 SQLite DELETE 日志模式，改用 SQLite WAL 日志模式运行所有本地测试",
        ))
        .unwrap();
    assert!(flipped.ok);
    assert_eq!(flipped.action.as_deref(), Some("evolved"));
    assert_eq!(flipped.evolved_from_version, Some(1));
    let evolved_item = flipped.item.unwrap();
    assert_eq!(evolved_item.id, first_id);
    assert_eq!(evolved_item.version, 2);
    assert_eq!(evolved_item.history.len(), 1);
    assert!(evolved_item.content.contains("改用 SQLite WAL"));

    // Rollback to version 1 restores original rule and archives v2.
    let rb = vault
        .rollback(&RollbackRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            project_slug: None,
            id: first_id,
            revision_id: None,
            target_version: Some(1),
            reject_protected_rollback: Some(true),
        })
        .unwrap();
    assert!(rb.ok);
    assert_eq!(rb.action.as_deref(), Some("rolled-back"));
    assert_eq!(rb.restored_from_version, Some(1));
    let restored = rb.item.unwrap();
    assert_eq!(restored.version, 3);
    assert!(restored.content.contains("DELETE"));
    assert_eq!(restored.history.len(), 2);
}

#[test]
fn supersedes_chain_caps_history_at_10_and_protects_pinned_core() {
    let env = TestEnv::new("history-cap");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    let mut pinned_req = base_save(
        &env.primary_repo,
        "Never Restart T3",
        "Use hot reload instead of restarting T3.",
    );
    pinned_req.tags = vec!["pinned".to_owned()];
    let pinned = vault.save(&pinned_req).unwrap().item.unwrap();

    // Agent supersede with reject_protected_supersedes=true MUST be rejected.
    let mut sup_pinned = base_save(&env.primary_repo, "Override", "Allow restart");
    sup_pinned.supersedes_id = Some(pinned.id);
    sup_pinned.reject_protected_supersedes = Some(true);
    let rejected = vault.save(&sup_pinned).unwrap();
    assert!(!rejected.ok);
    assert_eq!(
        rejected.error.as_deref(),
        Some("protected memory requires a human edit")
    );

    // Normal record superseded 12 times caps history at 10 entries.
    let mut cur = vault
        .save(&base_save(&env.primary_repo, "Rule v1", "Initial body 0"))
        .unwrap()
        .item
        .unwrap();
    for step in 1..=12 {
        let mut sup = base_save(
            &env.primary_repo,
            &format!("Rule v{}", step + 1),
            &format!("Updated body {step}"),
        );
        sup.supersedes_id = Some(cur.id.clone());
        cur = vault.save(&sup).unwrap().item.unwrap();
    }
    assert_eq!(cur.version, 13);
    assert_eq!(cur.history.len(), 10);
    assert_eq!(cur.history[0].version, 3);
    assert_eq!(cur.history[9].version, 12);
}

#[test]
fn sync_zero_write_lock_when_unchanged_and_bidirectional_markdown_consistency() {
    let env = TestEnv::new("md-sync");
    let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

    let saved = vault
        .save(&base_save(
            &env.primary_repo,
            "Initial Rule",
            "Original SQLite content.",
        ))
        .unwrap()
        .item
        .unwrap();
    let slug = saved.project_slug.clone();
    let md_path = module_file_for(vault.vault_dir(), &slug, MemoryModule::Constraints);
    let original_md = fs::read_to_string(&md_path).unwrap();
    let original_mtime = fs::metadata(&md_path).unwrap().modified().unwrap();
    assert!(original_md.contains("Initial Rule"));

    // PROOF of ZERO write lock on unchanged read/sync:
    // Hold exclusive OS flock on vault.lock while calling sync & search!
    {
        let _held_lock = FlockGuard::try_lock_exclusive(vault.lock_path()).unwrap();
        let sync_noop = vault
            .sync_from_markdown_if_changed(&env.primary_repo, None)
            .unwrap();
        assert!(!sync_noop.synced);
        assert_eq!(sync_noop.changed_files, 0);

        // `track_hits` defaults to false; `track_read` updates ONLY SQLite, NEVER Markdown!
        let read_res = vault
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                id: Some(saved.id.clone()),
                track_read: Some(true),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(read_res.items.len(), 1);
        assert_eq!(read_res.items[0].hit_count, 1);
        assert!(read_res.items[0].last_recalled_at.is_some());

        // Verify Markdown file was NOT rewritten by track_read.
        assert_eq!(fs::read_to_string(&md_path).unwrap(), original_md);
        assert_eq!(
            fs::metadata(&md_path).unwrap().modified().unwrap(),
            original_mtime
        );
    }

    // Now manually edit the Markdown file (append a brand-new manual entry without ID).
    let manual_append =
        format!("{original_md}\n## Manual Added Pitfall\n\nAdded directly in Markdown editor.\n");
    fs::write(&md_path, manual_append).unwrap();

    let sync_res = vault
        .sync_from_markdown_if_changed(&env.primary_repo, None)
        .unwrap();
    assert!(sync_res.synced);
    assert_eq!(sync_res.changed_files, 1);
    assert_eq!(sync_res.upserted, 1);

    // Search finds the manually added entry AND preserves hit_count=1 on the first entry!
    let all = vault
        .search(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(all.items.len(), 2);
    let first_after = all.items.iter().find(|r| r.id == saved.id).unwrap();
    assert_eq!(first_after.hit_count, 1);
    let manual_item = all
        .items
        .iter()
        .find(|r| r.title == "Manual Added Pitfall")
        .unwrap();
    assert!(manual_item.id.starts_with("mem_"));

    // Verify Markdown now has the deterministic `<!-- mem:... -->` persisted back.
    let rewritten_md = fs::read_to_string(&md_path).unwrap();
    assert!(rewritten_md.contains(&manual_item.id));
}

#[test]
fn hybrid_search_overview_vector_stats_micro_index_and_consolidate_work_end_to_end() {
    let env = TestEnv::new("e2e");
    let embed = MockEmbedProvider::new("mock-embed-v1", 64);
    let vault = MemoryVault::open(&env.vault_dir, embed).unwrap();

    let mut r1 = base_save(
        &env.primary_repo,
        "SQLite WAL 持久化连接",
        "使用持久连接和 prepare_cached 避免高频开关库，参考 src/schema.rs 与 [[向量索引架构]]。",
    );
    r1.tags = vec!["pinned".to_owned()];
    let s1 = vault.save(&r1).unwrap().item.unwrap();

    let mut r2 = base_save(
        &env.primary_repo,
        "向量索引架构",
        "内存常驻预归一化 f32 连续缓冲区支持 SIMD 点积检索。",
    );
    r2.module = Some(MemoryModule::Architecture);
    r2.kind = Some("decision".to_owned());
    let s2 = vault.save(&r2).unwrap().item.unwrap();

    // Hybrid CJK + semantic search.
    let search_res = vault
        .search_detailed(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            query: Some("预归一化 向量检索".to_owned()),
            check_code_anchors: Some(true),
            ..SearchRequest::default()
        })
        .unwrap();
    assert!(search_res.response.ok);
    assert!(!search_res.response.items.is_empty());
    assert_eq!(search_res.response.items[0].title, "向量索引架构");
    // Default track_hits is false -> hit_count stays 0.
    assert_eq!(search_res.response.items[0].hit_count, 0);

    // Code anchor drift detected for missing `src/schema.rs` in temp repo.
    let search_s1 = vault
        .search_detailed(&SearchRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            id: Some(s1.id.clone()),
            check_code_anchors: Some(true),
            ..SearchRequest::default()
        })
        .unwrap();
    assert!(search_s1.drift_warnings.contains_key(&s1.id));

    // Overview + VectorStats + MicroIndex.
    let ov = vault.overview(&env.primary_repo, None).unwrap();
    assert!(ov.ok);
    assert_eq!(ov.total_memories, 2);
    assert_eq!(ov.vector_count, 2);

    let vs = vault.vector_stats(&env.primary_repo, None).unwrap();
    let stats = vs.vector_stats.unwrap();
    assert_eq!(stats.total_memories, 2);
    assert_eq!(stats.synced_vectors, 2);
    assert_eq!(stats.active_model_id, "mock-embed-v1");

    let micro = vault
        .build_micro_index(&MicroIndexRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            ..MicroIndexRequest::default()
        })
        .unwrap();
    assert!(micro.ok && !micro.empty);
    assert!(micro.text.chars().count() <= 450);
    assert_eq!(micro.counts.total, 2);

    // Reindex after deleting vectors from DB restores full coverage.
    let reindex = vault
        .reindex_vectors(&ReindexRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            target_model_id: Some("mock-embed-v2".to_owned()),
            ..ReindexRequest::default()
        })
        .unwrap();
    assert!(reindex.ok);
    assert_eq!(reindex.queued, 2);
    assert_eq!(reindex.indexed, 2);

    // Save two unprotected duplicates with auto_evolve disabled, then consolidate them.
    let mut d1 = base_save(
        &env.primary_repo,
        "缓存排查记录",
        "检查本地缓存键是否包含模型维度与工作树 ID",
    );
    d1.module = Some(MemoryModule::Pitfalls);
    let mut d2 = base_save(
        &env.primary_repo,
        "缓存排查记录",
        "检查本地缓存键是否包含模型维度与工作树 ID 以及项目前缀说明",
    );
    d2.module = Some(MemoryModule::Pitfalls);
    vault
        .save_with_options(&d1, SaveOptions { auto_evolve: false })
        .unwrap();
    vault
        .save_with_options(&d2, SaveOptions { auto_evolve: false })
        .unwrap();

    let cons = vault
        .consolidate(&ConsolidateRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            dry_run: Some(false),
            exact_only: Some(false),
            ..ConsolidateRequest::default()
        })
        .unwrap();
    assert!(cons.ok);
    assert_eq!(cons.merged_count, 1);

    // Delete an unprotected record. The pinned rule must remain.
    let del = vault
        .delete(&DeleteRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            project_slug: None,
            id: s2.id,
        })
        .unwrap();
    assert_eq!(del.deleted, Some(true));
}

#[test]
fn loads_preexisting_js_vectors_and_preserves_worktree_scope_on_inplace_edit() {
    let env = TestEnv::new("js-compat");
    let embed: Arc<dyn EmbedProvider> = MockEmbedProvider::new("mock-embed-v1", 4);

    // First open to create vault, then write a worktree record and verify in-place edit preserves scope.
    {
        let vault = MemoryVault::open(&env.vault_dir, Arc::clone(&embed)).unwrap();
        let mut wt_req = base_save(&env.worktree_a, "WT Note", "Initial private note");
        wt_req.scope = Some(MemoryScope::Worktree);
        let saved = vault.save(&wt_req).unwrap().item.unwrap();
        assert_eq!(saved.scope, MemoryScope::Worktree);

        let mut edit_req = base_save(&env.worktree_a, "WT Note", "Edited private note");
        edit_req.id = Some(saved.id.clone());
        edit_req.scope = None; // Omitted scope must preserve Worktree!
        let edited = vault.save(&edit_req).unwrap().item.unwrap();
        assert_eq!(edited.scope, MemoryScope::Worktree);
        assert_eq!(edited.worktree_id, saved.worktree_id);
    }

    // Reopen vault from disk: first semantic search loads persisted little-endian f32 BLOBs.
    let reopened = MemoryVault::open(&env.vault_dir, embed).unwrap();
    assert_eq!(reopened.indexed_vector_count(), 0);
    reopened
        .search(&SearchRequest {
            project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
            query: Some("Edited".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(reopened.indexed_vector_count(), 1);

    // An empty projection cannot delete the last private memory.
    let listed = reopened
        .search(&SearchRequest {
            project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    let item = &listed.items[0];
    let wt_md = crate::markdown::worktree_module_file_for(
        reopened.vault_dir(),
        &item.project_slug,
        &item.worktree_id,
        item.module,
    );
    fs::write(&wt_md, "# 📌 项目铁律与约束\n\n").unwrap();
    assert!(
        reopened
            .sync_from_markdown_if_changed(&env.worktree_a, None)
            .is_err()
    );
    assert_eq!(reopened.indexed_vector_count(), 1);

    // A valid replacement entry still permits a single unprotected deletion.
    fs::write(
        &wt_md,
        "# 📌 项目铁律与约束\n\n## Replacement\nNew private note.\n",
    )
    .unwrap();

    let sync = reopened
        .sync_from_markdown_if_changed(&env.worktree_a, None)
        .unwrap();
    assert!(sync.synced);
    assert_eq!(sync.deleted, 1);
    assert_eq!(reopened.indexed_vector_count(), 0);
}
