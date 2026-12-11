//! Project-scoped memory consolidation with dry-run, polarity shields, and reference retention.

use super::helpers::{
    assert_project_rows_bound, compute_pair_similarity, is_near_duplicate, make_revision_snapshot,
    merge_unique_tags, model_compatible, normalize_crlf, record_matches_scope_filter,
    referenced_memory_ids_from_records,
};
use super::queries::load_visible_records_ordered;
use super::types::{BoundProject, ConsolidatePair, ConsolidateResponse, PendingProjection};
use super::{MAX_HISTORY_REVISIONS, MemoryVault};
use crate::anti_pollution::{has_polarity_flip, is_auto_evolve_protected};
use crate::schema::{
    delete_record_by_id, delete_vector, get_scoped_record_by_id, put_vector, sqlite_err,
    upsert_record,
};
use crate::time::now_iso;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use t3_core::{T3Error, T3Result, VerifiedProjectIdentity, content_hash_for};
use t3_protocol::memory::{
    ConsolidateRequest, MemoryModule, MemoryRecord, MemoryRevision, MemoryScope,
};

impl MemoryVault {
    /// Consolidates overlapping or exact-duplicate memories within the bound project,
    /// strictly honoring `dry_run` (100% pure read-only), `effective_scope_filter()`,
    /// worktree isolation, `[[...]]` / `supersedes_id` reference retention, pinned/core
    /// shields, polarity safety, and in-transaction re-verification.
    pub fn consolidate(&self, req: &ConsolidateRequest) -> T3Result<ConsolidateResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.consolidate_bound(&bound, req)
    }

    /// Consolidates memories using a pre-verified [`VerifiedProjectIdentity`].
    pub fn consolidate_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ConsolidateRequest,
    ) -> T3Result<ConsolidateResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.consolidate_bound(&bound, req)
    }

    pub(super) fn consolidate_bound(
        &self,
        bound: &BoundProject,
        req: &ConsolidateRequest,
    ) -> T3Result<ConsolidateResponse> {
        let dry_run = req.dry_run.unwrap_or(false);
        let exact_only = req.exact_only.unwrap_or(false);
        let scope_filter = req
            .effective_scope_filter()
            .map_err(T3Error::InvalidProjectScope)?;

        // When dry_run == true: 100% pure read-only path (0 write locks, 0 SQLite writes,
        // 0 Markdown sync/rewrites)!
        let _locks = if dry_run {
            None
        } else {
            let locks = self.acquire_write_locks()?;
            let _ = self.sync_under_lock(bound)?;
            Some(locks)
        };

        let db = self.lock_db()?;
        let _ = self.refresh_vector_index_if_stale(db.conn())?;

        let owners = assert_project_rows_bound(
            db.conn(),
            &bound.slug,
            &bound.worktree_id,
            &bound.canonical_root,
        )?;
        if owners.is_empty() {
            return Ok(ConsolidateResponse {
                ok: true,
                dry_run,
                merged_count: 0,
                retained_exact_duplicates: 0,
                retained_referenced_duplicates: 0,
                pairs: Vec::new(),
                items: Vec::new(),
                error: None,
            });
        }

        let all_visible = load_visible_records_ordered(
            db.conn(),
            &bound.slug,
            &bound.worktree_id,
            &owners,
            "created_at ASC, id ASC",
        )?;
        let referenced_ids = referenced_memory_ids_from_records(&all_visible);

        // Strictly apply `effective_scope_filter()` and exclude pinned/core/secret protected rows.
        let items: Vec<MemoryRecord> = all_visible
            .into_iter()
            .filter(|r| record_matches_scope_filter(r, scope_filter, &bound.worktree_id))
            .filter(|r| !is_auto_evolve_protected(r))
            .collect();

        let originals: HashMap<String, MemoryRecord> =
            items.iter().cloned().map(|r| (r.id.clone(), r)).collect();

        let active_model = self.active_embed_model_id();
        let mut cached_vecs: HashMap<String, Vec<f32>> = HashMap::new();
        if let Ok(idx) = self.vector_index.read() {
            for item in &items {
                if let Some((bkey, unit)) = idx.get_unit_vector(&item.id)
                    && model_compatible(&bkey.model_id, &active_model, bkey.dim)
                {
                    cached_vecs.insert(item.id.clone(), unit.to_vec());
                }
            }
        }

        let mut retained_exact_pairs: HashSet<(String, String)> = HashSet::new();
        let mut retained_referenced_pairs: HashSet<(String, String)> = HashSet::new();

        let pair_key = |a: &str, b: &str| -> (String, String) {
            if a <= b {
                (a.to_owned(), b.to_owned())
            } else {
                (b.to_owned(), a.to_owned())
            }
        };

        let check_overlap = |a: &MemoryRecord,
                             b: &MemoryRecord,
                             sim: (Option<f64>, f64, f64),
                             refs: &HashSet<String>,
                             ret_exact: &mut HashSet<(String, String)>,
                             ret_refs: &mut HashSet<(String, String)>|
         -> bool {
            let (cos, title_sim, lex_sim) = sim;
            if !exact_only {
                let high_sim =
                    cos.is_some_and(|c| c >= 0.82) || title_sim >= 0.75 || lex_sim >= 0.60;
                if !high_sim {
                    return false;
                }
                let ta = format!("{}\n{}", a.title, a.content);
                let tb = format!("{}\n{}", b.title, b.content);
                if has_polarity_flip(&ta, &tb) {
                    return false;
                }
                if refs.contains(&a.id) || refs.contains(&b.id) {
                    ret_refs.insert(pair_key(&a.id, &b.id));
                    return false;
                }
                return true;
            }
            if a.project_root != b.project_root
                || a.module != b.module
                || a.kind != b.kind
                || a.branch_name != b.branch_name
                || a.supersedes_id != b.supersedes_id
                || normalize_crlf(&a.title) != normalize_crlf(&b.title)
                || normalize_crlf(&a.content) != normalize_crlf(&b.content)
            {
                return false;
            }
            if refs.contains(&a.id) || refs.contains(&b.id) {
                ret_refs.insert(pair_key(&a.id, &b.id));
                return false;
            }
            if a.history.len() + b.history.len() + 2 > MAX_HISTORY_REVISIONS {
                ret_exact.insert(pair_key(&a.id, &b.id));
                return false;
            }
            true
        };

        let mut pairs = Vec::new();
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                let a = &items[i];
                let b = &items[j];
                // Strict scope + worktree isolation: never merge across worktrees!
                if a.scope != b.scope || a.worktree_id != b.worktree_id {
                    continue;
                }
                let sim = compute_pair_similarity(a, b, &cached_vecs);
                if check_overlap(
                    a,
                    b,
                    sim,
                    &referenced_ids,
                    &mut retained_exact_pairs,
                    &mut retained_referenced_pairs,
                ) {
                    pairs.push(ConsolidatePair {
                        id: a.id.clone(),
                        merge_id: b.id.clone(),
                        cosine: sim.0,
                        title_sim: sim.1,
                        lexical_sim: sim.2,
                    });
                }
            }
        }

        if dry_run || pairs.is_empty() {
            return Ok(ConsolidateResponse {
                ok: true,
                dry_run,
                merged_count: 0,
                retained_exact_duplicates: retained_exact_pairs.len(),
                retained_referenced_duplicates: retained_referenced_pairs.len(),
                pairs,
                items: Vec::new(),
                error: None,
            });
        }

        let mut active: HashMap<String, MemoryRecord> = items
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect();
        let mut changed: HashMap<String, MemoryRecord> = HashMap::new();
        let mut affected_mods: Vec<MemoryModule> = Vec::new();
        let mut deleted_ids: Vec<String> = Vec::new();
        let mut updated_vecs: Vec<(String, MemoryScope, String, Vec<f32>)> = Vec::new();
        let mut merged_count = 0usize;
        let mut projection_opt: Option<PendingProjection> = None;

        db.conn()
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(sqlite_err)?;
        let tx_res = (|| -> T3Result<()> {
            bound.identity.verify_unchanged()?;
            let live_owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            let live_visible = load_visible_records_ordered(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &live_owners,
                "created_at ASC, id ASC",
            )?;
            let live_refs = referenced_memory_ids_from_records(&live_visible);

            let row_still_matches =
                |conn: &Connection, snap: &MemoryRecord, already_changed: bool| -> T3Result<bool> {
                    let Some(live) =
                        get_scoped_record_by_id(conn, &snap.id, &bound.slug, &bound.worktree_id)?
                    else {
                        return Ok(false);
                    };
                    if !record_matches_scope_filter(&live, scope_filter, &bound.worktree_id)
                        || is_auto_evolve_protected(&live)
                        || is_auto_evolve_protected(snap)
                    {
                        return Ok(false);
                    }
                    if already_changed {
                        return Ok(true);
                    }
                    if let Some(orig) = originals.get(&snap.id) {
                        return Ok(live.version == orig.version
                            && live.updated_at == orig.updated_at
                            && live.content_hash == orig.content_hash
                            && live.tags == orig.tags
                            && live.scope == orig.scope
                            && live.worktree_id == orig.worktree_id);
                    }
                    Ok(false)
                };

            for pair in &pairs {
                let (Some(keep), Some(remove)) = (
                    active.get(&pair.id).cloned(),
                    active.get(&pair.merge_id).cloned(),
                ) else {
                    continue;
                };
                if keep.scope != remove.scope || keep.worktree_id != remove.worktree_id {
                    continue;
                }
                if live_refs.contains(&keep.id) || live_refs.contains(&remove.id) {
                    retained_referenced_pairs.insert(pair_key(&keep.id, &remove.id));
                    continue;
                }
                if !row_still_matches(db.conn(), &keep, changed.contains_key(&keep.id))?
                    || !row_still_matches(db.conn(), &remove, changed.contains_key(&remove.id))?
                {
                    if exact_only {
                        retained_exact_pairs.insert(pair_key(&keep.id, &remove.id));
                    }
                    continue;
                }
                let sim = compute_pair_similarity(&keep, &remove, &cached_vecs);
                if !check_overlap(
                    &keep,
                    &remove,
                    sim,
                    &live_refs,
                    &mut retained_exact_pairs,
                    &mut retained_referenced_pairs,
                ) {
                    continue;
                }

                let near_dup = is_near_duplicate(sim.0, sim.2);
                let source = if near_dup {
                    if remove.content.chars().count() > keep.content.chars().count() {
                        &remove
                    } else {
                        &keep
                    }
                } else if remove.updated_at >= keep.updated_at {
                    &remove
                } else {
                    &keep
                };

                let mut combined_history =
                    Vec::with_capacity(keep.history.len() + remove.history.len() + 2);
                combined_history.extend(keep.history.clone());
                combined_history.extend(remove.history.clone());
                combined_history.push(make_revision_snapshot(&remove, Some("consolidated")));
                combined_history.push(make_revision_snapshot(&keep, Some("consolidated")));

                let prev_max_ver = combined_history
                    .iter()
                    .map(|h| h.version)
                    .max()
                    .unwrap_or(1)
                    .max(keep.version.max(1))
                    .max(remove.version.max(1));

                let start = combined_history.len().saturating_sub(MAX_HISTORY_REVISIONS);
                let mut last_ver = 0u32;
                let history: Vec<MemoryRevision> = combined_history[start..]
                    .iter()
                    .cloned()
                    .map(|mut entry| {
                        last_ver = (last_ver + 1).max(entry.version.max(1));
                        entry.version = last_ver;
                        entry
                    })
                    .collect();

                let last_recalled_at = match (&keep.last_recalled_at, &remove.last_recalled_at) {
                    (Some(a), Some(b)) => Some(if a >= b { a.clone() } else { b.clone() }),
                    (Some(a), None) => Some(a.clone()),
                    (None, Some(b)) => Some(b.clone()),
                    (None, None) => None,
                };

                let merged = MemoryRecord {
                    id: keep.id.clone(),
                    project_slug: keep.project_slug.clone(),
                    project_root: keep.project_root.clone(),
                    module: keep.module,
                    kind: keep.kind.clone(),
                    title: source.title.clone(),
                    content: source.content.clone(),
                    agent: source.agent.clone(),
                    tags: merge_unique_tags(&keep.tags, &remove.tags),
                    content_hash: Some(content_hash_for(&source.content)),
                    created_at: keep.created_at.clone(),
                    updated_at: now_iso(),
                    scope: keep.scope,
                    worktree_id: keep.worktree_id.clone(),
                    branch_name: keep.branch_name.clone(),
                    version: prev_max_ver.max(last_ver).saturating_add(1),
                    hit_count: keep.hit_count.saturating_add(remove.hit_count),
                    last_recalled_at,
                    supersedes_id: keep.supersedes_id.clone(),
                    history,
                    score: None,
                };

                let source_vec = cached_vecs.get(&source.id).cloned();
                upsert_record(db.conn(), &merged)?;
                delete_record_by_id(db.conn(), &remove.id)?;
                delete_vector(db.conn(), &keep.id)?;
                if let Some(ref sv) = source_vec {
                    put_vector(db.conn(), &keep.id, &active_model, sv, &merged.updated_at)?;
                    cached_vecs.insert(keep.id.clone(), sv.clone());
                    updated_vecs.push((
                        keep.id.clone(),
                        merged.scope,
                        merged.worktree_id.clone(),
                        sv.clone(),
                    ));
                } else {
                    cached_vecs.remove(&keep.id);
                    deleted_ids.push(keep.id.clone());
                }
                cached_vecs.remove(&remove.id);
                deleted_ids.push(remove.id.clone());

                affected_mods.push(keep.module);
                affected_mods.push(remove.module);
                active.insert(keep.id.clone(), merged.clone());
                active.remove(&remove.id);
                changed.remove(&remove.id);
                changed.insert(keep.id.clone(), merged);
                merged_count += 1;
            }

            if merged_count > 0 {
                let wid_hints = if !bound.worktree_id.is_empty() {
                    vec![bound.worktree_id.clone()]
                } else {
                    Vec::new()
                };
                let proj = PendingProjection {
                    slug: bound.slug.clone(),
                    project_root: bound.canonical_root_str.clone(),
                    modules: affected_mods.clone(),
                    worktree_id: bound.worktree_id.clone(),
                    deleted_worktree_hints: wid_hints,
                    updated_at: now_iso(),
                };
                Self::record_pending_projection_in_tx(db.conn(), &proj)?;
                projection_opt = Some(proj);
            }
            Ok(())
        })();

        match tx_res {
            Ok(()) => {
                db.conn().execute_batch("COMMIT").map_err(sqlite_err)?;
            }
            Err(err) => {
                let _ = db.conn().execute_batch("ROLLBACK");
                return Err(err);
            }
        }

        // Update in-memory VectorIndex ONLY AFTER SQLite COMMIT succeeded!
        if let Ok(mut idx) = self.vector_index.write() {
            for id in &deleted_ids {
                idx.remove(id);
            }
            for (id, scope, wid, vec) in &updated_vecs {
                idx.upsert_scoped(&bound.slug, &active_model, id, *scope, wid, vec);
            }
        }

        if let Some(proj) = projection_opt {
            self.publish_projection_after_commit(db.conn(), &proj)?;
        }

        Ok(ConsolidateResponse {
            ok: true,
            dry_run: false,
            merged_count,
            retained_exact_duplicates: retained_exact_pairs.len(),
            retained_referenced_duplicates: retained_referenced_pairs.len(),
            pairs,
            items: changed.into_values().collect(),
            error: None,
        })
    }
}
