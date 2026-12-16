//! Parameterized SQLite filter, FTS5, recall-bump, and count queries.

use super::helpers::row_project_matches;
use super::types::BoundProject;
use crate::schema::{MEMORY_SELECT_COLS, row_to_record, run_in_immediate_tx, sqlite_err};
use crate::time::now_iso;
use rusqlite::{Connection, params, types::Value as SqlValue};
use std::collections::{HashMap, HashSet};
use t3_core::T3Result;
use t3_protocol::memory::{MemoryRecord, MemoryScope, ScopeFilter};

pub(super) fn record_matches_filters(
    rec: &MemoryRecord,
    bound: &BoundProject,
    scope_filter: ScopeFilter,
    module_filter: Option<&str>,
    id_filter: Option<&str>,
) -> bool {
    if rec.project_slug != bound.slug {
        return false;
    }
    if !row_project_matches(rec.project_root.as_deref(), &bound.canonical_root) {
        return false;
    }
    if let Some(id) = id_filter
        && rec.id != id
    {
        return false;
    }
    if let Some(mod_name) = module_filter
        && rec.module.as_str() != mod_name
    {
        return false;
    }
    match scope_filter {
        ScopeFilter::Shared => rec.scope == MemoryScope::Shared,
        ScopeFilter::Worktree => {
            rec.scope == MemoryScope::Worktree && rec.worktree_id == bound.worktree_id
        }
        ScopeFilter::Auto | ScopeFilter::All => {
            rec.scope == MemoryScope::Shared
                || (rec.scope == MemoryScope::Worktree && rec.worktree_id == bound.worktree_id)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Visibility {
    pub history: bool,
    pub candidates: bool,
}
impl Visibility {
    pub fn for_db(c: &Connection, history: bool, candidates: bool) -> T3Result<Self> {
        let legacy = !crate::schema::engineering::available(c)?;
        Ok(Self {
            history: legacy || history,
            candidates: legacy || candidates,
        })
    }
    pub fn clause(self, p: &str) -> String {
        let mut conditions = vec![];
        if !self.history {
            conditions.push(format!("{p}lifecycle_state='active'"));
        }
        if !self.candidates {
            conditions.push(format!("{p}vault_tier='verified'"));
        }
        if conditions.is_empty() {
            "1".into()
        } else {
            conditions.join(" AND ")
        }
    }
}
pub(super) fn build_filter_clause(
    visibility: Visibility,
    alias: &str,
    bound: &BoundProject,
    owners: &[String],
    scope_filter: ScopeFilter,
    module_filter: Option<&str>,
    id_filter: Option<&str>,
) -> (String, Vec<SqlValue>) {
    let p = if alias.is_empty() {
        String::new()
    } else {
        format!("{alias}.")
    };
    let mut conds = vec![visibility.clause(&p)];
    let mut vals: Vec<SqlValue> = Vec::new();

    conds.push(format!("{p}project_slug = ?"));
    vals.push(SqlValue::Text(bound.slug.clone()));

    conds.push(format!(
        "LOWER(COALESCE({p}memory_scope, 'shared')) != 'global'"
    ));

    let placeholders = vec!["?"; owners.len()].join(",");
    conds.push(format!("{p}project_root IN ({placeholders})"));
    for o in owners {
        vals.push(SqlValue::Text(o.clone()));
    }

    match scope_filter {
        ScopeFilter::Shared => {
            conds.push(format!(
                "({p}memory_scope = 'shared' OR {p}memory_scope IS NULL OR {p}memory_scope = '')"
            ));
        }
        ScopeFilter::Worktree => {
            conds.push(format!(
                "({p}memory_scope = 'worktree' AND {p}worktree_id = ?)"
            ));
            vals.push(SqlValue::Text(bound.worktree_id.clone()));
        }
        ScopeFilter::Auto | ScopeFilter::All => {
            conds.push(format!(
                "({p}memory_scope = 'shared' OR {p}memory_scope IS NULL OR {p}memory_scope = '' OR ({p}memory_scope = 'worktree' AND {p}worktree_id = ?))"
            ));
            vals.push(SqlValue::Text(bound.worktree_id.clone()));
        }
    }

    if let Some(m) = module_filter {
        conds.push(format!("{p}module = ?"));
        vals.push(SqlValue::Text(m.to_owned()));
    }
    if let Some(id) = id_filter {
        conds.push(format!("{p}id = ?"));
        vals.push(SqlValue::Text(id.to_owned()));
    }

    (conds.join(" AND "), vals)
}

pub(super) fn query_filtered_rows(
    conn: &Connection,
    ctx: &SearchFilterCtx,
    limit: usize,
) -> T3Result<Vec<MemoryRecord>> {
    let source = crate::schema::read_source(conn)?;
    let (where_sql, mut vals) = build_filter_clause(
        ctx.visibility,
        "",
        ctx.bound,
        ctx.owners,
        ctx.scope_filter,
        ctx.module_filter,
        ctx.id_filter,
    );
    vals.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(500)));
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM {source} WHERE {where_sql} ORDER BY updated_at DESC, created_at DESC LIMIT ?"
    );
    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(vals), row_to_record)
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(sqlite_err)?);
    }
    Ok(out)
}

/// Select rules independently so recency limits only apply to ordinary records.
/// UNION deduplicates rules that also occur in the recent window.
pub(super) fn query_index_rows(
    conn: &Connection,
    clause: &str,
    mut values: Vec<SqlValue>,
    recent_limit: usize,
) -> T3Result<Vec<MemoryRecord>> {
    let source = crate::schema::read_source(conn)?;
    values.push(SqlValue::Integer(
        i64::try_from(recent_limit).unwrap_or(100),
    ));
    let visible = Visibility::for_db(conn, false, false)?.clause("");
    let sql = format!(
        "WITH visible AS (
            SELECT id, module, tags_json, updated_at FROM {source} WHERE {clause} AND {visible}
         ), selected AS (
            SELECT id FROM visible WHERE module = 'constraints' OR EXISTS (
                SELECT 1 FROM json_each(CASE WHEN json_valid(tags_json) THEN tags_json ELSE '[]' END)
                WHERE lower(trim(value, char(9,10,11,12,13,32))) IN ('pinned','core')
            )
            UNION SELECT id FROM (SELECT id FROM visible ORDER BY updated_at DESC, id LIMIT ?)
         )
         SELECT {MEMORY_SELECT_COLS} FROM {source} WHERE id IN (SELECT id FROM selected)
         ORDER BY updated_at DESC, id"
    );
    conn.prepare_cached(&sql)
        .map_err(sqlite_err)?
        .query_map(rusqlite::params_from_iter(values), row_to_record)
        .map_err(sqlite_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sqlite_err)
}

pub(super) struct SearchFilterCtx<'a> {
    pub(super) bound: &'a BoundProject,
    pub(super) owners: &'a [String],
    pub(super) scope_filter: ScopeFilter,
    pub(super) module_filter: Option<&'a str>,
    pub(super) id_filter: Option<&'a str>,
    pub(super) cand_limit: usize,
    pub(super) visibility: Visibility,
}

/// Resolve module and ID filters against live metadata, before vector Top-K.
pub(super) fn vector_candidate_ids(
    conn: &Connection,
    ctx: &SearchFilterCtx<'_>,
) -> T3Result<Option<HashSet<String>>> {
    let source = crate::schema::read_source(conn)?;
    if ctx.visibility.history
        && ctx.visibility.candidates
        && ctx.module_filter.is_none()
        && ctx.id_filter.is_none()
    {
        return Ok(None);
    }
    let (clause, values) = build_filter_clause(
        ctx.visibility,
        "",
        ctx.bound,
        ctx.owners,
        ctx.scope_filter,
        ctx.module_filter,
        ctx.id_filter,
    );
    // Bound the allow-list before allocating it. A truncated list must never
    // become None (unrestricted); keep the newest eligible vectors first.
    const MAX_VECTOR_IDS: usize = 50_000;
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT id FROM {source} m WHERE {clause}
            AND EXISTS (SELECT 1 FROM memory_vectors v WHERE v.id=m.id)
            ORDER BY updated_at DESC,id LIMIT {MAX_VECTOR_IDS}"
        ))
        .map_err(sqlite_err)?;
    let ids = stmt
        .query_map(rusqlite::params_from_iter(values), |row| row.get(0))
        .map_err(sqlite_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sqlite_err)?;
    Ok(Some(ids))
}

// FTS5 bm25() uses global statistics. Compute TF, DF and average length only
// after applying ownership, worktree visibility and the request's filters.
pub(super) fn query_fts_candidates(
    conn: &Connection,
    query: &str,
    ctx: &SearchFilterCtx<'_>,
) -> T3Result<Vec<String>> {
    let source = crate::schema::read_source(conn)?;
    let mut seen = HashSet::new();
    let tokens: Vec<_> = crate::lexical::terms(query, true)
        .into_iter()
        .filter(|term| seen.insert(term.clone()))
        .take(crate::schema::fts::MAX_TERMS)
        .collect();
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let lookup: HashMap<_, _> = tokens
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_str(), i))
        .collect();
    let mut df = vec![0usize; tokens.len()];
    let (clause, mut args) = build_filter_clause(
        ctx.visibility,
        "m",
        ctx.bound,
        ctx.owners,
        ctx.scope_filter,
        ctx.module_filter,
        ctx.id_filter,
    );
    let indexed = crate::schema::lexical_index_ready(conn)?;
    let (mut n, mut total) = (0i64, 0i64);
    let sql = if indexed {
        (n, total) = conn
            .prepare_cached(&format!(
                "SELECT COUNT(*),COALESCE(SUM(f.token_count),0)
            FROM {source} m JOIN memories_fts_map f ON f.id=m.id WHERE {clause}"
            ))
            .map_err(sqlite_err)?
            .query_row(rusqlite::params_from_iter(&args), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(sqlite_err)?;
        let expr = tokens
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(" OR ");
        let project = crate::lexical::project_token(&ctx.bound.slug);
        args.insert(
            0,
            SqlValue::Text(format!("tags:{project} AND content:({expr})")),
        );
        format!(
            "SELECT f.id, f.token_count, t3_term_counts(memories_fts) FROM memories_fts
            CROSS JOIN memories_fts_map f ON f.fts_rowid=memories_fts.rowid
            CROSS JOIN {source} m ON m.id=f.id WHERE memories_fts MATCH ? AND {clause}"
        )
    } else {
        // An old strictly read-only vault cannot be migrated. Scan its visible
        // documents once, using the same tokenizer, until the next writable open.
        format!("SELECT m.id, m.title,m.content,m.tags_json FROM {source} m WHERE {clause}")
    };
    let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(args))
        .map_err(sqlite_err)?;
    let mut hits = Vec::new();
    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let (len, tf) = if indexed {
            let bytes = row
                .get_ref(2)
                .map_err(sqlite_err)?
                .as_blob()
                .map_err(|e| t3_core::T3Error::Sqlite(e.to_string()))?;
            if bytes.len() != tokens.len() * 4 {
                return Err(t3_core::T3Error::Sqlite(
                    "unexpected FTS5 phrase count".into(),
                ));
            }
            let tf = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|x| u32::from_ne_bytes(*x) as usize)
                .collect::<Vec<_>>();
            (row.get::<_, i64>(1).map_err(sqlite_err)?, tf)
        } else {
            let field = |i: usize| row.get::<_, String>(i).map_err(sqlite_err);
            let tags = serde_json::from_str::<Vec<String>>(&field(3)?).unwrap_or_default();
            let stream = crate::lexical::stream(&field(1)?, &field(2)?, &tags.join(" "));
            let mut tf = vec![0usize; tokens.len()];
            let mut len = 0;
            for word in stream.split_ascii_whitespace() {
                len += 1;
                if let Some(&i) = lookup.get(word) {
                    tf[i] += 1;
                }
            }
            n += 1;
            total += len;
            (len, tf)
        };
        let matches: Vec<_> = tf
            .into_iter()
            .enumerate()
            .filter(|(_, freq)| *freq > 0)
            .collect();
        if !matches.is_empty() {
            for &(i, _) in &matches {
                df[i] += 1;
            }
            hits.push((row.get::<_, String>(0).map_err(sqlite_err)?, len, matches));
        }
    }
    let avg = total.max(1) as f64 / n.max(1) as f64;
    let mut ranked: Vec<_> = hits
        .into_iter()
        .map(|(id, len, matches)| {
            let norm = 1.2 * (0.25 + 0.75 * len as f64 / avg);
            let score = matches
                .into_iter()
                .map(|(i, freq)| {
                    let idf = ((n as f64 + 1.0) / (df[i] as f64 + 0.5)).ln();
                    idf * 2.2 * freq as f64 / (freq as f64 + norm)
                })
                .sum::<f64>();
            (id, score)
        })
        .collect();
    ranked.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(ranked
        .into_iter()
        .take(ctx.cand_limit)
        .map(|(id, _)| id)
        .collect())
}

/// RRF uses only ranks, recall count and recency. Hydrate the winners afterwards.
pub(super) fn rank_fusion(
    conn: &Connection,
    ctx: &SearchFilterCtx<'_>,
    mut scores: HashMap<String, f64>,
    limit: usize,
) -> T3Result<Vec<MemoryRecord>> {
    let source = crate::schema::read_source(conn)?;
    if scores.is_empty() {
        return Ok(vec![]);
    }
    let (clause, mut args) = build_filter_clause(
        ctx.visibility,
        "",
        ctx.bound,
        ctx.owners,
        ctx.scope_filter,
        ctx.module_filter,
        ctx.id_filter,
    );
    args.push(SqlValue::Text(
        serde_json::to_string(&scores.keys().collect::<Vec<_>>())
            .map_err(|e| t3_core::T3Error::Other(e.to_string()))?,
    ));
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT id,hit_count,updated_at FROM {source} WHERE {clause}
        AND id IN (SELECT value FROM json_each(?))"
        ))
        .map_err(sqlite_err)?;
    let mut ranked = stmt
        .query_map(rusqlite::params_from_iter(args), |row| {
            let id: String = row.get(0)?;
            let boost = 1.0 + 0.01 * (row.get::<_, i64>(1)?.max(0) as f64).ln_1p().min(5.0);
            let score = scores.remove(&id).unwrap_or_default() * boost;
            Ok((id, score, row.get::<_, String>(2)?))
        })
        .map_err(sqlite_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sqlite_err)?;
    ranked.sort_unstable_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.truncate(limit);
    let ids = ranked.iter().map(|r| r.0.clone()).collect::<Vec<_>>();
    let mut records = crate::schema::get_records_by_ids(
        conn,
        &ids,
        &ctx.bound.slug,
        ctx.owners,
        ctx.scope_filter,
        &ctx.bound.worktree_id,
    )?;
    Ok(ranked
        .into_iter()
        .filter_map(|(id, score, _)| {
            let mut rec = records.remove(&id)?;
            rec.score = Some(score);
            record_matches_filters(
                &rec,
                ctx.bound,
                ctx.scope_filter,
                ctx.module_filter,
                ctx.id_filter,
            )
            .then_some(rec)
        })
        .collect())
}

/// Updates ONLY SQLite `hit_count` and `last_recalled_at` (never touches Markdown!).
pub(super) fn bump_recall_stats_sqlite_only(
    conn: &Connection,
    hits: &mut [MemoryRecord],
) -> T3Result<()> {
    if hits.is_empty() {
        return Ok(());
    }
    let ts = now_iso();
    run_in_immediate_tx(conn, |conn| {
        let mut stmt = conn
            .prepare_cached(
                "UPDATE records SET hit_count = hit_count + 1, last_recalled_at = ?1 WHERE id = ?2",
            )
            .map_err(sqlite_err)?;
        for item in hits.iter_mut() {
            stmt.execute(params![ts, item.id]).map_err(sqlite_err)?;
            item.hit_count = item.hit_count.saturating_add(1);
            item.last_recalled_at = Some(ts.clone());
        }
        Ok(())
    })
}

pub(super) fn find_exact_hash_duplicate(
    conn: &Connection,
    incoming: &MemoryRecord,
) -> T3Result<Option<MemoryRecord>> {
    let source = crate::schema::read_source(conn)?;
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM {source}
         WHERE lifecycle_state='active' AND vault_tier='verified' AND project_slug = ?1 AND module = ?2 AND content_hash = ?3
           AND ((?4 = 'worktree' AND memory_scope = 'worktree' AND worktree_id = ?5)
             OR (?4 = 'shared' AND COALESCE(memory_scope, '') IN ('shared', '')))"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map(
            params![
                incoming.project_slug,
                incoming.module.as_str(),
                incoming.content_hash,
                incoming.scope.as_str(),
                incoming.worktree_id
            ],
            row_to_record,
        )
        .map_err(sqlite_err)?;
    let body = super::helpers::normalize_crlf(&incoming.content);
    for row in rows {
        let row = row.map_err(sqlite_err)?;
        if row.title.trim() == incoming.title.trim()
            && super::helpers::normalize_crlf(&row.content) == body
        {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

pub(super) fn load_scope_candidates(
    conn: &Connection,
    slug: &str,
    scope: MemoryScope,
    worktree_id: &str,
) -> T3Result<Vec<MemoryRecord>> {
    let source = crate::schema::read_source(conn)?;
    let mut out = Vec::new();
    match scope {
        MemoryScope::Worktree => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM {source}
                 WHERE lifecycle_state='active' AND vault_tier='verified' AND project_slug = ?1 AND memory_scope = 'worktree' AND worktree_id = ?2
                 ORDER BY updated_at DESC, id ASC"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![slug, worktree_id], row_to_record)
                .map_err(sqlite_err)?;
            for r in rows {
                out.push(r.map_err(sqlite_err)?);
            }
        }
        MemoryScope::Shared => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM {source}
                 WHERE lifecycle_state='active' AND vault_tier='verified' AND project_slug = ?1
                   AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = '')
                 ORDER BY updated_at DESC, id ASC"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![slug], row_to_record)
                .map_err(sqlite_err)?;
            for r in rows {
                out.push(r.map_err(sqlite_err)?);
            }
        }
    }
    Ok(out)
}

pub(super) fn load_visible_records_ordered(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
    owners: &[String],
    order_by: &str,
) -> T3Result<Vec<MemoryRecord>> {
    let source = crate::schema::read_source(conn)?;
    let visible = Visibility::for_db(conn, false, false)?.clause("");
    let placeholders = vec!["?"; owners.len()].join(",");
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM {source}
         WHERE {visible} AND project_slug = ?
           AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = ''
                OR (memory_scope = 'worktree' AND worktree_id = ?))
           AND project_root IN ({placeholders})
         ORDER BY {order_by}"
    );
    let mut vals: Vec<SqlValue> = Vec::with_capacity(owners.len() + 2);
    vals.push(SqlValue::Text(slug.to_owned()));
    vals.push(SqlValue::Text(worktree_id.to_owned()));
    for o in owners {
        vals.push(SqlValue::Text(o.clone()));
    }
    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(vals), row_to_record)
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(sqlite_err)?);
    }
    Ok(out)
}

pub(super) fn count_visible_memories(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
    owners: &[String],
) -> T3Result<u64> {
    let source = crate::schema::read_source(conn)?;
    let visible = Visibility::for_db(conn, false, false)?.clause("");
    let placeholders = vec!["?"; owners.len()].join(",");
    let sql = format!(
        "SELECT COUNT(*) FROM {source}
         WHERE {visible} AND project_slug = ?
           AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = ''
                OR (memory_scope = 'worktree' AND worktree_id = ?))
           AND project_root IN ({placeholders})"
    );
    let mut vals: Vec<SqlValue> = Vec::with_capacity(owners.len() + 2);
    vals.push(SqlValue::Text(slug.to_owned()));
    vals.push(SqlValue::Text(worktree_id.to_owned()));
    for o in owners {
        vals.push(SqlValue::Text(o.clone()));
    }
    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let count: i64 = stmt
        .query_row(rusqlite::params_from_iter(vals), |r| r.get(0))
        .map_err(sqlite_err)?;
    Ok(u64::try_from(count).unwrap_or(0))
}

pub(super) fn count_visible_vectors(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
    owners: &[String],
    model_id: Option<&str>,
    dim: Option<usize>,
) -> T3Result<u64> {
    let source = crate::schema::read_source(conn)?;
    let placeholders = vec!["?"; owners.len()].join(",");
    let visible = Visibility::for_db(conn, false, false)?.clause("m.");
    let mut sql = format!(
        "SELECT COUNT(*) FROM memory_vectors v
         JOIN {source} m ON m.id = v.id
         WHERE {visible} AND m.project_slug = ?
           AND (m.memory_scope = 'shared' OR m.memory_scope IS NULL OR m.memory_scope = ''
                OR (m.memory_scope = 'worktree' AND m.worktree_id = ?))
           AND m.project_root IN ({placeholders})"
    );
    let mut vals: Vec<SqlValue> = Vec::with_capacity(owners.len() + 4);
    vals.push(SqlValue::Text(slug.to_owned()));
    vals.push(SqlValue::Text(worktree_id.to_owned()));
    for o in owners {
        vals.push(SqlValue::Text(o.clone()));
    }

    if let Some(mid) = model_id {
        sql.push_str(" AND ");
        sql.push_str(super::helpers::vector_model_clause(mid, dim, &mut vals));
    }

    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let count: i64 = stmt
        .query_row(rusqlite::params_from_iter(vals), |r| r.get(0))
        .map_err(sqlite_err)?;
    Ok(u64::try_from(count).unwrap_or(0))
}
