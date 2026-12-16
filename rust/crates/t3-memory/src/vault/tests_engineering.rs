use super::{
    tests_harness::{TestEnv, TestResult, base_save, required_item},
    *,
};
use serde_json::json;
use t3_protocol::memory::{CandidateReviewRequest, ExportSpecRequest, MemoryScope, SearchRequest};

fn put(v: &MemoryVault, root: &Path, id: &str, sub: &str, extra: Value) -> TestResult {
    let mut req = base_save(
        root,
        &format!("Rule {id}"),
        &format!("Stable unique evidence {id}"),
    );
    req.id = Some(id.into());
    let mut spec = json!({"subsystem":sub,"evidenceState":"verified"});
    if let (Some(m), Some(opts)) = (spec.as_object_mut(), extra.as_object()) {
        m.extend(opts.clone());
    }
    req.spec = serde_json::from_value(spec)?;
    let saved = v.save(&req)?;
    assert!(saved.ok && saved.error.is_none(), "{saved:?}");
    Ok(())
}
fn list(root: &Path) -> SearchRequest {
    SearchRequest {
        project_root: Some(root.to_string_lossy().into_owned()),
        ..Default::default()
    }
}
fn review(v: &MemoryVault, root: &Path, action: &str, id: Option<&str>) -> T3Result<Value> {
    let req: CandidateReviewRequest =
        serde_json::from_value(json!({"projectRoot":root,"action":action,"id":id}))
            .map_err(|e| T3Error::Protocol(e.to_string()))?;
    v.candidate_review(&req)
}

#[test]
fn strict_six_tables_and_orthogonal_lifecycle_evidence_states() -> TestResult {
    let e = TestEnv::new("strict");
    let root = &e.primary_repo;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    for (id, opts) in [
        ("active", json!({"evidenceState":"drifted"})),
        ("old", json!({"lifecycleState":"superseded"})),
        ("dead", json!({"lifecycleState":"retired"})),
        ("pending", json!({"evidenceState":"unverified"})),
    ] {
        put(&v, root, id, "core", opts)?;
    }
    let mut q = list(root);
    for query in [None, Some("unique".into())] {
        q.query = query;
        let visible = v.search(&q)?.items;
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "active");
    }
    q.include_history = true;
    assert_eq!(v.search(&q)?.items.len(), 3);
    q.include_candidates = true;
    assert_eq!(v.search(&q)?.items.len(), 4);
    let db = v.lock_db()?;
    let c = db.conn();
    assert_eq!(c.query_row("SELECT count(*) FROM pragma_table_list WHERE strict=1 AND name IN ('scopes','records','revisions','edges','operations','outbox')",[],|r|r.get::<_,i64>(0))?,6);
    assert!(
        c.execute("UPDATE records SET lifecycle_state='drifted'", [])
            .is_err()
    );
    assert!(c.execute("DELETE FROM revisions", []).is_err());
    drop(db);
    drop(v);
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    assert_eq!(v.search(&list(root))?.items.len(), 1);
    Ok(())
}

#[test]
fn static_map_md_under_150_lines_and_zero_dynamic_timestamps() -> TestResult {
    let e = TestEnv::new("map");
    let root = &e.primary_repo;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    put(
        &v,
        root,
        "first",
        "billing",
        json!({"anchors":[{"path":"src/bill.rs"}]}),
    )?;
    let first = required_item(v.search(&list(root))?.items.pop())?;
    let dir = project_dir_for(&e.vault_dir, &first.project_slug);
    let read = || fs::read_to_string(dir.join("MAP.md"));
    let initial = read()?;
    assert!(initial.contains("wiki/billing.md") && initial.contains("Rule first"));
    assert!(!initial.contains(&first.updated_at) && !initial.contains("hit_count"));
    let mut q = list(root);
    q.id = Some(first.id.clone());
    q.track_read = Some(true);
    v.search(&q)?;
    v.project_map(
        v.lock_db()?.conn(),
        &first.project_slug,
        &root.canonicalize()?,
        "",
    )?;
    assert_eq!(read()?, initial);
    let wiki = fs::read_to_string(dir.join("wiki/billing.md"))?;
    assert!(wiki.contains("[verified]") && wiki.contains("src/bill.rs"));
    let mut req = base_save(&e.worktree_a, "Private detail", "Private work");
    req.scope = Some(MemoryScope::Worktree);
    v.save(&req)?;
    assert!(!read()?.contains("Private detail"));
    let db = v.lock_db()?;
    run_in_immediate_tx(db.conn(), |c| {
        for n in 0..200 {
            let mut record = first.clone();
            record.id = format!("item{n}");
            crate::schema::upsert_record(c, &record)?;
            c.execute("UPDATE records SET subsystem=?1 WHERE id=?1", [record.id])
                .map_err(sqlite_err)?;
        }
        Ok(())
    })?;
    v.project_map(db.conn(), &first.project_slug, &root.canonicalize()?, "")?;
    let text = read()?;
    assert!(text.lines().count() <= 150 && text.len() <= 4096 && text.chars().count() <= 3200);
    Ok(())
}

#[test]
fn spec_export_folds_cyclic_sccs_and_audits_abcd_coverage_gaps() -> TestResult {
    let e = TestEnv::new("spec");
    let root = &e.primary_repo;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    fs::create_dir(root.join("tests"))?;
    fs::write(root.join("tests/order.rs"), "fn oracle() {}")?;
    fs::write(root.join("openapi.yaml"), "openapi: 3.1.0")?;
    for id in ["a", "b", "c", "d", "outside", "zombie"] {
        put(&v, root, id, id, json!({}))?;
    }
    for (id, s, options) in [
        (
            "a",
            "a",
            json!({"payload":{"trigger":{"qty":0},"expected":{"error":"invalid"}},"edges":[{"dstId":"b","relType":"depends_on"}]}),
        ),
        (
            "b",
            "b",
            json!({"anchors":[{"path":"tests/order.rs","symbol":"oracle"}],"edges":[{"dstId":"c","relType":"subsystem_link"}]}),
        ),
        (
            "c",
            "c",
            json!({"edges":[{"dstId":"a","relType":"depends_on"},{"dstId":"outside","relType":"depends_on"}]}),
        ),
        ("d", "a", json!({"anchors":[{"path":"missing.rs"}]})),
        ("zombie", "a", json!({"lifecycleState":"retired"})),
    ] {
        put(&v, root, id, s, options)?;
    }
    let mut req: ExportSpecRequest = serde_json::from_value(
        json!({"projectRoot":root,"subsystem":"a","includeTransitive":true,"maxDepth":0}),
    )?;
    let report = v.export_spec(&req)?;
    assert_eq!(report["components"], json!([["a", "b", "c"]]));
    assert_eq!(report["contracts"][0]["path"], "openapi.yaml");
    let rows = report["records"].as_array().ok_or("no records")?;
    assert_eq!(rows.len(), 4);
    for (id, grade) in [("a", "A"), ("b", "B"), ("c", "C"), ("d", "D")] {
        assert!(
            rows.iter().any(|r| r["id"] == id && r["grade"] == grade),
            "{report}"
        );
    }
    assert_eq!(report["coverageGaps"].as_array().map(Vec::len), Some(3));
    req.max_depth = Some(1);
    assert_eq!(
        v.export_spec(&req)?["records"].as_array().map(Vec::len),
        Some(5)
    );
    Ok(())
}

#[test]
fn audit_drift_and_projection_commit_together_and_recover_on_reopen() -> TestResult {
    let e = TestEnv::new("audit-recovery");
    let root = &e.primary_repo;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    put(
        &v,
        root,
        "missing",
        "orders",
        json!({"anchors":[{"path":"src/lost.rs"}]}),
    )?;
    let slug = required_item(v.search(&list(root))?.items.pop())?.project_slug;
    let key = format!("{PENDING_PROJECTION_PREFIX}{slug}");
    let wiki = project_dir_for(&e.vault_dir, &slug).join("wiki/orders.md");
    let check = |v: &MemoryVault, state: &str, pending: bool| -> TestResult {
        let db = v.lock_db()?;
        let c = db.conn();
        assert_eq!(
            c.query_row(
                "SELECT evidence_state FROM records WHERE id='missing'",
                [],
                |r| r.get::<_, String>(0)
            )?,
            state
        );
        let marker = crate::schema::get_meta(c, &key)?;
        assert_eq!(marker.is_some(), pending);
        let count: i64 = c.query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))?;
        assert_eq!(count, i64::from(pending));
        if let Some(raw) = marker {
            let payload: String =
                c.query_row("SELECT payload_json FROM outbox", [], |r| r.get(0))?;
            assert_eq!(payload, raw);
        }
        Ok(())
    };
    // A failure to enqueue must also roll back the evidence change.
    v.lock_db()?.conn().execute_batch(
        "CREATE TEMP TRIGGER fail_enqueue BEFORE INSERT ON meta
         WHEN NEW.key LIKE 'pending_projection:%' BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )?;
    assert!(review(&v, root, "audit", None).is_err());
    check(&v, "verified", false)?;
    v.lock_db()?
        .conn()
        .execute_batch("DROP TRIGGER fail_enqueue")?;

    // Recovery must not overwrite an unsynced edit in the affected module.
    let module = project_dir_for(&e.vault_dir, &slug).join("constraints.md");
    let original = fs::read(&module)?;
    fs::write(&module, "manual edit")?;
    assert!(review(&v, root, "audit", None).is_err());
    check(&v, "verified", false)?;
    assert_eq!(fs::read_to_string(&module)?, "manual edit");
    fs::write(&module, original)?;

    // Block only wiki publication, then simulate a restart after commit.
    assert!(fs::read_to_string(&wiki)?.contains("[verified]"));
    fs::remove_file(&wiki)?;
    fs::create_dir(&wiki)?;
    assert_eq!(review(&v, root, "audit", None)?["markdownPending"], true);
    check(&v, "drifted", true)?;
    drop(v);
    fs::remove_dir(&wiki)?;
    let reopened = MemoryVault::open_offline(&e.vault_dir)?;
    assert!(fs::read_to_string(wiki)?.contains("[drifted]"));
    check(&reopened, "drifted", false)
}

#[test]
fn candidate_review_approve_reject_and_deterministic_audit_without_llm() -> TestResult {
    let e = TestEnv::new("review");
    let root = &e.primary_repo;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    for id in ["keep", "reject"] {
        put(
            &v,
            root,
            id,
            "sql",
            json!({"vaultTier":"candidate","evidenceState":"unverified"}),
        )?;
    }
    put(
        &v,
        root,
        "missing",
        "sql",
        json!({"anchors":[{"path":"src/lost.rs"}]}),
    )?;
    assert_eq!(
        review(&v, root, "list", None)?["items"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    review(&v, root, "approve", Some("keep"))?;
    assert!(review(&v, root, "approve", Some("keep")).is_err());
    review(&v, root, "reject", Some("reject"))?;
    assert_eq!(review(&v, root, "list", None)?["items"], json!([]));
    assert_eq!(v.search(&list(root))?.items.len(), 2);
    let audit = review(&v, root, "audit", None)?;
    assert!(audit["issues"].to_string().contains("drifted"));
    assert_eq!(audit["markdownPending"], false);
    assert_eq!(v.search(&list(root))?.items.len(), 2);
    let db = v.lock_db()?;
    assert!(crate::schema::list_meta_by_prefix(db.conn(), PENDING_PROJECTION_PREFIX)?.is_empty());
    assert_eq!(
        db.conn().query_row(
            "SELECT evidence_state FROM records WHERE id='missing'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "drifted"
    );
    assert!(
        db.conn().query_row(
            "SELECT count(*) FROM revisions WHERE record_id='keep'",
            [],
            |r| r.get::<_, i64>(0)
        )? > 1
    );
    Ok(())
}

#[test]
fn legacy_rows_migrate_once_and_reject_external_writes() -> TestResult {
    let e = TestEnv::new("legacy-v2");
    let root = e.primary_repo.canonicalize()?;
    let path = e.vault_dir.join("index.sqlite");
    let dir = project_dir_for(&e.vault_dir, "my-app");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("_meta.json"),
        json!({"projectRoot":root}).to_string(),
    )?;
    let legacy = Connection::open(&path)?;
    legacy.execute_batch("CREATE TABLE memories(
        id TEXT PRIMARY KEY,project_slug TEXT NOT NULL,project_root TEXT,module TEXT NOT NULL,
        kind TEXT NOT NULL,title TEXT NOT NULL,content TEXT NOT NULL,agent TEXT NOT NULL,
        tags_json TEXT NOT NULL,content_hash TEXT NOT NULL,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);")?;
    legacy.execute("INSERT INTO memories VALUES ('example','my-app',?1,'pitfalls','pitfall','Rule','Before','user','[]','legacy','t','t')",[root.to_string_lossy()])?;
    drop(legacy);
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    let item = required_item(v.search(&list(&root))?.items.pop())?;
    assert_eq!(
        item.spec.record_type,
        Some(t3_protocol::memory::RecordType::Regression)
    );
    let conn = Connection::open(&path)?;
    let revisions = || conn.query_row("SELECT count(*) FROM revisions", [], |r| r.get::<_, i64>(0));
    let n = revisions()?;
    drop(v);
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    assert_eq!(revisions()?, n);
    for sql in [
        "UPDATE memories SET content='Changed' WHERE id='example'",
        "DELETE FROM memories",
        "INSERT INTO memories(id) VALUES('invalid')",
    ] {
        assert!(conn.execute(sql, []).is_err());
    }
    assert_eq!(
        conn.query_row(
            "SELECT statement FROM records WHERE id='example'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "Before"
    );
    assert_eq!(revisions()?, n);
    assert_eq!(v.search(&list(&root))?.items[0].content, "Before");
    Ok(())
}

#[test]
fn candidate_audit_reports_conflicts_duplicate_hashes_and_broken_references() -> TestResult {
    let e = TestEnv::new("audit");
    let root = &e.primary_repo;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    put(&v, root, "original", "orders", json!({}))?;
    let mut req = base_save(root, "Counterexample", "Stable unique evidence original");
    req.id = Some("other".into());
    req.spec = serde_json::from_value(
        json!({"subsystem":"orders","evidenceState":"verified","edges":[{"dstId":"original","relType":"contradicts"}]}),
    )?;
    v.save(&req)?;
    let mut missing = base_save(root, "Reference", "Read [[nonexistent]] for details");
    missing.id = Some("broken".into());
    v.save(&missing)?;
    let report = review(&v, root, "audit", None)?;
    assert_eq!(report["duplicates"].as_array().map(Vec::len), Some(1));
    let issues = report["issues"].as_array().ok_or("missing issues")?;
    assert_eq!(
        issues
            .iter()
            .filter(|i| i["reasons"].to_string().contains("conflict"))
            .count(),
        2
    );
    assert!(
        issues
            .iter()
            .any(|i| i["id"] == "broken" && i["reasons"].to_string().contains("broken_link"))
    );
    let mut private = base_save(&e.worktree_a, "private", "This is private");
    private.scope = Some(MemoryScope::Worktree);
    private.spec = serde_json::from_value(json!({"vaultTier":"candidate"}))?;
    let id = required_item(v.save(&private)?.item)?.id;
    assert!(review(&v, &e.worktree_b, "approve", Some(&id)).is_err());
    assert_eq!(review(&v, &e.worktree_b, "list", None)?["items"], json!([]));
    assert!(review(&v, &e.worktree_a, "approve", Some(&id)).is_ok());
    req.spec = serde_json::from_value(
        json!({"evidenceState":"verified","edges":[{"dstId":id,"relType":"depends_on"}]}),
    )?;
    assert!(v.save(&req).is_err());
    Ok(())
}

#[test]
fn explicit_review_isolates_approximate_proposals_and_failed_imports() -> TestResult {
    let e = TestEnv::new("proposal");
    let root = &e.primary_repo;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    let identity = v.bind_identity(root)?;
    let mut req = base_save(
        root,
        "Additive note",
        "one two three four five six seven eight nine ten eleven twelve",
    );
    req.auto_evolve = Some(false);
    let first = required_item(v.save(&req)?.item)?;
    req.content.push_str(" thirteen");
    assert!(v.save(&req)?.ok);
    let result = v.consolidate_with_identity(
        &identity,
        &ConsolidateRequest {
            dry_run: Some(false),
            ..Default::default()
        },
    )?;
    assert_eq!(result.merged_count, 0);
    assert_eq!(v.search(&list(root))?.items.len(), 2);
    let candidates = review(&v, root, "list", None)?;
    assert_eq!(candidates["items"][0]["payload"]["proposal"], "merge");
    let md = project_dir_for(&e.vault_dir, &first.project_slug).join("constraints.md");
    fs::write(&md, "")?;
    assert!(v.sync_from_markdown_if_changed(root, None).is_err());
    let pending = review(&v, root, "list", None)?;
    assert!(pending["items"].to_string().contains("importWarning"));
    review(&v, root, "audit", None)?;
    assert_eq!(
        review(&v, root, "list", None)?["items"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(fs::read_to_string(md)?, "");
    Ok(())
}

#[test]
fn m0_save_snapshots_final_metadata_exactly_once() -> TestResult {
    let e = TestEnv::new("snapshot-once");
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    for (n, kind) in [(1, "create"), (2, "change")] {
        let mut req = base_save(&e.primary_repo, "One snapshot", &format!("Body {n}"));
        req.id = Some("one".into());
        req.spec = serde_json::from_value(json!({
            "subsystem":"billing","evidenceState":"verified",
            "payload":{"step":n},"anchors":[{"path":"src/bill.rs"}]
        }))?;
        assert!(v.save(&req)?.ok);
        let db = v.lock_db()?;
        let c = db.conn();
        let counts = c.query_row(
            "SELECT (SELECT count(*) FROM revisions), (SELECT count(*) FROM operations), record_gen FROM scopes",
            [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?;
        assert_eq!(counts, (n, n, n));
        let current = c.query_row(
            "SELECT json_extract(v.payload_json,'$.step'),json_extract(v.anchors_json,'$[0].path'),o.op_kind
             FROM records r JOIN revisions v ON v.rev_id=r.current_rev_id JOIN operations o ON o.op_id=v.rev_id
             WHERE v.statement=r.statement AND v.version=r.version AND json_extract(o.result_json,'$.evidence')='verified'",
            [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?;
        assert_eq!(current, (n, "src/bill.rs".into(), kind.into()));
    }
    Ok(())
}

#[test]
fn m0_fts_deduplicates_before_limiting_unique_terms_in_order() -> TestResult {
    let e = TestEnv::new("fts-dedup");
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    put(&v, &e.primary_repo, "ztail", "core", json!({}))?;
    put(&v, &e.primary_repo, "aoverflow", "core", json!({}))?;
    let mut q = list(&e.primary_repo);
    let unique = (0..126)
        .map(|i| format!("word{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    q.query = Some(format!("{}{unique} ztail aoverflow", "repeat ".repeat(130)));
    let hits = v.search(&q)?.items;
    assert_eq!(
        hits.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["ztail"]
    );
    Ok(())
}

#[test]
fn m0_delete_protects_pinned_and_core() -> TestResult {
    let e = TestEnv::new("delete-shield");
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    for tag in ["pinned", " CoRe "] {
        let mut req = base_save(&e.primary_repo, tag, "Protected text");
        req.tags = vec![tag.into()];
        let row = required_item(v.save(&req)?.item)?;
        let result = v.delete(&t3_protocol::memory::DeleteRequest {
            project_root: req.project_root,
            project_slug: None,
            id: row.id.clone(),
        });
        assert!(matches!(result, Err(T3Error::Protocol(ref msg)) if msg.contains("protected")));
        assert!(
            v.search(&list(&e.primary_repo))?
                .items
                .iter()
                .any(|r| r.id == row.id)
        );
    }
    Ok(())
}

#[test]
fn v3_preserves_version_timestamp_and_filters_absolute_windows_paths() -> TestResult {
    let e = TestEnv::new("migration-paths");
    let db_path = e.vault_dir.join("index.sqlite");
    let c = Connection::open(&db_path)?;
    c.execute_batch(include_str!("../schema/legacy_fixture.sql"))?;
    let mut cases = Vec::new();
    for (path, allowed) in [
        (r"C:\work\repo", true),
        ("d:/repo", true),
        (r"\\server\share\repo", true),
        (r"\\?\D:\repo", true),
        (r"\\?\UNC\server\share\repo", true),
        (r"\\server", false),
        (r"\\.\pipe\service", false),
        (r"\repo", false),
        ("/repo", true),
        ("C:relative", false),
        ("repo", false),
        ("1:/repo", false),
    ] {
        let id = format!("path{}", cases.len());
        c.execute("INSERT INTO memories(id,project_slug,project_root,module,kind,title,content,agent,tags_json,content_hash,created_at,updated_at,version)
            VALUES(?1,?1,?2,'constraints','fact','Title','Body','user','[]','hash','t','later',8)",[id.as_str(),path])?;
        cases.push((id, path, allowed));
    }
    let _db = VaultDb::open(&db_path)?;
    for (id, path, allowed) in cases {
        assert_eq!(c.query_row("SELECT EXISTS(SELECT 1 FROM records WHERE id=?1 AND version=8 AND updated_at='later')",[id],|r|r.get::<_,bool>(0))?,allowed,"{path}");
    }
    Ok(())
}

#[test]
fn m0_v1_upgrade_preserves_history_and_backfills_windows_once() -> TestResult {
    let e = TestEnv::new("mirror-upgrade");
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    put(&v, &e.primary_repo, "existing", "core", json!({}))?;
    let db = v.lock_db()?;
    let c = db.conn();
    c.execute_batch("CREATE TABLE original AS SELECT * FROM memories;
        DROP VIEW memories;
        ALTER TABLE original RENAME TO memories;
        DROP TRIGGER record_vector_move;
        CREATE TRIGGER mirror_update AFTER UPDATE OF content ON memories BEGIN SELECT 1; END;
        CREATE VIEW legacy_engineering AS SELECT * FROM memories WHERE substr(project_root,1,1)='/';
        UPDATE meta SET value='1' WHERE key='engineering_version';
        INSERT INTO memories(id,project_slug,project_root,module,kind,title,content,agent,tags_json,content_hash,created_at,updated_at,version,hit_count,history_json,memory_scope,worktree_id,branch_name)
        VALUES('win','windows','D:/src','pitfalls','pitfall','Title','Windows text','user','[]','legacy','t','t',1,0,'[]','shared','','');")?;
    drop(db);
    drop(v);
    for _ in 0..2 {
        let upgraded = MemoryVault::open_offline(&e.vault_dir)?;
        let db = upgraded.lock_db()?;
        let c = db.conn();
        assert_eq!(
            c.query_row("SELECT count(*) FROM revisions", [], |r| r.get::<_, i64>(0))?,
            2
        );
        assert_eq!(
            c.query_row("SELECT raw_hash FROM records WHERE id='win'", [], |r| {
                r.get::<_, String>(0)
            })?,
            t3_core::sha256_hex(b"Windows text")
        );
        assert!(
            c.execute("UPDATE memories SET version=19 WHERE id='win'", [])
                .is_err()
        );
        assert_eq!(
            c.query_row("SELECT version FROM records WHERE id='win'", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
    }
    Ok(())
}

#[test]
fn m0_candidate_approval_snapshots_once_and_preserves_mirror_version() -> TestResult {
    let e = TestEnv::new("candidate-snapshot");
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    put(
        &v,
        &e.primary_repo,
        "review",
        "core",
        json!({"evidenceState":"unverified"}),
    )?;
    review(&v, &e.primary_repo, "approve", Some("review"))?;
    let db = v.lock_db()?;
    let c = db.conn();
    assert_eq!(
        c.query_row("SELECT count(*) FROM revisions", [], |r| r.get::<_, i64>(0))?,
        2
    );
    assert_eq!(c.query_row("SELECT count(*) FROM records r JOIN memories m USING(id)
        WHERE r.version=m.version AND r.updated_at=m.updated_at AND r.current_rev_id IN (SELECT rev_id FROM revisions)",[],|r|r.get::<_,i64>(0))?,1);
    Ok(())
}

#[test]
fn m0_filtered_vector_allow_list_limits_newest_eligible_ids() -> TestResult {
    use super::queries::{SearchFilterCtx, Visibility, vector_candidate_ids};
    let e = TestEnv::new("vector-cap");
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    let bound = v.resolve_bound_project(e.primary_repo.to_str(), None)?;
    let c = Connection::open_in_memory()?;
    c.execute_batch(
        "CREATE TABLE memories(id TEXT PRIMARY KEY, project_slug TEXT, project_root TEXT,
        module TEXT, memory_scope TEXT, updated_at INTEGER) STRICT;
        CREATE TABLE memory_vectors(id TEXT PRIMARY KEY) STRICT;",
    )?;
    c.execute("WITH RECURSIVE seq(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM seq WHERE n<50002)
        INSERT INTO memories SELECT CAST(n AS TEXT),?1,?2,CASE WHEN n=50001 THEN 'topics' ELSE 'constraints' END,'shared',n FROM seq",
        [&bound.slug,&bound.canonical_root_str])?;
    c.execute(
        "INSERT INTO memory_vectors SELECT id FROM memories WHERE id<>'50002'",
        [],
    )?;
    let ctx = SearchFilterCtx {
        bound: &bound,
        owners: std::slice::from_ref(&bound.canonical_root_str),
        scope_filter: t3_protocol::memory::ScopeFilter::Shared,
        module_filter: Some("constraints"),
        id_filter: None,
        cand_limit: 40,
        visibility: Visibility {
            history: true,
            candidates: true,
        },
    };
    let ids = vector_candidate_ids(&c, &ctx)?.ok_or("unexpected unrestricted filter")?;
    assert_eq!(ids.len(), 50_000);
    assert!(ids.contains("50000") && ids.contains("1"));
    assert!(!ids.contains("0") && !ids.contains("50001") && !ids.contains("50002"));
    Ok(())
}

#[test]
fn m0_supersession_redirect_is_part_of_the_same_save() -> TestResult {
    let e = TestEnv::new("redirect-snapshot");
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    put(&v, &e.primary_repo, "past", "core", json!({}))?;
    put(&v, &e.primary_repo, "current", "core", json!({}))?;
    let mut req = base_save(&e.primary_repo, "Replacement", "Updated statement");
    req.id = Some("current".into());
    req.supersedes_id = Some("past".into());
    assert!(v.save(&req)?.ok);
    let db = v.lock_db()?;
    let c = db.conn();
    let counts = c.query_row(
        "SELECT (SELECT count(*) FROM revisions), (SELECT count(*) FROM operations), record_gen FROM scopes",
        [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?;
    assert_eq!(counts, (3, 3, 3));
    assert!(c.query_row("SELECT EXISTS(SELECT 1 FROM records old JOIN records replacement ON replacement.id=old.redirect_to
        JOIN operations o ON o.op_id=replacement.current_rev_id WHERE old.id='past' AND old.lifecycle_state='superseded'
        AND replacement.id='current' AND json_extract(o.result_json,'$.supersedesId')=old.id)", [], |r|r.get::<_,bool>(0))?);
    Ok(())
}

fn seed_v2(e: &TestEnv) -> TestResult {
    let root = e.primary_repo.canonicalize()?;
    let dir = project_dir_for(&e.vault_dir, "my-app");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("_meta.json"),
        json!({"projectRoot":root}).to_string(),
    )?;
    let c = Connection::open(e.vault_dir.join("index.sqlite"))?;
    c.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        INSERT INTO meta VALUES('engineering_version','2');",
    )?;
    c.execute_batch(include_str!("../schema/legacy_fixture.sql"))?;
    c.execute_batch(include_str!("../schema/legacy_records_fixture.sql"))?;
    c.execute_batch(
        "CREATE TABLE edges(src_id TEXT,dst_id TEXT,rel_type TEXT,valid_from TEXT,
        valid_until TEXT,PRIMARY KEY(src_id,dst_id,rel_type)) STRICT;",
    )?;
    c.execute("INSERT INTO memories(id,project_slug,project_root,module,kind,title,content,agent,tags_json,content_hash,created_at,updated_at)
        VALUES ('rule','my-app',?1,'constraints','fact','Rule','Original rule','user','[]','a','t','t'),
               ('pending','my-app',?1,'constraints','fact','Pending','Review this','user','[]','b','t','t')",
        [root.to_string_lossy()])?;
    c.execute_batch("INSERT INTO scopes(scope_key,project_slug,canonical_root,updated_at)
        SELECT 'my-app::shared',project_slug,project_root,updated_at FROM memories WHERE id='rule';
        INSERT INTO records(id,scope_key,record_type,title,statement,raw_hash,norm_hash,current_rev_id,created_at,updated_at,vault_tier)
        SELECT id,'my-app::shared','contract',title,content,content_hash,content_hash,'rev_'||id,created_at,updated_at,
            CASE id WHEN 'rule' THEN 'verified' ELSE 'candidate' END FROM memories;")?;
    Ok(())
}

#[test]
fn v2_readonly_export_and_candidate_list_without_deleted_column() -> TestResult {
    let e = TestEnv::new("v2-readonly");
    seed_v2(&e)?;
    let v = MemoryVault::open_readonly_offline(&e.vault_dir)?;
    let req = serde_json::from_value(json!({"projectRoot":e.primary_repo,"subsystem":"core"}))?;
    let report = v.export_spec(&req)?;
    assert_eq!(report["records"][0]["id"], "rule");
    assert_eq!(report["records"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        review(&v, &e.primary_repo, "list", None)?["items"][0]["id"],
        "pending"
    );
    let db = v.lock_db()?;
    assert_eq!(
        crate::schema::get_meta(db.conn(), "engineering_version")?.as_deref(),
        Some("2")
    );
    assert!(!db.conn().column_exists(None, "records", "deleted")?);
    Ok(())
}

#[cfg(unix)]
#[test]
fn v2_mixed_aliases_support_save_rollback_and_promote() -> TestResult {
    let e = TestEnv::new("v2-alias");
    seed_v2(&e)?;
    let root = e.primary_repo.canonicalize()?;
    let alias = e.root.join("alias");
    std::os::unix::fs::symlink(&root, &alias)?;
    let c = Connection::open(e.vault_dir.join("index.sqlite"))?;
    c.execute(
        "UPDATE memories SET project_root=?1 WHERE id='rule'",
        [alias.to_string_lossy()],
    )?;
    c.execute(
        "UPDATE scopes SET canonical_root=?1",
        [format!("{}/", alias.display())],
    )?;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    let scope_root = || {
        c.query_row(
            "SELECT canonical_root FROM scopes WHERE scope_key='my-app::shared'",
            [],
            |r| r.get::<_, String>(0),
        )
    };
    assert_eq!(scope_root()?, root.to_string_lossy());
    let mut edit = base_save(&root, "Rule", "Revised rule");
    edit.id = Some("rule".into());
    assert_eq!(required_item(v.save(&edit)?.item)?.version, 2);
    let restored = v.rollback(&tests_harness::rollback_to_first(&e, "rule"))?;
    assert_eq!(required_item(restored.item)?.content, "Original rule");
    let mut private = base_save(&e.worktree_a, "Private rule", "Private evidence");
    private.scope = Some(MemoryScope::Worktree);
    let id = required_item(v.save(&private)?.item)?.id;
    let promoted = v.promote_worktree_memory(&PromoteRequest {
        project_root: private.project_root,
        project_slug: None,
        id,
    })?;
    assert!(promoted.ok && promoted.promoted);
    assert_eq!(required_item(promoted.item)?.scope, MemoryScope::Shared);
    Ok(())
}

#[test]
fn v2_existing_scope_alias_is_repaired_but_different_owner_is_rejected() -> TestResult {
    let e = TestEnv::new("v2-existing-scope");
    seed_v2(&e)?;
    let v = MemoryVault::open_offline(&e.vault_dir)?;
    let root = e.primary_repo.canonicalize()?;
    let row = required_item(v.search(&list(&root))?.items.pop())?;
    let db = v.lock_db()?;
    let c = db.conn();
    c.execute(
        "UPDATE scopes SET canonical_root=?1",
        [format!("{}/", root.display())],
    )?;
    crate::schema::ensure_scope(c, &row)?;
    assert_eq!(
        c.query_row("SELECT canonical_root FROM scopes", [], |r| r
            .get::<_, String>(0))?,
        root.to_string_lossy()
    );
    let other = e.root.join("other");
    fs::create_dir(&other)?;
    c.execute(
        "UPDATE scopes SET canonical_root=?1",
        [other.to_string_lossy()],
    )?;
    assert!(matches!(
        crate::schema::ensure_scope(c, &row),
        Err(T3Error::InvalidProjectScope(_))
    ));
    Ok(())
}

#[test]
fn v2_same_slug_different_directories_aborts_migration() -> TestResult {
    let e = TestEnv::new("v2-conflict");
    seed_v2(&e)?;
    let c = Connection::open(e.vault_dir.join("index.sqlite"))?;
    let other = e.root.join("other");
    fs::create_dir(&other)?;
    c.execute(
        "UPDATE memories SET project_root=?1 WHERE id='pending'",
        [other.to_string_lossy()],
    )?;
    let err = MemoryVault::open_offline(&e.vault_dir)
        .err()
        .ok_or("conflicting owners merged")?;
    assert!(err.to_string().contains("record mismatch"), "{err}");
    assert_eq!(
        crate::schema::get_meta(&c, "engineering_version")?.as_deref(),
        Some("2")
    );
    assert!(!c.column_exists(None, "records", "deleted")?);
    Ok(())
}
