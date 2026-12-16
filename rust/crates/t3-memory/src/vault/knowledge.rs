//! One scoped read model for projections, review, and export. Never resolve
//! another scope's edge endpoints or fall back to a global project.
use super::{assert_project_rows_bound, sqlite_err};
use crate::schema::engineering::valid_name;
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use t3_core::{T3Error, T3Result, contains_secret};
use t3_protocol::memory::CodeAnchor;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Fact {
    pub id: String,
    pub subsystem: String,
    pub record_type: String,
    pub title: String,
    pub statement: String,
    pub evidence_state: String,
    pub vault_tier: String,
    pub protected: bool,
    pub payload: Value,
    pub anchors: Vec<CodeAnchor>,
    #[serde(skip)]
    pub module: String,
    #[serde(skip)]
    pub worktree: String,
    #[serde(skip)]
    pub hash: String,
    #[serde(skip)]
    pub rev: String,
    #[serde(skip)]
    pub edges: Vec<(String, String)>,
}

pub(super) fn load(
    c: &Connection,
    slug: &str,
    root: &Path,
    wid: &str,
    candidates: bool,
) -> T3Result<Vec<Fact>> {
    let owners = assert_project_rows_bound(c, slug, wid, root)?;
    if owners.is_empty() {
        return Ok(vec![]);
    }
    // Read-only v2 vaults have active/retired states but no v3 tombstones.
    let live = if c
        .column_exists(None, "records", "deleted")
        .map_err(sqlite_err)?
    {
        "AND NOT r.deleted"
    } else {
        ""
    };
    let mut q=c.prepare_cached(&format!("SELECT r.id,r.subsystem,r.record_type,r.title,r.statement,r.evidence_state,r.vault_tier,
        r.protected,r.payload_json,r.anchors_json,r.legacy_module,s.worktree_id,r.norm_hash,r.current_rev_id
        FROM scopes s JOIN records r ON r.scope_key=s.scope_key
        WHERE s.project_slug=?1 AND s.worktree_id IN ('',?2) {live}
        AND r.lifecycle_state='active' AND (?3 OR r.vault_tier='verified')
        ORDER BY r.protected DESC,r.subsystem,r.record_type,r.title,r.id")).map_err(sqlite_err)?;
    let mut edge_query=c.prepare_cached("SELECT rel_type,dst_id FROM edges WHERE src_id=?1 AND valid_until IS NULL ORDER BY rel_type,dst_id").map_err(sqlite_err)?;
    let mut rows = q
        .query(params![slug, wid, candidates])
        .map_err(sqlite_err)?;
    let mut facts = Vec::new();
    while let Some(r) = rows.next().map_err(sqlite_err)? {
        let field = |i| r.get::<_, String>(i).map_err(sqlite_err);
        let id = field(0)?;
        let subsystem = field(1)?;
        let title = field(3)?;
        let statement = field(4)?;
        let raw = field(8)?;
        let anchors = field(9)?;
        if !valid_name(&subsystem)
            || [&id, &title, &statement, &raw, &anchors, &subsystem]
                .into_iter()
                .any(|s| contains_secret(s))
        {
            continue;
        }
        let edges = edge_query
            .query_map([&id], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(sqlite_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sqlite_err)?;
        let mut anchors: Vec<CodeAnchor> =
            serde_json::from_str(&anchors).map_err(|e| T3Error::Protocol(e.to_string()))?;
        for path in crate::extract_code_anchors(&statement).into_iter().take(64) {
            if !anchors.iter().any(|a| a.path == path) {
                anchors.push(CodeAnchor {
                    path,
                    ..Default::default()
                });
            }
        }
        facts.push(Fact {
            id,
            subsystem,
            record_type: field(2)?,
            title,
            statement,
            evidence_state: field(5)?,
            vault_tier: field(6)?,
            protected: r.get(7).map_err(sqlite_err)?,
            payload: serde_json::from_str(&raw).map_err(|e| T3Error::Protocol(e.to_string()))?,
            anchors,
            module: field(10)?,
            worktree: field(11)?,
            hash: field(12)?,
            rev: field(13)?,
            edges,
        });
    }
    Ok(facts)
}
