//! A single writer transaction owns the cutoff, receipt, import and validation.
use super::{
    MEMORY_SELECT_COLS, MIGRATION_COLUMNS, RECORD_SOURCE, SCHEMA_BASE_SQL, VaultDb,
    backfill_fts_map_idempotent, backup, delete_meta, get_meta, parse_history_json, put_meta,
    run_in_immediate_tx, sqlite_err, table_columns,
};
use rusqlite::{Connection, OpenFlags, params};
use std::path::Path;
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result, content_hash_for, sha256_hex};

const RECORD_COLUMNS: &[(&str, &str)] = &[
    ("kind", "TEXT NOT NULL DEFAULT 'fact'"),
    ("agent", "TEXT NOT NULL DEFAULT ''"),
    ("tags_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("hit_count", "INTEGER NOT NULL DEFAULT 0"),
    ("last_recalled_at", "TEXT"),
    ("branch_name", "TEXT NOT NULL DEFAULT ''"),
    ("supersedes_id", "TEXT"),
    ("history_json", "TEXT NOT NULL DEFAULT '[]'"),
    (
        "deleted",
        "INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0,1))",
    ),
    ("legacy_content_hash", "TEXT"),
];

const V4_RECORD_COLUMNS: &[(&str, &str)] = &[
    (
        "source_origin",
        "TEXT NOT NULL DEFAULT 'agent' CHECK (source_origin IN ('agent','companion_boss','dream','migrated'))",
    ),
    (
        "defect_state",
        "TEXT CHECK (defect_state IS NULL OR defect_state IN ('open','deferred','fixed','wontfix'))",
    ),
    (
        "severity",
        "TEXT CHECK (severity IS NULL OR severity IN ('critical','high','medium','low'))",
    ),
    (
        "release_blocker",
        "INTEGER NOT NULL DEFAULT 0 CHECK (release_blocker IN (0,1))",
    ),
    ("evidence_ref", "TEXT"),
];

/// Pass A war-report columns appended to `dream_state`; added idempotently on
/// every writable open so pre-existing v4 databases keep their rows intact.
const DREAM_STATE_COLUMNS: &[(&str, &str)] = &[
    ("last_merged_count", "INTEGER NOT NULL DEFAULT 0"),
    ("last_conflicts_queued", "INTEGER NOT NULL DEFAULT 0"),
    ("last_outcome", "TEXT NOT NULL DEFAULT ''"),
];

const V4_TABLES_SQL: &str = "
CREATE INDEX IF NOT EXISTS records_release_blockers
    ON records(scope_key,lifecycle_state,defect_state,release_blocker);

CREATE TABLE IF NOT EXISTS dream_state (
    scope_key        TEXT PRIMARY KEY,
    last_run_at_ms   INTEGER NOT NULL DEFAULT 0,
    last_source_hash TEXT NOT NULL DEFAULT '',
    last_record_gen  INTEGER NOT NULL DEFAULT 0,
    auto_enabled     INTEGER NOT NULL DEFAULT 1 CHECK (auto_enabled IN (0,1)),
    cooldown_secs    INTEGER NOT NULL DEFAULT 600 CHECK (cooldown_secs >= 0),
    last_merged_count INTEGER NOT NULL DEFAULT 0,
    last_conflicts_queued INTEGER NOT NULL DEFAULT 0,
    last_outcome     TEXT NOT NULL DEFAULT '',
    updated_at       TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS conflict_queue (
    id                 TEXT PRIMARY KEY,
    scope_key          TEXT NOT NULL,
    existing_record_id TEXT NOT NULL REFERENCES records(id),
    proposed_record_id TEXT NOT NULL REFERENCES records(id),
    conflict_reason    TEXT NOT NULL,
    summary            TEXT NOT NULL,
    status             TEXT NOT NULL DEFAULT 'open'
        CHECK (status IN ('open','resolved_keep_old','resolved_accept_new','resolved_merged','dismissed')),
    created_at         TEXT NOT NULL,
    resolved_at        TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS idx_conflict_queue_scope_status
    ON conflict_queue(scope_key,status);
";

fn add_columns(c: &Connection, table: &str, columns: &[(&str, &str)]) -> T3Result<()> {
    let present = table_columns(c, table)?;
    for (name, ddl) in columns {
        if !present.contains(*name) {
            c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {ddl}"))
                .map_err(sqlite_err)?;
        }
    }
    Ok(())
}

fn version(c: &Connection) -> T3Result<Option<String>> {
    if c.table_exists(None, "meta").map_err(sqlite_err)? {
        get_meta(c, "engineering_version")
    } else {
        Ok(None)
    }
}

pub(super) fn ensure_schema(db: &VaultDb, guard: &SafePathGuard, parent: &Path) -> T3Result<()> {
    let c = &db.conn;
    if version(c)?.as_deref() == Some("4") {
        // Existing v4 databases predate the Pass A war-report columns; append
        // them idempotently (defaults leave prior rows and counts untouched).
        if c.table_exists(None, "dream_state").map_err(sqlite_err)? {
            run_in_immediate_tx(c, |tx| add_columns(tx, "dream_state", DREAM_STATE_COLUMNS))?;
        }
        return backfill_fts_map_idempotent(c);
    }
    let state = if parent == Path::new(".") {
        Path::new("_state").to_path_buf()
    } else {
        parent.join("_state")
    };
    #[cfg(unix)]
    let _dir = guard.open_verified_dir(&state, true)?;
    #[cfg(not(unix))]
    std::fs::create_dir_all(guard.anchor().join(&state))?;
    let _lock = FlockGuard::lock_exclusive_in_guard(guard, state.join("vault.lock"))?;
    let mut published = None;
    run_in_immediate_tx(c, |c| {
        let v = version(c)?;
        match v.as_deref() {
            Some("4") => return Ok(()),
            Some("3") => {
                // Additive v3 -> v4 upgrade: back up file-backed DB before DDL.
                c.execute_batch(backup::VAULT_BACKUPS_STRICT_MIGRATION_SQL)
                    .map_err(sqlite_err)?;
                if c.path() != Some("") {
                    let source = Connection::open_with_flags(
                        &db.db_path,
                        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                    )
                    .map_err(sqlite_err)?;
                    let dest = db.db_path.with_file_name(format!(
                        "pre-v4-{}.sqlite",
                        crate::time::generate_backup_id()
                    ));
                    let (receipt, file) = backup::backup_vacuum_into(&source, c, &dest)?;
                    published = Some(file);
                    put_meta(c, "v4_migration_backup_id", &receipt.id)?;
                }
                add_columns(c, "records", V4_RECORD_COLUMNS)?;
                c.execute_batch(V4_TABLES_SQL).map_err(sqlite_err)?;
                add_columns(c, "dream_state", DREAM_STATE_COLUMNS)?;
                put_meta(c, "engineering_version", "4")?;
                if version(c)?.as_deref() != Some("4") {
                    return Err(T3Error::Sqlite(
                        "failed to publish engineering version 4".into(),
                    ));
                }
                backfill_fts_map_idempotent(c)?;
                return Ok(());
            }
            None | Some("0" | "1" | "2") => (),
            _ => return Err(T3Error::Sqlite("unsupported engineering version".into())),
        }
        let legacy = c.table_exists(None, "memories").map_err(sqlite_err)?;
        if !legacy && v.is_some() {
            return Err(T3Error::Sqlite("missing legacy memories table".into()));
        }
        c.execute_batch(backup::VAULT_BACKUPS_STRICT_MIGRATION_SQL)
            .map_err(sqlite_err)?;
        let receipt = if legacy && c.path() != Some("") {
            let source = Connection::open_with_flags(
                &db.db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(sqlite_err)?;
            let dest = db.db_path.with_file_name(format!(
                "pre-records-{}.sqlite",
                crate::time::generate_backup_id()
            ));
            let (receipt, file) = backup::backup_vacuum_into(&source, c, &dest)?;
            published = Some(file);
            Some(receipt)
        } else {
            None
        };
        c.execute_batch(SCHEMA_BASE_SQL).map_err(sqlite_err)?;
        if let Some(receipt) = receipt {
            put_meta(c, "records_migration_backup_id", &receipt.id)?;
            if get_meta(c, "records_migration_backup_id")?.as_deref() != Some(receipt.id.as_str()) {
                return Err(T3Error::Sqlite(
                    "missing migration backup receipt ID".into(),
                ));
            }
        }
        add_columns(c, "vault_sync", &[("file_size", "INTEGER")])?;
        c.execute_batch("CREATE INDEX IF NOT EXISTS idx_memory_vectors_model_dim ON memory_vectors(model_id,dim);
            CREATE INDEX IF NOT EXISTS idx_memories_fts_rowid ON memories_fts_map(fts_rowid);").map_err(sqlite_err)?;
        c.execute_batch(include_str!("engineering.sql"))
            .map_err(sqlite_err)?;
        add_columns(c, "records", RECORD_COLUMNS)?;
        add_columns(c, "records", V4_RECORD_COLUMNS)?;
        c.execute_batch(V4_TABLES_SQL).map_err(sqlite_err)?;
        add_columns(c, "dream_state", DREAM_STATE_COLUMNS)?;
        if legacy {
            add_columns(c, "memories", &MIGRATION_COLUMNS)?;
            c.execute_batch(include_str!("retire.sql"))
                .map_err(sqlite_err)?;
        }
        install_triggers(c)?;
        if legacy {
            import(c)?;
        }
        delete_meta(c, "lexical_version")?;
        backfill_fts_map_idempotent(c)?;
        if legacy {
            validate(c)?;
            c.execute_batch(
                "DROP VIEW temp.legacy_engineering;
                DROP TABLE temp.migration_roots; DROP TABLE temp.expected; DROP TABLE temp.expected_vectors;
                ALTER TABLE memories RENAME TO memories_pre_records;",
            )
            .map_err(sqlite_err)?;
        }
        c.execute_batch(&format!(
            "CREATE VIEW memories AS SELECT {MEMORY_SELECT_COLS} FROM {RECORD_SOURCE}"
        ))
        .map_err(sqlite_err)?;
        put_meta(c, "engineering_version", "4")?;
        if version(c)?.as_deref() != Some("4") {
            return Err(T3Error::Sqlite(
                "failed to publish engineering version".into(),
            ));
        }
        Ok(())
    })?;
    if let Some(mut file) = published {
        file.disarm();
    }
    Ok(())
}

fn install_triggers(c: &Connection) -> T3Result<()> {
    for (name, event, ids) in [
        ("add", "INSERT ON memory_vectors", "NEW.id"),
        ("change", "UPDATE ON memory_vectors", "OLD.id,NEW.id"),
        ("remove", "DELETE ON memory_vectors", "OLD.id"),
    ] {
        c.execute_batch(&format!("CREATE TRIGGER scope_vector_{name} AFTER {event} BEGIN
            UPDATE scopes SET vector_gen=vector_gen+1 WHERE scope_key IN (SELECT scope_key FROM records WHERE id IN ({ids}));
            INSERT INTO meta(key,value) SELECT DISTINCT 'vector_gen:'||project_slug,'1' FROM scopes
                WHERE scope_key IN (SELECT scope_key FROM records WHERE id IN ({ids}))
                ON CONFLICT(key) DO UPDATE SET value=CAST(value AS INTEGER)+1;
            END;")).map_err(sqlite_err)?;
    }
    c.execute_batch("CREATE TRIGGER record_vector_move AFTER UPDATE OF scope_key ON records
        WHEN OLD.scope_key<>NEW.scope_key AND EXISTS(SELECT 1 FROM memory_vectors WHERE id=NEW.id)
        BEGIN
            UPDATE scopes SET vector_gen=vector_gen+1 WHERE scope_key IN (OLD.scope_key,NEW.scope_key);
            INSERT INTO meta(key,value) SELECT DISTINCT 'vector_gen:'||project_slug,'1' FROM scopes
                WHERE scope_key IN (OLD.scope_key,NEW.scope_key)
                ON CONFLICT(key) DO UPDATE SET value=CAST(value AS INTEGER)+1;
        END;").map_err(sqlite_err)?;
    for (name, event, reason) in [
        ("create", "INSERT ON records", "create"),
        (
            "change",
            "UPDATE OF current_rev_id ON records WHEN NEW.current_rev_id <> OLD.current_rev_id",
            "change",
        ),
    ] {
        c.execute_batch(&format!("CREATE TRIGGER snapshot_{name} AFTER {event} BEGIN
            INSERT INTO revisions(rev_id,record_id,version,title,statement,payload_json,anchors_json,author,reason,created_at)
            VALUES(NEW.current_rev_id,NEW.id,NEW.version,NEW.title,NEW.statement,NEW.payload_json,NEW.anchors_json,NEW.agent,'{reason}',NEW.updated_at);
            INSERT INTO operations VALUES(NEW.current_rev_id,NEW.scope_key,'{reason}',
                json_object('id',NEW.id,'tier',NEW.vault_tier,'lifecycle',NEW.lifecycle_state,'evidence',NEW.evidence_state),NEW.updated_at);
            UPDATE scopes SET record_gen=record_gen+1,updated_at=NEW.updated_at WHERE scope_key=NEW.scope_key;
        END;")).map_err(sqlite_err)?;
    }
    Ok(())
}

// Resolve each spelling once, leaving the original memories and backup untouched.
fn stage_roots(c: &Connection) -> T3Result<()> {
    c.execute_batch(
        "CREATE TEMP TABLE migration_roots(
        original TEXT PRIMARY KEY, canonical TEXT NOT NULL) STRICT;",
    )
    .map_err(sqlite_err)?;
    let mut roots = c
        .prepare(
            "SELECT project_root FROM legacy_engineering
        UNION SELECT canonical_root FROM scopes",
        )
        .map_err(sqlite_err)?;
    let mut insert = c
        .prepare("INSERT INTO migration_roots VALUES(?1,?2)")
        .map_err(sqlite_err)?;
    let rows = roots
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(sqlite_err)?;
    for row in rows {
        let original = row.map_err(sqlite_err)?;
        let path = Path::new(&original);
        // Never resolve a foreign platform's absolute path relative to this process.
        let canonical = if path.is_absolute() {
            t3_core::normalize_project_root(path)
        } else {
            path.to_path_buf()
        };
        let normalized = canonical.to_str().ok_or_else(|| {
            T3Error::InvalidProjectScope("non-UTF-8 canonical project root".into())
        })?;
        insert
            .execute(params![original, normalized])
            .map_err(sqlite_err)?;
    }
    Ok(())
}

fn import(c: &Connection) -> T3Result<()> {
    c.execute_batch(include_str!("legacy.sql"))
        .map_err(sqlite_err)?;
    stage_roots(c)?;
    c.execute_batch(include_str!("import.sql"))
        .map_err(sqlite_err)?;
    let mut stmt = c
        .prepare(
            "SELECT m.id,m.content,m.history_json,m.content_hash,e.is_new
        FROM legacy_engineering m JOIN expected e USING(id)",
        )
        .map_err(sqlite_err)?;
    let mut rows = stmt.query([]).map_err(sqlite_err)?;
    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let field = |i| row.get::<_, String>(i).map_err(sqlite_err);
        let id = field(0)?;
        let content = field(1)?;
        let raw = sha256_hex(content.as_bytes());
        let norm = content_hash_for(&content);
        c.prepare_cached("UPDATE expected SET raw_hash=?2,norm_hash=?3 WHERE id=?1")
            .map_err(sqlite_err)?
            .execute(params![id, raw, norm])
            .map_err(sqlite_err)?;
        c.prepare_cached("UPDATE records SET raw_hash=?2,norm_hash=?3,legacy_content_hash=nullif(?4,?3) WHERE id=?1").map_err(sqlite_err)?
            .execute(params![id,raw,norm,field(3)?]).map_err(sqlite_err)?;
        if row.get::<_, bool>(4).map_err(sqlite_err)? {
            for rev in parse_history_json(&id, &field(2)?) {
                let key =
                    sha256_hex(format!("{}:{}:{}", id, rev.version, rev.revision_id).as_bytes());
                c.prepare_cached("INSERT INTO revisions(rev_id,record_id,version,title,statement,payload_json,author,reason,created_at)
                    VALUES(?1,?2,?3,?4,?5,'{}',?6,'legacy',?7) ON CONFLICT(rev_id) DO NOTHING").map_err(sqlite_err)?
                    .execute(params![key,id,rev.version,rev.title,rev.content,rev.agent,rev.updated_at]).map_err(sqlite_err)?;
            }
        }
    }
    Ok(())
}

fn validate(c: &Connection) -> T3Result<()> {
    let invalid: Option<String> = c
        .query_row(include_str!("validate.sql"), [], |r| r.get(0))
        .map_err(sqlite_err)?;
    if let Some(reason) = invalid {
        return Err(T3Error::Sqlite(format!(
            "records migration failed: {reason}"
        )));
    }
    c.execute_batch("INSERT INTO memories_fts(memories_fts) VALUES('integrity-check')")
        .map_err(sqlite_err)?;
    let ok: String = c
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(sqlite_err)?;
    if ok != "ok" {
        return Err(T3Error::Sqlite(
            "records migration failed: quick_check".into(),
        ));
    }
    Ok(())
}
