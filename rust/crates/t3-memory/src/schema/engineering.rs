//! Legacy clients keep writing memories. Mirror content changes inside their own
//! transactions without requiring custom SQLite functions on those connections.
use super::{delete_meta, get_meta, put_meta, run_in_immediate_tx, sqlite_err, upsert_record};
use crate::time::generate_revision_id;
use rusqlite::{Connection, params};
use t3_core::{T3Error, T3Result, contains_secret, sha256_hex};
use t3_protocol::memory::{EdgeType, EvidenceState, MemoryRecord, RecordSpec, VaultTier};

pub(super) fn migrate(conn: &Connection) -> T3Result<()> {
    run_in_immediate_tx(conn, |c| {
        let version = get_meta(c, "engineering_version")?;
        if version.as_deref() == Some("1") {
            // Replace only the v1 projections. Existing records and immutable history stay intact.
            c.execute_batch(
                "DROP TRIGGER IF EXISTS mirror_insert;
                DROP TRIGGER IF EXISTS mirror_update;
                DROP TRIGGER IF EXISTS snapshot_create;
                DROP TRIGGER IF EXISTS snapshot_change;
                DROP VIEW IF EXISTS legacy_engineering;",
            )
            .map_err(sqlite_err)?;
        }
        c.execute_batch(include_str!("engineering.sql"))
            .map_err(sqlite_err)?;
        let mirror = include_str!("mirror.sql");
        for (name, event) in [
            ("insert", "INSERT"),
            (
                "update",
                "UPDATE OF title,content,module,kind,agent,tags_json,project_slug,project_root,memory_scope,worktree_id,supersedes_id,version,updated_at",
            ),
        ] {
            let sql = mirror.replace("/*selection*/ 1", "id=NEW.id");
            c.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS mirror_{name} AFTER {event} ON memories
                WHEN NOT EXISTS(SELECT 1 FROM meta WHERE key='engineering_skip_mirror' AND value=NEW.id)
                BEGIN {sql} END;")).map_err(sqlite_err)?;
        }
        for (name, event, owner) in [
            ("add", "INSERT", "NEW"),
            ("change", "UPDATE", "NEW"),
            ("remove", "DELETE", "OLD"),
        ] {
            c.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS scope_vector_{name} AFTER {event} ON memory_vectors BEGIN
                UPDATE scopes SET vector_gen=vector_gen+1 WHERE scope_key=(SELECT scope_key FROM records WHERE id={owner}.id);
            END;")).map_err(sqlite_err)?;
        }
        for (name, event) in [("create", "INSERT"), ("change", "UPDATE OF current_rev_id")] {
            // A structured create is finalized by UPDATE after the mirror insert.
            let reason = if name == "create" {
                "'create'"
            } else {
                "CASE WHEN EXISTS(SELECT 1 FROM revisions WHERE record_id=NEW.id) THEN 'change' ELSE 'create' END"
            };
            c.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS snapshot_{name} AFTER {event} ON records
                WHEN NOT EXISTS(SELECT 1 FROM meta WHERE key='engineering_defer_snapshot' AND value=NEW.id)
                BEGIN
                INSERT INTO revisions(rev_id,record_id,version,title,statement,payload_json,anchors_json,author,reason,created_at)
                VALUES(NEW.current_rev_id,NEW.id,NEW.version,NEW.title,NEW.statement,NEW.payload_json,NEW.anchors_json,
                    COALESCE((SELECT agent FROM memories WHERE id=NEW.id),'vault'),{reason},NEW.updated_at);
                INSERT INTO operations VALUES(NEW.current_rev_id,NEW.scope_key,(SELECT reason FROM revisions WHERE rev_id=NEW.current_rev_id),
                    json_object('id',NEW.id,'tier',NEW.vault_tier,'lifecycle',NEW.lifecycle_state,'evidence',NEW.evidence_state),NEW.updated_at);
                UPDATE scopes SET record_gen=record_gen+1,updated_at=NEW.updated_at WHERE scope_key=NEW.scope_key;
            END;")).map_err(sqlite_err)?;
        }
        if matches!(version.as_deref(), None | Some("1")) {
            // Reuse exactly the new IDs for history and edges. On v1 upgrades
            // this includes Windows roots without re-importing existing history.
            c.execute_batch(
                "CREATE TEMP TABLE engineering_import_ids(id TEXT PRIMARY KEY) STRICT;
                INSERT INTO engineering_import_ids SELECT id FROM legacy_engineering
                WHERE id NOT IN (SELECT id FROM records);",
            )
            .map_err(sqlite_err)?;
            c.execute_batch(&mirror.replace(
                "/*selection*/ 1",
                "id IN (SELECT id FROM temp.engineering_import_ids)",
            ))
            .map_err(sqlite_err)?;
            c.execute_batch("INSERT OR IGNORE INTO edges(src_id,dst_id,rel_type,valid_from)
                SELECT m.id,m.supersedes_id,'supersedes',m.updated_at FROM memories m
                JOIN records a ON a.id=m.id JOIN records b ON b.id=m.supersedes_id AND b.scope_key=a.scope_key
                WHERE m.id<>m.supersedes_id AND m.id IN (SELECT id FROM temp.engineering_import_ids);").map_err(sqlite_err)?;
            // Preserve the bounded legacy history even if later edits rotate
            // it out of memories.history_json. Existing IDs stay untouched.
            let mut rows=c.prepare("SELECT m.id,m.history_json,m.content FROM memories m JOIN temp.engineering_import_ids i ON i.id=m.id").map_err(sqlite_err)?;
            let mut cursor = rows.query([]).map_err(sqlite_err)?;
            while let Some(row) = cursor.next().map_err(sqlite_err)? {
                let id: String = row.get(0).map_err(sqlite_err)?;
                let history: Option<String> = row.get(1).map_err(sqlite_err)?;
                let content: String = row.get(2).map_err(sqlite_err)?;
                c.execute(
                    "UPDATE records SET raw_hash=?2,norm_hash=?3 WHERE id=?1",
                    params![
                        id,
                        sha256_hex(content.as_bytes()),
                        t3_core::content_hash_for(&content)
                    ],
                )
                .map_err(sqlite_err)?;
                for rev in super::parse_history_json(&id, history.as_deref().unwrap_or("[]")) {
                    let key = sha256_hex(
                        format!("{}:{}:{}", id, rev.version, rev.revision_id).as_bytes(),
                    );
                    c.execute("INSERT OR IGNORE INTO revisions(rev_id,record_id,version,title,statement,payload_json,author,reason,created_at)
                        VALUES(?1,?2,?3,?4,?5,'{}',?6,'legacy',?7)",params![key,id,rev.version,rev.title,rev.content,rev.agent,rev.updated_at]).map_err(sqlite_err)?;
                }
            }
            drop(cursor);
            drop(rows);
            c.execute_batch("DROP TABLE temp.engineering_import_ids;")
                .map_err(sqlite_err)?;
            put_meta(c, "engineering_version", "2")?;
        }
        Ok(())
    })
}

pub(crate) fn available(c: &Connection) -> T3Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='records')",
        [],
        |r| r.get(0),
    )
    .map_err(sqlite_err)
}

pub(crate) fn active_verified(c: &Connection, id: &str) -> T3Result<bool> {
    if !available(c)? {
        return Ok(true);
    }
    c.query_row("SELECT EXISTS(SELECT 1 FROM records WHERE id=?1 AND lifecycle_state='active' AND vault_tier='verified')",[id],|r|r.get(0)).map_err(sqlite_err)
}

pub(crate) fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
}

fn invalid(msg: &str) -> T3Error {
    T3Error::Protocol(msg.into())
}

pub(crate) fn validate(spec: &RecordSpec) -> T3Result<()> {
    if spec.subsystem.as_deref().is_some_and(|s| !valid_name(s))
        || spec.payload.as_ref().is_some_and(|p| !p.is_object())
        || spec.anchors.as_ref().is_some_and(|a| {
            a.len() > 64
                || a.iter().any(|v| {
                    !safe_path(&v.path) || v.test_ref.as_deref().is_some_and(|s| !safe_path(s))
                })
        })
        || spec.edges.as_ref().is_some_and(|e| e.len() > 128)
    {
        return Err(invalid("invalid subsystem, payload, anchors or edges"));
    }
    let wire = serde_json::to_string(spec).map_err(|e| invalid(&e.to_string()))?;
    if wire.len() > 131072 || contains_secret(&wire) {
        return Err(invalid("secret or oversized record metadata"));
    }
    Ok(())
}

pub(crate) fn safe_path(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(['\\', '\0', '\n', '\r'])
        && s.split('/').all(|v| !matches!(v, "" | "." | ".."))
}

/// Only use inside the caller's immediate transaction. SQLite serializes writers,
/// so other connections never observe these per-record markers, even on rollback.
pub(crate) fn sync_review_version(c: &Connection, id: &str, updated_at: &str) -> T3Result<()> {
    put_meta(c, "engineering_skip_mirror", id)?;
    c.execute(
        "UPDATE memories SET version=version+1,updated_at=?2 WHERE id=?1",
        params![id, updated_at],
    )
    .map_err(sqlite_err)?;
    delete_meta(c, "engineering_skip_mirror")
}

pub(crate) fn save(c: &Connection, r: &MemoryRecord, spec: &RecordSpec) -> T3Result<()> {
    let inferred = r
        .tags
        .iter()
        .find_map(|s| s.strip_prefix("subsystem:").filter(|s| valid_name(s)))
        .or_else(|| {
            spec.anchors.as_ref()?.iter().find_map(|a| {
                a.path
                    .split_once('/')
                    .map(|p| p.0)
                    .filter(|s| valid_name(s))
            })
        });
    let subsystem = spec.subsystem.as_deref().or(inferred);
    let payload = spec.payload.as_ref().map(ToString::to_string);
    let anchors = spec
        .anchors
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| invalid(&e.to_string()))?;
    let lifecycle_only = spec.lifecycle_state.is_some()
        && spec.evidence_state.is_none()
        && spec.vault_tier.is_none()
        && spec.anchors.is_none()
        && spec.payload.is_none()
        && spec.edges.is_none();
    let tier = if *spec == RecordSpec::default() || lifecycle_only {
        None
    } else if matches!(spec.evidence_state, None | Some(EvidenceState::Unverified)) {
        Some("candidate")
    } else {
        spec.vault_tier.map(VaultTier::as_str)
    };
    if *spec == RecordSpec::default() && subsystem.is_none() {
        upsert_record(c, r)?;
        c.execute(
            "UPDATE records SET raw_hash=?2 WHERE id=?1",
            params![r.id, sha256_hex(r.content.as_bytes())],
        )
        .map_err(sqlite_err)?;
    } else {
        // The legacy mirror writes the row first. Snapshot only the final metadata.
        put_meta(c, "engineering_defer_snapshot", &r.id)?;
        upsert_record(c, r)?;
        delete_meta(c, "engineering_defer_snapshot")?;
        c.execute("UPDATE records SET subsystem=coalesce(?2,subsystem),record_type=coalesce(?3,record_type),
        lifecycle_state=coalesce(?4,lifecycle_state),evidence_state=coalesce(?5,evidence_state),
        vault_tier=coalesce(?6,vault_tier),payload_json=coalesce(?7,payload_json),anchors_json=coalesce(?8,anchors_json),
        raw_hash=?9,current_rev_id=?10 WHERE id=?1",params![r.id,subsystem,spec.record_type.map(|x|x.as_str()),
        spec.lifecycle_state.map(|x|x.as_str()),spec.evidence_state.map(|x|x.as_str()),tier,payload,anchors,
        sha256_hex(r.content.as_bytes()),generate_revision_id()]).map_err(sqlite_err)?;
    }
    if let Some(edges) = &spec.edges {
        c.execute(
            "UPDATE edges SET valid_until=?2 WHERE src_id=?1 AND valid_until IS NULL",
            [&r.id, &r.updated_at],
        )
        .map_err(sqlite_err)?;
        for e in edges {
            if e.rel_type == EdgeType::Supersedes && r.supersedes_id.as_deref() != Some(&e.dst_id) {
                return Err(invalid("supersedes edges require a validated supersedesId"));
            }
            link(c, r, &e.dst_id, e.rel_type)?;
        }
    }
    if let Some(target) = &r.supersedes_id {
        link(c, r, target, EdgeType::Supersedes)?;
        // The redirect changes visibility, not the predecessor's content.
        // Keep its revision and audit the redirect on the replacement operation.
        let redirected = c.execute("UPDATE records SET lifecycle_state='superseded',redirect_to=?1
            WHERE id=?2 AND protected=0 AND lifecycle_state='active' AND EXISTS(
            SELECT 1 FROM records WHERE id=?1 AND vault_tier='verified' AND lifecycle_state='active')",
            params![r.id,target]).map_err(sqlite_err)?;
        if redirected == 1 {
            c.execute(
                "UPDATE operations SET result_json=json_set(result_json,'$.supersedesId',?2)
                 WHERE op_id=(SELECT current_rev_id FROM records WHERE id=?1)",
                params![r.id, target],
            )
            .map_err(sqlite_err)?;
        }
    }
    Ok(())
}

fn link(c: &Connection, r: &MemoryRecord, target: &str, kind: EdgeType) -> T3Result<()> {
    let n = c
        .execute(
            "INSERT INTO edges(src_id,dst_id,rel_type,valid_from)
        SELECT a.id,b.id,?3,?4 FROM records a JOIN records b ON a.scope_key=b.scope_key
        WHERE a.id=?1 AND b.id=?2 ON CONFLICT(src_id,dst_id,rel_type)
        DO UPDATE SET valid_until=NULL,valid_from=excluded.valid_from",
            params![r.id, target, kind.as_str(), r.updated_at],
        )
        .map_err(sqlite_err)?;
    if n == 0 {
        return Err(invalid("edge target unavailable in this scope"));
    }
    Ok(())
}

/// Hydrate winners only, under the same WAL snapshot as ranking. Scope changes
/// cannot expose private dependency identifiers through the shared record.
pub(crate) fn hydrate(c: &Connection, rows: &mut [MemoryRecord]) -> T3Result<()> {
    let mut stmt = c
        .prepare_cached(
            "SELECT json_object('subsystem',subsystem,'recordType',record_type,
        'lifecycleState',lifecycle_state,'evidenceState',evidence_state,'vaultTier',vault_tier,
        'anchors',json(anchors_json),'payload',json(payload_json),
        'edges',json((SELECT json_group_array(json_object('dstId',e.dst_id,'relType',e.rel_type))
          FROM edges e JOIN records dest ON dest.id=e.dst_id
          WHERE e.src_id=r.id AND e.valid_until IS NULL AND dest.scope_key=r.scope_key
          AND dest.vault_tier='verified' AND dest.lifecycle_state='active')))
        FROM records r WHERE id=?1",
        )
        .map_err(sqlite_err)?;
    for row in rows {
        let data = stmt
            .query_row([&row.id], |r| r.get::<_, String>(0))
            .map_err(sqlite_err)?;
        row.spec = serde_json::from_str(&data).map_err(|e| invalid(&e.to_string()))?;
    }
    Ok(())
}
