//! Structured metadata and edges for the canonical record store.
use super::sqlite_err;
use rusqlite::{Connection, params};
use t3_core::{T3Error, T3Result, contains_secret};
use t3_protocol::memory::{EdgeType, MemoryRecord, RecordSpec};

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

pub(crate) fn save(c: &Connection, r: &MemoryRecord, spec: &RecordSpec) -> T3Result<()> {
    super::store_record(c, r, None, spec)?;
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
    let has_v4 = c
        .column_exists(None, "records", "source_origin")
        .map_err(sqlite_err)?;
    let sql = if has_v4 {
        "SELECT json_object('subsystem',subsystem,'recordType',record_type,
        'lifecycleState',lifecycle_state,'evidenceState',evidence_state,'vaultTier',vault_tier,
        'anchors',json(anchors_json),'payload',json(payload_json),
        'sourceOrigin',source_origin,'defectState',defect_state,'severity',severity,
        'releaseBlocker',CASE WHEN release_blocker=1 THEN json('true') ELSE json('false') END,
        'evidenceRef',evidence_ref,
        'edges',json((SELECT json_group_array(json_object('dstId',e.dst_id,'relType',e.rel_type))
          FROM edges e JOIN records dest ON dest.id=e.dst_id
          WHERE e.src_id=r.id AND e.valid_until IS NULL AND dest.scope_key=r.scope_key
          AND dest.vault_tier='verified' AND dest.lifecycle_state='active')))
        FROM records r WHERE id=?1"
    } else {
        "SELECT json_object('subsystem',subsystem,'recordType',record_type,
        'lifecycleState',lifecycle_state,'evidenceState',evidence_state,'vaultTier',vault_tier,
        'anchors',json(anchors_json),'payload',json(payload_json),
        'edges',json((SELECT json_group_array(json_object('dstId',e.dst_id,'relType',e.rel_type))
          FROM edges e JOIN records dest ON dest.id=e.dst_id
          WHERE e.src_id=r.id AND e.valid_until IS NULL AND dest.scope_key=r.scope_key
          AND dest.vault_tier='verified' AND dest.lifecycle_state='active')))
        FROM records r WHERE id=?1"
    };
    let mut stmt = c.prepare_cached(sql).map_err(sqlite_err)?;
    for row in rows {
        let data = stmt
            .query_row([&row.id], |r| r.get::<_, String>(0))
            .map_err(sqlite_err)?;
        row.spec = serde_json::from_str(&data).map_err(|e| invalid(&e.to_string()))?;
    }
    Ok(())
}
