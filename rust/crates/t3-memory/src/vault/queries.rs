//! Parameterized SQLite filter, FTS5, CJK LIKE, recall-bump, and count queries.

use super::helpers::row_project_matches;
use super::types::BoundProject;
use crate::schema::{MEMORY_SELECT_COLS, MEMORY_SELECT_COLS_M, row_to_record, sqlite_err};
use crate::time::now_iso;
use crate::vector_index::LEGACY_GEMMA_MODEL_ID;
use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use std::collections::HashSet;
use t3_core::T3Result;
use t3_protocol::memory::{MemoryModule, MemoryRecord, MemoryScope, ScopeFilter};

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

pub(super) fn build_filter_clause(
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
    let mut conds = Vec::new();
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
    bound: &BoundProject,
    owners: &[String],
    scope_filter: ScopeFilter,
    module_filter: Option<&str>,
    id_filter: Option<&str>,
    limit: usize,
) -> T3Result<Vec<MemoryRecord>> {
    let (where_sql, mut vals) =
        build_filter_clause("", bound, owners, scope_filter, module_filter, id_filter);
    vals.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(500)));
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM memories WHERE {where_sql} ORDER BY updated_at DESC, created_at DESC LIMIT ?"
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

pub(super) struct SearchFilterCtx<'a> {
    pub(super) bound: &'a BoundProject,
    pub(super) owners: &'a [String],
    pub(super) scope_filter: ScopeFilter,
    pub(super) module_filter: Option<&'a str>,
    pub(super) id_filter: Option<&'a str>,
    pub(super) cand_limit: usize,
}

pub(super) fn is_fts_syntax_error(err: &rusqlite::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("fts5: syntax error")
        || msg.contains("malformed match expression")
        || msg.contains("unterminated string")
        || msg.contains("fts5: unknown special query")
        || msg.contains("no such column:")
}

pub(super) fn query_fts_candidates(
    conn: &Connection,
    fts_query: &str,
    ctx: &SearchFilterCtx<'_>,
) -> T3Result<Vec<MemoryRecord>> {
    let (where_sql, filter_vals) = build_filter_clause(
        "m",
        ctx.bound,
        ctx.owners,
        ctx.scope_filter,
        ctx.module_filter,
        ctx.id_filter,
    );
    let mut vals = Vec::with_capacity(filter_vals.len() + 2);
    vals.push(SqlValue::Text(fts_query.to_owned()));
    vals.extend(filter_vals);
    vals.push(SqlValue::Integer(
        i64::try_from(ctx.cand_limit).unwrap_or(200),
    ));

    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS_M}, bm25(memories_fts) AS _rank
         FROM memories_fts
         JOIN memories m ON m.id = memories_fts.id
         WHERE memories_fts MATCH ? AND {where_sql}
         ORDER BY _rank ASC
         LIMIT ?"
    );
    let mut stmt = match conn.prepare_cached(&sql) {
        Ok(s) => s,
        Err(err) if is_fts_syntax_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(sqlite_err(err)),
    };
    let rows = match stmt.query_map(rusqlite::params_from_iter(vals), row_to_record) {
        Ok(r) => r,
        Err(err) if is_fts_syntax_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(sqlite_err(err)),
    };
    let mut out = Vec::new();
    for r in rows {
        match r {
            Ok(rec) => out.push(rec),
            Err(err) if out.is_empty() && is_fts_syntax_error(&err) => return Ok(Vec::new()),
            Err(err) => return Err(sqlite_err(err)),
        }
    }
    Ok(out)
}

pub(super) fn query_like_candidates(
    conn: &Connection,
    term: &str,
    ctx: &SearchFilterCtx<'_>,
) -> T3Result<Vec<MemoryRecord>> {
    let (where_sql, mut vals) = build_filter_clause(
        "",
        ctx.bound,
        ctx.owners,
        ctx.scope_filter,
        ctx.module_filter,
        ctx.id_filter,
    );
    let pat = format!("%{}%", escape_like(term));
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat));
    vals.push(SqlValue::Integer(
        i64::try_from(ctx.cand_limit).unwrap_or(200),
    ));

    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM memories
         WHERE {where_sql}
           AND (title LIKE ? ESCAPE '\\' OR content LIKE ? ESCAPE '\\' OR tags_json LIKE ? ESCAPE '\\')
         ORDER BY updated_at DESC
         LIMIT ?"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(vals), row_to_record)
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(sqlite_err)?);
    }
    Ok(out)
}

pub(super) fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

pub(super) fn extract_query_tokens(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in query.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub(super) fn build_cjk_like_terms(
    query: &str,
    tokens: &[String],
    include_ascii: bool,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_term = |t: String| {
        if !t.is_empty() && out.len() < 40 && seen.insert(t.clone()) {
            out.push(t);
        }
    };

    for tok in tokens {
        if include_ascii || !tok.is_ascii() {
            push_term(tok.clone());
        }
    }

    // Extract contiguous Han runs and emit 2-char and 3-char substrings.
    let mut run: Vec<char> = Vec::new();
    let flush_run = |chars: &mut Vec<char>, push: &mut dyn FnMut(String)| {
        if chars.len() >= 2 {
            for w in chars.windows(2) {
                push(w.iter().collect());
            }
            if chars.len() >= 3 {
                for w in chars.windows(3) {
                    push(w.iter().collect());
                }
            }
        }
        chars.clear();
    };
    for ch in query.chars() {
        if matches!(ch as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF) {
            run.push(ch);
        } else {
            flush_run(&mut run, &mut push_term);
        }
    }
    flush_run(&mut run, &mut push_term);

    let q_chars = query.chars().count();
    if (2..=40).contains(&q_chars) {
        push_term(query.to_owned());
    }
    out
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
    conn.execute_batch("BEGIN IMMEDIATE").map_err(sqlite_err)?;
    let res = (|| -> T3Result<()> {
        let mut stmt = conn
            .prepare_cached(
                "UPDATE memories SET hit_count = hit_count + 1, last_recalled_at = ?1 WHERE id = ?2",
            )
            .map_err(sqlite_err)?;
        for item in hits.iter_mut() {
            stmt.execute(params![ts, item.id]).map_err(sqlite_err)?;
            item.hit_count = item.hit_count.saturating_add(1);
            item.last_recalled_at = Some(ts.clone());
        }
        Ok(())
    })();
    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT").map_err(sqlite_err)?;
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

pub(super) fn find_exact_hash_duplicate(
    conn: &Connection,
    slug: &str,
    module: MemoryModule,
    scope: MemoryScope,
    worktree_id: &str,
    content_hash: &str,
) -> T3Result<Option<MemoryRecord>> {
    match scope {
        MemoryScope::Worktree => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM memories
                 WHERE project_slug = ?1 AND module = ?2 AND content_hash = ?3
                   AND memory_scope = 'worktree' AND worktree_id = ?4
                 LIMIT 1"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            stmt.query_row(
                params![slug, module.as_str(), content_hash, worktree_id],
                row_to_record,
            )
            .optional()
            .map_err(sqlite_err)
        }
        MemoryScope::Shared => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM memories
                 WHERE project_slug = ?1 AND module = ?2 AND content_hash = ?3
                   AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = '')
                 LIMIT 1"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            stmt.query_row(params![slug, module.as_str(), content_hash], row_to_record)
                .optional()
                .map_err(sqlite_err)
        }
    }
}

pub(super) fn load_scope_candidates(
    conn: &Connection,
    slug: &str,
    scope: MemoryScope,
    worktree_id: &str,
) -> T3Result<Vec<MemoryRecord>> {
    let mut out = Vec::new();
    match scope {
        MemoryScope::Worktree => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM memories
                 WHERE project_slug = ?1 AND memory_scope = 'worktree' AND worktree_id = ?2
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
                "SELECT {MEMORY_SELECT_COLS} FROM memories
                 WHERE project_slug = ?1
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
    let placeholders = vec!["?"; owners.len()].join(",");
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM memories
         WHERE project_slug = ?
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
    let placeholders = vec!["?"; owners.len()].join(",");
    let sql = format!(
        "SELECT COUNT(*) FROM memories
         WHERE project_slug = ?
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
    let placeholders = vec!["?"; owners.len()].join(",");
    let mut sql = format!(
        "SELECT COUNT(*) FROM memory_vectors v
         JOIN memories m ON m.id = v.id
         WHERE m.project_slug = ?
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
        if mid == LEGACY_GEMMA_MODEL_ID {
            sql.push_str(
                " AND v.model_id IN ('mlx-community/embeddinggemma-2-8bit','local','powercontext-legacy') AND v.dim = 768",
            );
        } else if let Some(d) = dim.filter(|&x| x > 0) {
            sql.push_str(" AND v.model_id = ? AND v.dim = ?");
            vals.push(SqlValue::Text(mid.to_owned()));
            vals.push(SqlValue::Integer(i64::try_from(d).unwrap_or(0)));
        } else {
            sql.push_str(" AND v.model_id = ?");
            vals.push(SqlValue::Text(mid.to_owned()));
        }
    }

    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let count: i64 = stmt
        .query_row(rusqlite::params_from_iter(vals), |r| r.get(0))
        .map_err(sqlite_err)?;
    Ok(u64::try_from(count).unwrap_or(0))
}
