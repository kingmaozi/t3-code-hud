//! Post-commit embedding refresh, revision rollback, and scoped record deletion.

use super::MemoryVault;
use super::helpers::{
    archive_revision, assert_project_rows_bound, assert_record_ownership_for_bound, embedding_text,
    rollback_err, row_project_matches,
};
use super::types::{BoundProject, PendingProjection, RollbackResponse};
use crate::anti_pollution::{is_auto_evolve_protected, is_pinned_or_core};
use crate::schema::{
    delete_record_by_id_scoped, delete_vector, get_scoped_record_by_id, inspect_record_ownership,
    is_global_identifier, parse_scope_strict, put_vector_if_current, run_in_immediate_tx,
    sqlite_err, upsert_record,
};
use crate::time::now_iso;
use rusqlite::TransactionBehavior;
use t3_core::{
    SECRET_ERROR, T3Error, T3Result, VerifiedProjectIdentity, contains_secret, content_hash_for,
};
use t3_protocol::memory::{
    DeleteRequest, DeleteResponse, MemoryRecord, MemoryRevision, MemoryScope, RollbackRequest,
    RollbackResponse as ProtocolRollbackResponse,
};

impl MemoryVault {
    pub(super) fn embed_document(&self, text: &str) -> Option<(Vec<f32>, String)> {
        let batch = self
            .embed_provider
            .embed(&[text.to_owned()], Some("document"))
            .ok()?;
        let vector = batch.vectors.into_iter().next()?;
        let model = self.resolve_stored_model_id(batch.model_id.as_deref());
        Some((vector, model))
    }

    pub(super) fn refresh_committed_embedding(&self, item: &MemoryRecord) {
        let text = embedding_text(&item.title, &item.content);
        if let Some((vector, model)) = self.embed_document(&text)
            && let Ok(mut db) = self.lock_db()
            && let Ok(Some((scope, worktree_id))) =
                put_vector_if_current(db.conn_mut(), item, &model, &vector, &now_iso())
            && let Ok(mut idx) = self.vector_index.write()
        {
            idx.upsert_scoped(
                &item.project_slug,
                model,
                &item.id,
                scope,
                worktree_id,
                &vector,
            );
        }
    }

    /// Rolls a memory record back to a historical revision from `history`.
    pub fn rollback(&self, req: &RollbackRequest) -> T3Result<RollbackResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.rollback_bound(&bound, req)
    }

    /// Rolls a memory record back using a pre-verified [`VerifiedProjectIdentity`].
    pub fn rollback_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &RollbackRequest,
    ) -> T3Result<ProtocolRollbackResponse> {
        let result = self.rollback_detailed_with_identity(identity, req)?;
        Ok(ProtocolRollbackResponse {
            ok: result.ok,
            action: result.action,
            restored_from_version: result.restored_from_version,
            restored_from_revision_id: result.restored_from_revision_id,
            item: result.item,
            error: result.error,
        })
    }

    /// Rolls back using a verified identity and returns Markdown projection status.
    pub fn rollback_detailed_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &RollbackRequest,
    ) -> T3Result<RollbackResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.rollback_bound(&bound, req)
    }

    pub(super) fn rollback_bound(
        &self,
        bound: &BoundProject,
        req: &RollbackRequest,
    ) -> T3Result<RollbackResponse> {
        self.require_writable()?;
        let id = req.id.trim();
        if id.is_empty() {
            return Ok(rollback_err("id required"));
        }

        let _locks = self.acquire_write_locks()?;
        let _ = self.sync_under_lock(bound)?;

        let mut db = self.lock_db()?;
        let tx = db
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sqlite_err)?;

        let tx_outcome =
            (|| -> T3Result<Result<(MemoryRecord, MemoryRevision, PendingProjection), String>> {
                bound.identity.verify_unchanged()?;
                let _owners = assert_project_rows_bound(
                    &tx,
                    &bound.slug,
                    &bound.worktree_id,
                    &bound.canonical_root,
                )?;

                if let Some(own) = inspect_record_ownership(&tx, id)? {
                    assert_record_ownership_for_bound(&own, bound)?;
                }
                let Some(current) =
                    get_scoped_record_by_id(&tx, id, &bound.slug, &bound.worktree_id)?
                else {
                    return Ok(Err(format!("memory not found: {id}")));
                };
                if !crate::schema::engineering::active_verified(&tx, id)? {
                    return Ok(Err("review candidate or history first".into()));
                }
                if req.reject_protected_rollback == Some(true) && is_auto_evolve_protected(&current)
                {
                    return Ok(Err("protected memory requires a human edit".to_owned()));
                }

                let matches: Vec<&MemoryRevision> = if let Some(rev_id) = req.revision_id.as_deref()
                {
                    current
                        .history
                        .iter()
                        .filter(|entry| entry.revision_id == rev_id)
                        .collect()
                } else if let Some(target_ver) = req.target_version {
                    current
                        .history
                        .iter()
                        .filter(|entry| entry.version == target_ver)
                        .collect()
                } else {
                    current.history.last().into_iter().collect()
                };

                if matches.len() > 1 {
                    return Ok(Err(
                        "ambiguous history version; revisionId required".to_owned()
                    ));
                }
                let Some(&target) = matches.first() else {
                    return Ok(Err("history version not found".to_owned()));
                };
                if contains_secret(&target.title)
                    || contains_secret(&target.content)
                    || contains_secret(&target.agent)
                    || contains_secret(&current.branch_name)
                {
                    return Err(T3Error::SecretDetected {
                        context: SECRET_ERROR.to_owned(),
                    });
                }

                let mut updated = current.clone();
                updated.title = target.title.clone();
                updated.content = target.content.clone();
                updated.agent = target.agent.clone();
                updated.version = current.version.max(1).saturating_add(1);
                updated.updated_at = now_iso();
                updated.content_hash = Some(content_hash_for(&updated.content));
                updated.history = archive_revision(&current, Some("rollback"));

                let projection = PendingProjection {
                    slug: bound.slug.clone(),
                    project_root: bound.canonical_root_str.clone(),
                    modules: vec![updated.module],
                    worktree_id: bound.worktree_id.clone(),
                    deleted_worktree_hints: Vec::new(),
                    updated_at: updated.updated_at.clone(),
                };

                upsert_record(&tx, &updated)?;
                delete_vector(&tx, &updated.id)?;
                Self::record_pending_projection_in_tx(&tx, &projection)?;
                Ok(Ok((updated, target.clone(), projection)))
            })();

        let (item, target, projection) = match tx_outcome? {
            Ok(triple) => triple,
            Err(domain_err) => return Ok(rollback_err(domain_err)),
        };
        tx.commit().map_err(sqlite_err)?;

        self.apply_vector_invalidations(std::slice::from_ref(&item.id));
        let publish_warning = self
            .publish_projection_after_commit(db.conn(), &projection)
            .err()
            .map(|err| err.to_string());
        let markdown_pending = publish_warning.is_some();
        drop(db);
        drop(_locks);

        self.refresh_committed_embedding(&item);

        Ok(RollbackResponse {
            ok: true,
            action: Some("rolled-back".to_owned()),
            restored_from_version: Some(target.version),
            restored_from_revision_id: Some(target.revision_id),
            item: Some(item),
            error: publish_warning,
            markdown_pending,
        })
    }

    /// Deletes a visible memory record by ID from SQLite, `VectorIndex`, and Markdown.
    pub fn delete(&self, req: &DeleteRequest) -> T3Result<DeleteResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.delete_bound(&bound, req)
    }

    /// Deletes a visible memory record using a pre-verified [`VerifiedProjectIdentity`].
    pub fn delete_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &DeleteRequest,
    ) -> T3Result<DeleteResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.delete_bound(&bound, req)
    }

    pub(super) fn delete_bound(
        &self,
        bound: &BoundProject,
        req: &DeleteRequest,
    ) -> T3Result<DeleteResponse> {
        self.require_writable()?;
        let id = req.id.trim();
        if id.is_empty() {
            return Ok(DeleteResponse {
                markdown_pending: false,
                ok: false,
                deleted: None,
                error: Some("id required".to_owned()),
            });
        }

        let _locks = self.acquire_write_locks()?;
        let _ = self.sync_under_lock(bound)?;

        let db = self.lock_db()?;
        let projection = run_in_immediate_tx(db.conn(), |conn| {
            bound.identity.verify_unchanged()?;
            let _owners = assert_project_rows_bound(
                conn,
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;

            if let Some(own) = inspect_record_ownership(conn, id)? {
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
                if own.project_slug != bound.slug
                    || !row_project_matches(own.project_root.as_deref(), &bound.canonical_root)
                {
                    return Ok(None);
                }
                let parsed_scope = parse_scope_strict(own.memory_scope.as_deref())?;
                if parsed_scope == MemoryScope::Worktree && own.worktree_id != bound.worktree_id {
                    return Ok(None);
                }
            } else {
                return Ok(None);
            }

            let Some(row) = get_scoped_record_by_id(conn, id, &bound.slug, &bound.worktree_id)?
            else {
                return Ok(None);
            };

            if is_pinned_or_core(&row) {
                return Err(T3Error::Protocol(
                    "protected memory must be unpinned before deletion".into(),
                ));
            }
            let deleted = delete_record_by_id_scoped(conn, id, &bound.slug, &bound.worktree_id)?;
            if !deleted {
                return Ok(None);
            }

            let wid_hints = if row.scope == MemoryScope::Worktree && !row.worktree_id.is_empty() {
                vec![row.worktree_id]
            } else {
                Vec::new()
            };
            let projection = PendingProjection {
                slug: bound.slug.clone(),
                project_root: bound.canonical_root_str.clone(),
                modules: vec![row.module],
                worktree_id: bound.worktree_id.clone(),
                deleted_worktree_hints: wid_hints,
                updated_at: now_iso(),
            };
            Self::record_pending_projection_in_tx(conn, &projection)?;
            Ok(Some(projection))
        })?;
        let Some(projection) = projection else {
            return Ok(DeleteResponse {
                markdown_pending: false,
                ok: true,
                deleted: Some(false),
                error: None,
            });
        };

        // Remove from VectorIndex ONLY AFTER SQLite COMMIT succeeded!
        if let Ok(mut idx) = self.vector_index.write() {
            idx.remove(id);
        }

        let warning = self
            .publish_projection_after_commit(db.conn(), &projection)
            .err()
            .map(|err| err.to_string());

        Ok(DeleteResponse {
            markdown_pending: warning.is_some(),
            ok: true,
            deleted: Some(true),
            error: warning,
        })
    }
}
