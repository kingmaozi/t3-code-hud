//! Chunked conditional vector reindexing for [`MemoryVault`].

use super::helpers::{assert_project_rows_bound, embedding_text, vector_model_clause};
use super::queries::build_filter_clause;
use super::types::{BoundProject, ReindexRequest, ReindexResponse};
use super::{MemoryVault, REINDEX_BATCH_SIZE};
use crate::embed_client::EmbedHealth;
use crate::schema::{
    RECORD_SOURCE, cleanup_orphan_vectors, parse_scope_strict, put_vector, run_in_immediate_tx,
    sqlite_err,
};
use crate::time::now_iso;
use rusqlite::{OptionalExtension, params};
use std::time::Instant;
use t3_core::{
    FlockGuard, T3Error, T3Result, VerifiedProjectIdentity, content_hash_for, sha256_hex,
};
use t3_protocol::memory::{MemoryScope, ScopeFilter};

impl MemoryVault {
    /// Reindexes missing or stale vectors for the bound project in chunks of 16,
    /// persisting conditionally inside `BEGIN IMMEDIATE` transactions (verifying
    /// `(id, content_hash, project_slug)` still match), tagging with the actual
    /// response `model_id`, updating [`VectorIndex`] only after commit, and never
    /// returning silent `ok: true` on embedding or DB failure.
    pub fn reindex_vectors(&self, req: &ReindexRequest) -> T3Result<ReindexResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.reindex_vectors_bound(&bound, req, false)
    }

    /// Reindexes vectors using a pre-verified [`VerifiedProjectIdentity`].
    pub fn reindex_vectors_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ReindexRequest,
    ) -> T3Result<ReindexResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.reindex_vectors_bound(&bound, req, false)
    }

    /// Wait behind an in-flight reindex on the background switch worker, then
    /// refresh service health and re-evaluate stale vectors for this identity.
    pub fn force_model_sync(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ReindexRequest,
    ) -> T3Result<ReindexResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.reindex_vectors_bound(&bound, req, true)
    }

    pub(super) fn reindex_vectors_bound(
        &self,
        bound: &BoundProject,
        req: &ReindexRequest,
        wait_for_reindex: bool,
    ) -> T3Result<ReindexResponse> {
        self.require_writable()?;
        let busy = || ReindexResponse {
            ok: true,
            queued: 0,
            indexed: 0,
            failed_count: 0,
            degraded: false,
            already_reindexing: true,
            model_id: req
                .target_model_id
                .clone()
                .unwrap_or_else(|| self.default_embed_model_id.clone()),
            error: None,
        };
        let _guard = if wait_for_reindex {
            self.reindexing
                .lock()
                .map_err(|_| T3Error::Other("reindex lock poisoned".into()))?
        } else {
            match self.reindexing.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return Ok(busy()),
                Err(_) => return Err(T3Error::Other("reindex lock poisoned".into())),
            }
        };
        // Serialize overlapping shared rows across all worktrees and processes.
        // Only this dedicated lease spans HTTP, never a SQLite or vault write lock.
        let path = format!("_state/reindex-{}.lock", sha256_hex(bound.slug.as_bytes()));
        let _lease = if wait_for_reindex {
            FlockGuard::lock_exclusive_in_guard(&self.vault_guard, path)?
        } else {
            match FlockGuard::try_lock_exclusive_in_guard(&self.vault_guard, path) {
                Ok(lock) => lock,
                Err(T3Error::LockBusy { .. }) => return Ok(busy()),
                Err(err) => return Err(err),
            }
        };
        bound.identity.verify_unchanged()?;
        // Always refresh cached health on explicit reindex / model switch.
        self.invalidate_embed_health_cache();
        let raw_health = self.embed_provider.health();
        if let Ok(mut guard) = self.health_cache.lock() {
            guard.fetched_at = Some(Instant::now());
            guard.health = raw_health.clone();
        }
        let provider_offline = raw_health.is_none();
        let health = raw_health.unwrap_or(EmbedHealth {
            model_id: None,
            dim: None,
        });
        let target_model_id = req
            .target_model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| health.model_id.filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| self.default_embed_model_id.clone());
        let active_dim = health.dim;

        struct ReindexCandidate {
            id: String,
            content_hash: String,
            embed_text: String,
            owner: String,
        }

        let to_embed: Vec<ReindexCandidate> = {
            let db = self.lock_db()?;
            run_in_immediate_tx(db.conn(), cleanup_orphan_vectors)?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                Vec::new()
            } else {
                let (visible, mut args) = build_filter_clause(
                    super::queries::Visibility::for_db(db.conn(), false, false)?,
                    "m",
                    bound,
                    &owners,
                    ScopeFilter::Auto,
                    None,
                    None,
                );
                let current = vector_model_clause(&target_model_id, active_dim, &mut args);
                let sql = format!(
                    "SELECT m.id, m.content_hash, m.title, m.content, m.project_root FROM {RECORD_SOURCE} m
                     LEFT JOIN memory_vectors v ON v.id = m.id
                     WHERE {visible} AND (v.id IS NULL OR NOT ({current}))
                     ORDER BY m.updated_at DESC, m.id"
                );
                db.conn()
                    .prepare_cached(&sql)
                    .map_err(sqlite_err)?
                    .query_map(rusqlite::params_from_iter(args), |row| {
                        let content: String = row.get(3)?;
                        Ok(ReindexCandidate {
                            id: row.get(0)?,
                            content_hash: row
                                .get::<_, Option<String>>(1)?
                                .unwrap_or_else(|| content_hash_for(&content)),
                            embed_text: embedding_text(&row.get::<_, String>(2)?, &content),
                            owner: row.get(4)?,
                        })
                    })
                    .map_err(sqlite_err)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(sqlite_err)?
            }
        };

        let queued = to_embed.len();
        let mut indexed = 0usize;
        let mut failed_count = 0usize;
        let mut effective_model_id = target_model_id.clone();
        let mut first_error: Option<String> = None;

        for (chunk_idx, chunk) in to_embed.chunks(REINDEX_BATCH_SIZE).enumerate() {
            let texts: Vec<String> = chunk.iter().map(|c| c.embed_text.clone()).collect();
            let batch = match self.embed_provider.embed(&texts, Some("document")) {
                Ok(b) => b,
                Err(err) => {
                    let remaining = queued.saturating_sub(chunk_idx * REINDEX_BATCH_SIZE);
                    failed_count = failed_count.saturating_add(remaining);
                    first_error = Some(err.to_string());
                    break;
                }
            };
            if batch.vectors.len() != chunk.len() {
                let remaining = queued.saturating_sub(chunk_idx * REINDEX_BATCH_SIZE);
                failed_count = failed_count.saturating_add(remaining);
                first_error = Some(format!(
                    "embedding batch size mismatch: expected {}, got {}",
                    chunk.len(),
                    batch.vectors.len()
                ));
                break;
            }
            let batch_model = batch
                .model_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| target_model_id.clone());
            effective_model_id = batch_model.clone();

            let db = self.lock_db()?;
            let ts = now_iso();
            let mut committed_updates: Vec<(String, MemoryScope, String, Vec<f32>)> =
                Vec::with_capacity(chunk.len());

            run_in_immediate_tx(db.conn(), |conn| {
                let mut check_stmt = conn
                    .prepare_cached(
                        &format!("SELECT project_slug, content_hash, title, content, memory_scope, worktree_id
                         FROM {RECORD_SOURCE}
                         WHERE id = ?1 AND project_root = ?2
                           AND LOWER(TRIM(project_slug)) NOT IN ('_global', 'global')"),
                    )
                    .map_err(sqlite_err)?;

                for (cand, vec) in chunk.iter().zip(batch.vectors) {
                    let live: Option<(String, String, String, String, Option<String>, String)> =
                        check_stmt
                            .query_row(params![cand.id, cand.owner], |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                                ))
                            })
                            .optional()
                            .map_err(sqlite_err)?;

                    let Some((
                        live_slug,
                        live_hash,
                        live_title,
                        live_content,
                        live_scope_raw,
                        live_wid,
                    )) = live
                    else {
                        continue;
                    };
                    // Conditional writeback: verify `(id, content_hash, project_slug)` still match!
                    if live_slug != bound.slug
                        || live_hash != cand.content_hash
                        || embedding_text(&live_title, &live_content) != cand.embed_text
                    {
                        continue;
                    }
                    let Ok(live_scope) = parse_scope_strict(live_scope_raw.as_deref()) else {
                        continue;
                    };
                    if live_scope == MemoryScope::Worktree && live_wid != bound.worktree_id {
                        continue;
                    }
                    if !put_vector(conn, &cand.id, &batch_model, &vec, &ts)? {
                        failed_count += 1;
                        first_error.get_or_insert_with(|| "invalid embedding vector".to_owned());
                        continue;
                    }
                    committed_updates.push((cand.id.clone(), live_scope, live_wid, vec));
                }
                Ok(())
            })?;

            // Update VectorIndex ONLY AFTER SQLite COMMIT succeeded!
            if let Ok(mut idx) = self.vector_index.write() {
                for (id, scope, wid, vec) in committed_updates {
                    idx.upsert_scoped(&bound.slug, &batch_model, &id, scope, &wid, &vec);
                    indexed += 1;
                }
            } else {
                indexed += committed_updates.len();
            }
        }

        let ok = failed_count == 0 && first_error.is_none();
        Ok(ReindexResponse {
            ok,
            queued,
            indexed,
            failed_count,
            degraded: !ok && provider_offline,
            already_reindexing: false,
            model_id: effective_model_id,
            error: first_error,
        })
    }
}
