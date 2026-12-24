//! Read-only diagnostics, overview, vector statistics, and project micro-index builders.

use super::MemoryVault;
use super::helpers::assert_project_rows_bound;
use super::queries::{
    build_filter_clause, count_visible_memories, count_visible_vectors,
    load_visible_records_ordered, query_index_rows,
};
use super::types::{
    BoundProject, HealthRequest, MicroIndexCounts, MicroIndexRequest, MicroIndexResponse,
};
use crate::anti_pollution::{
    DEFAULT_MICRO_INDEX_MAX_CHARS, analyze_memory_links, format_project_micro_index,
    is_pinned_or_core,
};
use crate::time::{now_epoch_ms, parse_iso_to_epoch_ms};
use serde_json::Value;
use std::path::Path;
use t3_core::{T3Result, VerifiedProjectIdentity, contains_secret};
use t3_protocol::memory::{
    CeilingStatus, HealthResponse, MemoryModule, MemoryScope, ModuleCounts, OverviewResponse,
    ProjectSummary, ScopeFilter, VectorStats, VectorStatsResponse,
};

impl MemoryVault {
    /// Read-only hook candidates. The limit applies only to the recent window.
    pub fn session_start_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        recent_limit: usize,
    ) -> T3Result<t3_protocol::memory::SearchResponse> {
        self.session_start_scoped_with_identity(identity, ScopeFilter::Auto, recent_limit)
    }

    /// Loads active verified project memories for session-start / guardrail backfill
    /// while strictly honoring the caller's [`ScopeFilter`].
    pub fn session_start_scoped_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        scope_filter: ScopeFilter,
        recent_limit: usize,
    ) -> T3Result<t3_protocol::memory::SearchResponse> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        let owners = assert_project_rows_bound(
            db.conn(),
            &bound.slug,
            &bound.worktree_id,
            &bound.canonical_root,
        )?;
        let items = if owners.is_empty() {
            Vec::new()
        } else {
            let (clause, args) = build_filter_clause(
                super::queries::Visibility::for_db(db.conn(), false, false)?,
                "",
                &bound,
                &owners,
                scope_filter,
                None,
                None,
            );
            query_index_rows(db.conn(), &clause, args, recent_limit.min(500))?
        };
        Ok(t3_protocol::memory::SearchResponse {
            ok: true,
            project_slug: Some(bound.slug),
            items,
            error: None,
        })
    }

    /// Count only vectors owned by this project and visible in this checkout.
    pub fn indexed_vector_count_for_identity(
        &self,
        identity: &VerifiedProjectIdentity,
    ) -> T3Result<u64> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        let owners = assert_project_rows_bound(
            db.conn(),
            &bound.slug,
            &bound.worktree_id,
            &bound.canonical_root,
        )?;
        if owners.is_empty() {
            return Ok(0);
        }
        count_visible_vectors(
            db.conn(),
            &bound.slug,
            &bound.worktree_id,
            &owners,
            None,
            None,
        )
    }

    /// Computes project health diagnostics (pinned, stale, broken `[[...]]` links,
    /// isolated count, and ceiling watermark status).
    pub fn health(&self, req: &HealthRequest) -> T3Result<HealthResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.health_bound(&bound, req)
    }

    /// Computes project health diagnostics using a pre-verified [`VerifiedProjectIdentity`].
    pub fn health_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &HealthRequest,
    ) -> T3Result<HealthResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.health_bound(&bound, req)
    }

    pub(super) fn health_bound(
        &self,
        bound: &BoundProject,
        req: &HealthRequest,
    ) -> T3Result<HealthResponse> {
        let stale_days = req.stale_days.unwrap_or(60);
        let ceiling = req.ceiling.unwrap_or(250);
        let now_ms = req.now_epoch_ms.unwrap_or_else(now_epoch_ms);
        let stale_ms = i64::try_from(stale_days.saturating_mul(86_400_000)).unwrap_or(i64::MAX);

        let rows = {
            let db = self.lock_db()?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                Vec::new()
            } else {
                load_visible_records_ordered(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    "updated_at DESC, id ASC",
                )?
            }
        };

        let total = rows.len() as u64;
        let mut pinned_count = 0u64;
        let mut stale_count = 0u64;

        for rec in &rows {
            if is_pinned_or_core(rec) {
                pinned_count += 1;
            }
            let ts_str = if !rec.updated_at.is_empty() {
                rec.updated_at.as_str()
            } else {
                rec.created_at.as_str()
            };
            if let Some(ts_ms) = parse_iso_to_epoch_ms(ts_str)
                && now_ms.saturating_sub(ts_ms) > stale_ms
            {
                stale_count += 1;
            }
        }

        let links = analyze_memory_links(&rows);
        let broken_count = links.broken_links.len() as u64;
        let warn_threshold = (ceiling as f64) * 0.8;
        let ceiling_status = if total > ceiling {
            CeilingStatus::Over
        } else if (total as f64) > warn_threshold {
            CeilingStatus::Warn
        } else {
            CeilingStatus::Ok
        };

        Ok(HealthResponse {
            ok: true,
            total,
            pinned_count,
            stale_count,
            broken_links: links.broken_links,
            isolated_count: links.isolated_count,
            ceiling_status,
            broken_count,
            error: None,
        })
    }

    /// Returns a strictly project-scoped vault overview mirroring `getOverview`.
    pub fn overview(
        &self,
        project_root: impl AsRef<Path>,
        project_slug: Option<&str>,
    ) -> T3Result<OverviewResponse> {
        let root_str = project_root.as_ref().to_string_lossy();
        let bound = self.resolve_bound_project(Some(root_str.as_ref()), project_slug)?;
        self.overview_bound(&bound)
    }

    /// Returns a strictly project-scoped vault overview using a pre-verified [`VerifiedProjectIdentity`].
    pub fn overview_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        project_slug: Option<&str>,
    ) -> T3Result<OverviewResponse> {
        let bound = self.bind_from_verified_identity(identity, project_slug)?;
        self.overview_bound(&bound)
    }

    pub(super) fn overview_bound(&self, bound: &BoundProject) -> T3Result<OverviewResponse> {
        let (total_memories, by_module, latest_updated, worktree_memory_count, vector_count) = {
            let db = self.lock_db()?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                (0u64, ModuleCounts::default(), None, 0u64, 0u64)
            } else {
                let rows = load_visible_records_ordered(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    "updated_at DESC, id ASC",
                )?;
                let mut counts = ModuleCounts::default();
                let mut wt_count = 0u64;
                let mut max_updated: Option<String> = None;
                for rec in &rows {
                    match rec.module {
                        MemoryModule::Constraints => counts.constraints += 1,
                        MemoryModule::Architecture => counts.architecture += 1,
                        MemoryModule::Pitfalls => counts.pitfalls += 1,
                        MemoryModule::Topics => counts.topics += 1,
                    }
                    if rec.scope == MemoryScope::Worktree {
                        wt_count += 1;
                    }
                    if !rec.updated_at.is_empty()
                        && max_updated
                            .as_ref()
                            .is_none_or(|cur| rec.updated_at.as_str() > cur.as_str())
                    {
                        max_updated = Some(rec.updated_at.clone());
                    }
                }
                let vec_cnt = count_visible_vectors(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    None,
                    None,
                )?;
                (rows.len() as u64, counts, max_updated, wt_count, vec_cnt)
            }
        };

        let meta = self.read_project_meta(&bound.slug);
        let title = meta
            .as_ref()
            .and_then(|v| v.get("title"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                bound
                    .canonical_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&bound.slug)
                    .to_owned()
            });
        let meta_updated = meta
            .as_ref()
            .and_then(|v| v.get("updatedAt"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        let health = self.health_bound(bound, &HealthRequest::default())?;

        Ok(OverviewResponse {
            ok: true,
            current_project_slug: Some(bound.slug.clone()),
            total_memories,
            projects: vec![ProjectSummary {
                slug: bound.slug.clone(),
                title,
                project_root: Some(bound.canonical_root_str.clone()),
                total: total_memories,
                by_module,
                updated_at: latest_updated.or(meta_updated),
            }],
            vector_count,
            worktree_memory_count,
            health: Some(health),
            error: None,
        })
    }

    /// Returns vector synchronization metrics mirroring `getVectorStats`.
    pub fn vector_stats(
        &self,
        project_root: impl AsRef<Path>,
        project_slug: Option<&str>,
    ) -> T3Result<VectorStatsResponse> {
        let root_str = project_root.as_ref().to_string_lossy();
        let bound = self.resolve_bound_project(Some(root_str.as_ref()), project_slug)?;
        self.vector_stats_bound(&bound)
    }

    /// Returns vector synchronization metrics using a pre-verified [`VerifiedProjectIdentity`].
    pub fn vector_stats_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        project_slug: Option<&str>,
    ) -> T3Result<VectorStatsResponse> {
        let bound = self.bind_from_verified_identity(identity, project_slug)?;
        self.vector_stats_bound(&bound)
    }

    pub(super) fn vector_stats_bound(&self, bound: &BoundProject) -> T3Result<VectorStatsResponse> {
        let health = self.get_embed_health();
        let active_model_id = health
            .model_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.default_embed_model_id.clone());
        let active_dim = health.dim;

        let (stats, _) = self.model_vector_stats(bound, active_model_id, active_dim)?;
        Ok(VectorStatsResponse {
            ok: true,
            vector_stats: Some(stats),
            error: None,
        })
    }

    /// Count visible, synchronized and stale vectors against the model reported
    /// by this status probe, without probing the service a second time.
    pub fn embed_vector_stats(
        &self,
        root: &str,
        slug: Option<&str>,
        model: &str,
        dim: Option<usize>,
    ) -> T3Result<(VectorStats, u64)> {
        let bound = self.resolve_bound_project(Some(root), slug)?;
        self.model_vector_stats(&bound, model.to_owned(), dim)
    }

    fn model_vector_stats(
        &self,
        bound: &BoundProject,
        active_model_id: String,
        active_dim: Option<usize>,
    ) -> T3Result<(VectorStats, u64)> {
        let (total_memories, synced_vectors, stale) = {
            let db = self.lock_db()?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                (0u64, 0u64, 0u64)
            } else {
                let total =
                    count_visible_memories(db.conn(), &bound.slug, &bound.worktree_id, &owners)?;
                let synced = count_visible_vectors(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    Some(&active_model_id),
                    active_dim,
                )?;
                let all = count_visible_vectors(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    None,
                    None,
                )?;
                (total, synced, all.saturating_sub(synced))
            }
        };

        Ok((
            VectorStats {
                total_memories,
                synced_vectors,
                active_model_id,
                reindexing: self.reindexing.try_lock().is_err(),
            },
            stale,
        ))
    }

    /// Builds a compact `<= 450`-character project micro-index for hook injection.
    pub fn build_micro_index(&self, req: &MicroIndexRequest) -> T3Result<MicroIndexResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.build_micro_index_bound(&bound, req)
    }

    /// Builds a compact project micro-index using a pre-verified [`VerifiedProjectIdentity`].
    pub fn build_micro_index_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &MicroIndexRequest,
    ) -> T3Result<MicroIndexResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.build_micro_index_bound(&bound, req)
    }

    pub(super) fn build_micro_index_bound(
        &self,
        bound: &BoundProject,
        req: &MicroIndexRequest,
    ) -> T3Result<MicroIndexResponse> {
        let max_chars = req.max_chars.unwrap_or(DEFAULT_MICRO_INDEX_MAX_CHARS);
        let sql_limit = req.limit.unwrap_or(100).clamp(20, 200);

        let (items, counts, map) = {
            let db = self.lock_db()?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                return Ok(MicroIndexResponse {
                    ok: true,
                    empty: true,
                    project_slug: bound.slug.clone(),
                    text: String::new(),
                    pinned_ids: Vec::new(),
                    recent_ids: Vec::new(),
                    counts: MicroIndexCounts::default(),
                    error: None,
                });
            }

            let scope = if req.shared_only {
                ScopeFilter::Shared
            } else {
                ScopeFilter::Auto
            };
            let (clause, args) = build_filter_clause(
                super::queries::Visibility::for_db(db.conn(), false, false)?,
                "",
                bound,
                &owners,
                scope,
                None,
                None,
            );
            let map = if crate::schema::engineering::available(db.conn())? {
                Some(super::spec_map::prefix(db.conn(), &clause, &args)?)
            } else {
                None
            };
            let all_rows = query_index_rows(db.conn(), &clause, args, sql_limit)?;
            let mut counts = MicroIndexCounts::default();
            let mut clean_items = Vec::with_capacity(all_rows.len());
            for row in all_rows {
                match row.module {
                    MemoryModule::Constraints => counts.constraints += 1,
                    MemoryModule::Architecture => counts.architecture += 1,
                    MemoryModule::Pitfalls => counts.pitfalls += 1,
                    MemoryModule::Topics => counts.topics += 1,
                }
                counts.total += 1;
                if contains_secret(&row.title) || row.tags.iter().any(|t| contains_secret(t)) {
                    continue;
                }
                clean_items.push(row);
            }
            (clean_items, counts, map)
        };

        if items.is_empty() {
            return Ok(MicroIndexResponse {
                ok: true,
                empty: true,
                project_slug: bound.slug.clone(),
                text: String::new(),
                pinned_ids: Vec::new(),
                recent_ids: Vec::new(),
                counts,
                error: None,
            });
        }

        let mut formatted = format_project_micro_index(&items, max_chars);
        if let Some(map) = map {
            formatted.text = map.chars().take(max_chars).collect();
        }
        let empty = formatted.text.is_empty();
        Ok(MicroIndexResponse {
            ok: true,
            empty,
            project_slug: bound.slug.clone(),
            text: formatted.text,
            pinned_ids: formatted.pinned_ids,
            recent_ids: formatted.recent_ids,
            counts,
            error: None,
        })
    }
}
