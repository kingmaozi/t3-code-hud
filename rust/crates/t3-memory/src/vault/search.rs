//! Hybrid project-local FTS5 + SIMD vector RRF search for [`MemoryVault`].

use super::MemoryVault;
use super::helpers::assert_project_rows_bound;
use super::queries::{
    SearchFilterCtx, bump_recall_stats_sqlite_only, query_filtered_rows, query_fts_candidates,
    rank_fusion,
};
use super::types::{BoundProject, SearchDetailedResponse};
use crate::anti_pollution::detect_code_anchor_drifts;
use crate::schema::sqlite_err;
use std::collections::HashMap;
use t3_core::{T3Error, T3Result, VerifiedProjectIdentity};
use t3_protocol::memory::{MemoryRecord, SearchRequest, SearchResponse};

impl MemoryVault {
    /// Searches or lists project memories using project-local FTS5 BM25 +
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

        // Embedding and the fallback model health probe may both involve I/O.
        let query_embed = if query.is_empty() {
            None
        } else {
            self.embed_provider
                .embed(&[query.to_owned()], Some("query"))
                .ok()
                .and_then(|batch| {
                    let vector = batch.vectors.into_iter().next()?;
                    Some((
                        vector,
                        self.resolve_stored_model_id(batch.model_id.as_deref()),
                    ))
                })
        };

        let mut hits: Vec<MemoryRecord> = {
            let db = self.lock_db()?;
            let snapshot = db.conn().unchecked_transaction().map_err(sqlite_err)?;
            let owners = assert_project_rows_bound(
                &snapshot,
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;

            let cand_limit = limit.saturating_mul(4).clamp(40, 200);
            let filter_ctx = SearchFilterCtx {
                bound,
                owners: &owners,
                scope_filter,
                module_filter: module_filter.as_deref(),
                id_filter: id_filter.as_deref(),
                cand_limit,
                visibility: super::queries::Visibility::for_db(
                    &snapshot,
                    req.include_history,
                    req.include_candidates,
                )?,
            };
            let mut rows = if owners.is_empty() {
                Vec::new()
            } else if query.is_empty() {
                let mut rows = query_filtered_rows(&snapshot, &filter_ctx, limit)?;
                for rec in &mut rows {
                    rec.score = Some(0.0);
                }
                rows
            } else {
                let mut scores = HashMap::new();
                for (i, id) in query_fts_candidates(&snapshot, query, &filter_ctx)?
                    .into_iter()
                    .enumerate()
                {
                    scores.insert(id, 1.0 / (61.0 + i as f64));
                }
                if let Some((qv, active_model)) = query_embed {
                    self.refresh_vector_index_if_stale(&snapshot, &bound.slug)?;
                    let allowed_ids = super::queries::vector_candidate_ids(&snapshot, &filter_ctx)?;
                    let scan_limit = (limit.saturating_mul(4)).max(200);
                    let sim_hits = self
                        .vector_index
                        .read()
                        .map(|idx| {
                            idx.top_k_matching(
                                &bound.slug,
                                &active_model,
                                &qv,
                                scan_limit,
                                crate::vector_index::VectorFilter {
                                    scope: scope_filter,
                                    worktree: &bound.worktree_id,
                                    allowed_ids: allowed_ids.as_ref(),
                                },
                            )
                        })
                        .unwrap_or_default();

                    for (i, hit) in sim_hits.into_iter().enumerate() {
                        if !scores.contains_key(&hit.id)
                            && min_cosine.is_some_and(|min| {
                                !hit.score.is_finite() || f64::from(hit.score) < min
                            })
                        {
                            continue;
                        }
                        *scores.entry(hit.id).or_default() += 1.2 / (61.0 + i as f64);
                    }
                }
                rank_fusion(&snapshot, &filter_ctx, scores, limit)?
            };
            if !rows.is_empty() && crate::schema::engineering::available(&snapshot)? {
                crate::schema::engineering::hydrate(&snapshot, &mut rows)?;
            }
            rows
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
