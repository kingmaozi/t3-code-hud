#[path = "migration_tests.rs"]
mod migration_tests;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("t3-mem-schema-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn explain_plan(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let rows = stmt.query_map([], |r| r.get::<_, String>(3)).unwrap();
    rows.map(|r| r.unwrap()).collect()
}

#[test]
fn opens_wal_mode_creates_all_tables_and_composite_indexes() {
    let dir = TestDir::new("wal");
    let db_path = dir.0.join("index.sqlite");
    let db = VaultDb::open(&db_path).unwrap();

    assert_eq!(
        get_meta(db.conn(), "engineering_version")
            .unwrap()
            .as_deref(),
        Some("4")
    );
    assert_eq!(
        db.conn()
            .query_row(
                "SELECT type FROM sqlite_schema WHERE name='memories'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "view"
    );
    assert!(
        !db.conn()
            .table_exists(None, "memories_pre_records")
            .unwrap()
    );
    assert_eq!(
        db.conn()
            .query_row("SELECT count(*) FROM vault_backups", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );

    let mode: String = db
        .conn()
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "wal");

    let fk: i64 = db
        .conn()
        .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);

    for expected_idx in [
        "idx_memory_vectors_model_dim",
        "records_updated",
        "records_module",
    ] {
        let idx: Option<String> = db
            .conn()
            .query_row(
                "SELECT name FROM sqlite_master WHERE type='index' AND name=?1",
                params![expected_idx],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(idx.as_deref(), Some(expected_idx), "missing {expected_idx}");
    }

    let cols = table_columns(db.conn(), "memories").unwrap();
    for (name, _) in MIGRATION_COLUMNS {
        assert!(cols.contains(name), "missing migrated column {name}");
    }
}

#[test]
fn upgrades_v1_schema_idempotently_backfills_fts_map_and_cleans_orphan_vectors() {
    let dir = TestDir::new("v1-upgrade");
    let db_path = dir.0.join("index.sqlite");

    // Create a v1-only memories table + legacy FTS row without memories_fts_map.
    {
        let raw = Connection::open(&db_path).unwrap();
        raw.execute_batch(
            "
            CREATE TABLE memories(
                id TEXT PRIMARY KEY,
                project_slug TEXT NOT NULL,
                project_root TEXT,
                module TEXT NOT NULL,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                agent TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE VIRTUAL TABLE memories_fts USING fts5(id UNINDEXED, title, content, tags, tokenize='unicode61');
            CREATE TABLE memory_vectors(id TEXT PRIMARY KEY, model_id TEXT NOT NULL, dim INTEGER NOT NULL, vec_f32 BLOB NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE vault_sync(file_path TEXT PRIMARY KEY, mtime_ms REAL NOT NULL, content_hash TEXT NOT NULL);
            INSERT INTO memories(id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at)
            VALUES ('mem_legacy1', 'proj', '/repo', 'constraints', 'constraint', 'Legacy', 'Body', 'user', '[]', 'h1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
            INSERT INTO memories_fts(id, title, content, tags) VALUES ('mem_legacy1', 'Legacy', 'Body', '');
            INSERT INTO memory_vectors(id, model_id, dim, vec_f32, updated_at) VALUES ('orphan_1', 'local', 2, X'0000803F00000000', '2026-01-01T00:00:00Z');
            ",
        )
        .unwrap();
    }

    let db = VaultDb::open(&db_path).unwrap();
    let cols = table_columns(db.conn(), "memories").unwrap();
    assert!(cols.contains("memory_scope"));
    assert!(cols.contains("worktree_id"));
    assert!(cols.contains("history_json"));

    // Verify memories_fts_map was backfilled from memories_fts!
    let mapped: Option<i64> = db
        .conn()
        .query_row(
            "SELECT fts_rowid FROM memories_fts_map WHERE id = 'mem_legacy1'",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap();
    assert!(mapped.is_some());

    // Deleting via delete_record_by_id removes FTS row via rowid without scan.
    delete_record_by_id(db.conn(), "mem_legacy1").unwrap();
    let fts_left: i64 = db
        .conn()
        .query_row("SELECT COUNT(*) FROM memories_fts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fts_left, 0);

    let removed = cleanup_orphan_vectors(db.conn()).unwrap();
    assert_eq!(removed, 1);
}

#[test]
fn explain_query_plan_verifies_no_table_scans_for_fts_delete_worktree_list_and_module_export() {
    let dir = TestDir::new("eqp");
    let db = VaultDb::open(dir.0.join("index.sqlite")).unwrap();

    // 1. FTS map lookup + FTS delete by rowid:
    //    - memories_fts_map lookup uses PK index (no table scans_fts_map).
    //    - FTS5 rowid delete uses `VIRTUAL TABLE INDEX 0:=` (exact rowid seek),
    //      NOT `VIRTUAL TABLE INDEX 0:` (full virtual table scan like `WHERE id = ?`).
    let fts_map_plan = explain_plan(
        db.conn(),
        "SELECT fts_rowid FROM memories_fts_map WHERE id = 'mem_1'",
    );
    assert!(
        fts_map_plan
            .iter()
            .all(|l| !l.contains("SCAN memories_fts_map")),
        "unexpected scan in fts_map_plan: {fts_map_plan:?}"
    );
    let fts_del_plan = explain_plan(db.conn(), "DELETE FROM memories_fts WHERE rowid = 1");
    assert!(
        fts_del_plan
            .iter()
            .any(|l| l.contains("VIRTUAL TABLE INDEX 0:=")),
        "expected FTS5 rowid index seek (`VIRTUAL TABLE INDEX 0:=`), got: {fts_del_plan:?}"
    );
    // Counterexample: unindexed `WHERE id = ?` causes a full scan (`VIRTUAL TABLE INDEX 0:` with no `=`).
    let bad_fts_plan = explain_plan(db.conn(), "DELETE FROM memories_fts WHERE id = 'mem_1'");
    assert!(
        bad_fts_plan
            .iter()
            .all(|l| !l.contains("VIRTUAL TABLE INDEX 0:=")),
        "expected unindexed id delete to lack rowid seek: {bad_fts_plan:?}"
    );

    // 2. Worktree-filtered list query: uses records_updated, no table scans.
    let wt_list_plan = explain_plan(
        db.conn(),
        "SELECT id FROM memories
         WHERE project_slug = 'proj' AND memory_scope = 'worktree' AND worktree_id = '~wt1'
         ORDER BY updated_at DESC, id ASC
         LIMIT 50",
    );
    assert!(
        wt_list_plan
            .iter()
            .all(|l| !l.contains("SCAN r") && !l.contains("SCAN s")),
        "unexpected scan in wt_list_plan: {wt_list_plan:?}"
    );
    assert!(
        wt_list_plan.iter().any(|l| l.contains("records_updated")),
        "expected composite worktree index in wt_list_plan: {wt_list_plan:?}"
    );

    // 3. Module Markdown export query: uses records_module, no table scans.
    let mod_export_plan = explain_plan(
        db.conn(),
        "SELECT id FROM memories
         WHERE project_slug = 'proj' AND module = 'constraints'
           AND memory_scope = 'worktree' AND worktree_id = '~wt1'
         ORDER BY updated_at DESC, id ASC",
    );
    assert!(
        mod_export_plan
            .iter()
            .all(|l| !l.contains("SCAN r") && !l.contains("SCAN s")),
        "unexpected scan in mod_export_plan: {mod_export_plan:?}"
    );
    assert!(
        mod_export_plan.iter().any(|l| l.contains("records_module")),
        "expected composite module index in mod_export_plan: {mod_export_plan:?}"
    );
}

#[test]
fn rejects_global_scope_and_unknown_scope_in_decoder_vectors_and_batched_ids() {
    let dir = TestDir::new("global-reject");
    let path = dir.0.join("index.sqlite");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(SCHEMA_BASE_SQL).unwrap();
    raw.execute_batch(include_str!("legacy_fixture.sql"))
        .unwrap();

    // Directly insert forbidden global and unknown-scope rows + vectors into SQLite.
    raw.execute_batch(
            "
            INSERT INTO memories(id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at, memory_scope, worktree_id)
            VALUES
              ('mem_g1', '_global', '/repo', 'constraints', 'constraint', 'G1', 'Body', 'user', '[]', 'h1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'global', ''),
              ('mem_g2', 'proj', '/repo', 'constraints', 'constraint', 'G2', 'Body', 'user', '[]', 'h2', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'global', ''),
              ('mem_u1', 'proj', '/repo', 'constraints', 'constraint', 'U1', 'Body', 'user', '[]', 'h3', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'weird_scope', ''),
              ('mem_ok', 'proj', '/repo', 'constraints', 'constraint', 'OK', 'Body', 'user', '[]', 'h4', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'shared', ''),
              ('mem_other', 'proj2', '/repo2', 'constraints', 'constraint', 'Other', 'Body', 'user', '[]', 'h5', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'shared', '');
            INSERT INTO memory_vectors(id, model_id, dim, vec_f32, updated_at)
            VALUES
              ('mem_g1', 'm1', 2, X'0000803F00000000', '2026-01-01T00:00:00Z'),
              ('mem_g2', 'm1', 2, X'0000803F00000000', '2026-01-01T00:00:00Z'),
              ('mem_u1', 'm1', 2, X'0000803F00000000', '2026-01-01T00:00:00Z'),
              ('mem_ok', 'm1', 2, X'0000803F00000000', '2026-01-01T00:00:00Z');
            ",
        )
        .unwrap();

    let db = VaultDb::open(&path).unwrap();
    assert_eq!(
        get_meta(db.conn(), "legacy_unmigrated_count")
            .unwrap()
            .as_deref(),
        Some("3")
    );
    // Decoder strictly rejects global and unknown scopes.
    assert!(parse_scope_strict(Some("global")).is_err());
    assert!(parse_scope_strict(Some("_global")).is_err());
    assert!(parse_scope_strict(Some("weird_scope")).is_err());
    let raw_sql = format!("SELECT {MEMORY_SELECT_COLS} FROM memories_pre_records WHERE id = ?1");
    assert!(
        db.conn()
            .query_row(&raw_sql, params!["mem_g2"], row_to_record)
            .is_err()
    );
    assert!(
        db.conn()
            .query_row(&raw_sql, params!["mem_u1"], row_to_record)
            .is_err()
    );

    // Vector loader excludes global and unknown rows.
    let vecs = load_all_vector_rows(db.conn()).unwrap();
    assert_eq!(vecs.len(), 1);
    assert_eq!(vecs[0].id, "mem_ok");
    assert_eq!(vecs[0].scope, MemoryScope::Shared);

    // get_records_by_ids filters out global and cross-project rows in SQL.
    let ids = vec![
        "mem_g1".to_owned(),
        "mem_g2".to_owned(),
        "mem_u1".to_owned(),
        "mem_ok".to_owned(),
        "mem_other".to_owned(),
    ];
    let fetched = get_records_by_ids(
        db.conn(),
        &ids,
        "proj",
        &["/repo".to_owned()],
        ScopeFilter::Auto,
        "",
    )
    .unwrap();
    assert_eq!(fetched.len(), 1);
    assert!(fetched.contains_key("mem_ok"));
}

#[cfg(unix)]
#[test]
fn rejects_symlink_parent_db_and_sidecars_on_open_and_open_readonly() {
    use std::os::unix::fs::symlink;

    let dir = TestDir::new("symlink-db");
    let outside = TestDir::new("symlink-db-out");

    // 1. Symlink parent directory rejected.
    let sym_dir = dir.0.join("evil-parent");
    symlink(&outside.0, &sym_dir).unwrap();
    assert!(matches!(
        VaultDb::open(sym_dir.join("index.sqlite")),
        Err(T3Error::SymlinkEscape { .. })
    ));

    // 2. Create real DB, then plant symlink -wal sidecar.
    let real_db = dir.0.join("real.sqlite");
    {
        let _db = VaultDb::open(&real_db).unwrap();
    }
    let wal_path = dir.0.join("real.sqlite-wal");
    let _ = fs::remove_file(&wal_path);
    let outside_wal = outside.0.join("fake-wal");
    fs::write(&outside_wal, b"evil").unwrap();
    symlink(&outside_wal, &wal_path).unwrap();

    assert!(matches!(
        VaultDb::open(&real_db),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        VaultDb::open_readonly(&real_db),
        Err(T3Error::SymlinkEscape { .. })
    ));
    fs::remove_file(&wal_path).unwrap();

    // 3. open_readonly succeeds on clean DB and blocks writes.
    let ro = VaultDb::open_readonly(&real_db).unwrap();
    assert!(ro.is_read_only());
    assert!(put_meta(ro.conn(), "k", "v").is_err());
}

#[test]
fn preserves_unknown_history_fields_losslessly_across_upsert() {
    let dir = TestDir::new("lossless-history");
    let path = dir.0.join("index.sqlite");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(include_str!("legacy_fixture.sql"))
        .unwrap();

    let legacy_hist = r#"[{"version":1,"title":"Old","content":"Body","updatedAt":"2026-01-01T00:00:00Z","agent":"user","customMeta":{"authorNote":"keep-me"}}]"#;
    raw.execute(
            "INSERT INTO memories(id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at, version, history_json, memory_scope, worktree_id)
             VALUES ('mem_hist1', 'proj', '/repo', 'constraints', 'constraint', 'Now', 'Now body', 'user', '[]', 'h1', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z', 2, ?1, 'shared', '')",
            params![legacy_hist],
        )
        .unwrap();

    let db = VaultDb::open(&path).unwrap();
    let mut rec = get_record_by_id(db.conn(), "mem_hist1").unwrap().unwrap();
    assert_eq!(rec.history.len(), 1);
    let original_rev_id = rec.history[0].revision_id.clone();

    // Upsert record back (e.g. after editing tags) and verify unknown field & selector survive!
    rec.tags.push("verified".to_owned());
    upsert_record(db.conn(), &rec).unwrap();

    let stored_raw: String = db
        .conn()
        .query_row(
            "SELECT history_json FROM memories WHERE id = 'mem_hist1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(stored_raw.contains("customMeta"));
    assert!(stored_raw.contains("keep-me"));
    assert!(stored_raw.contains(&original_rev_id));

    let reread = get_record_by_id(db.conn(), "mem_hist1").unwrap().unwrap();
    assert_eq!(reread.history[0].revision_id, original_rev_id);
}

#[test]
fn run_in_immediate_tx_rolls_back_on_deferred_fk_commit_failure_and_restores_autocommit() {
    let dir = TestDir::new("deferred-fk-commit-fail");
    let db_path = dir.0.join("index.sqlite");
    {
        let db = VaultDb::open(&db_path).unwrap();
        db.conn()
            .execute_batch(
                "
                CREATE TABLE fk_parent(id INTEGER PRIMARY KEY);
                CREATE TABLE fk_child(
                    id INTEGER PRIMARY KEY,
                    parent_id INTEGER NOT NULL REFERENCES fk_parent(id)
                );
                ",
            )
            .unwrap();

        assert!(db.conn().is_autocommit());

        // Defer FK enforcement until COMMIT so the INSERT succeeds inside the
        // transaction body and the error fires strictly inside `tx.commit()`.
        let commit_res = run_in_immediate_tx(db.conn(), |conn| {
            conn.execute_batch("PRAGMA defer_foreign_keys = ON;")
                .map_err(sqlite_err)?;
            conn.execute("INSERT INTO fk_child(id, parent_id) VALUES (1, 999)", [])
                .map_err(sqlite_err)?;
            Ok(())
        });
        assert!(
            matches!(commit_res, Err(T3Error::Sqlite(_))),
            "deferred FK violation must fail at COMMIT, got: {commit_res:?}"
        );
        assert!(
            db.conn().is_autocommit(),
            "connection MUST return to autocommit after failed COMMIT"
        );

        let child_count: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM fk_child", [], |r| r.get(0))
            .unwrap();
        assert_eq!(child_count, 0, "failed COMMIT must roll back inserted row");

        // Subsequent write in `run_in_immediate_tx` must actually commit (not stay
        // stranded in a leaked transaction!).
        run_in_immediate_tx(db.conn(), |conn| {
            put_meta(conn, "post_failed_commit", "durably-committed")
        })
        .unwrap();
        assert!(db.conn().is_autocommit());

        // When already inside an outer transaction, `run_in_immediate_tx` must
        // execute directly without taking over the outer commit/rollback lifecycle.
        db.conn().execute_batch("BEGIN IMMEDIATE").unwrap();
        assert!(!db.conn().is_autocommit());
        run_in_immediate_tx(db.conn(), |conn| {
            put_meta(conn, "outer_tx_rolled_back", "should-not-persist")
        })
        .unwrap();
        assert!(!db.conn().is_autocommit());
        db.conn().execute_batch("ROLLBACK").unwrap();
        assert!(db.conn().is_autocommit());
    }

    // Reopen a brand-new connection and verify the subsequent write persisted
    // while the rolled-back outer transaction did not.
    let reopened = VaultDb::open(&db_path).unwrap();
    assert_eq!(
        get_meta(reopened.conn(), "post_failed_commit")
            .unwrap()
            .as_deref(),
        Some("durably-committed")
    );
    assert_eq!(
        get_meta(reopened.conn(), "outer_tx_rolled_back").unwrap(),
        None
    );
}
