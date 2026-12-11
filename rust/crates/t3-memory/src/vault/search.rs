//! Hybrid FTS5 + CJK LIKE + SIMD vector RRF search for [`MemoryVault`].

use super::MemoryVault;
use super::helpers::assert_project_rows_bound;
use super::queries::{
    SearchFilterCtx, build_cjk_like_terms, bump_recall_stats_sqlite_only, extract_query_tokens,
    query_filtered_rows, query_fts_candidates, query_like_candidates, record_matches_filters,
};
use super::types::{BoundProject, SearchDetailedResponse};
use crate::anti_pollution::detect_code_anchor_drifts;
use crate::schema::get_records_by_ids;
use std::collections::HashMap;
use t3_core::{T3Error, T3Result, VerifiedProjectIdentity};
use t3_protocol::memory::{MemoryRecord, SearchRequest, SearchResponse};

impl MemoryVault {
    /// Searches or lists project memories using FTS5 BM25 + CJK LIKE fallback +
    /// in-memory SIMD semantic RRF fusion.
    ///
    /// - `track_hits` defaults to `false` (preventing zombie recall inflation).
    /// - `track_read == Some(true)` on a single exact-ID hit updates **only SQLite**
    ///   `hit_count` / `last_recalled_at` and **never rewrites Markdown**.
    pub fn search(&self, req: &SearchRequest) -> T3Result<SearchResponse> {
        Ok(self.search_detailed(req)?.response)
    }

    /// Searches or lists project memories using a pre-verified [`VerifiedProjectIdentity`].
    pub fn search_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> T3Result<SearchResponse> {
        Ok(self.search_detailed_with_identity(identity, req)?.response)
    }

    /// Runs [`Self::search`] and additionally returns code-anchor drift warnings
    /// when `req.check_code_anchors == Some(true)`.
    pub fn search_detailed(&self, req: &SearchRequest) -> T3Result<SearchDetailedResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.search_detailed_bound(&bound, req, self.read_only)
    }

    /// Runs [`Self::search_detailed`] using a pre-verified [`VerifiedProjectIdentity`].
    pub fn search_detailed_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> T3Result<SearchDetailedResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.search_detailed_bound(&bound, req, self.read_only)
    }

    /// 100% read-only search (zero Markdown sync, zero write locks, zero SQLite writes)
    /// suitable for Silent Hook injection and read-only vaults.
    pub fn search_readonly(&self, req: &SearchRequest) -> T3Result<SearchResponse> {
        Ok(self.search_detailed_readonly(req)?.response)
    }

    /// 100% read-only detailed search (zero Markdown sync, zero write locks, zero SQLite writes).
    pub fn search_detailed_readonly(
        &self,
        req: &SearchRequest,
    ) -> T3Result<SearchDetailedResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.search_detailed_bound(&bound, req, true)
    }

    /// 100% read-only search using a pre-verified [`VerifiedProjectIdentity`].
    pub fn search_readonly_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> T3Result<SearchResponse> {
        Ok(self
            .search_detailed_readonly_with_identity(identity, req)?
            .response)
    }

    /// 100% read-only detailed search using a pre-verified [`VerifiedProjectIdentity`].
    pub fn search_detailed_readonly_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> T3Result<SearchDetailedResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.search_detailed_bound(&bound, req, true)
    }

    pub(super) fn search_detailed_bound(
        &self,
        bound: &BoundProject,
        req: &SearchRequest,
        strictly_readonly: bool,
    ) -> T3Result<SearchDetailedResponse> {
        if !strictly_readonly {
            // Reconcile Markdown if changed (0 write locks when unchanged).
            let _ = self.sync_from_markdown_bound(bound)?;
        }

        let limit = req
            .limit
            .filter(|&l| l > 0)
            .map_or(50usize, |l| (l as usize).min(500));
        let scope_filter = req
            .effective_scope_filter()
            .map_err(T3Error::InvalidProjectScope)?;
        let module_filter = req
            .module
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(str::to_ascii_lowercase);
        let id_filter = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let query = req.query.as_deref().map(str::trim).unwrap_or("");
        let min_cosine = req.min_cosine.filter(|v| v.is_finite());

        let mut hits: Vec<MemoryRecord> = {
            let db = self.lock_db()?;
            // Auto-refresh in-memory VectorIndex if another process wrote to index.sqlite.
            let _ = self.refresh_vector_index_if_stale(db.conn())?;

            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;

            if owners.is_empty() {
                Vec::new()
            } else if query.is_empty() {
                let mut rows = query_filtered_rows(
                    db.conn(),
                    bound,
                    &owners,
                    scope_filter,
                    module_filter.as_deref(),
                    id_filter.as_deref(),
                    limit,
                )?;
                for rec in &mut rows {
                    rec.score = Some(0.0);
                }
                rows
            } else {
                // 1. Lexical ranking: FTS5 BM25 + CJK LIKE fallback.
                let mut lex_map: HashMap<String, (MemoryRecord, usize)> = HashMap::new();
                let mut lex_rank = 0usize;

                let cand_limit = limit.saturating_mul(4).clamp(40, 200);
                let filter_ctx = SearchFilterCtx {
                    bound,
                    owners: &owners,
                    scope_filter,
                    module_filter: module_filter.as_deref(),
                    id_filter: id_filter.as_deref(),
                    cand_limit,
                };
                let query_tokens = extract_query_tokens(query);
                if !query_tokens.is_empty() {
                    let fts_query = query_tokens
                        .iter()
                        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    let fts_rows = query_fts_candidates(db.conn(), &fts_query, &filter_ctx)?;
                    for rec in fts_rows {
                        if !lex_map.contains_key(&rec.id) {
                            lex_rank += 1;
                            lex_map.insert(rec.id.clone(), (rec, lex_rank));
                        }
                    }
                }

                // FTS5 `unicode61` indexes ASCII tokens natively; run LIKE fallback for
                // CJK terms always, and for ASCII tokens only when FTS5 returned fewer
                // than `limit` candidates (e.g. substring queries).
                let include_ascii_like = lex_map.len() < limit;
                let like_terms = build_cjk_like_terms(query, &query_tokens, include_ascii_like);
                for term in like_terms {
                    let like_rows = query_like_candidates(db.conn(), &term, &filter_ctx)?;
                    for rec in like_rows {
                        if !lex_map.contains_key(&rec.id) {
                            lex_rank += 1;
                            lex_map.insert(rec.id.clone(), (rec, lex_rank));
                        }
                    }
                }

                // 2. In-memory SIMD semantic search with pre-ranking worktree visibility filter.
                let mut vec_map: HashMap<String, (MemoryRecord, usize, f64)> = HashMap::new();
                let query_embed = self
                    .embed_provider
                    .embed(&[query.to_owned()], Some("query"))
                    .ok()
                    .and_then(|batch| {
                        let mid = batch.model_id;
                        batch.vectors.into_iter().next().map(|v| (v, mid))
                    });

                if let Some((qv, query_model_id)) = query_embed {
                    let active_model = self.resolve_stored_model_id(query_model_id.as_deref());
                    let scan_limit = (limit.saturating_mul(4)).max(200);
                    let sim_hits = self
                        .vector_index
                        .read()
                        .map(|idx| {
                            idx.top_k_filtered(
                                &bound.slug,
                                &active_model,
                                &qv,
                                scan_limit,
                                None,
                                (scope_filter, &bound.worktree_id),
                            )
                        })
                        .unwrap_or_default();

                    let hit_ids: Vec<String> = sim_hits.iter().map(|h| h.id.clone()).collect();
                    let mut fetched = get_records_by_ids(
                        db.conn(),
                        &hit_ids,
                        &bound.slug,
                        &owners,
                        scope_filter,
                        &bound.worktree_id,
                    )?;
                    let mut vec_rank = 0usize;
                    for hit in sim_hits {
                        let Some(rec) = fetched.remove(&hit.id) else {
                            continue;
                        };
                        if !record_matches_filters(
                            &rec,
                            bound,
                            scope_filter,
                            module_filter.as_deref(),
                            id_filter.as_deref(),
                        ) {
                            continue;
                        }
                        vec_rank += 1;
                        vec_map.insert(rec.id.clone(), (rec, vec_rank, f64::from(hit.score)));
                    }
                }

                // 3. RRF Fusion.
                struct FusionEntry {
                    record: MemoryRecord,
                    lex_rank: Option<usize>,
                    vec_rank: Option<usize>,
                    vec_sim: Option<f64>,
                }

                let mut union: HashMap<String, FusionEntry> = HashMap::new();
                for (id, (rec, lr)) in lex_map {
                    union.insert(
                        id,
                        FusionEntry {
                            record: rec,
                            lex_rank: Some(lr),
                            vec_rank: None,
                            vec_sim: None,
                        },
                    );
                }
                for (id, (rec, vr, vs)) in vec_map {
                    if let Some(entry) = union.get_mut(&id) {
                        entry.vec_rank = Some(vr);
                        entry.vec_sim = Some(vs);
                    } else {
                        union.insert(
                            id,
                            FusionEntry {
                                record: rec,
                                lex_rank: None,
                                vec_rank: Some(vr),
                                vec_sim: Some(vs),
                            },
                        );
                    }
                }

                let mut scored: Vec<MemoryRecord> = union
                    .into_values()
                    .filter(|u| {
                        if let Some(min_c) = min_cosine
                            && u.lex_rank.is_none()
                            && u.vec_sim.is_none_or(|sim| !sim.is_finite() || sim < min_c)
                        {
                            return false;
                        }
                        true
                    })
                    .map(|mut u| {
                        let lex_part = u.lex_rank.map_or(0.0, |r| 1.0 / (60.0 + r as f64));
                        let vec_part = u.vec_rank.map_or(0.0, |r| 1.2 / (60.0 + r as f64));
                        let boost =
                            1.0 + 0.05 * ((1.0 + u.record.hit_count as f64).log2()).min(5.0);
                        u.record.score = Some((lex_part + vec_part) * boost);
                        u.record
                    })
                    .collect();

                scored.sort_by(|a, b| {
                    let sa = a.score.unwrap_or(0.0);
                    let sb = b.score.unwrap_or(0.0);
                    sb.total_cmp(&sa)
                        .then_with(|| b.updated_at.cmp(&a.updated_at))
                        .then_with(|| a.id.cmp(&b.id))
                });
                scored.truncate(limit);
                scored
            }
        };

        // Recall stats: `track_hits` defaults to FALSE; strictly skipped in read-only mode.
        if !strictly_readonly {
            let wants_track_hits = req.track_hits == Some(true) && !hits.is_empty();
            let wants_track_read =
                req.track_read == Some(true) && id_filter.is_some() && hits.len() == 1;
            if wants_track_hits || wants_track_read {
                let db = self.lock_db()?;
                bump_recall_stats_sqlite_only(db.conn(), &mut hits)?;
            }
        }

        let drift_warnings = if req.check_code_anchors == Some(true) && !hits.is_empty() {
            detect_code_anchor_drifts(&hits, &bound.input_root)
        } else {
            HashMap::new()
        };

        Ok(SearchDetailedResponse {
            response: SearchResponse {
                ok: true,
                project_slug: Some(bound.slug.clone()),
                items: hits,
                error: None,
            },
            drift_warnings,
        })
    }
}
