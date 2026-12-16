//! Pure domain helpers, similarity thresholds, and strict project/worktree ownership guards.

use super::MAX_HISTORY_REVISIONS;
use super::types::{BoundProject, RollbackResponse, SaveDetailedResponse};
use crate::anti_pollution::extract_memory_links;
use crate::schema::{RecordOwnership, is_global_identifier, parse_scope_strict, sqlite_err};
use crate::time::generate_revision_id;
use crate::vector_index::{LEGACY_GEMMA_ALIASES, LEGACY_GEMMA_DIM, LEGACY_GEMMA_MODEL_ID};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};
use t3_core::{T3Error, T3Result, canonical_project_path, normalize_project_root, scope_hash_for};
use t3_protocol::memory::{MemoryRecord, MemoryRevision, MemoryScope, SaveResponse, ScopeFilter};

pub(super) fn save_detailed_err(msg: impl Into<String>) -> SaveDetailedResponse {
    SaveDetailedResponse {
        response: SaveResponse {
            ok: false,
            action: None,
            deduplicated: None,
            evolved_from_version: None,
            item: None,
            error: Some(msg.into()),
        },
        conflict: false,
        saved: false,
        existing_id: None,
        conflict_reason: None,
        candidates: Vec::new(),
        markdown_pending: false,
    }
}

pub(super) fn rollback_err(msg: impl Into<String>) -> RollbackResponse {
    RollbackResponse {
        ok: false,
        action: None,
        restored_from_version: None,
        restored_from_revision_id: None,
        item: None,
        error: Some(msg.into()),
        markdown_pending: false,
    }
}

pub(super) fn assert_record_ownership_for_bound(
    own: &RecordOwnership,
    bound: &BoundProject,
) -> T3Result<()> {
    if is_global_identifier(&own.project_slug)
        || own
            .memory_scope
            .as_deref()
            .is_some_and(is_global_identifier)
    {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }
    let scope = parse_scope_strict(own.memory_scope.as_deref())?;
    if own.project_slug != bound.slug
        || !row_project_matches(own.project_root.as_deref(), &bound.canonical_root)
    {
        return Err(T3Error::InvalidProjectScope(
            "memory belongs to another project or worktree".to_owned(),
        ));
    }
    if scope == MemoryScope::Worktree && own.worktree_id != bound.worktree_id {
        return Err(T3Error::InvalidProjectScope(
            "memory belongs to another project or worktree".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn record_matches_scope_filter(
    rec: &MemoryRecord,
    scope_filter: ScopeFilter,
    active_worktree_id: &str,
) -> bool {
    match scope_filter {
        ScopeFilter::Shared => rec.scope == MemoryScope::Shared,
        ScopeFilter::Worktree => {
            rec.scope == MemoryScope::Worktree && rec.worktree_id == active_worktree_id
        }
        ScopeFilter::Auto | ScopeFilter::All => {
            rec.scope == MemoryScope::Shared
                || (rec.scope == MemoryScope::Worktree && rec.worktree_id == active_worktree_id)
        }
    }
}

/// Computes the set of memory IDs referenced by any visible record via `[[id]]`,
/// `[[#id]]`, `[[title]]`, or `supersedes_id` so consolidation never drops a
/// referenced target (mirroring `referencedDreamIds` in `src/memory-vault.cjs`).
pub(super) fn referenced_memory_ids_from_records(records: &[MemoryRecord]) -> HashSet<String> {
    let mut targets: HashSet<String> = HashSet::new();
    for rec in records {
        let combined = format!("{}\n{}", rec.title, rec.content);
        for link in extract_memory_links(&combined) {
            let trimmed = link.trim();
            if !trimmed.is_empty() {
                targets.insert(trimmed.to_owned());
                if let Some(no_hash) = trimmed.strip_prefix('#') {
                    targets.insert(no_hash.trim().to_owned());
                }
            }
        }
        if let Some(ref sid) = rec.supersedes_id
            && !sid.trim().is_empty()
        {
            targets.insert(sid.trim().to_owned());
        }
    }

    let mut referenced = HashSet::new();
    for rec in records {
        let id = rec.id.trim();
        let hash_id = format!("#{id}");
        let title = rec.title.trim();
        if targets.contains(id)
            || targets.contains(&hash_id)
            || (!title.is_empty() && targets.contains(title))
        {
            referenced.insert(rec.id.clone());
        }
    }
    referenced
}

/// Private rows from other worktrees never cross the SQL boundary. Only link
/// targets may protect a shared record, never a private record in this checkout.
pub(super) fn project_references(
    conn: &Connection,
    bound: &BoundProject,
    visible: &[MemoryRecord],
) -> T3Result<HashSet<String>> {
    let source = crate::schema::read_source(conn)?;
    let mut refs = referenced_memory_ids_from_records(visible);
    if crate::schema::engineering::available(conn)? {
        // Never merge away an explicit dependency or its source.
        let mut q=conn.prepare_cached("SELECT r.id FROM records r JOIN scopes s ON r.scope_key=s.scope_key
            WHERE s.project_slug=?1 AND s.worktree_id IN ('',?2)
            AND EXISTS(SELECT 1 FROM edges WHERE (dst_id=r.id OR src_id=r.id) AND valid_until IS NULL)").map_err(sqlite_err)?;
        for id in q
            .query_map(params![bound.slug, bound.worktree_id], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sqlite_err)?
        {
            refs.insert(id.map_err(sqlite_err)?);
        }
    }
    if !visible.iter().any(|r| r.scope == MemoryScope::Shared) {
        return Ok(refs);
    }
    let mut stmt = conn
        .prepare_cached(&format!(
            "WITH RECURSIVE other AS (
            SELECT project_root, title, content, supersedes_id FROM {source}
            WHERE project_slug = ?1 AND memory_scope = 'worktree' AND worktree_id <> ?2
        ), links(root, tail, after_open) AS (
            SELECT project_root, title || char(10) || content, 0 FROM other
            WHERE instr(title, '[[') OR instr(content, '[[')
            UNION ALL
            SELECT root, substr(tail, instr(tail, '[[') + 2), 1 FROM links WHERE instr(tail, '[[')
        ), targets(root, target) AS (
            SELECT root, substr(tail, 1, instr(tail, ']]') - 1)
            FROM links WHERE after_open AND instr(tail, ']]') BETWEEN 2 AND 201
        )
        SELECT root, target FROM targets
        WHERE NOT instr(target, '[') AND NOT instr(target, ']') AND NOT instr(target, char(10))
        UNION SELECT project_root, supersedes_id FROM other WHERE supersedes_id IS NOT NULL"
        ))
        .map_err(sqlite_err)?;
    let mut rows = stmt
        .query(params![bound.slug, bound.worktree_id])
        .map_err(sqlite_err)?;
    let mut targets = HashSet::new();
    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let root: Option<String> = row.get(0).map_err(sqlite_err)?;
        if !row_project_matches(root.as_deref(), &bound.canonical_root) {
            continue;
        }
        let target: String = row.get(1).map_err(sqlite_err)?;
        let target = target.trim();
        if let Some(id) = target.strip_prefix('#') {
            targets.insert(id.trim().to_owned());
        }
        targets.insert(target.to_owned());
    }
    for r in visible {
        if r.scope == MemoryScope::Shared
            && (targets.contains(r.id.trim()) || targets.contains(r.title.trim()))
        {
            refs.insert(r.id.clone());
        }
    }
    Ok(refs)
}

pub(super) fn is_recent_file(path: &Path, window: Duration) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return true;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age < window,
        Err(_) => true,
    }
}

pub(super) use t3_core::lock::pid_is_alive;

pub(super) fn embedding_text(title: &str, content: &str) -> String {
    let combined = format!("{title}\n{content}");
    combined.chars().take(8000).collect()
}

pub(super) fn normalize_crlf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

pub(super) fn make_revision_snapshot(item: &MemoryRecord, reason: Option<&str>) -> MemoryRevision {
    MemoryRevision {
        revision_id: generate_revision_id(),
        version: item.version.max(1),
        title: item.title.clone(),
        content: item.content.clone(),
        updated_at: item.updated_at.clone(),
        agent: item.agent.clone(),
        reason: reason.map(str::to_owned),
    }
}

pub(super) fn archive_revision(item: &MemoryRecord, reason: Option<&str>) -> Vec<MemoryRevision> {
    let mut history = item.history.clone();
    history.push(make_revision_snapshot(item, reason));
    if history.len() > MAX_HISTORY_REVISIONS {
        let excess = history.len() - MAX_HISTORY_REVISIONS;
        history.drain(..excess);
    }
    history
}

pub(super) fn merge_unique_tags(a: &[String], b: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let mut seen = HashSet::new();
    for tag in a.iter().chain(b.iter()) {
        if seen.insert(tag.as_str()) {
            out.push(tag.clone());
        }
    }
    out
}

pub(super) fn is_near_duplicate(cosine: Option<f64>, lexical_sim: f64) -> bool {
    cosine.is_some_and(|c| c >= 0.92) || lexical_sim >= 0.85
}

pub(super) fn is_same_topic(cosine: Option<f64>, title_sim: f64, lexical_sim: f64) -> bool {
    cosine.is_some_and(|c| (0.84..0.92).contains(&c)) || (title_sim >= 0.78 && lexical_sim >= 0.45)
}

pub(super) fn model_compatible(stored_model: &str, active_model: &str, dim: usize) -> bool {
    stored_model == active_model
        || (active_model == LEGACY_GEMMA_MODEL_ID
            && dim == LEGACY_GEMMA_DIM
            && LEGACY_GEMMA_ALIASES.contains(&stored_model))
}

/// Shared SQL fingerprint predicate for stats and reindex candidates.
/// Keep aliases restricted to the known 768-dimensional legacy Gemma model.
pub(super) fn vector_model_clause(
    model: &str,
    dim: Option<usize>,
    values: &mut Vec<rusqlite::types::Value>,
) -> &'static str {
    if model == LEGACY_GEMMA_MODEL_ID && dim.is_none_or(|d| d == LEGACY_GEMMA_DIM) {
        return "v.model_id IN ('mlx-community/embeddinggemma-2-8bit','local','powercontext-legacy') AND v.dim = 768";
    }
    values.push(model.to_owned().into());
    if let Some(d) = dim.filter(|d| *d > 0) {
        values.push(i64::try_from(d).unwrap_or(0).into());
        "v.model_id = ? AND v.dim = ?"
    } else {
        "v.model_id = ?"
    }
}

pub(super) fn project_meta_matches_root(meta: Option<&Value>, canonical_root: &Path) -> bool {
    let Some(Value::Object(map)) = meta else {
        return false;
    };
    if let Some(Value::String(pr)) = map.get("projectRoot")
        && Path::new(pr).is_absolute()
    {
        let p = Path::new(pr);
        let resolved = canonical_project_path(p).unwrap_or_else(|_| normalize_project_root(p));
        return resolved == canonical_root;
    }
    if let Some(Value::String(sh)) = map.get("scopeHash") {
        return *sh == scope_hash_for(canonical_root);
    }
    false
}

pub(super) fn row_project_matches(project_root: Option<&str>, expected_canonical: &Path) -> bool {
    let Some(pr) = project_root else {
        return false;
    };
    let p = Path::new(pr);
    if !p.is_absolute() {
        return false;
    }
    let resolved = canonical_project_path(p).unwrap_or_else(|_| normalize_project_root(p));
    resolved == expected_canonical
}

pub(super) fn assert_project_rows_bound(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
    expected_canonical: &Path,
) -> T3Result<Vec<String>> {
    let source = crate::schema::read_source(conn)?;
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT DISTINCT project_root FROM {source}
             WHERE project_slug = ?1
               AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = ''
                    OR (memory_scope = 'worktree' AND worktree_id = ?2))"
        ))
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(params![slug, worktree_id], |r| {
            r.get::<_, Option<String>>(0)
        })
        .map_err(sqlite_err)?;

    let mut owners = Vec::new();
    for r in rows {
        let pr = r.map_err(sqlite_err)?;
        if !row_project_matches(pr.as_deref(), expected_canonical) {
            return Err(T3Error::InvalidProjectScope(
                "项目记忆归属无法确认，已暂停访问；原有数据保留".to_owned(),
            ));
        }
        if let Some(s) = pr {
            owners.push(s);
        }
    }
    Ok(owners)
}
