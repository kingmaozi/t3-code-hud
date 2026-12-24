//! Fast overlay-aware CodeGraph queries, BFS impact analysis, Tarjan SCC cycles,
//! and deterministic anti-bloat reports.

use crate::census::module_bucket_for_path;
use crate::schema::{SCHEMA_VERSION, sqlite_err};
use crate::store::CodeGraph;
use crate::types::{
    BloatReport, CodeGraphStatus, DuplicateWheelGroup, EdgeHit, ImpactReport, ModuleCycle,
    ModuleSummary, OversizedFileSignal, OversizedSymbolSignal, ProjectSkeleton, SymbolHit,
};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use t3_core::T3Result;

/// Oversized file line threshold for deterministic bloat signals.
pub const BLOAT_FILE_LINES: u32 = 600;
/// Oversized function/method line span threshold.
pub const BLOAT_FUNC_LINES: u32 = 120;
/// High parameter count threshold.
pub const BLOAT_PARAM_COUNT: u32 = 7;

fn build_fts_query(raw: &str) -> String {
    let mut terms = Vec::new();
    for token in raw.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')) {
        let trimmed = token.trim();
        if trimmed.len() >= 2 {
            let escaped = trimmed.replace('"', "\"\"");
            terms.push(format!("\"{escaped}\"*"));
        }
    }
    if terms.is_empty() {
        String::new()
    } else {
        terms.join(" OR ")
    }
}

/// Extracts candidate code identifiers from a free-form natural language prompt
/// (CamelCase, snake_case, file stems, or backticked tokens) for `<5ms` hook lookup.
#[must_use]
pub fn extract_prompt_code_tokens(prompt: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in
        prompt.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')))
    {
        let token = raw.trim_matches(|c: char| matches!(c, '.' | '/' | '-'));
        if token.len() < 3 || token.len() > 80 {
            continue;
        }
        let looks_like_code = token.contains('_')
            || token.contains('.')
            || token.contains('/')
            || (token.chars().any(char::is_lowercase) && token.chars().any(char::is_uppercase));
        if !looks_like_code {
            continue;
        }
        let clean = token
            .rsplit('/')
            .next()
            .unwrap_or(token)
            .split('.')
            .next()
            .unwrap_or(token);
        if clean.len() >= 3 && seen.insert(clean.to_ascii_lowercase()) {
            out.push(clean.to_owned());
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}

impl CodeGraph {
    fn wt(&self) -> &str {
        &self.active_worktree_id
    }

    /// Searches indexed symbols using FTS5 BM25 + exact/prefix name boost.
    pub fn search(
        &self,
        query: &str,
        lang: Option<&str>,
        kind: Option<&str>,
        limit: usize,
    ) -> T3Result<Vec<SymbolHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let clamped_limit = limit.clamp(1, 50);
        let wt = self.wt();
        let lang_norm = lang
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let kind_norm = kind
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let mut scored: HashMap<String, f64> = HashMap::new();

        // 1. Exact and prefix symbol name hits receive highest priority.
        {
            let prefix_pat = format!("{trimmed}%");
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT s.id, s.name, s.qualified_name FROM cg_symbols s \
                     WHERE (s.name = ?1 OR s.qualified_name = ?1 OR s.name LIKE ?2) \
                       AND (s.worktree_id = ?3 \
                            OR (s.worktree_id = '' AND s.rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?3))) \
                     LIMIT 60",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![trimmed, prefix_pat, wt], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(sqlite_err)?;
            for row in rows {
                let (id, name, qname) = row.map_err(sqlite_err)?;
                let boost = if name == trimmed || qname == trimmed {
                    100.0
                } else {
                    50.0
                };
                let entry = scored.entry(id).or_insert(0.0);
                if boost > *entry {
                    *entry = boost;
                }
            }
        }

        // 2. FTS5 search over name, qualified_name, rel_path, and signature.
        let fts_q = build_fts_query(trimmed);
        if !fts_q.is_empty() {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT f.symbol_id, bm25(cg_symbols_fts, 8.0, 6.0, 2.0, 1.5) AS rank \
                     FROM cg_symbols_fts f \
                     JOIN cg_symbols s ON s.id = f.symbol_id \
                     WHERE cg_symbols_fts MATCH ?1 \
                       AND (s.worktree_id = ?2 \
                            OR (s.worktree_id = '' AND s.rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?2))) \
                     ORDER BY rank ASC \
                     LIMIT ?3",
                )
                .map_err(sqlite_err)?;
            let fetch = i64::try_from(clamped_limit.saturating_mul(4).max(30)).unwrap_or(60);
            let rows = stmt
                .query_map(params![fts_q, wt, fetch], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
                })
                .map_err(sqlite_err)?;
            for (idx, row) in rows.enumerate() {
                let (id, bm25_rank) = row.map_err(sqlite_err)?;
                let fts_score = (30.0 / (1.0 + idx as f64)) + (-bm25_rank).clamp(0.0, 20.0);
                *scored.entry(id).or_insert(0.0) += fts_score;
            }
        }

        let mut ranked: Vec<(String, f64)> = scored.into_iter().collect();
        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        let mut hits = Vec::with_capacity(clamped_limit);
        for (sym_id, score) in ranked {
            if hits.len() >= clamped_limit {
                break;
            }
            let Some(mut hit) = hydrate_symbol(&self.conn, &sym_id, wt)? else {
                continue;
            };
            if let Some(ref lf) = lang_norm
                && hit.lang != *lf
            {
                continue;
            }
            if let Some(ref kf) = kind_norm
                && hit.kind != *kf
            {
                continue;
            }
            hit.score = Some((score * 100.0).round() / 100.0);
            hits.push(hit);
        }
        Ok(hits)
    }

    /// Finds incoming callers / dependants of `target` (symbol ID, qualified name, or short name).
    pub fn callers(&self, target: &str, max_depth: u32, limit: usize) -> T3Result<Vec<EdgeHit>> {
        self.traverse_edges(target, true, max_depth, limit)
    }

    /// Finds outgoing callees / dependencies of `target`.
    pub fn callees(&self, target: &str, max_depth: u32, limit: usize) -> T3Result<Vec<EdgeHit>> {
        self.traverse_edges(target, false, max_depth, limit)
    }

    fn traverse_edges(
        &self,
        target: &str,
        incoming: bool,
        max_depth: u32,
        limit: usize,
    ) -> T3Result<Vec<EdgeHit>> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let max_depth = max_depth.clamp(1, 4);
        let limit = limit.clamp(1, 100);
        let wt = self.wt();

        let seeds = self.resolve_seed_symbols(trimmed)?;
        let mut queue: VecDeque<(String, String, u32)> = VecDeque::new();
        let mut visited_nodes: HashSet<String> = HashSet::new();

        if seeds.is_empty() {
            queue.push_back((String::new(), trimmed.to_owned(), 0));
            visited_nodes.insert(format!("name:{trimmed}"));
        } else {
            for sym in &seeds {
                queue.push_back((sym.id.clone(), sym.name.clone(), 0));
                visited_nodes.insert(sym.id.clone());
            }
        }

        let mut results = Vec::new();
        let mut seen_edges: HashSet<(String, String, String, u32)> = HashSet::new();

        while let Some((sym_id, sym_name, depth)) = queue.pop_front() {
            if depth >= max_depth || results.len() >= limit {
                break;
            }
            let next_depth = depth + 1;
            let step_edges = if incoming {
                query_incoming_edges(&self.conn, wt, &sym_id, &sym_name)?
            } else {
                query_outgoing_edges(&self.conn, wt, &sym_id)?
            };

            for mut edge in step_edges {
                edge.depth = next_depth;
                let dedup = (
                    edge.src_symbol_id.clone(),
                    edge.dst_name.clone(),
                    edge.edge_kind.clone(),
                    edge.line,
                );
                if !seen_edges.insert(dedup) {
                    continue;
                }
                if incoming {
                    if !edge.src_symbol_id.is_empty()
                        && visited_nodes.insert(edge.src_symbol_id.clone())
                    {
                        queue.push_back((
                            edge.src_symbol_id.clone(),
                            edge.src_name.clone(),
                            next_depth,
                        ));
                    }
                } else if let Some(ref next_id) = edge.dst_symbol_id
                    && visited_nodes.insert(next_id.clone())
                {
                    queue.push_back((next_id.clone(), edge.dst_name.clone(), next_depth));
                }
                results.push(edge);
                if results.len() >= limit {
                    break;
                }
            }
        }

        Ok(results)
    }

    fn resolve_seed_symbols(&self, target: &str) -> T3Result<Vec<SymbolHit>> {
        let wt = self.wt();
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM cg_symbols \
                 WHERE (id = ?1 OR qualified_name = ?1 OR name = ?1 OR rel_path = ?1) \
                   AND (worktree_id = ?2 \
                        OR (worktree_id = '' AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?2))) \
                 LIMIT 24",
            )
            .map_err(sqlite_err)?;
        let ids: Vec<String> = stmt
            .query_map(params![target, wt], |r| r.get::<_, String>(0))
            .map_err(sqlite_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sqlite_err)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(hit) = hydrate_symbol(&self.conn, &id, wt)? {
                out.push(hit);
            }
        }
        Ok(out)
    }

    /// Computes multi-hop reverse blast radius for a symbol or relative file path.
    pub fn impact(&self, target: &str, max_depth: u32) -> T3Result<ImpactReport> {
        let depth = max_depth.clamp(1, 4);
        let matched_symbols = self.resolve_seed_symbols(target.trim())?;
        let affected_symbols = self.callers(target, depth, 80)?;

        let mut files: BTreeSet<String> = BTreeSet::new();
        let mut modules: BTreeSet<String> = BTreeSet::new();
        for sym in &matched_symbols {
            files.insert(sym.rel_path.clone());
            modules.insert(module_bucket_for_path(&sym.rel_path));
        }
        for edge in &affected_symbols {
            if !edge.src_rel_path.is_empty() {
                files.insert(edge.src_rel_path.clone());
                modules.insert(module_bucket_for_path(&edge.src_rel_path));
            }
        }

        let risk_level = if files.len() >= 8 || modules.len() >= 4 || affected_symbols.len() >= 20 {
            "high"
        } else if files.len() >= 3 || modules.len() >= 2 || affected_symbols.len() >= 6 {
            "medium"
        } else {
            "low"
        };

        Ok(ImpactReport {
            target: target.trim().to_owned(),
            max_depth: depth,
            risk_level: risk_level.to_owned(),
            matched_symbols,
            affected_symbols,
            affected_files: files.into_iter().collect(),
            affected_modules: modules.into_iter().collect(),
        })
    }

    /// Detects circular module dependencies via Tarjan's strongly connected components.
    pub fn detect_cycles(&self) -> T3Result<Vec<ModuleCycle>> {
        let wt = self.wt();
        let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut stmt = self
            .conn
            .prepare("SELECT src_module, dst_module FROM cg_module_deps WHERE worktree_id = ?1")
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([wt], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(sqlite_err)?;
        for row in rows {
            let (src, dst) = row.map_err(sqlite_err)?;
            adj.entry(src).or_default().push(dst.clone());
            adj.entry(dst).or_default();
        }
        for neighbors in adj.values_mut() {
            neighbors.sort();
            neighbors.dedup();
        }
        Ok(tarjan_scc(&adj))
    }

    /// Produces deterministic anti-bloat and anti-blowup structural signals.
    pub fn bloat_signals(&self) -> T3Result<BloatReport> {
        let wt = self.wt();

        let oversized_files = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT rel_path, line_count, size_bytes FROM cg_files \
                     WHERE line_count >= ?1 \
                       AND ((worktree_id = ?2 AND deleted = 0) \
                            OR (worktree_id = '' AND deleted = 0 AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?2))) \
                     ORDER BY line_count DESC LIMIT 25",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![i64::from(BLOAT_FILE_LINES), wt], |r| {
                    Ok(OversizedFileSignal {
                        rel_path: r.get(0)?,
                        line_count: u32::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                        size_bytes: u64::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                    })
                })
                .map_err(sqlite_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_err)?
        };

        let oversized_functions = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT qualified_name, rel_path, line_start, line_span, param_count \
                     FROM cg_symbols \
                     WHERE kind IN ('function', 'method') AND line_span >= ?1 \
                       AND (worktree_id = ?2 \
                            OR (worktree_id = '' AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?2))) \
                     ORDER BY line_span DESC LIMIT 25",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![i64::from(BLOAT_FUNC_LINES), wt], |r| {
                    Ok(OversizedSymbolSignal {
                        qualified_name: r.get(0)?,
                        rel_path: r.get(1)?,
                        line_start: u32::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                        line_span: u32::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                        param_count: u32::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                    })
                })
                .map_err(sqlite_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_err)?
        };

        let high_param_functions = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT qualified_name, rel_path, line_start, line_span, param_count \
                     FROM cg_symbols \
                     WHERE kind IN ('function', 'method') AND param_count >= ?1 \
                       AND (worktree_id = ?2 \
                            OR (worktree_id = '' AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?2))) \
                     ORDER BY param_count DESC LIMIT 25",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![i64::from(BLOAT_PARAM_COUNT), wt], |r| {
                    Ok(OversizedSymbolSignal {
                        qualified_name: r.get(0)?,
                        rel_path: r.get(1)?,
                        line_start: u32::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                        line_span: u32::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                        param_count: u32::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                    })
                })
                .map_err(sqlite_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_err)?
        };

        let duplicate_wheels = {
            let mut groups: BTreeMap<String, (u32, Vec<String>)> = BTreeMap::new();
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT body_hash, line_span, rel_path, qualified_name, line_start \
                     FROM cg_symbols \
                     WHERE body_hash <> '' \
                       AND (worktree_id = ?1 \
                            OR (worktree_id = '' AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1)))",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([wt], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        u32::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        u32::try_from(r.get::<_, i64>(4)?).unwrap_or(0),
                    ))
                })
                .map_err(sqlite_err)?;
            for row in rows {
                let (hash, span, path, qname, line) = row.map_err(sqlite_err)?;
                let entry = groups.entry(hash).or_insert_with(|| (span, Vec::new()));
                entry.0 = entry.0.max(span);
                entry.1.push(format!("{path}:{line} ({qname})"));
            }
            let mut dupes: Vec<DuplicateWheelGroup> = groups
                .into_iter()
                .filter(|(_, (_, locs))| locs.len() >= 2)
                .map(|(body_hash, (line_span, mut locations))| {
                    locations.sort();
                    DuplicateWheelGroup {
                        body_hash,
                        line_span,
                        locations,
                    }
                })
                .collect();
            dupes.sort_by_key(|a| std::cmp::Reverse(a.line_span));
            dupes.truncate(20);
            dupes
        };

        let module_cycles = self.detect_cycles()?;

        Ok(BloatReport {
            oversized_files,
            oversized_functions,
            high_param_functions,
            duplicate_wheels,
            module_cycles,
        })
    }

    /// Builds a compact architectural skeleton for hooks, MCP `initialize`, and `context-pack`.
    pub fn project_skeleton(
        &self,
        max_modules: usize,
        max_hubs: usize,
    ) -> T3Result<ProjectSkeleton> {
        let wt = self.wt();
        let mut mod_files: HashMap<String, u32> = HashMap::new();
        let mut mod_syms: HashMap<String, u32> = HashMap::new();
        let mut total_files = 0u32;

        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT rel_path FROM cg_files \
                     WHERE (worktree_id = ?1 AND deleted = 0) \
                        OR (worktree_id = '' AND deleted = 0 AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([wt], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            for row in rows {
                let rel = row.map_err(sqlite_err)?;
                total_files = total_files.saturating_add(1);
                let bucket = module_bucket_for_path(&rel);
                let entry = mod_files.entry(bucket).or_insert(0);
                *entry = entry.saturating_add(1);
            }
        }

        let mut total_symbols = 0u32;
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT rel_path FROM cg_symbols \
                     WHERE worktree_id = ?1 \
                        OR (worktree_id = '' AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([wt], |r| r.get::<_, String>(0))
                .map_err(sqlite_err)?;
            for row in rows {
                let rel = row.map_err(sqlite_err)?;
                total_symbols = total_symbols.saturating_add(1);
                let bucket = module_bucket_for_path(&rel);
                let entry = mod_syms.entry(bucket).or_insert(0);
                *entry = entry.saturating_add(1);
            }
        }

        let total_edges: u32 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM cg_edges \
                 WHERE worktree_id = ?1 \
                    OR (worktree_id = '' AND src_rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))",
                [wt],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
            .map_err(sqlite_err)?;

        let mut incoming: HashMap<String, u32> = HashMap::new();
        let mut outgoing: HashMap<String, u32> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT src_module, dst_module, edge_count FROM cg_module_deps WHERE worktree_id = ?1",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([wt], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        u32::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                    ))
                })
                .map_err(sqlite_err)?;
            for row in rows {
                let (src, dst, cnt) = row.map_err(sqlite_err)?;
                *outgoing.entry(src).or_insert(0) += cnt;
                *incoming.entry(dst).or_insert(0) += cnt;
            }
        }

        let mut top_modules: Vec<ModuleSummary> = mod_files
            .into_iter()
            .map(|(module, file_count)| ModuleSummary {
                symbol_count: mod_syms.get(&module).copied().unwrap_or(0),
                incoming_deps: incoming.get(&module).copied().unwrap_or(0),
                outgoing_deps: outgoing.get(&module).copied().unwrap_or(0),
                module,
                file_count,
            })
            .collect();
        top_modules.sort_by(|a, b| {
            b.symbol_count
                .cmp(&a.symbol_count)
                .then_with(|| b.incoming_deps.cmp(&a.incoming_deps))
                .then_with(|| a.module.cmp(&b.module))
        });
        top_modules.truncate(max_modules);

        let hub_symbols = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT s.qualified_name, s.rel_path, s.line_start, COUNT(e.id) AS fan_in \
                     FROM cg_edges e \
                     JOIN cg_symbols s ON s.id = e.dst_symbol_id \
                     WHERE (e.worktree_id = ?1 \
                            OR (e.worktree_id = '' AND e.src_rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))) \
                     GROUP BY s.id \
                     ORDER BY fan_in DESC, s.qualified_name ASC \
                     LIMIT ?2",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![wt, i64::try_from(max_hubs).unwrap_or(6)], |r| {
                    let qname: String = r.get(0)?;
                    let path: String = r.get(1)?;
                    let line: i64 = r.get(2)?;
                    let fan_in: i64 = r.get(3)?;
                    Ok(format!("{qname} ({path}:{line}, {fan_in} refs)"))
                })
                .map_err(sqlite_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_err)?
        };

        let cycle_count = self.detect_cycles()?.len();

        Ok(ProjectSkeleton {
            total_files,
            total_symbols,
            total_edges,
            cycle_count,
            top_modules,
            hub_symbols,
        })
    }

    /// Returns diagnostic statistics for this CodeGraph database.
    pub fn status(&self) -> T3Result<CodeGraphStatus> {
        let wt = self.wt();
        let mut languages: BTreeMap<String, u32> = BTreeMap::new();
        let mut modules: BTreeSet<String> = BTreeSet::new();
        let mut file_count = 0u32;

        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT rel_path, lang FROM cg_files \
                     WHERE (worktree_id = ?1 AND deleted = 0) \
                        OR (worktree_id = '' AND deleted = 0 AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([wt], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(sqlite_err)?;
            for row in rows {
                let (rel, lang) = row.map_err(sqlite_err)?;
                file_count = file_count.saturating_add(1);
                modules.insert(module_bucket_for_path(&rel));
                if !lang.is_empty() {
                    let entry = languages.entry(lang).or_insert(0);
                    *entry = entry.saturating_add(1);
                }
            }
        }

        let symbol_count: u32 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM cg_symbols \
                 WHERE worktree_id = ?1 \
                    OR (worktree_id = '' AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))",
                [wt],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
            .map_err(sqlite_err)?;

        let edge_count: u32 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM cg_edges \
                 WHERE worktree_id = ?1 \
                    OR (worktree_id = '' AND src_rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))",
                [wt],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
            .map_err(sqlite_err)?;

        let head_key = if wt.is_empty() {
            "base_git_head".to_owned()
        } else {
            format!("wt_git_head:{wt}")
        };
        let indexed_head: String = self
            .conn
            .query_row(
                "SELECT value FROM cg_meta WHERE key = ?1",
                [&head_key],
                |r| r.get(0),
            )
            .unwrap_or_default();

        let cycle_count = self.detect_cycles()?.len();

        Ok(CodeGraphStatus {
            ok: true,
            available: true,
            stale: self.stale,
            schema_version: SCHEMA_VERSION,
            db_path: self.db_path.to_string_lossy().into_owned(),
            canonical_slug: self.canonical_slug.clone(),
            is_linked_worktree: self.is_linked_worktree,
            worktree_id: self.active_worktree_id.clone(),
            indexed_head,
            file_count,
            symbol_count,
            edge_count,
            module_count: u32::try_from(modules.len()).unwrap_or(u32::MAX),
            cycle_count,
            languages,
        })
    }
}

fn hydrate_symbol(conn: &Connection, symbol_id: &str, wt: &str) -> T3Result<Option<SymbolHit>> {
    let mut stmt = conn
        .prepare(
            "SELECT s.id, s.rel_path, COALESCE(f.lang, ''), s.name, s.qualified_name, s.kind, \
                    s.signature, s.line_start, s.line_end, s.line_span, s.param_count, \
                    s.visibility, s.is_exported \
             FROM cg_symbols s \
             LEFT JOIN cg_files f ON f.worktree_id = s.worktree_id AND f.rel_path = s.rel_path \
             WHERE s.id = ?1",
        )
        .map_err(sqlite_err)?;
    let mut rows = stmt.query([symbol_id]).map_err(sqlite_err)?;
    let Some(r) = rows.next().map_err(sqlite_err)? else {
        return Ok(None);
    };
    let id: String = r.get(0).map_err(sqlite_err)?;
    let name: String = r.get(3).map_err(sqlite_err)?;

    let caller_count: u32 = conn
        .query_row(
            "SELECT COUNT(*) FROM cg_edges \
             WHERE (dst_symbol_id = ?1 OR (dst_symbol_id IS NULL AND dst_name = ?2)) \
               AND (worktree_id = ?3 \
                    OR (worktree_id = '' AND src_rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?3)))",
            params![&id, &name, wt],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
        .unwrap_or(0);

    let callee_count: u32 = conn
        .query_row(
            "SELECT COUNT(*) FROM cg_edges \
             WHERE src_symbol_id = ?1 \
               AND (worktree_id = ?2 \
                    OR (worktree_id = '' AND src_rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?2)))",
            params![&id, wt],
            |row| row.get::<_, i64>(0),
        )
        .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
        .unwrap_or(0);

    Ok(Some(SymbolHit {
        id,
        rel_path: r.get(1).map_err(sqlite_err)?,
        lang: r.get(2).map_err(sqlite_err)?,
        name,
        qualified_name: r.get(4).map_err(sqlite_err)?,
        kind: r.get(5).map_err(sqlite_err)?,
        signature: r.get(6).map_err(sqlite_err)?,
        line_start: u32::try_from(r.get::<_, i64>(7).map_err(sqlite_err)?).unwrap_or(0),
        line_end: u32::try_from(r.get::<_, i64>(8).map_err(sqlite_err)?).unwrap_or(0),
        line_span: u32::try_from(r.get::<_, i64>(9).map_err(sqlite_err)?).unwrap_or(0),
        param_count: u32::try_from(r.get::<_, i64>(10).map_err(sqlite_err)?).unwrap_or(0),
        visibility: r.get(11).map_err(sqlite_err)?,
        is_exported: r.get::<_, i64>(12).map_err(sqlite_err)? != 0,
        caller_count,
        callee_count,
        score: None,
    }))
}

fn query_incoming_edges(
    conn: &Connection,
    wt: &str,
    dst_symbol_id: &str,
    dst_name: &str,
) -> T3Result<Vec<EdgeHit>> {
    let mut stmt = conn
        .prepare(
            "SELECT e.edge_kind, e.src_symbol_id, COALESCE(s.qualified_name, e.src_rel_path), \
                    e.src_rel_path, e.dst_name, e.dst_symbol_id, e.dst_rel_path, e.line, e.confidence \
             FROM cg_edges e \
             LEFT JOIN cg_symbols s ON s.id = e.src_symbol_id \
             WHERE ((?1 <> '' AND e.dst_symbol_id = ?1) OR (e.dst_symbol_id IS NULL AND e.dst_name = ?2) OR (?1 = '' AND e.dst_name = ?2)) \
               AND (e.worktree_id = ?3 \
                    OR (e.worktree_id = '' AND e.src_rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?3))) \
             LIMIT 100",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(params![dst_symbol_id, dst_name, wt], |r| {
            Ok(EdgeHit {
                depth: 1,
                edge_kind: r.get(0)?,
                src_symbol_id: r.get(1)?,
                src_name: r.get(2)?,
                src_rel_path: r.get(3)?,
                dst_name: r.get(4)?,
                dst_symbol_id: r.get(5)?,
                dst_rel_path: r.get(6)?,
                line: u32::try_from(r.get::<_, i64>(7)?).unwrap_or(0),
                confidence: r.get(8)?,
            })
        })
        .map_err(sqlite_err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sqlite_err)
}

fn query_outgoing_edges(
    conn: &Connection,
    wt: &str,
    src_symbol_id: &str,
) -> T3Result<Vec<EdgeHit>> {
    if src_symbol_id.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT e.edge_kind, e.src_symbol_id, COALESCE(s.qualified_name, e.src_rel_path), \
                    e.src_rel_path, e.dst_name, e.dst_symbol_id, e.dst_rel_path, e.line, e.confidence \
             FROM cg_edges e \
             LEFT JOIN cg_symbols s ON s.id = e.src_symbol_id \
             WHERE e.src_symbol_id = ?1 \
               AND (e.worktree_id = ?2 \
                    OR (e.worktree_id = '' AND e.src_rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?2))) \
             LIMIT 100",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(params![src_symbol_id, wt], |r| {
            Ok(EdgeHit {
                depth: 1,
                edge_kind: r.get(0)?,
                src_symbol_id: r.get(1)?,
                src_name: r.get(2)?,
                src_rel_path: r.get(3)?,
                dst_name: r.get(4)?,
                dst_symbol_id: r.get(5)?,
                dst_rel_path: r.get(6)?,
                line: u32::try_from(r.get::<_, i64>(7)?).unwrap_or(0),
                confidence: r.get(8)?,
            })
        })
        .map_err(sqlite_err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sqlite_err)
}

/// Iterative-safe Tarjan SCC over a directed module dependency graph.
fn tarjan_scc(adj: &BTreeMap<String, Vec<String>>) -> Vec<ModuleCycle> {
    struct State<'a> {
        adj: &'a BTreeMap<String, Vec<String>>,
        index: usize,
        indices: HashMap<String, usize>,
        lowlink: HashMap<String, usize>,
        stack: Vec<String>,
        on_stack: HashSet<String>,
        cycles: Vec<ModuleCycle>,
    }

    fn strongconnect(v: &str, st: &mut State<'_>) {
        let idx = st.index;
        st.index += 1;
        st.indices.insert(v.to_owned(), idx);
        st.lowlink.insert(v.to_owned(), idx);
        st.stack.push(v.to_owned());
        st.on_stack.insert(v.to_owned());

        if let Some(neighbors) = st.adj.get(v) {
            for w in neighbors {
                if !st.indices.contains_key(w) {
                    strongconnect(w, st);
                    let low_w = st.lowlink.get(w).copied().unwrap_or(usize::MAX);
                    let low_v = st.lowlink.get(v).copied().unwrap_or(usize::MAX);
                    if low_w < low_v {
                        st.lowlink.insert(v.to_owned(), low_w);
                    }
                } else if st.on_stack.contains(w) {
                    let idx_w = st.indices.get(w).copied().unwrap_or(usize::MAX);
                    let low_v = st.lowlink.get(v).copied().unwrap_or(usize::MAX);
                    if idx_w < low_v {
                        st.lowlink.insert(v.to_owned(), idx_w);
                    }
                }
            }
        }

        if st.lowlink.get(v) == st.indices.get(v) {
            let mut scc = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack.remove(&w);
                let done = w == v;
                scc.push(w);
                if done {
                    break;
                }
            }
            if scc.len() >= 2 {
                scc.sort();
                let size = scc.len();
                st.cycles.push(ModuleCycle { modules: scc, size });
            }
        }
    }

    let mut state = State {
        adj,
        index: 0,
        indices: HashMap::new(),
        lowlink: HashMap::new(),
        stack: Vec::new(),
        on_stack: HashSet::new(),
        cycles: Vec::new(),
    };

    for node in adj.keys() {
        if !state.indices.contains_key(node) {
            strongconnect(node, &mut state);
        }
    }
    state
        .cycles
        .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.modules.cmp(&b.modules)));
    state.cycles
}
