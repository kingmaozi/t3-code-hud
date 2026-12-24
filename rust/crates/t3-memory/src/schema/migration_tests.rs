use super::*;
use crate::vector_index::VectorIndex;

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

fn seed(path: &Path, version: &str) -> Result {
    let c = Connection::open(path)?;
    c.execute_batch(SCHEMA_BASE_SQL)?;
    c.execute_batch(include_str!("legacy_fixture.sql"))?;
    c.execute_batch(include_str!("legacy_records_fixture.sql"))?;
    c.execute_batch(backup::VAULT_BACKUPS_STRICT_MIGRATION_SQL)?;
    put_meta(&c, "engineering_version", version)?;
    put_meta(&c, "lexical_version", LEXICAL_VERSION)?;
    c.execute_batch(r#"
        INSERT INTO memories(id,project_slug,project_root,module,kind,title,content,agent,tags_json,content_hash,created_at,updated_at)
        VALUES
            ('past','alpha','/alpha','constraints','fact','Past','Old rule','A','[]','a','t','t'),
            ('current','alpha','/alpha','constraints','rule','Rule','Durable evidence','B','["pinned","extra"]','b','t','u'),
            ('private','alpha','/alpha','pitfalls','pitfall','Private','Needle rollback','C','["core"]','c','t','u'),
            ('second','beta','/beta','topics','note','Topic','Other evidence','D','[]','d','t','u'),
            ('orphan','beta',NULL,'topics','note','Missing','Retain','E','[]','e','t','u'),
            ('forbidden','_global','/beta','topics','note','Global','Retain','F','[]','f','t','u');
        UPDATE memories SET memory_scope='worktree',worktree_id='wt',branch_name='feature',
            version=7,hit_count=15,last_recalled_at='yesterday',
            history_json='[{"version":6,"title":"Before","content":"Old","agent":"C","updatedAt":"t","extra":true}]'
            WHERE id='private';
        UPDATE memories SET supersedes_id='past' WHERE id='current';
        INSERT INTO scopes(scope_key,project_slug,canonical_root,updated_at,record_gen)
            VALUES('alpha::shared','alpha','/alpha','t',2);
        INSERT INTO records(id,scope_key,record_type,title,statement,protected,raw_hash,norm_hash,
          current_rev_id,created_at,updated_at,lifecycle_state,subsystem)
          SELECT id,'alpha::shared','contract',title,content,id='current',content_hash,content_hash,
          'rev_'||id,created_at,updated_at,CASE id WHEN 'past' THEN 'superseded' ELSE 'active' END,'engine'
          FROM memories WHERE id IN ('past','current');
        CREATE TABLE revisions(rev_id TEXT PRIMARY KEY,record_id TEXT NOT NULL REFERENCES records(id),
            version INTEGER NOT NULL,title TEXT NOT NULL,statement TEXT NOT NULL,payload_json TEXT NOT NULL,
            anchors_json TEXT NOT NULL DEFAULT '[]',author TEXT NOT NULL,reason TEXT NOT NULL,created_at TEXT NOT NULL) STRICT;
        INSERT INTO revisions SELECT current_rev_id,id,version,title,statement,'{}','[]','original','create',created_at FROM records;
        CREATE VIEW legacy_engineering AS SELECT * FROM memories WHERE project_root LIKE '/%';
        CREATE TRIGGER mirror_update AFTER UPDATE ON memories BEGIN SELECT 1; END;
        CREATE TRIGGER vector_gen_insert AFTER INSERT ON memory_vectors BEGIN SELECT 1 FROM memories; END;
        CREATE TRIGGER snapshot_change AFTER UPDATE OF current_rev_id ON records BEGIN SELECT 1 FROM memories; END;
        INSERT INTO memories_fts VALUES('stale','obsolete','stale','');
    "#)?;
    for id in ["private", "second", "forbidden"] {
        assert!(put_vector(&c, id, "local", &[1., 0.], "t")?);
    }
    Ok(())
}

#[test]
fn upgrades_v1_and_v2_with_receipt_exact_projection_and_scoped_search() -> Result {
    for version in ["1", "2"] {
        let dir = TestDir::new("migration");
        let path = dir.0.join("index.sqlite");
        seed(&path, version)?;
        let db = VaultDb::open(&path)?;
        let c = db.conn();
        let count = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
        assert_eq!(get_meta(c, "engineering_version")?.as_deref(), Some("4"));
        assert_eq!(
            get_meta(c, "legacy_unmigrated_count")?.as_deref(),
            Some("2")
        );
        let (backup,size,hash):(String,i64,String)=c.query_row("SELECT backup_path,size_bytes,sha256 FROM vault_backups WHERE id=(SELECT value FROM meta WHERE key='records_migration_backup_id')",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        let bytes = fs::read(&backup)?;
        assert_eq!(i64::try_from(bytes.len())?, size);
        assert_eq!(t3_core::sha256_hex(&bytes), hash);
        let snapshot = Connection::open_with_flags(backup, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(
            get_meta(&snapshot, "engineering_version")?.as_deref(),
            Some(version)
        );
        assert!(!table_columns(&snapshot, "records")?.contains("kind"));
        assert_eq!(count("SELECT count(*) FROM memories_pre_records")?, 6);
        assert_eq!(count("SELECT count(*) FROM memories")?, 4);
        assert_eq!(count("SELECT count(*) FROM records WHERE protected=1")?, 2);
        assert_eq!(
            count(
                "SELECT count(*) FROM records WHERE subsystem='engine' AND lifecycle_state='superseded'"
            )?,
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM revisions WHERE author='original'")?,
            2
        );
        assert_eq!(
            count("SELECT count(*) FROM revisions WHERE record_id='private' AND reason='legacy'")?,
            1
        );
        assert_eq!(
            count(
                "SELECT count(*) FROM edges WHERE src_id='current' AND dst_id='past' AND rel_type='supersedes'"
            )?,
            1
        );
        assert_eq!(
            count(
                "SELECT count(*) FROM sqlite_schema WHERE name='legacy_engineering' OR (type='trigger' AND (name LIKE 'mirror_%' OR name LIKE 'vector_gen_%' OR tbl_name='memories_pre_records'))"
            )?,
            0
        );
        assert_eq!(
            c.prepare("SELECT * FROM memories")?
                .column_names()
                .collect::<Vec<_>>()
                .join(", "),
            MEMORY_SELECT_COLS
        );
        let before = format!(
            "SELECT {MEMORY_SELECT_COLS} FROM memories_pre_records WHERE id NOT IN ('orphan','forbidden')"
        );
        for diff in [
            format!("{before} EXCEPT SELECT * FROM memories"),
            format!("SELECT * FROM memories EXCEPT {before}"),
        ] {
            assert_eq!(count(&format!("SELECT count(*) FROM ({diff})"))?, 0);
        }
        assert_eq!(c.query_row("SELECT project_root,memory_scope,worktree_id,created_at,updated_at FROM memories
            WHERE project_slug=?1 AND lower(trim(memory_scope))='worktree' AND worktree_id=?2 AND updated_at>=?3
            ORDER BY updated_at DESC LIMIT 16",["alpha","wt","t"],|r|r.get::<_,String>(0))?,"/alpha");
        assert_eq!(
            c.query_row(
                "SELECT id FROM memories_fts WHERE memories_fts MATCH 'needle'",
                [],
                |r| r.get::<_, String>(0)
            )?,
            "private"
        );
        let index = VectorIndex::load_from_db(c)?;
        assert_eq!(index.total_vectors(), 2);
        assert_eq!(
            index.top_k_filtered(
                "alpha",
                "local",
                &[1., 0.],
                1,
                None,
                (ScopeFilter::Worktree, "wt")
            )[0]
            .id,
            "private"
        );
        assert!(
            index
                .top_k_filtered(
                    "alpha",
                    "local",
                    &[1., 0.],
                    1,
                    None,
                    (ScopeFilter::Worktree, "other")
                )
                .is_empty()
        );
        assert_eq!(cleanup_orphan_vectors(c)?, 0);
        assert_eq!(count("SELECT count(*) FROM memory_vectors")?, 3);
        assert!(c.execute("UPDATE memories SET title='bad'", []).is_err());
        let reopened = VaultDb::open(&path)?;
        assert_eq!(
            reopened
                .conn()
                .query_row("SELECT count(*) FROM vault_backups", [], |r| r
                    .get::<_, i64>(0))?,
            1
        );
    }
    Ok(())
}

#[test]
fn receipt_and_validation_failures_roll_back_ddl_data_and_publication() -> Result {
    for (injection, reason) in [
        (
            "CREATE TRIGGER fault BEFORE INSERT ON vault_backups BEGIN SELECT RAISE(IGNORE); END;",
            "receipt",
        ),
        (
            "CREATE TRIGGER fault AFTER UPDATE OF raw_hash ON records BEGIN UPDATE records SET title='corrupt' WHERE id=NEW.id; END;",
            "record mismatch",
        ),
        (
            "CREATE TRIGGER fault AFTER UPDATE OF raw_hash ON records BEGIN DELETE FROM memory_vectors WHERE id='private'; END;",
            "vector mismatch",
        ),
    ] {
        let dir = TestDir::new("migration-fault");
        let path = dir.0.join("index.sqlite");
        seed(&path, "2")?;
        let c = Connection::open(&path)?;
        c.execute_batch(injection)?;
        let err = VaultDb::open(&path)
            .err()
            .ok_or("fault did not abort migration")?;
        assert!(err.to_string().contains(reason), "{err}");
        assert_eq!(get_meta(&c, "engineering_version")?.as_deref(), Some("2"));
        assert_eq!(get_meta(&c, "records_migration_backup_id")?, None);
        assert!(!table_columns(&c, "records")?.contains("kind"));
        assert!(!c.table_exists(None, "memories_pre_records")?);
        assert_eq!(
            c.query_row(
                "SELECT type FROM sqlite_schema WHERE name='memories'",
                [],
                |r| r.get::<_, String>(0)
            )?,
            "table"
        );
        for (table, n) in [
            ("memories", 6),
            ("records", 2),
            ("memory_vectors", 3),
            ("vault_backups", 0),
        ] {
            assert_eq!(
                c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))?,
                n
            );
        }
        assert_eq!(
            c.query_row("SELECT title FROM records WHERE id='current'", [], |r| {
                r.get::<_, String>(0)
            })?,
            "Rule"
        );
        assert!(
            fs::read_dir(&dir.0)?
                .filter_map(std::result::Result::ok)
                .all(|e| !e.file_name().to_string_lossy().starts_with("pre-records-"))
        );
        c.execute_batch("DROP TRIGGER fault")?;
        let _retry = VaultDb::open(&path)?;
    }
    Ok(())
}

#[test]
fn concurrent_openers_publish_one_receipt_and_one_import() -> Result {
    let dir = TestDir::new("migration-race");
    let path = dir.0.join("index.sqlite");
    seed(&path, "2")?;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || -> T3Result<_> {
                barrier.wait();
                let db = VaultDb::open(path)?;
                get_meta(db.conn(), "records_migration_backup_id")
            })
        })
        .collect();
    let mut receipts = HashSet::new();
    for handle in handles {
        receipts.insert(
            handle
                .join()
                .map_err(|_| "opener failed")??
                .ok_or("missing receipt")?,
        );
    }
    assert_eq!(receipts.len(), 1);
    let c = Connection::open(&path)?;
    assert_eq!(
        c.query_row("SELECT count(*) FROM vault_backups", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        c.query_row("SELECT count(*) FROM revisions", [], |r| r.get::<_, i64>(0))?,
        5
    );
    Ok(())
}

#[test]
fn in_memory_migration_needs_no_disk_receipt() -> Result {
    let dir = TestDir::new("migration-in-memory");
    let guard = SafePathGuard::new(&dir.0)?;
    let db = VaultDb {
        conn: Connection::open_in_memory()?,
        db_path: PathBuf::from(":memory:"),
        read_only: false,
    };
    db.conn()
        .execute_batch(include_str!("legacy_fixture.sql"))?;
    migration::ensure_schema(&db, &guard, Path::new("."))?;
    assert_eq!(
        get_meta(db.conn(), "engineering_version")?.as_deref(),
        Some("4")
    );
    assert_eq!(get_meta(db.conn(), "records_migration_backup_id")?, None);
    assert!(db.conn().table_exists(None, "memories_pre_records")?);
    Ok(())
}

#[test]
fn v2_shared_stale_and_null_worktree_ids_normalize_without_changing_archive() -> Result {
    let dir = TestDir::new("migration-shared");
    let path = dir.0.join("index.sqlite");
    seed(&path, "2")?;
    let c = Connection::open(&path)?;
    c.execute_batch(
        "ALTER TABLE memories DROP COLUMN worktree_id;
        ALTER TABLE memories ADD COLUMN worktree_id TEXT;
        UPDATE memories SET worktree_id='wt-stale' WHERE id='current';
        UPDATE memories SET worktree_id='wt' WHERE id='private';",
    )?;
    let db = VaultDb::open(&path)?;
    let c = db.conn();
    assert_eq!(get_meta(c, "engineering_version")?.as_deref(), Some("4"));
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM scopes WHERE scope_key LIKE '%::shared' AND worktree_id=''",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    let unchanged: i64 = c.query_row(
        "SELECT count(*) FROM memories_pre_records
         WHERE (id='current' AND worktree_id='wt-stale') OR (id='past' AND worktree_id IS NULL)",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(unchanged, 2);
    Ok(())
}

#[test]
fn v2_mirrored_fields_refresh_from_legacy_without_losing_engineering_metadata() -> Result {
    let dir = TestDir::new("migration-mirror");
    let path = dir.0.join("index.sqlite");
    seed(&path, "2")?;
    let c = Connection::open(&path)?;
    c.execute_batch(
        "INSERT INTO scopes(scope_key,project_slug,canonical_root,worktree_id,updated_at)
        VALUES('alpha::wt::wt','alpha','/alpha','wt','t');
        UPDATE records SET scope_key='alpha::wt::wt',protected=0,legacy_module='topics',
            title='stale',statement='stale' WHERE id='current';",
    )?;
    let db = VaultDb::open(&path)?;
    let refreshed: bool = db.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM records r JOIN revisions v ON v.rev_id=r.current_rev_id
         WHERE r.id='current' AND r.scope_key='alpha::shared' AND r.protected=1
           AND r.legacy_module='constraints' AND r.title='Rule' AND r.statement='Durable evidence'
           AND r.subsystem='engine' AND r.lifecycle_state='active'
           AND v.title=r.title AND v.statement=r.statement AND v.rev_id<>'rev_current')",
        [],
        |r| r.get(0),
    )?;
    assert!(refreshed);
    Ok(())
}

#[test]
fn v2_existing_id_cannot_move_between_projects() -> Result {
    let dir = TestDir::new("migration-id-conflict");
    let path = dir.0.join("index.sqlite");
    seed(&path, "2")?;
    let c = Connection::open(&path)?;
    c.execute(
        "UPDATE memories SET project_slug='beta',project_root='/beta' WHERE id='current'",
        [],
    )?;
    let err = VaultDb::open(&path).err().ok_or("record changed owners")?;
    assert!(
        err.to_string().contains("scope or lifecycle counts"),
        "{err}"
    );
    assert_eq!(get_meta(&c, "engineering_version")?.as_deref(), Some("2"));
    let owner: String = c.query_row(
        "SELECT scope_key FROM records WHERE id='current'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(owner, "alpha::shared");
    Ok(())
}

#[test]
fn v3_to_v4_additive_upgrade_backs_up_and_adds_governance_tables() -> Result {
    let dir = TestDir::new("migration-v3-v4");
    let path = dir.0.join("index.sqlite");
    // Start from a v2 fixture, upgrade to v4, then simulate a pure v3 file DB by
    // creating a genuine v3 schema without v4 columns/tables.
    let c = Connection::open(&path)?;
    c.execute_batch(SCHEMA_BASE_SQL)?;
    c.execute_batch(backup::VAULT_BACKUPS_STRICT_MIGRATION_SQL)?;
    c.execute_batch(
        "CREATE TABLE scopes (
            scope_key TEXT PRIMARY KEY, project_slug TEXT NOT NULL,
            canonical_root TEXT NOT NULL, worktree_id TEXT NOT NULL DEFAULT '',
            record_gen INTEGER NOT NULL DEFAULT 0, vector_gen INTEGER NOT NULL DEFAULT 0,
            updated_at TEXT NOT NULL
        ) STRICT;
        CREATE TABLE records (
            id TEXT PRIMARY KEY, scope_key TEXT NOT NULL REFERENCES scopes(scope_key),
            subsystem TEXT NOT NULL DEFAULT 'core',
            record_type TEXT NOT NULL CHECK (record_type IN ('contract','regression','decision')),
            vault_tier TEXT NOT NULL DEFAULT 'verified',
            lifecycle_state TEXT NOT NULL DEFAULT 'active',
            evidence_state TEXT NOT NULL DEFAULT 'unverified',
            protected INTEGER NOT NULL DEFAULT 0, redirect_to TEXT,
            kind TEXT NOT NULL DEFAULT 'fact', agent TEXT NOT NULL DEFAULT '',
            tags_json TEXT NOT NULL DEFAULT '[]', hit_count INTEGER NOT NULL DEFAULT 0,
            last_recalled_at TEXT, branch_name TEXT NOT NULL DEFAULT '',
            supersedes_id TEXT, history_json TEXT NOT NULL DEFAULT '[]',
            deleted INTEGER NOT NULL DEFAULT 0, legacy_content_hash TEXT,
            legacy_module TEXT NOT NULL DEFAULT 'constraints',
            title TEXT NOT NULL, statement TEXT NOT NULL,
            payload_json TEXT NOT NULL DEFAULT '{}', anchors_json TEXT NOT NULL DEFAULT '[]',
            raw_hash TEXT NOT NULL, norm_hash TEXT NOT NULL,
            current_rev_id TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL, updated_at TEXT NOT NULL
        ) STRICT;
        CREATE TABLE legacy_unmigrated(id TEXT PRIMARY KEY) STRICT;
        INSERT INTO scopes VALUES('alpha::shared','alpha','/alpha','',1,0,'2026-01-01T00:00:00Z');
        INSERT INTO records(id,scope_key,record_type,title,statement,raw_hash,norm_hash,current_rev_id,created_at,updated_at)
        VALUES('r1','alpha::shared','contract','Keep WAL','Always keep WAL','rh','nh','rev1','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
    )?;
    put_meta(&c, "engineering_version", "3")?;
    put_meta(&c, "lexical_version", LEXICAL_VERSION)?;
    drop(c);

    let db = VaultDb::open(&path)?;
    let conn = db.conn();
    assert_eq!(get_meta(conn, "engineering_version")?.as_deref(), Some("4"));
    assert!(get_meta(conn, "v4_migration_backup_id")?.is_some());
    assert!(conn.table_exists(None, "dream_state")?);
    assert!(conn.table_exists(None, "conflict_queue")?);
    assert!(conn.column_exists(None, "records", "source_origin")?);
    assert!(conn.column_exists(None, "records", "defect_state")?);
    assert!(conn.column_exists(None, "records", "release_blocker")?);
    let preserved: String =
        conn.query_row("SELECT source_origin FROM records WHERE id='r1'", [], |r| {
            r.get(0)
        })?;
    assert_eq!(preserved, "agent");
    Ok(())
}
