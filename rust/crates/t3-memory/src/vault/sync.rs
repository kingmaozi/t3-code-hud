//! Transactional outbox projection and bidirectional Markdown synchronization.

use super::helpers::assert_project_rows_bound;
use super::types::{BoundProject, PendingProjection, SyncResult};
use super::{MemoryVault, PENDING_PROJECTION_PREFIX};
use crate::markdown::{
    ALL_MODULES, SyncStats, has_any_markdown_changed, rewrite_project_modules,
    sync_project_markdown_under_lock,
};
use crate::schema::{delete_meta, get_meta, list_meta_by_prefix, put_meta, run_in_immediate_tx};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use t3_core::{T3Error, T3Result, VerifiedProjectIdentity};

impl MemoryVault {
    /// Writes or merges a transactional outbox marker `pending_projection:<slug>`
    /// inside the caller's active `BEGIN IMMEDIATE` SQLite transaction.
    pub(super) fn record_pending_projection_in_tx(
        conn: &Connection,
        new_proj: &PendingProjection,
    ) -> T3Result<()> {
        let key = format!("{PENDING_PROJECTION_PREFIX}{}", new_proj.slug);
        let merged = if let Some(existing_raw) = get_meta(conn, &key)?
            && let Ok(mut prev) = serde_json::from_str::<PendingProjection>(&existing_raw)
        {
            for &m in &new_proj.modules {
                if !prev.modules.contains(&m) {
                    prev.modules.push(m);
                }
            }
            for h in &new_proj.deleted_worktree_hints {
                if !h.is_empty() && !prev.deleted_worktree_hints.contains(h) {
                    prev.deleted_worktree_hints.push(h.clone());
                }
            }
            if !new_proj.worktree_id.is_empty() {
                if !prev.worktree_id.is_empty() && prev.worktree_id != new_proj.worktree_id {
                    let old_wid = prev.worktree_id.clone();
                    if !prev.deleted_worktree_hints.contains(&old_wid) {
                        prev.deleted_worktree_hints.push(old_wid);
                    }
                }
                prev.worktree_id = new_proj.worktree_id.clone();
            }
            if !new_proj.project_root.is_empty() {
                prev.project_root = new_proj.project_root.clone();
            }
            prev.updated_at = new_proj.updated_at.clone();
            prev
        } else {
            new_proj.clone()
        };

        let encoded = serde_json::to_string(&merged)
            .map_err(|e| T3Error::Other(format!("failed to encode pending projection: {e}")))?;
        put_meta(conn, &key, &encoded)
    }

    /// Idempotently flushes a pending outbox projection from committed SQLite
    /// state to Markdown files, `vault_sync`, `INDEX.md`, and `_meta.json`, then
    /// clears `pending_projection:<slug>` only after every write succeeds.
    pub(super) fn flush_pending_projection_under_lock(
        &self,
        conn: &Connection,
        proj: &PendingProjection,
    ) -> T3Result<()> {
        let canonical_root = PathBuf::from(&proj.project_root);
        self.ensure_project_vault_under_lock(
            conn,
            &proj.slug,
            &canonical_root,
            &proj.project_root,
        )?;
        let mods = if proj.modules.is_empty() {
            ALL_MODULES.to_vec()
        } else {
            proj.modules.clone()
        };
        rewrite_project_modules(
            conn,
            &self.vault_guard,
            &self.vault_dir,
            &proj.slug,
            &mods,
            Some(&proj.worktree_id),
            &proj.deleted_worktree_hints,
        )?;
        self.sync_project_index_file_under_lock(conn, &proj.slug, &canonical_root)?;
        self.touch_project_meta(&proj.slug, &proj.updated_at)?;

        let key = format!("{PENDING_PROJECTION_PREFIX}{}", proj.slug);
        run_in_immediate_tx(conn, |conn| delete_meta(conn, &key))?;
        Ok(())
    }

    pub(super) fn flush_pending_projection_for_slug_under_lock(
        &self,
        conn: &Connection,
        slug: &str,
    ) -> T3Result<bool> {
        let key = format!("{PENDING_PROJECTION_PREFIX}{slug}");
        let Some(raw) = get_meta(conn, &key)? else {
            return Ok(false);
        };
        let proj: PendingProjection = serde_json::from_str(&raw).map_err(|e| {
            T3Error::Other(format!("corrupt pending projection outbox for {slug}: {e}"))
        })?;
        self.flush_pending_projection_under_lock(conn, &proj)?;
        Ok(true)
    }

    pub(super) fn recover_all_pending_projections(&self) -> T3Result<()> {
        let pending_entries = {
            let db = self.lock_db()?;
            list_meta_by_prefix(db.conn(), PENDING_PROJECTION_PREFIX)?
        };
        if pending_entries.is_empty() {
            return Ok(());
        }
        let _locks = self.acquire_write_locks()?;
        let db = self.lock_db()?;
        let fresh_entries = list_meta_by_prefix(db.conn(), PENDING_PROJECTION_PREFIX)?;
        for (_key, raw) in fresh_entries {
            let proj: PendingProjection = serde_json::from_str(&raw).map_err(|e| {
                T3Error::Other(format!("corrupt pending projection outbox entry: {e}"))
            })?;
            self.flush_pending_projection_under_lock(db.conn(), &proj)?;
        }
        Ok(())
    }

    pub(super) fn publish_projection_after_commit(
        &self,
        conn: &Connection,
        proj: &PendingProjection,
    ) -> T3Result<()> {
        self.flush_pending_projection_under_lock(conn, proj)
            .map_err(|err| {
                T3Error::Other(format!(
                    "sqlite committed, markdown pending publication for {}: {err}",
                    proj.slug
                ))
            })
    }

    pub(super) fn apply_vector_invalidations(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(mut idx) = self.vector_index.write() {
            for id in ids {
                idx.remove(id);
            }
        }
    }

    /// Incrementally reconciles Markdown files into SQLite for the bound project.
    ///
    /// Performs a pure read-only pre-check (`pending_projection` + content hash);
    /// when nothing changed and no outbox projection is pending, **zero write locks**
    /// are acquired and **zero SQLite write statements** are executed.
    pub fn sync_from_markdown_if_changed(
        &self,
        project_root: impl AsRef<Path>,
        project_slug: Option<&str>,
    ) -> T3Result<SyncResult> {
        let root_str = project_root.as_ref().to_string_lossy();
        let bound = self.resolve_bound_project(Some(root_str.as_ref()), project_slug)?;
        self.sync_from_markdown_bound(&bound)
    }

    /// Incrementally reconciles Markdown files using a pre-verified [`VerifiedProjectIdentity`].
    pub fn sync_from_markdown_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        project_slug: Option<&str>,
    ) -> T3Result<SyncResult> {
        let bound = self.bind_from_verified_identity(identity, project_slug)?;
        self.sync_from_markdown_bound(&bound)
    }

    pub(super) fn sync_from_markdown_bound(&self, bound: &BoundProject) -> T3Result<SyncResult> {
        self.require_writable()?;
        // Fast read-only pre-check: 0 FlockGuard write lock when nothing changed!
        let (has_pending_outbox, changed) = {
            let db = self.lock_db()?;
            assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            let outbox_key = format!("{PENDING_PROJECTION_PREFIX}{}", bound.slug);
            let pending = get_meta(db.conn(), &outbox_key)?.is_some();
            let md_changed = if pending {
                false
            } else {
                has_any_markdown_changed(
                    db.conn(),
                    &self.vault_guard,
                    &self.vault_dir,
                    &bound.slug,
                    &bound.worktree_id,
                )?
            };
            (pending, md_changed)
        };

        if !has_pending_outbox && !changed {
            return Ok(SyncResult {
                ok: true,
                synced: false,
                changed_files: 0,
                upserted: 0,
                deleted: 0,
            });
        }

        // Only acquire exclusive write locks when a pending projection or Markdown change was detected.
        let _locks = self.acquire_write_locks()?;
        let stats = self.sync_under_lock(bound)?;
        Ok(SyncResult {
            ok: true,
            synced: stats.synced,
            changed_files: stats.changed_files,
            upserted: stats.upserted,
            deleted: stats.deleted,
        })
    }

    pub(super) fn sync_under_lock(&self, bound: &BoundProject) -> T3Result<SyncStats> {
        let stats = {
            let db = self.lock_db()?;
            assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            // Flush any pending outbox projection SQLite -> Markdown FIRST so deleted
            // SQLite rows can never resurrect from stale Markdown files.
            let _ = self.flush_pending_projection_for_slug_under_lock(db.conn(), &bound.slug)?;

            let still_changed = has_any_markdown_changed(
                db.conn(),
                &self.vault_guard,
                &self.vault_dir,
                &bound.slug,
                &bound.worktree_id,
            )?;
            if !still_changed {
                return Ok(SyncStats::default());
            }
            let stats = sync_project_markdown_under_lock(
                db.conn(),
                &self.vault_guard,
                &self.vault_dir,
                &bound.slug,
                &bound.canonical_root_str,
                &bound.worktree_id,
            )?;
            if stats.synced {
                self.sync_project_index_file_under_lock(
                    db.conn(),
                    &bound.slug,
                    &bound.canonical_root,
                )?;
            }
            stats
        };
        self.apply_vector_invalidations(&stats.invalidated_vector_ids);
        Ok(stats)
    }
}
