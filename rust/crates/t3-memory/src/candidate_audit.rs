//! Explicit review only. No inference, embedding or model calls.
use super::{
    MemoryVault, knowledge,
    spec_export::inspect,
    types::{BoundProject, PendingProjection},
};
use crate::{
    schema::{engineering, run_in_immediate_tx, sqlite_err, upsert_record},
    time::{generate_revision_id, now_iso},
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use t3_core::{SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity, sha256_hex};
use t3_protocol::memory::{
    CandidateReviewRequest, MemoryModule, MemoryRecord, MemoryScope, RecordSpec, ReviewAction,
    VaultTier,
};

impl MemoryVault {
    pub fn candidate_review(&self, req: &CandidateReviewRequest) -> T3Result<Value> {
        self.candidate_review_with_identity(&self.bind_identity(&req.project_root)?, req)
    }
    pub fn candidate_review_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &CandidateReviewRequest,
    ) -> T3Result<Value> {
        let b = self.bind_from_verified_identity(identity, None)?;
        let _locks = if req.action == ReviewAction::List {
            None
        } else {
            Some(self.acquire_write_locks()?)
        };
        if req.action == ReviewAction::Approve {
            // Do not publish over a concurrent manual edit or a failed import.
            self.sync_under_lock(&b)?;
        }
        let db = self.lock_db()?;
        let c = db.conn();
        // Failed imports must not change the database. Consume the scoped
        // receipt only on explicit review, after the import has rolled back.
        let receipt = import_path(&b);
        let pending = match self.vault_guard.read_regular_limited(&receipt, 1024) {
            Ok(bytes) => {
                let msg = String::from_utf8(bytes)
                    .map_err(|_| T3Error::Protocol("bad import receipt".into()))?;
                if !msg.starts_with("unsafe Markdown import") || t3_core::contains_secret(&msg) {
                    return Err(T3Error::Protocol("invalid import receipt".into()));
                }
                let warning = import_warning(&b, &msg);
                if req.action != ReviewAction::List {
                    run_in_immediate_tx(c, |c| {
                        identity.verify_unchanged()?;
                        proposal(c, &warning, json!({"importWarning":msg}))
                    })?;
                    self.vault_guard.remove_file_safe(&receipt)?;
                    None
                } else {
                    Some(warning)
                }
            }
            Err(T3Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        let facts = {
            let tx = c.unchecked_transaction().map_err(sqlite_err)?;
            knowledge::load(&tx, &b.slug, &b.canonical_root, &b.worktree_id, true)?
        };
        if req.action == ReviewAction::List {
            let mut items: Vec<_> = facts
                .iter()
                .filter(|f| f.vault_tier == "candidate")
                .map(|f| json!(f))
                .collect();
            if let Some(warning) = pending
                && !items.iter().any(|f| f["id"] == warning.id)
            {
                items.push(json!({"id":warning.id,"title":warning.title,"statement":warning.content,"vaultTier":"candidate","evidenceState":"unverified","payload":{"importWarning":warning.content}}));
            }
            return Ok(json!({"ok":true,"items":items}));
        }
        let mut projection = PendingProjection {
            slug: b.slug.clone(),
            project_root: b.canonical_root_str.clone(),
            modules: vec![],
            worktree_id: b.worktree_id.clone(),
            deleted_worktree_hints: vec![],
            updated_at: now_iso(),
        };
        let mut result = if req.action == ReviewAction::Audit {
            let guard = SafePathGuard::new(&b.input_root)?;
            identity.verify_unchanged()?;
            let findings = inspect(&facts, &guard);
            let mut hashes = BTreeMap::new();
            let mut issues = Vec::new();
            for f in &facts {
                hashes
                    .entry((&f.worktree, &f.hash))
                    .or_insert_with(Vec::new)
                    .push(&f.id);
            }
            let duplicates: Vec<_> = hashes.into_values().filter(|g| g.len() > 1).collect();
            run_in_immediate_tx(c, |c| {
                identity.verify_unchanged()?;
                for f in &facts {
                    let check = &findings[&f.id];
                    if !check.reasons.is_empty() {
                        issues.push(json!({"id":f.id,"reasons":check.reasons}));
                    }
                    if check.reasons.contains("drifted")
                        && f.evidence_state != "drifted"
                        && !f.protected
                    {
                        let changed=c.execute("UPDATE records SET evidence_state='drifted',current_rev_id=?3,updated_at=?4 WHERE id=?1 AND current_rev_id=?2 AND protected=0",
                            params![f.id,f.rev,generate_revision_id(),projection.updated_at]).map_err(sqlite_err)?;
                        let module = crate::schema::parse_module(&f.module);
                        if changed == 1 && !projection.modules.contains(&module) {
                            projection.modules.push(module);
                        }
                    }
                }
                if !projection.modules.is_empty() {
                    // Recovery republishes module files too. Never enqueue over manual edits.
                    if crate::markdown::has_any_markdown_changed(
                        c,
                        &self.vault_guard,
                        &self.vault_dir,
                        &b.slug,
                        &b.worktree_id,
                    )? {
                        return Err(T3Error::Protocol(
                            "resolve pending Markdown edits before auditing evidence".into(),
                        ));
                    }
                    Self::record_pending_projection_in_tx(c, &projection)?;
                }
                Ok(())
            })?;
            json!({"ok":true,"issues":issues,"duplicates":duplicates})
        } else {
            let f = facts
                .iter()
                .find(|f| {
                    Some(&f.id) == req.id.as_ref() && f.vault_tier == "candidate" && !f.protected
                })
                .ok_or_else(|| T3Error::Protocol("active unprotected candidate required".into()))?;
            let approve = req.action == ReviewAction::Approve;
            if approve && f.payload.get("importWarning").is_some() {
                return Err(T3Error::Protocol(
                    "repair the quarantined Markdown source before import".into(),
                ));
            }
            if approve {
                projection
                    .modules
                    .push(crate::schema::parse_module(&f.module));
            }
            run_in_immediate_tx(c, |c| {
                identity.verify_unchanged()?;
                let n=c.execute("UPDATE records SET vault_tier=CASE WHEN ?3 THEN 'verified' ELSE vault_tier END,
                    lifecycle_state=CASE WHEN ?3 THEN 'active' ELSE 'retired' END,
                    current_rev_id=?4,version=version+1,updated_at=?5
                    WHERE id=?1 AND current_rev_id=?2 AND protected=0 AND vault_tier='candidate' AND lifecycle_state='active'",
                    params![f.id,f.rev,approve,generate_revision_id(),projection.updated_at]).map_err(sqlite_err)?;
                if n != 1 {
                    return Err(T3Error::Protocol("candidate changed during review".into()));
                }
                c.execute(
                    "UPDATE memories SET version=version+1,updated_at=?2 WHERE id=?1",
                    params![f.id, projection.updated_at],
                )
                .map_err(sqlite_err)?;
                if approve {
                    Self::record_pending_projection_in_tx(c, &projection)?
                }
                Ok(())
            })?;
            json!({"ok":true,"id":f.id,"action":req.action})
        };
        if !projection.modules.is_empty() {
            let published = if req.action == ReviewAction::Audit {
                // Publish the merged marker, including any earlier interrupted write.
                self.flush_pending_projection_for_slug_under_lock(c, &b.slug)
                    .map(|_| ())
            } else {
                self.publish_projection_after_commit(c, &projection)
            };
            result["markdownPending"] = json!(published.is_err());
        }
        Ok(result)
    }
}

pub(super) fn import_path(b: &BoundProject) -> String {
    format!(
        "_state/import-{}.txt",
        sha256_hex(format!("{}:{}", b.canonical_root_str, b.worktree_id).as_bytes())
    )
}
fn import_warning(b: &BoundProject, reason: &str) -> MemoryRecord {
    let now = now_iso();
    let id = format!(
        "mem_{}",
        &sha256_hex(format!("{}:{}:{reason}", b.canonical_root_str, b.worktree_id).as_bytes())
            [..24]
    );
    MemoryRecord {
        id,
        project_slug: b.slug.clone(),
        project_root: Some(b.canonical_root_str.clone()),
        module: MemoryModule::Pitfalls,
        kind: "pitfall".into(),
        title: "Quarantined Markdown change".into(),
        content: reason.into(),
        agent: "import".into(),
        tags: vec![],
        content_hash: None,
        created_at: now.clone(),
        updated_at: now,
        scope: if b.worktree_id.is_empty() {
            MemoryScope::Shared
        } else {
            MemoryScope::Worktree
        },
        worktree_id: b.worktree_id.clone(),
        branch_name: String::new(),
        version: 1,
        hit_count: 0,
        last_recalled_at: None,
        supersedes_id: None,
        history: vec![],
        spec: Default::default(),
        score: None,
    }
}

pub(super) fn proposal(c: &Connection, item: &MemoryRecord, payload: Value) -> T3Result<()> {
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM records WHERE id=?1)",
        [&item.id],
        |r| r.get::<_, bool>(0),
    )
    .map_err(sqlite_err)?
    {
        return Ok(());
    }
    upsert_record(c, item)?;
    engineering::apply(
        c,
        item,
        &RecordSpec {
            vault_tier: Some(VaultTier::Candidate),
            payload: Some(payload),
            ..Default::default()
        },
    )
}
