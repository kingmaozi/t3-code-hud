//! Pass B manual semantic integration: strictly manual two-phase
//! `Preview -> User Confirm -> Atomic Apply` over Vault A.
//!
//! The preview half lives in `t3-companion`; this module owns the atomic
//! apply primitive. A single `BEGIN IMMEDIATE` transaction re-validates the
//! preview snapshot (`record_gen` + per-record revisions), enforces Vault A
//! protection invariants from the database itself (never trusting a
//! caller-supplied `protected` flag), and only then mutates records,
//! FTS/vector indexes, conflict queues, edges, scope generations, and the
//! Markdown projection outbox.

use super::MemoryVault;
use super::dream::{
    bump_scopes_record_gen, is_boss_or_protected, is_defect_or_release_governed,
    sum_scope_record_gen, visible_scope_keys,
};
use super::helpers::{archive_revision, assert_project_rows_bound, row_project_matches};
use super::types::PendingProjection;
use crate::schema::{
    MEMORY_SELECT_COLS, delete_fts_entry_by_id, delete_vector, get_scoped_record_by_id,
    parse_module, read_source, row_to_record, run_in_immediate_tx, sqlite_err, upsert_record,
};
use crate::time::{generate_mem_id, generate_revision_id, now_iso};
use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use t3_core::{
    SECRET_ERROR, T3Error, T3Result, VerifiedProjectIdentity, contains_secret, content_hash_for,
};
use t3_protocol::memory::{
    EvidenceState, MemoryModule, MemoryRecord, MemoryScope, RecordSpec, SourceOrigin,
};

fn is_companion_boundary_mirror(record: &MemoryRecord) -> bool {
    record
        .spec
        .evidence_ref
        .as_deref()
        .is_some_and(|ev| ev.trim().starts_with("companion-boundary:"))
}

/// Semantic integration kind proposed by Pass B.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassBKind {
    /// `target_ids = [keeper_id, superseded_id]`.
    Supersede,
    /// `target_ids = [retired_id]`.
    Retire,
    /// `target_ids = [keeper_id, secondary_ids...]`, `merged_content` required.
    Merge,
    /// `target_ids = [existing_id, proposed_id]` for an open conflict row.
    ResolveConflict,
}

impl PassBKind {
    const fn valid_target_count(self, count: usize) -> bool {
        match self {
            Self::Retire => count == 1,
            Self::Supersede | Self::ResolveConflict => count == 2,
            Self::Merge => count >= 2,
        }
    }
}

/// One LLM-proposed semantic integration step (inside a preview).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassBProposal {
    pub proposal_id: String,
    pub kind: PassBKind,
    pub target_ids: Vec<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_content: Option<String>,
    pub reason: String,
    /// Display hint computed from Vault A at preview time; the apply path
    /// never trusts it and re-derives protection from the database.
    #[serde(default)]
    pub protected: bool,
}

/// Atomic apply request carrying the preview snapshot for CAS validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassBApplyRequest {
    pub expected_record_gen: i64,
    /// `record_id -> current_rev_id` observed at preview time.
    #[serde(default)]
    pub expected_revisions: HashMap<String, String>,
    pub proposals: Vec<PassBProposal>,
}

/// Outcome of a successful atomic Pass B apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassBApplyResult {
    pub applied: usize,
    pub skipped: Vec<String>,
    pub new_record_gen: i64,
}

fn stale_preview() -> T3Error {
    T3Error::Protocol("STALE_PREVIEW".to_owned())
}

fn protected_rejected() -> T3Error {
    T3Error::Protocol("PROTECTED_RECORD_REJECTED".to_owned())
}

fn touch_scope(
    affected_modules: &mut Vec<MemoryModule>,
    touched_scopes: &mut HashSet<String>,
    meta: &(String, String),
) {
    let module = parse_module(&meta.0);
    if !affected_modules.contains(&module) {
        affected_modules.push(module);
    }
    touched_scopes.insert(meta.1.clone());
}

fn supersedes_edge(tx: &Connection, keeper_id: &str, dead_id: &str, now: &str) -> T3Result<()> {
    // Defense-in-depth matching `schema/engineering.rs:99`: enforce identical
    // `scope_key` directly in SQL so a cross-scope edge can never be created.
    let changed = tx
        .execute(
            "INSERT INTO edges(src_id, dst_id, rel_type, valid_from) \
             SELECT a.id, b.id, 'supersedes', ?3 \
             FROM records a JOIN records b ON a.scope_key = b.scope_key \
             WHERE a.id = ?1 AND b.id = ?2 \
             ON CONFLICT(src_id, dst_id, rel_type) DO UPDATE SET valid_until = NULL",
            params![keeper_id, dead_id, now],
        )
        .map_err(sqlite_err)?;
    if changed != 1 {
        return Err(T3Error::InvalidProjectScope(
            "CROSS_SCOPE_REJECTED".to_owned(),
        ));
    }
    Ok(())
}

fn deactivate_record(
    tx: &Connection,
    id: &str,
    new_state: &str,
    redirect_to: Option<&str>,
    now: &str,
) -> T3Result<()> {
    let new_rev = generate_revision_id();
    let changed = tx
        .execute(
            "UPDATE records SET lifecycle_state = ?1, redirect_to = ?2, \
             current_rev_id = ?3, updated_at = ?4 \
             WHERE id = ?5 AND lifecycle_state = 'active' AND NOT deleted",
            params![new_state, redirect_to, new_rev, now, id],
        )
        .map_err(sqlite_err)?;
    if changed != 1 {
        return Err(stale_preview());
    }
    Ok(())
}

impl MemoryVault {
    /// Lists up to `limit.min(30)` currently visible active records
    /// (`lifecycle_state = 'active'`, not deleted) plus the summed visible
    /// scope `record_gen`. Pure read path: never writes, safe on read-only
    /// vaults and pre-engineering databases.
    pub fn list_active_records_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        limit: usize,
    ) -> T3Result<(Vec<MemoryRecord>, i64)> {
        self.list_active_records_inner(identity, limit.min(30))
    }

    /// SQL-filtered, uncapped query returning EVERY active verified
    /// `CompanionBoss` boundary mirror (`evidence_ref LIKE 'companion-boundary:%'`)
    /// for the bound project/worktree. Never truncates across unrelated regular
    /// memories so projects with >1000 memories still reconcile every mirror.
    pub fn list_active_companion_boundary_mirrors_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
    ) -> T3Result<Vec<MemoryRecord>> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        let conn = db.conn();
        let owners = assert_project_rows_bound(
            conn,
            &bound.slug,
            &bound.worktree_id,
            &bound.canonical_root,
        )?;
        if owners.is_empty() {
            return Ok(Vec::new());
        }
        let has_modern_records = conn
            .column_exists(None, "records", "history_json")
            .map_err(sqlite_err)?
            && conn
                .column_exists(None, "records", "source_origin")
                .map_err(sqlite_err)?
            && conn
                .column_exists(None, "records", "evidence_ref")
                .map_err(sqlite_err)?;
        if !has_modern_records {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; owners.len()].join(",");
        let sql = format!(
            "SELECT r.id, s.project_slug, s.canonical_root AS project_root, \
                    r.legacy_module AS module, r.kind, r.title, r.statement AS content, \
                    r.agent, r.tags_json, \
                    coalesce(r.legacy_content_hash, r.norm_hash) AS content_hash, \
                    r.created_at, r.updated_at, r.version, r.hit_count, \
                    r.last_recalled_at, r.history_json, r.supersedes_id, \
                    CASE WHEN s.worktree_id = '' THEN 'shared' ELSE 'worktree' END AS memory_scope, \
                    s.worktree_id, r.branch_name \
             FROM records r JOIN scopes s USING(scope_key) \
             WHERE NOT r.deleted \
               AND lower(trim(s.project_slug)) NOT IN ('', 'global', '_global') \
               AND s.project_slug = ? \
               AND (s.worktree_id = '' OR s.worktree_id = ?) \
               AND s.canonical_root IN ({placeholders}) \
               AND r.lifecycle_state = 'active' \
               AND r.vault_tier = 'verified' \
               AND r.source_origin = 'companion_boss' \
               AND r.evidence_ref LIKE 'companion-boundary:%' \
             ORDER BY r.updated_at DESC, r.id ASC"
        );
        let mut vals: Vec<SqlValue> = Vec::with_capacity(owners.len() + 2);
        vals.push(SqlValue::Text(bound.slug));
        vals.push(SqlValue::Text(bound.worktree_id));
        for owner in &owners {
            vals.push(SqlValue::Text(owner.clone()));
        }
        let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals), row_to_record)
            .map_err(sqlite_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sqlite_err)?);
        }
        drop(stmt);
        crate::schema::engineering::hydrate(conn, &mut out)?;
        Ok(out)
    }

    /// Atomically replace any existing active mirror(s) for `companion-boundary:<boundary_id>`
    /// with a single canonical `CompanionBoss` verified/protected record in ONE
    /// `BEGIN IMMEDIATE` transaction. Bypasses non-structured exact-hash dedup
    /// and `auto_evolve` so migrated or ordinary `Constraints` rows with the
    /// same text can never swallow a boundary mirror or trap reconcile in a
    /// permanent `missing` loop.
    pub fn upsert_companion_boundary_mirror_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        boundary_id: &str,
        title: &str,
        content: &str,
        level: &str,
    ) -> T3Result<String> {
        self.require_writable()?;
        let bid = boundary_id.trim();
        let clean_title = title.trim();
        let clean_content = content.trim();
        if bid.is_empty() || clean_title.is_empty() || clean_content.is_empty() {
            return Err(T3Error::Protocol(
                "boundary_id, title, and content must be non-empty".to_owned(),
            ));
        }
        if contains_secret(clean_title) || contains_secret(clean_content) {
            return Err(T3Error::SecretDetected {
                context: SECRET_ERROR.to_owned(),
            });
        }

        let bound = self.bind_from_verified_identity(identity, None)?;
        let _locks = self.acquire_write_locks()?;
        let _sync_report = self.sync_under_lock(&bound)?;
        let db = self.lock_db()?;
        let now = now_iso();
        let evidence_ref = format!("companion-boundary:{bid}");
        let allowed_scopes: Vec<String> = visible_scope_keys(&bound.slug, &bound.worktree_id);

        let mut tags = vec![
            "pinned".to_owned(),
            "core".to_owned(),
            "companion-boss".to_owned(),
        ];
        if matches!(level, "red" | "amber") {
            tags.push(format!("level:{level}"));
        }
        let new_id = generate_mem_id();
        let new_record = MemoryRecord {
            id: new_id.clone(),
            project_slug: bound.slug.clone(),
            project_root: Some(bound.canonical_root_str.clone()),
            module: MemoryModule::Constraints,
            kind: "boundary".to_owned(),
            title: clean_title.to_owned(),
            content: clean_content.to_owned(),
            agent: "companion-boss".to_owned(),
            tags,
            content_hash: Some(content_hash_for(clean_content)),
            created_at: now.clone(),
            updated_at: now.clone(),
            version: 1,
            hit_count: 0,
            last_recalled_at: None,
            score: None,
            history: Vec::new(),
            supersedes_id: None,
            scope: MemoryScope::Shared,
            worktree_id: String::new(),
            branch_name: String::new(),
            spec: RecordSpec {
                source_origin: Some(SourceOrigin::CompanionBoss),
                evidence_ref: Some(evidence_ref.clone()),
                evidence_state: Some(EvidenceState::Verified),
                ..RecordSpec::default()
            },
        };

        let mut evict_vec_ids: Vec<String> = Vec::new();
        let mut projection_opt: Option<PendingProjection> = None;

        run_in_immediate_tx(db.conn(), |tx| {
            let mut affected_modules: Vec<MemoryModule> = vec![MemoryModule::Constraints];
            let mut touched_scopes: HashSet<String> = HashSet::new();

            // 1. Retire every active verified mirror already carrying this evidence_ref.
            let placeholders = vec!["?"; allowed_scopes.len()].join(",");
            let find_sql = format!(
                "SELECT id, legacy_module, scope_key FROM records \
                 WHERE evidence_ref = ? \
                   AND NOT deleted \
                   AND lifecycle_state = 'active' \
                   AND vault_tier = 'verified' \
                   AND scope_key IN ({placeholders})"
            );
            let mut find_vals: Vec<SqlValue> = Vec::with_capacity(allowed_scopes.len() + 1);
            find_vals.push(SqlValue::Text(evidence_ref.clone()));
            for sk in &allowed_scopes {
                find_vals.push(SqlValue::Text(sk.clone()));
            }
            let existing_mirrors: Vec<(String, String, String)> = {
                let mut stmt = tx.prepare(&find_sql).map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(find_vals), |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })
                    .map_err(sqlite_err)?;
                let mut list = Vec::new();
                for row in rows {
                    list.push(row.map_err(sqlite_err)?);
                }
                list
            };
            for (old_id, mod_raw, sk) in &existing_mirrors {
                deactivate_record(tx, old_id, "retired", Some(&new_id), &now)?;
                delete_fts_entry_by_id(tx, old_id)?;
                delete_vector(tx, old_id)?;
                evict_vec_ids.push(old_id.clone());
                tx.execute(
                    "UPDATE conflict_queue SET status = 'dismissed', resolved_at = ?1 \
                     WHERE status = 'open' \
                       AND (existing_record_id = ?2 OR proposed_record_id = ?2)",
                    params![now, old_id],
                )
                .map_err(sqlite_err)?;
                tx.execute(
                    "UPDATE edges SET valid_until = ?1 \
                     WHERE rel_type = 'contradicts' AND valid_until IS NULL \
                       AND (src_id = ?2 OR dst_id = ?2)",
                    params![now, old_id],
                )
                .map_err(sqlite_err)?;
                let module = parse_module(mod_raw);
                if !affected_modules.contains(&module) {
                    affected_modules.push(module);
                }
                touched_scopes.insert(sk.clone());
            }

            // 2. Insert the single canonical verified/protected CompanionBoss mirror.
            upsert_record(tx, &new_record)?;
            tx.execute(
                "UPDATE records \
                 SET source_origin = 'companion_boss', \
                     evidence_ref = ?1, \
                     evidence_state = 'verified', \
                     vault_tier = 'verified', \
                     protected = 1, \
                     lifecycle_state = 'active', \
                     redirect_to = NULL \
                 WHERE id = ?2",
                params![evidence_ref, new_id],
            )
            .map_err(sqlite_err)?;
            let new_scope_key: String = tx
                .query_row(
                    "SELECT scope_key FROM records WHERE id = ?1",
                    params![new_id],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            touched_scopes.insert(new_scope_key);

            bump_scopes_record_gen(tx, &touched_scopes, &now)?;
            let wid_hints = if bound.worktree_id.is_empty() {
                Vec::new()
            } else {
                vec![bound.worktree_id.clone()]
            };
            let proj = PendingProjection {
                slug: bound.slug.clone(),
                project_root: bound.canonical_root_str.clone(),
                modules: affected_modules,
                worktree_id: bound.worktree_id.clone(),
                deleted_worktree_hints: wid_hints,
                updated_at: now.clone(),
            };
            Self::record_pending_projection_in_tx(tx, &proj)?;
            projection_opt = Some(proj);
            Ok(())
        })?;

        self.evict_vector_index(&evict_vec_ids);
        if let Some(proj) = projection_opt
            && self
                .publish_projection_after_commit(db.conn(), &proj)
                .is_err()
        {
            // Pending outbox projection remains durable in SQLite for the next flush.
        }
        Ok(new_id)
    }

    fn list_active_records_inner(
        &self,
        identity: &VerifiedProjectIdentity,
        limit: usize,
    ) -> T3Result<(Vec<MemoryRecord>, i64)> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        let conn = db.conn();
        let record_gen = sum_scope_record_gen(conn, &bound.slug, &bound.worktree_id)?;
        let owners = assert_project_rows_bound(
            conn,
            &bound.slug,
            &bound.worktree_id,
            &bound.canonical_root,
        )?;
        if owners.is_empty() {
            return Ok((Vec::new(), record_gen));
        }
        let source = read_source(conn)?;
        // The pre-engineering `memories` fallback exposes no lifecycle
        // column; every current source (RECORD_SOURCE / joined view) already
        // excludes deleted rows and supports the explicit active filter.
        let lifecycle_clause = if source == "memories" {
            ""
        } else {
            " AND lifecycle_state = 'active' AND vault_tier = 'verified'"
        };
        let placeholders = vec!["?"; owners.len()].join(",");
        let sql = format!(
            "SELECT {MEMORY_SELECT_COLS} FROM {source} \
             WHERE project_slug = ? \
               AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = '' \
                    OR (memory_scope = 'worktree' AND worktree_id = ?)) \
               AND project_root IN ({placeholders}){lifecycle_clause} \
             ORDER BY updated_at DESC, id ASC LIMIT ?"
        );
        let mut vals: Vec<SqlValue> = Vec::with_capacity(owners.len() + 3);
        vals.push(SqlValue::Text(bound.slug.clone()));
        vals.push(SqlValue::Text(bound.worktree_id));
        for owner in &owners {
            vals.push(SqlValue::Text(owner.clone()));
        }
        vals.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(30)));
        let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals), row_to_record)
            .map_err(sqlite_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sqlite_err)?);
        }
        drop(stmt);
        crate::schema::engineering::hydrate(conn, &mut out)?;
        Ok((out, record_gen))
    }

    /// Returns `record_id -> current_rev_id` for every visible active record,
    /// captured read-only for Pass B preview snapshots.
    pub fn active_record_revisions_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
    ) -> T3Result<HashMap<String, String>> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        let conn = db.conn();
        let mut out = HashMap::new();
        if !conn.table_exists(None, "records").map_err(sqlite_err)?
            || !conn
                .column_exists(None, "records", "current_rev_id")
                .map_err(sqlite_err)?
        {
            return Ok(out);
        }
        let has_tier = conn
            .column_exists(None, "records", "vault_tier")
            .map_err(sqlite_err)?;
        let tier_clause = if has_tier {
            " AND vault_tier = 'verified'"
        } else {
            ""
        };
        let keys = visible_scope_keys(&bound.slug, &bound.worktree_id);
        let placeholders = vec!["?"; keys.len()].join(",");
        let sql = format!(
            "SELECT id, COALESCE(current_rev_id, '') FROM records \
             WHERE scope_key IN ({placeholders}) AND NOT deleted \
               AND lifecycle_state = 'active'{tier_clause}"
        );
        let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(keys.into_iter().map(SqlValue::Text)),
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .map_err(sqlite_err)?;
        for row in rows {
            let (id, rev) = row.map_err(sqlite_err)?;
            out.insert(id, rev);
        }
        Ok(out)
    }

    /// Atomically applies a user-confirmed Pass B preview batch.
    ///
    /// The whole batch is one `BEGIN IMMEDIATE` transaction: any snapshot
    /// drift (`STALE_PREVIEW`) or protected-record violation
    /// (`PROTECTED_RECORD_REJECTED`) rolls back every proposal with zero
    /// writes. Protection is re-derived from Vault A rows inside the
    /// transaction; the caller-supplied `protected` flag is ignored.
    pub fn apply_pass_b_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &PassBApplyRequest,
    ) -> T3Result<PassBApplyResult> {
        self.require_writable()?;
        if req.proposals.is_empty() {
            return Err(T3Error::Protocol(
                "passB proposals must not be empty".to_owned(),
            ));
        }
        let mut seen_proposal_ids: HashSet<&str> = HashSet::new();
        let mut seen_targets: HashSet<&str> = HashSet::new();
        for proposal in &req.proposals {
            if proposal.proposal_id.trim().is_empty() {
                return Err(T3Error::Protocol(
                    "passB proposal_id must not be empty".to_owned(),
                ));
            }
            if !seen_proposal_ids.insert(proposal.proposal_id.as_str()) {
                return Err(T3Error::Protocol(
                    "passB proposals have duplicate proposal_id values".to_owned(),
                ));
            }
            if proposal.target_ids.is_empty()
                || !proposal.kind.valid_target_count(proposal.target_ids.len())
            {
                return Err(T3Error::Protocol(format!(
                    "passB {} proposal has an invalid target count",
                    proposal.kind.kind_name()
                )));
            }
            for target in &proposal.target_ids {
                if target.trim().is_empty() || !seen_targets.insert(target.as_str()) {
                    return Err(T3Error::Protocol(
                        "passB proposals have empty or overlapping target_ids".to_owned(),
                    ));
                }
            }
            let merged = proposal
                .merged_content
                .as_deref()
                .map(str::trim)
                .unwrap_or("");
            if proposal.kind == PassBKind::Merge && merged.is_empty() {
                return Err(T3Error::Protocol(
                    "passB merge proposal requires mergedContent".to_owned(),
                ));
            }
            if !merged.is_empty() && contains_secret(merged) {
                return Err(T3Error::SecretDetected {
                    context: SECRET_ERROR.to_owned(),
                });
            }
        }

        let bound = self.bind_from_verified_identity(identity, None)?;
        let _locks = self.acquire_write_locks()?;
        let _sync_report = self.sync_under_lock(&bound)?;
        let db = self.lock_db()?;
        let now = now_iso();
        let allowed_scopes: HashSet<String> = visible_scope_keys(&bound.slug, &bound.worktree_id)
            .into_iter()
            .collect();
        let mut evict_vec_ids: Vec<String> = Vec::new();
        let mut projection_opt: Option<PendingProjection> = None;

        let new_record_gen = run_in_immediate_tx(db.conn(), |tx| {
            let current_gen = sum_scope_record_gen(tx, &bound.slug, &bound.worktree_id)?;
            if current_gen != req.expected_record_gen {
                return Err(stale_preview());
            }

            // Load and snapshot-validate every touched record first; any
            // drift aborts the whole batch before a single write.
            let mut records: HashMap<String, MemoryRecord> = HashMap::new();
            let mut metas: HashMap<String, (String, String)> = HashMap::new();
            for proposal in &req.proposals {
                for target_id in &proposal.target_ids {
                    let meta: Option<(String, String, String, i64, String, String)> = tx
                        .query_row(
                            "SELECT legacy_module, scope_key, COALESCE(current_rev_id, ''), \
                                    deleted, lifecycle_state, COALESCE(vault_tier, '') \
                             FROM records WHERE id = ?1",
                            params![target_id],
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(sqlite_err)?;
                    let Some((mod_raw, scope_key, current_rev, deleted, lifecycle, vault_tier)) =
                        meta
                    else {
                        return Err(stale_preview());
                    };
                    if deleted != 0
                        || lifecycle != "active"
                        || vault_tier != "verified"
                        || !allowed_scopes.contains(&scope_key)
                    {
                        return Err(stale_preview());
                    }
                    if let Some(expected) = req.expected_revisions.get(target_id)
                        && expected != &current_rev
                    {
                        return Err(stale_preview());
                    }
                    let Some(loaded) =
                        get_scoped_record_by_id(tx, target_id, &bound.slug, &bound.worktree_id)?
                    else {
                        return Err(stale_preview());
                    };
                    // row_to_record alone leaves engineering spec fields
                    // (defect/governance/source_origin) empty; hydrate so the
                    // in-transaction protection checks see the real rows.
                    let mut hydrate_buf = vec![loaded];
                    crate::schema::engineering::hydrate(tx, &mut hydrate_buf)?;
                    let record = hydrate_buf.into_iter().next().ok_or_else(stale_preview)?;
                    if !row_project_matches(record.project_root.as_deref(), &bound.canonical_root) {
                        return Err(stale_preview());
                    }
                    records.insert(target_id.clone(), record);
                    metas.insert(target_id.clone(), (mod_raw, scope_key));
                }
            }

            let mut affected_modules: Vec<MemoryModule> = Vec::new();
            let mut touched_scopes: HashSet<String> = HashSet::new();
            let mut dead_ids: Vec<String> = Vec::new();

            for proposal in &req.proposals {
                let targets = &proposal.target_ids;
                // Enforce strict same-scope isolation within every Pass B
                // proposal: a linked worktree may never supersede or merge
                // across `shared` vs `worktree` scopes.
                let first_scope = metas.get(&targets[0]).ok_or_else(stale_preview)?.1.as_str();
                if targets[1..].iter().any(|tid| {
                    metas
                        .get(tid)
                        .is_none_or(|meta| meta.1.as_str() != first_scope)
                }) {
                    return Err(T3Error::InvalidProjectScope(
                        "CROSS_SCOPE_REJECTED".to_owned(),
                    ));
                }
                match proposal.kind {
                    PassBKind::Retire => {
                        let dead_id = &targets[0];
                        let record = records.get(dead_id).ok_or_else(stale_preview)?;
                        if is_boss_or_protected(record) || is_defect_or_release_governed(record) {
                            return Err(protected_rejected());
                        }
                        deactivate_record(tx, dead_id, "retired", None, &now)?;
                        delete_fts_entry_by_id(tx, dead_id)?;
                        delete_vector(tx, dead_id)?;
                        evict_vec_ids.push(dead_id.clone());
                        dead_ids.push(dead_id.clone());
                        if let Some(meta) = metas.get(dead_id) {
                            touch_scope(&mut affected_modules, &mut touched_scopes, meta);
                        }
                    }
                    PassBKind::Supersede => {
                        let keeper_id = &targets[0];
                        let dead_id = &targets[1];
                        let record = records.get(dead_id).ok_or_else(stale_preview)?;
                        if is_boss_or_protected(record) || is_defect_or_release_governed(record) {
                            return Err(protected_rejected());
                        }
                        deactivate_record(tx, dead_id, "superseded", Some(keeper_id), &now)?;
                        supersedes_edge(tx, keeper_id, dead_id, &now)?;
                        delete_fts_entry_by_id(tx, dead_id)?;
                        delete_vector(tx, dead_id)?;
                        evict_vec_ids.push(dead_id.clone());
                        dead_ids.push(dead_id.clone());
                        if let Some(meta) = metas.get(dead_id) {
                            touch_scope(&mut affected_modules, &mut touched_scopes, meta);
                        }
                    }
                    PassBKind::Merge => {
                        let keeper_id = &targets[0];
                        let keeper = records.get(keeper_id).ok_or_else(stale_preview)?;
                        // Never overwrite an unresolved/release-blocking defect
                        // body or a Companion-owned boss boundary mirror via Pass B
                        // (reconcile owns `companion-boundary:*` mirrors and would
                        // otherwise retire the merged row and orphan `redirect_to`).
                        if is_defect_or_release_governed(keeper)
                            || is_companion_boundary_mirror(keeper)
                        {
                            return Err(protected_rejected());
                        }
                        for secondary_id in &targets[1..] {
                            let record = records.get(secondary_id).ok_or_else(stale_preview)?;
                            if is_boss_or_protected(record) || is_defect_or_release_governed(record)
                            {
                                return Err(protected_rejected());
                            }
                        }
                        let merged_text = proposal
                            .merged_content
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("");
                        let keep_verified =
                            keeper.spec.evidence_state == Some(EvidenceState::Verified);
                        let mut updated = keeper.clone();
                        updated.history = archive_revision(keeper, Some("pass_b_merge"));
                        updated.content = merged_text.to_owned();
                        updated.version = keeper.version.max(1).saturating_add(1);
                        updated.updated_at = now.clone();
                        updated.content_hash = Some(content_hash_for(merged_text));
                        upsert_record(tx, &updated)?;
                        tx.execute(
                            "UPDATE records SET lifecycle_state = 'active', \
                             redirect_to = NULL WHERE id = ?1",
                            params![keeper_id],
                        )
                        .map_err(sqlite_err)?;
                        if keep_verified {
                            tx.execute(
                                "UPDATE records SET evidence_state = 'verified', \
                                 vault_tier = 'verified' WHERE id = ?1",
                                params![keeper_id],
                            )
                            .map_err(sqlite_err)?;
                        }
                        delete_vector(tx, keeper_id)?;
                        evict_vec_ids.push(keeper_id.clone());
                        if let Some(meta) = metas.get(keeper_id) {
                            touch_scope(&mut affected_modules, &mut touched_scopes, meta);
                        }
                        for secondary_id in &targets[1..] {
                            deactivate_record(
                                tx,
                                secondary_id,
                                "superseded",
                                Some(keeper_id),
                                &now,
                            )?;
                            supersedes_edge(tx, keeper_id, secondary_id, &now)?;
                            delete_fts_entry_by_id(tx, secondary_id)?;
                            delete_vector(tx, secondary_id)?;
                            evict_vec_ids.push(secondary_id.clone());
                            dead_ids.push(secondary_id.clone());
                            if let Some(meta) = metas.get(secondary_id) {
                                touch_scope(&mut affected_modules, &mut touched_scopes, meta);
                            }
                        }
                    }
                    PassBKind::ResolveConflict => {
                        let existing_id = &targets[0];
                        let proposed_id = &targets[1];
                        // The deactivated side may never be a boss-protected
                        // row or an unresolved/release-blocking defect, and a
                        // defect-governed existing row may never have its body
                        // overwritten through Pass B.
                        let existing_record = records.get(existing_id).ok_or_else(stale_preview)?;
                        let proposed_record = records.get(proposed_id).ok_or_else(stale_preview)?;
                        if is_boss_or_protected(proposed_record)
                            || is_defect_or_release_governed(proposed_record)
                            || is_defect_or_release_governed(existing_record)
                        {
                            return Err(protected_rejected());
                        }
                        let scope_placeholders = vec!["?"; allowed_scopes.len()].join(",");
                        let conflict_sql = format!(
                            "SELECT id FROM conflict_queue \
                             WHERE status = 'open' \
                               AND scope_key IN ({scope_placeholders}) \
                               AND existing_record_id = ? AND proposed_record_id = ? \
                             ORDER BY created_at ASC, id ASC LIMIT 1"
                        );
                        let mut conflict_vals: Vec<SqlValue> = allowed_scopes
                            .iter()
                            .map(|sk| SqlValue::Text(sk.clone()))
                            .collect();
                        conflict_vals.push(SqlValue::Text(existing_id.clone()));
                        conflict_vals.push(SqlValue::Text(proposed_id.clone()));
                        let conflict_id: Option<String> = tx
                            .query_row(
                                &conflict_sql,
                                rusqlite::params_from_iter(conflict_vals),
                                |r| r.get(0),
                            )
                            .optional()
                            .map_err(sqlite_err)?;
                        let Some(conflict_id) = conflict_id else {
                            return Err(stale_preview());
                        };
                        let merged_text = proposal
                            .merged_content
                            .as_deref()
                            .map(str::trim)
                            .filter(|t| !t.is_empty());
                        if merged_text.is_some() && is_companion_boundary_mirror(existing_record) {
                            return Err(protected_rejected());
                        }
                        let status = if let Some(text) = merged_text {
                            let existing = records.get(existing_id).ok_or_else(stale_preview)?;
                            let keep_verified =
                                existing.spec.evidence_state == Some(EvidenceState::Verified);
                            let mut updated = existing.clone();
                            updated.history = archive_revision(existing, Some("pass_b_merge"));
                            updated.content = text.to_owned();
                            updated.version = existing.version.max(1).saturating_add(1);
                            updated.updated_at = now.clone();
                            updated.content_hash = Some(content_hash_for(text));
                            upsert_record(tx, &updated)?;
                            tx.execute(
                                "UPDATE records SET lifecycle_state = 'active', \
                                 redirect_to = NULL WHERE id = ?1",
                                params![existing_id],
                            )
                            .map_err(sqlite_err)?;
                            if keep_verified {
                                tx.execute(
                                    "UPDATE records SET evidence_state = 'verified', \
                                     vault_tier = 'verified' WHERE id = ?1",
                                    params![existing_id],
                                )
                                .map_err(sqlite_err)?;
                            }
                            delete_vector(tx, existing_id)?;
                            evict_vec_ids.push(existing_id.clone());
                            if let Some(meta) = metas.get(existing_id) {
                                touch_scope(&mut affected_modules, &mut touched_scopes, meta);
                            }
                            deactivate_record(
                                tx,
                                proposed_id,
                                "superseded",
                                Some(existing_id),
                                &now,
                            )?;
                            supersedes_edge(tx, existing_id, proposed_id, &now)?;
                            "resolved_merged"
                        } else {
                            deactivate_record(tx, proposed_id, "retired", Some(existing_id), &now)?;
                            "resolved_keep_old"
                        };
                        delete_fts_entry_by_id(tx, proposed_id)?;
                        delete_vector(tx, proposed_id)?;
                        evict_vec_ids.push(proposed_id.clone());
                        dead_ids.push(proposed_id.clone());
                        if let Some(meta) = metas.get(proposed_id) {
                            touch_scope(&mut affected_modules, &mut touched_scopes, meta);
                        }
                        tx.execute(
                            "UPDATE conflict_queue SET status = ?1, resolved_at = ?2 \
                             WHERE id = ?3",
                            params![status, now, conflict_id],
                        )
                        .map_err(sqlite_err)?;
                        tx.execute(
                            "UPDATE edges SET valid_until = ?1 \
                             WHERE rel_type = 'contradicts' AND valid_until IS NULL \
                               AND ((src_id = ?2 AND dst_id = ?3) \
                                    OR (src_id = ?3 AND dst_id = ?2))",
                            params![now, existing_id, proposed_id],
                        )
                        .map_err(sqlite_err)?;
                    }
                }
            }

            // Cascade-dismiss every other open conflict referencing a record
            // this batch just deactivated (the just-resolved row above is no
            // longer `open`, so it is naturally excluded).
            for dead_id in &dead_ids {
                tx.execute(
                    "UPDATE conflict_queue SET status = 'dismissed', resolved_at = ?1 \
                     WHERE status = 'open' \
                       AND (existing_record_id = ?2 OR proposed_record_id = ?2)",
                    params![now, dead_id],
                )
                .map_err(sqlite_err)?;
                tx.execute(
                    "UPDATE edges SET valid_until = ?1 \
                     WHERE rel_type = 'contradicts' AND valid_until IS NULL \
                       AND (src_id = ?2 OR dst_id = ?2)",
                    params![now, dead_id],
                )
                .map_err(sqlite_err)?;
            }

            if !touched_scopes.is_empty() {
                bump_scopes_record_gen(tx, &touched_scopes, &now)?;
            }
            if !affected_modules.is_empty() {
                let wid_hints = if bound.worktree_id.is_empty() {
                    Vec::new()
                } else {
                    vec![bound.worktree_id.clone()]
                };
                let proj = PendingProjection {
                    slug: bound.slug.clone(),
                    project_root: bound.canonical_root_str.clone(),
                    modules: affected_modules,
                    worktree_id: bound.worktree_id.clone(),
                    deleted_worktree_hints: wid_hints,
                    updated_at: now.clone(),
                };
                Self::record_pending_projection_in_tx(tx, &proj)?;
                projection_opt = Some(proj);
            }
            sum_scope_record_gen(tx, &bound.slug, &bound.worktree_id)
        })?;

        self.evict_vector_index(&evict_vec_ids);
        if let Some(proj) = projection_opt
            && self
                .publish_projection_after_commit(db.conn(), &proj)
                .is_err()
        {
            // Pending outbox projection remains durable in SQLite for the next flush.
        }

        Ok(PassBApplyResult {
            applied: req.proposals.len(),
            skipped: Vec::new(),
            new_record_gen,
        })
    }
}

impl PassBKind {
    const fn kind_name(self) -> &'static str {
        match self {
            Self::Supersede => "supersede",
            Self::Retire => "retire",
            Self::Merge => "merge",
            Self::ResolveConflict => "resolve_conflict",
        }
    }
}

/// Scope key for a bound project identity (shared with Pass A state rows).
#[cfg(test)]
#[must_use]
pub fn pass_b_scope_key(identity: &VerifiedProjectIdentity) -> String {
    let worktree_id = identity.worktree().worktree_id.clone();
    super::dream::scope_key_for_project(identity.canonical_slug(), &worktree_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::tests_harness::{TestEnv, base_save};
    use t3_protocol::memory::{
        DefectSeverity, DefectState, EvidenceState, MemoryModule, RecordSpec, SourceOrigin,
        VaultTier,
    };

    fn save_plain(
        vault: &MemoryVault,
        id: &VerifiedProjectIdentity,
        env: &TestEnv,
        title: &str,
        content: &str,
    ) -> T3Result<String> {
        let req = base_save(&env.primary_repo, title, content);
        let saved = vault.save_with_identity_and_options(
            id,
            &req,
            crate::SaveOptions { auto_evolve: false },
        )?;
        saved
            .item
            .map(|item| item.id)
            .ok_or_else(|| T3Error::Other("missing saved record".into()))
    }

    fn save_boss(
        vault: &MemoryVault,
        id: &VerifiedProjectIdentity,
        env: &TestEnv,
        title: &str,
        content: &str,
    ) -> T3Result<String> {
        let mut req = base_save(&env.primary_repo, title, content);
        req.tags = vec!["pinned".to_owned(), "core".to_owned()];
        req.spec = RecordSpec {
            source_origin: Some(SourceOrigin::CompanionBoss),
            ..RecordSpec::default()
        };
        let saved = vault.save_with_identity_and_options(
            id,
            &req,
            crate::SaveOptions { auto_evolve: false },
        )?;
        saved
            .item
            .map(|item| item.id)
            .ok_or_else(|| T3Error::Other("missing boss record".into()))
    }

    fn save_defect(
        vault: &MemoryVault,
        id: &VerifiedProjectIdentity,
        env: &TestEnv,
        title: &str,
        content: &str,
    ) -> T3Result<String> {
        let mut req = base_save(&env.primary_repo, title, content);
        req.module = Some(MemoryModule::Pitfalls);
        req.spec = RecordSpec {
            defect_state: Some(DefectState::Open),
            severity: Some(DefectSeverity::Critical),
            release_blocker: Some(true),
            ..RecordSpec::default()
        };
        let saved = vault.save_with_identity_and_options(
            id,
            &req,
            crate::SaveOptions { auto_evolve: false },
        )?;
        saved
            .item
            .map(|item| item.id)
            .ok_or_else(|| T3Error::Other("missing defect record".into()))
    }

    fn proposal(
        proposal_id: &str,
        kind: PassBKind,
        target_ids: &[&str],
        merged_content: Option<&str>,
    ) -> PassBProposal {
        PassBProposal {
            proposal_id: proposal_id.to_owned(),
            kind,
            target_ids: target_ids.iter().map(|t| (*t).to_owned()).collect(),
            summary: format!("proposal {proposal_id}"),
            merged_content: merged_content.map(ToOwned::to_owned),
            reason: "unit test".to_owned(),
            protected: false,
        }
    }

    fn snapshot(
        vault: &MemoryVault,
        identity: &VerifiedProjectIdentity,
        ids: &[&str],
    ) -> T3Result<(i64, HashMap<String, String>)> {
        let (_, record_gen_snapshot) = vault.list_active_records_with_identity(identity, 30)?;
        let revisions = vault.active_record_revisions_with_identity(identity)?;
        let mut expected = HashMap::new();
        for id in ids {
            if let Some(rev) = revisions.get(*id) {
                expected.insert((*id).to_owned(), rev.clone());
            }
        }
        Ok((record_gen_snapshot, expected))
    }

    fn raw_state(vault: &MemoryVault, record_id: &str) -> T3Result<(String, Option<String>)> {
        let db = vault.lock_db()?;
        let row = db
            .conn()
            .query_row(
                "SELECT lifecycle_state, redirect_to FROM records WHERE id = ?1",
                params![record_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .map_err(sqlite_err)?;
        Ok(row)
    }

    fn vector_count(vault: &MemoryVault, record_id: &str) -> T3Result<i64> {
        let db = vault.lock_db()?;
        let count: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM memory_vectors WHERE id = ?1",
                params![record_id],
                |r| r.get(0),
            )
            .map_err(sqlite_err)?;
        Ok(count)
    }

    fn seed_conflict(
        vault: &MemoryVault,
        identity: &VerifiedProjectIdentity,
        existing: &str,
        proposed: &str,
    ) -> T3Result<()> {
        let db = vault.lock_db()?;
        let scope_key = pass_b_scope_key(identity);
        db.conn().execute(
            "INSERT INTO conflict_queue \
             (id, scope_key, existing_record_id, proposed_record_id, conflict_reason, summary, status, created_at) \
             VALUES ('conf_passb_test', ?1, ?2, ?3, 'unit-test', 'pass b conflict', 'open', '2026-01-01T00:00:00Z') \
             ON CONFLICT(id) DO NOTHING",
            params![scope_key, existing, proposed],
        ).map_err(sqlite_err)?;
        Ok(())
    }

    #[test]
    fn pass_b_supersede_retire_and_merge_apply_atomically() -> T3Result<()> {
        let env = TestEnv::new("passb-apply");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let keeper_id = save_plain(
            &vault,
            &identity,
            &env,
            "Keeper rule alpha",
            "Keeper alpha body stays canonical.",
        )?;
        let dup_id = save_plain(
            &vault,
            &identity,
            &env,
            "Duplicate rule beta",
            "Duplicate beta body is fully covered.",
        )?;
        let solo_id = save_plain(
            &vault,
            &identity,
            &env,
            "Solo note gamma",
            "Solo gamma body should be retired.",
        )?;
        let merge_keeper = save_plain(
            &vault,
            &identity,
            &env,
            "Merge keeper delta",
            "Merge keeper original delta.",
        )?;
        let merge_second = save_plain(
            &vault,
            &identity,
            &env,
            "Merge second epsilon",
            "Merge second original epsilon.",
        )?;
        let (record_gen_snapshot, revisions) = snapshot(
            &vault,
            &identity,
            &[&keeper_id, &dup_id, &solo_id, &merge_keeper, &merge_second],
        )?;
        assert_eq!(revisions.len(), 5);

        let req = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions,
            proposals: vec![
                proposal("p-sup", PassBKind::Supersede, &[&keeper_id, &dup_id], None),
                proposal("p-ret", PassBKind::Retire, &[&solo_id], None),
                proposal(
                    "p-merge",
                    PassBKind::Merge,
                    &[&merge_keeper, &merge_second],
                    Some("Merged delta epsilon canonical body."),
                ),
            ],
        };
        let result = vault.apply_pass_b_with_identity(&identity, &req)?;
        assert_eq!(result.applied, 3);
        assert!(result.skipped.is_empty());
        assert!(result.new_record_gen > record_gen_snapshot);

        assert_eq!(
            raw_state(&vault, &dup_id)?,
            ("superseded".to_owned(), Some(keeper_id.clone()))
        );
        assert_eq!(raw_state(&vault, &solo_id)?.0, "retired");
        assert_eq!(
            raw_state(&vault, &merge_second)?,
            ("superseded".to_owned(), Some(merge_keeper.clone()))
        );
        assert_eq!(vector_count(&vault, &dup_id)?, 0);
        assert_eq!(vector_count(&vault, &solo_id)?, 0);
        assert_eq!(vector_count(&vault, &merge_second)?, 0);

        let db = vault.lock_db()?;
        let edge_count: i64 = db.conn().query_row(
            "SELECT COUNT(*) FROM edges WHERE src_id = ?1 AND dst_id = ?2 AND rel_type = 'supersedes' AND valid_until IS NULL",
            params![keeper_id, dup_id],
            |r| r.get(0),
        ).map_err(sqlite_err)?;
        assert_eq!(edge_count, 1);
        let pending: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM meta WHERE key LIKE 'pending_projection:%'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(-1);
        assert_eq!(pending, 0, "projection outbox must be flushed after commit");
        drop(db);

        let merged = {
            let db_guard = vault.lock_db()?;
            get_scoped_record_by_id(
                db_guard.conn(),
                &merge_keeper,
                identity.canonical_slug(),
                "",
            )?
        }
        .ok_or_else(|| T3Error::Other("keeper missing".into()))?;
        assert_eq!(merged.content, "Merged delta epsilon canonical body.");
        assert_eq!(merged.history.len(), 1);
        assert_eq!(merged.history[0].reason.as_deref(), Some("pass_b_merge"));

        let (active, _) = vault.list_active_records_with_identity(&identity, 30)?;
        let active_ids: HashSet<&str> = active.iter().map(|r| r.id.as_str()).collect();
        assert!(active_ids.contains(keeper_id.as_str()));
        assert!(active_ids.contains(merge_keeper.as_str()));
        assert!(!active_ids.contains(dup_id.as_str()));
        assert!(!active_ids.contains(solo_id.as_str()));
        assert!(!active_ids.contains(merge_second.as_str()));
        Ok(())
    }

    #[test]
    fn pass_b_resolve_conflict_merged_and_keep_old() -> T3Result<()> {
        let env = TestEnv::new("passb-resolve-merge");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let existing_id = save_plain(
            &vault,
            &identity,
            &env,
            "Conflict existing zeta",
            "Existing zeta body.",
        )?;
        let proposed_id = save_plain(
            &vault,
            &identity,
            &env,
            "Conflict proposed eta",
            "Proposed eta body.",
        )?;
        seed_conflict(&vault, &identity, &existing_id, &proposed_id)?;
        let (record_gen_snapshot, revisions) =
            snapshot(&vault, &identity, &[&existing_id, &proposed_id])?;
        let req = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions,
            proposals: vec![proposal(
                "p-res",
                PassBKind::ResolveConflict,
                &[&existing_id, &proposed_id],
                Some("Merged zeta eta resolution body."),
            )],
        };
        let result = vault.apply_pass_b_with_identity(&identity, &req)?;
        assert_eq!(result.applied, 1);
        assert_eq!(
            raw_state(&vault, &proposed_id)?,
            ("superseded".to_owned(), Some(existing_id.clone()))
        );
        let kept = {
            let db_guard = vault.lock_db()?;
            get_scoped_record_by_id(db_guard.conn(), &existing_id, identity.canonical_slug(), "")?
        }
        .ok_or_else(|| T3Error::Other("existing missing".into()))?;
        assert_eq!(kept.content, "Merged zeta eta resolution body.");
        let db = vault.lock_db()?;
        let status: String = db
            .conn()
            .query_row(
                "SELECT status FROM conflict_queue WHERE id = 'conf_passb_test'",
                [],
                |r| r.get(0),
            )
            .map_err(sqlite_err)?;
        assert_eq!(status, "resolved_merged");
        drop(db);

        // Keep-old variant in a fresh vault.
        let env2 = TestEnv::new("passb-resolve-keepold");
        let vault2 = MemoryVault::open_offline(&env2.vault_dir)?;
        let identity2 = VerifiedProjectIdentity::bind(&env2.primary_repo)?;
        let existing2 = save_plain(
            &vault2,
            &identity2,
            &env2,
            "Conflict existing theta",
            "Existing theta body.",
        )?;
        let proposed2 = save_plain(
            &vault2,
            &identity2,
            &env2,
            "Conflict proposed iota",
            "Proposed iota body.",
        )?;
        seed_conflict(&vault2, &identity2, &existing2, &proposed2)?;
        let (gen2, revisions2) = snapshot(&vault2, &identity2, &[&existing2, &proposed2])?;
        let req2 = PassBApplyRequest {
            expected_record_gen: gen2,
            expected_revisions: revisions2,
            proposals: vec![proposal(
                "p-keep",
                PassBKind::ResolveConflict,
                &[&existing2, &proposed2],
                None,
            )],
        };
        vault2.apply_pass_b_with_identity(&identity2, &req2)?;
        assert_eq!(raw_state(&vault2, &proposed2)?.0, "retired");
        let db2 = vault2.lock_db()?;
        let status2: String = db2
            .conn()
            .query_row(
                "SELECT status FROM conflict_queue WHERE id = 'conf_passb_test'",
                [],
                |r| r.get(0),
            )
            .map_err(sqlite_err)?;
        assert_eq!(status2, "resolved_keep_old");
        Ok(())
    }

    #[test]
    fn pass_b_stale_preview_rolls_back_entire_batch() -> T3Result<()> {
        let env = TestEnv::new("passb-stale");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let keeper_id = save_plain(
            &vault,
            &identity,
            &env,
            "Stale keeper kappa",
            "Stale keeper body.",
        )?;
        let dup_id = save_plain(
            &vault,
            &identity,
            &env,
            "Stale dup lambda",
            "Stale dup body.",
        )?;
        let (record_gen_snapshot, revisions) = snapshot(&vault, &identity, &[&keeper_id, &dup_id])?;

        // Revision drift only: corrupt one expected revision.
        let mut drifted = revisions.clone();
        drifted.insert(dup_id.clone(), "rev_drifted_unit_test".to_owned());
        let req = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: drifted,
            proposals: vec![proposal(
                "p-sup",
                PassBKind::Supersede,
                &[&keeper_id, &dup_id],
                None,
            )],
        };
        let err = vault
            .apply_pass_b_with_identity(&identity, &req)
            .expect_err("revision drift must fail");
        assert!(
            matches!(&err, T3Error::Protocol(msg) if msg == "STALE_PREVIEW"),
            "{err:?}"
        );
        assert_eq!(raw_state(&vault, &dup_id)?.0, "active");
        assert_eq!(raw_state(&vault, &keeper_id)?.0, "active");

        // Generation drift: snapshot taken, then a new record bumps the record_gen_snapshot.
        let extra_id = save_plain(&vault, &identity, &env, "Later record mu", "Later mu body.")?;
        assert!(!extra_id.is_empty());
        let req2 = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions,
            proposals: vec![proposal(
                "p-sup",
                PassBKind::Supersede,
                &[&keeper_id, &dup_id],
                None,
            )],
        };
        let err2 = vault
            .apply_pass_b_with_identity(&identity, &req2)
            .expect_err("generation drift must fail");
        assert!(
            matches!(&err2, T3Error::Protocol(msg) if msg == "STALE_PREVIEW"),
            "{err2:?}"
        );
        assert_eq!(raw_state(&vault, &dup_id)?.0, "active");
        Ok(())
    }

    #[test]
    fn pass_b_protected_and_defect_records_reject_whole_batch() -> T3Result<()> {
        let env = TestEnv::new("passb-protected");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let boss_id = save_boss(
            &vault,
            &identity,
            &env,
            "Boss protected rule",
            "Boss protected body must survive.",
        )?;
        let plain_id = save_plain(
            &vault,
            &identity,
            &env,
            "Plain keeper nu",
            "Plain keeper body.",
        )?;
        let defect_id = save_defect(
            &vault,
            &identity,
            &env,
            "Open defect xi",
            "Open defect body blocks release.",
        )?;
        let other_id = save_plain(
            &vault,
            &identity,
            &env,
            "Plain retire other",
            "Plain other body would retire.",
        )?;
        let (record_gen_snapshot, revisions) = snapshot(
            &vault,
            &identity,
            &[&boss_id, &plain_id, &defect_id, &other_id],
        )?;

        // Superseding a boss-protected record must reject the entire batch,
        // including the otherwise-valid retire proposal.
        let req = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions.clone(),
            proposals: vec![
                proposal("p-ret", PassBKind::Retire, &[&other_id], None),
                proposal("p-sup", PassBKind::Supersede, &[&plain_id, &boss_id], None),
            ],
        };
        let err = vault
            .apply_pass_b_with_identity(&identity, &req)
            .expect_err("protected supersede target must fail");
        assert!(
            matches!(&err, T3Error::Protocol(msg) if msg == "PROTECTED_RECORD_REJECTED"),
            "{err:?}"
        );
        assert_eq!(raw_state(&vault, &plain_id)?.0, "active");
        assert_eq!(raw_state(&vault, &other_id)?.0, "active");
        assert_eq!(raw_state(&vault, &boss_id)?.0, "active");

        // Retiring an open defect must reject.
        let req2 = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions,
            proposals: vec![proposal("p-def", PassBKind::Retire, &[&defect_id], None)],
        };
        let err2 = vault
            .apply_pass_b_with_identity(&identity, &req2)
            .expect_err("defect retire must fail");
        assert!(
            matches!(&err2, T3Error::Protocol(msg) if msg == "PROTECTED_RECORD_REJECTED"),
            "{err2:?}"
        );
        assert_eq!(raw_state(&vault, &defect_id)?.0, "active");

        // Merge into a protected keeper is allowed; covering a defect
        // secondary is not.
        let survivor = save_plain(
            &vault,
            &identity,
            &env,
            "Merge sacrifice omicron",
            "Sacrifice omicron body.",
        )?;
        let (gen2, revisions2) = snapshot(&vault, &identity, &[&boss_id, &survivor, &defect_id])?;
        let ok_req = PassBApplyRequest {
            expected_record_gen: gen2,
            expected_revisions: revisions2,
            proposals: vec![proposal(
                "p-merge-ok",
                PassBKind::Merge,
                &[&boss_id, &survivor],
                Some("Boss merged canonical body."),
            )],
        };
        let ok = vault.apply_pass_b_with_identity(&identity, &ok_req)?;
        assert_eq!(ok.applied, 1);
        assert_eq!(raw_state(&vault, &survivor)?.0, "superseded");

        let (gen3, revisions3) = snapshot(&vault, &identity, &[&plain_id, &defect_id])?;
        let bad_req = PassBApplyRequest {
            expected_record_gen: gen3,
            expected_revisions: revisions3,
            proposals: vec![proposal(
                "p-merge-bad",
                PassBKind::Merge,
                &[&plain_id, &defect_id],
                Some("Defect covering merged body."),
            )],
        };
        let err3 = vault
            .apply_pass_b_with_identity(&identity, &bad_req)
            .expect_err("defect merge secondary must fail");
        assert!(
            matches!(&err3, T3Error::Protocol(msg) if msg == "PROTECTED_RECORD_REJECTED"),
            "{err3:?}"
        );
        assert_eq!(raw_state(&vault, &defect_id)?.0, "active");
        Ok(())
    }

    #[test]
    fn pass_b_overlap_secret_and_shape_rejections_write_nothing() -> T3Result<()> {
        let env = TestEnv::new("passb-overlap");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let a_id = save_plain(
            &vault,
            &identity,
            &env,
            "Overlap keeper pi",
            "Overlap keeper body.",
        )?;
        let b_id = save_plain(
            &vault,
            &identity,
            &env,
            "Overlap second rho",
            "Overlap second body.",
        )?;
        let c_id = save_plain(
            &vault,
            &identity,
            &env,
            "Overlap third sigma",
            "Overlap third body.",
        )?;
        let (record_gen_snapshot, revisions) = snapshot(&vault, &identity, &[&a_id, &b_id, &c_id])?;

        let overlap = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions.clone(),
            proposals: vec![
                proposal("p-1", PassBKind::Supersede, &[&a_id, &b_id], None),
                proposal("p-2", PassBKind::Retire, &[&b_id], None),
            ],
        };
        assert!(
            vault
                .apply_pass_b_with_identity(&identity, &overlap)
                .is_err()
        );
        assert_eq!(raw_state(&vault, &b_id)?.0, "active");

        let synthetic_secret_body =
            ["merged body api", "_key=proj-internal-codename-7742 end"].concat();
        let secret = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions.clone(),
            proposals: vec![proposal(
                "p-3",
                PassBKind::Merge,
                &[&a_id, &c_id],
                Some(&synthetic_secret_body),
            )],
        };
        let secret_err = vault
            .apply_pass_b_with_identity(&identity, &secret)
            .expect_err("secret merged content must fail");
        assert!(
            matches!(secret_err, T3Error::SecretDetected { .. }),
            "{secret_err:?}"
        );
        assert_eq!(raw_state(&vault, &c_id)?.0, "active");

        let empty_targets = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions.clone(),
            proposals: vec![proposal("p-4", PassBKind::Retire, &[], None)],
        };
        assert!(
            vault
                .apply_pass_b_with_identity(&identity, &empty_targets)
                .is_err()
        );

        let empty_batch = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions,
            proposals: Vec::new(),
        };
        assert!(
            vault
                .apply_pass_b_with_identity(&identity, &empty_batch)
                .is_err()
        );
        assert_eq!(raw_state(&vault, &a_id)?.0, "active");
        Ok(())
    }
    fn save_candidate(
        vault: &MemoryVault,
        id: &VerifiedProjectIdentity,
        env: &TestEnv,
        title: &str,
        content: &str,
    ) -> T3Result<String> {
        let mut req = base_save(&env.primary_repo, title, content);
        req.spec = RecordSpec {
            source_origin: Some(SourceOrigin::CompanionBoss),
            vault_tier: Some(VaultTier::Candidate),
            evidence_state: Some(EvidenceState::Unverified),
            evidence_ref: Some("companion-boundary:b-cand".to_owned()),
            ..RecordSpec::default()
        };
        let saved = vault.save_with_identity_and_options(
            id,
            &req,
            crate::SaveOptions { auto_evolve: false },
        )?;
        saved
            .item
            .map(|item| item.id)
            .ok_or_else(|| T3Error::Other("missing candidate record".into()))
    }

    fn save_verified_evidence(
        vault: &MemoryVault,
        id: &VerifiedProjectIdentity,
        env: &TestEnv,
        title: &str,
        content: &str,
    ) -> T3Result<String> {
        let mut req = base_save(&env.primary_repo, title, content);
        req.spec = RecordSpec {
            evidence_state: Some(EvidenceState::Verified),
            vault_tier: Some(VaultTier::Verified),
            ..RecordSpec::default()
        };
        let saved = vault.save_with_identity_and_options(
            id,
            &req,
            crate::SaveOptions { auto_evolve: false },
        )?;
        saved
            .item
            .map(|item| item.id)
            .ok_or_else(|| T3Error::Other("missing verified record".into()))
    }

    fn raw_evidence_state(
        vault: &MemoryVault,
        record_id: &str,
    ) -> T3Result<(Option<String>, Option<String>)> {
        let db = vault.lock_db()?;
        let row = db
            .conn()
            .query_row(
                "SELECT evidence_state, vault_tier FROM records WHERE id = ?1",
                params![record_id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                    ))
                },
            )
            .map_err(sqlite_err)?;
        Ok(row)
    }

    fn conflict_status(vault: &MemoryVault) -> T3Result<String> {
        let db = vault.lock_db()?;
        let status: String = db
            .conn()
            .query_row(
                "SELECT status FROM conflict_queue WHERE id = 'conf_passb_test'",
                [],
                |r| r.get(0),
            )
            .map_err(sqlite_err)?;
        Ok(status)
    }

    #[test]
    fn pass_b_resolve_conflict_direction_and_protection() -> T3Result<()> {
        // (a) Proposed side is a boss-protected rule: deactivating it via
        // ResolveConflict must reject the whole batch with zero writes.
        let env = TestEnv::new("passb-resolve-boss");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let existing_id = save_plain(
            &vault,
            &identity,
            &env,
            "Resolve existing plain tau",
            "Existing plain tau body.",
        )?;
        let boss_id = save_boss(
            &vault,
            &identity,
            &env,
            "Resolve proposed boss upsilon",
            "Boss upsilon body must survive.",
        )?;
        seed_conflict(&vault, &identity, &existing_id, &boss_id)?;
        let (record_gen_snapshot, revisions) =
            snapshot(&vault, &identity, &[&existing_id, &boss_id])?;
        let req = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions,
            proposals: vec![proposal(
                "p-res-boss",
                PassBKind::ResolveConflict,
                &[&existing_id, &boss_id],
                Some("Merged tau upsilon body."),
            )],
        };
        let err = vault
            .apply_pass_b_with_identity(&identity, &req)
            .expect_err("boss proposed side must reject");
        assert!(
            matches!(&err, T3Error::Protocol(msg) if msg == "PROTECTED_RECORD_REJECTED"),
            "{err:?}"
        );
        assert_eq!(raw_state(&vault, &boss_id)?.0, "active");
        assert_eq!(raw_state(&vault, &existing_id)?.0, "active");
        assert_eq!(conflict_status(&vault)?, "open");

        // (b) Existing side is an open release-blocking defect: merged
        // overwrite of its body must reject with zero writes.
        let env2 = TestEnv::new("passb-resolve-defect");
        let vault2 = MemoryVault::open_offline(&env2.vault_dir)?;
        let identity2 = VerifiedProjectIdentity::bind(&env2.primary_repo)?;
        let defect_id = save_defect(
            &vault2,
            &identity2,
            &env2,
            "Resolve existing defect phi",
            "Open defect phi body blocks release.",
        )?;
        let plain_id = save_plain(
            &vault2,
            &identity2,
            &env2,
            "Resolve proposed plain chi",
            "Proposed plain chi body.",
        )?;
        seed_conflict(&vault2, &identity2, &defect_id, &plain_id)?;
        let (gen2, revisions2) = snapshot(&vault2, &identity2, &[&defect_id, &plain_id])?;
        let req2 = PassBApplyRequest {
            expected_record_gen: gen2,
            expected_revisions: revisions2,
            proposals: vec![proposal(
                "p-res-defect",
                PassBKind::ResolveConflict,
                &[&defect_id, &plain_id],
                Some("Merged phi chi overwrite body."),
            )],
        };
        let err2 = vault2
            .apply_pass_b_with_identity(&identity2, &req2)
            .expect_err("defect existing side must reject");
        assert!(
            matches!(&err2, T3Error::Protocol(msg) if msg == "PROTECTED_RECORD_REJECTED"),
            "{err2:?}"
        );
        assert_eq!(raw_state(&vault2, &defect_id)?.0, "active");
        assert_eq!(raw_state(&vault2, &plain_id)?.0, "active");
        assert_eq!(conflict_status(&vault2)?, "open");

        // (c) Reversed target order does not match the queued direction:
        // strict existing->proposed matching must report STALE_PREVIEW.
        let env3 = TestEnv::new("passb-resolve-direction");
        let vault3 = MemoryVault::open_offline(&env3.vault_dir)?;
        let identity3 = VerifiedProjectIdentity::bind(&env3.primary_repo)?;
        let first_id = save_plain(
            &vault3,
            &identity3,
            &env3,
            "Direction first psi",
            "Direction first psi body.",
        )?;
        let second_id = save_plain(
            &vault3,
            &identity3,
            &env3,
            "Direction second omega",
            "Direction second omega body.",
        )?;
        seed_conflict(&vault3, &identity3, &first_id, &second_id)?;
        let (gen3, revisions3) = snapshot(&vault3, &identity3, &[&first_id, &second_id])?;
        let req3 = PassBApplyRequest {
            expected_record_gen: gen3,
            expected_revisions: revisions3,
            proposals: vec![proposal(
                "p-res-rev",
                PassBKind::ResolveConflict,
                &[&second_id, &first_id],
                Some("Reversed direction merged body."),
            )],
        };
        let err3 = vault3
            .apply_pass_b_with_identity(&identity3, &req3)
            .expect_err("reversed direction must reject");
        assert!(
            matches!(&err3, T3Error::Protocol(msg) if msg == "STALE_PREVIEW"),
            "{err3:?}"
        );
        assert_eq!(raw_state(&vault3, &first_id)?.0, "active");
        assert_eq!(raw_state(&vault3, &second_id)?.0, "active");
        assert_eq!(conflict_status(&vault3)?, "open");
        Ok(())
    }

    #[test]
    fn pass_b_candidate_tier_isolated_from_preview_and_apply() -> T3Result<()> {
        let env = TestEnv::new("passb-candidate");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let keeper_id = save_plain(
            &vault,
            &identity,
            &env,
            "Candidate keeper alpha",
            "Candidate keeper body.",
        )?;
        let dup_id = save_plain(
            &vault,
            &identity,
            &env,
            "Candidate dup beta",
            "Candidate dup body.",
        )?;
        let candidate_id = save_candidate(
            &vault,
            &identity,
            &env,
            "Candidate pending gamma",
            "Candidate pending body.",
        )?;

        let (active, _) = vault.list_active_records_with_identity(&identity, 30)?;
        let active_ids: HashSet<&str> = active.iter().map(|r| r.id.as_str()).collect();
        assert!(active_ids.contains(keeper_id.as_str()));
        assert!(active_ids.contains(dup_id.as_str()));
        assert!(
            !active_ids.contains(candidate_id.as_str()),
            "candidate tier record must not enter the Pass B preview list"
        );
        let revisions = vault.active_record_revisions_with_identity(&identity)?;
        assert!(revisions.contains_key(&keeper_id));
        assert!(
            !revisions.contains_key(&candidate_id),
            "candidate tier record must not enter the revision snapshot"
        );

        let (record_gen_snapshot, expected) = snapshot(&vault, &identity, &[&keeper_id, &dup_id])?;
        for (label, proposal) in [
            (
                "retire",
                proposal("p-cand-ret", PassBKind::Retire, &[&candidate_id], None),
            ),
            (
                "supersede-dead",
                proposal(
                    "p-cand-sup",
                    PassBKind::Supersede,
                    &[&keeper_id, &candidate_id],
                    None,
                ),
            ),
            (
                "merge-keeper",
                proposal(
                    "p-cand-mk",
                    PassBKind::Merge,
                    &[&candidate_id, &dup_id],
                    Some("Candidate keeper merged body."),
                ),
            ),
            (
                "merge-secondary",
                proposal(
                    "p-cand-ms",
                    PassBKind::Merge,
                    &[&keeper_id, &candidate_id],
                    Some("Candidate secondary merged body."),
                ),
            ),
        ] {
            let req = PassBApplyRequest {
                expected_record_gen: record_gen_snapshot,
                expected_revisions: expected.clone(),
                proposals: vec![proposal],
            };
            let err = vault
                .apply_pass_b_with_identity(&identity, &req)
                .expect_err("candidate target must reject");
            assert!(
                matches!(&err, T3Error::Protocol(msg) if msg == "STALE_PREVIEW"),
                "{label}: {err:?}"
            );
            assert_eq!(raw_state(&vault, &candidate_id)?.0, "active", "{label}");
            assert_eq!(raw_state(&vault, &keeper_id)?.0, "active", "{label}");
            assert_eq!(raw_state(&vault, &dup_id)?.0, "active", "{label}");
        }
        Ok(())
    }

    #[test]
    fn pass_b_merge_preserves_verified_evidence_state() -> T3Result<()> {
        let env = TestEnv::new("passb-evidence-merge");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let keeper_id = save_verified_evidence(
            &vault,
            &identity,
            &env,
            "Verified keeper delta",
            "Verified keeper original body.",
        )?;
        let second_id = save_plain(
            &vault,
            &identity,
            &env,
            "Verified second epsilon",
            "Verified second original body.",
        )?;
        let (record_gen_snapshot, revisions) =
            snapshot(&vault, &identity, &[&keeper_id, &second_id])?;
        let req = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions: revisions,
            proposals: vec![proposal(
                "p-merge-verified",
                PassBKind::Merge,
                &[&keeper_id, &second_id],
                Some("Verified merged canonical body."),
            )],
        };
        vault.apply_pass_b_with_identity(&identity, &req)?;
        assert_eq!(
            raw_evidence_state(&vault, &keeper_id)?,
            (Some("verified".to_owned()), Some("verified".to_owned()))
        );

        // ResolveConflict merged path keeps verified evidence and an active,
        // unredirected survivor row.
        let env2 = TestEnv::new("passb-evidence-resolve");
        let vault2 = MemoryVault::open_offline(&env2.vault_dir)?;
        let identity2 = VerifiedProjectIdentity::bind(&env2.primary_repo)?;
        let existing_id = save_verified_evidence(
            &vault2,
            &identity2,
            &env2,
            "Verified existing zeta",
            "Verified existing original.",
        )?;
        let proposed_id = save_plain(
            &vault2,
            &identity2,
            &env2,
            "Verified proposed eta",
            "Verified proposed original.",
        )?;
        seed_conflict(&vault2, &identity2, &existing_id, &proposed_id)?;
        let (gen2, revisions2) = snapshot(&vault2, &identity2, &[&existing_id, &proposed_id])?;
        let req2 = PassBApplyRequest {
            expected_record_gen: gen2,
            expected_revisions: revisions2,
            proposals: vec![proposal(
                "p-res-verified",
                PassBKind::ResolveConflict,
                &[&existing_id, &proposed_id],
                Some("Verified resolved merged body."),
            )],
        };
        vault2.apply_pass_b_with_identity(&identity2, &req2)?;
        assert_eq!(
            raw_evidence_state(&vault2, &existing_id)?,
            (Some("verified".to_owned()), Some("verified".to_owned()))
        );
        assert_eq!(
            raw_state(&vault2, &existing_id)?,
            ("active".to_owned(), None)
        );
        Ok(())
    }

    #[test]
    fn pass_b_merge_and_resolve_reject_defect_keeper_and_boundary_mirror_overwrite() -> T3Result<()>
    {
        let env = TestEnv::new("passb-defect-and-boundary-keeper");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        // 1. Defect-governed keeper (no pinned/core tags) MUST NOT be overwritten by Merge.
        let defect_id = vault
            .save_with_identity(
                &identity,
                &t3_protocol::memory::SaveRequest {
                    project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                    project_slug: None,
                    id: None,
                    module: Some(MemoryModule::Pitfalls),
                    kind: Some("pitfall".to_owned()),
                    title: "Open blocker defect keeper".to_owned(),
                    content: "Original blocker evidence.".to_owned(),
                    agent: Some("test".to_owned()),
                    tags: vec![],
                    scope: Some(MemoryScope::Shared),
                    worktree_id: None,
                    branch_name: None,
                    supersedes_id: None,
                    conflict_guard: None,
                    auto_evolve: Some(false),
                    record_history: None,
                    reject_protected_supersedes: None,
                    spec: RecordSpec {
                        defect_state: Some(DefectState::Open),
                        release_blocker: Some(true),
                        severity: Some(DefectSeverity::Critical),
                        ..RecordSpec::default()
                    },
                },
            )?
            .item
            .ok_or_else(|| T3Error::Other("missing defect".into()))?
            .id;
        let plain_id = save_plain(
            &vault,
            &identity,
            &env,
            "Plain secondary alpha",
            "Plain secondary body.",
        )?;
        let (gen1, revs) = snapshot(&vault, &identity, &[&defect_id, &plain_id])?;
        let merge_defect = PassBApplyRequest {
            expected_record_gen: gen1,
            expected_revisions: revs,
            proposals: vec![proposal(
                "p-merge-defect-keeper",
                PassBKind::Merge,
                &[&defect_id, &plain_id],
                Some("Rewritten defect body."),
            )],
        };
        let err = vault
            .apply_pass_b_with_identity(&identity, &merge_defect)
            .expect_err("merging into defect-governed keeper must be rejected");
        assert!(
            matches!(err, T3Error::Protocol(ref m) if m == "PROTECTED_RECORD_REJECTED"),
            "{err:?}"
        );
        assert_eq!(raw_state(&vault, &plain_id)?.0, "active");

        // 2. CompanionBoss boundary mirror MUST NOT be overwritten by Merge OR ResolveConflict(mergedContent).
        let mirror_id = vault.upsert_companion_boundary_mirror_with_identity(
            &identity,
            "b-guard",
            "Boundary guard rule",
            "Never rewrite mirror body via Pass B.",
            "red",
        )?;
        let (gen2, revs2) = snapshot(&vault, &identity, &[&mirror_id, &plain_id])?;
        let merge_mirror = PassBApplyRequest {
            expected_record_gen: gen2,
            expected_revisions: revs2,
            proposals: vec![proposal(
                "p-merge-mirror",
                PassBKind::Merge,
                &[&mirror_id, &plain_id],
                Some("Mutated mirror text."),
            )],
        };
        let err2 = vault
            .apply_pass_b_with_identity(&identity, &merge_mirror)
            .expect_err("merging into companion-boundary mirror must be rejected");
        assert!(
            matches!(err2, T3Error::Protocol(ref m) if m == "PROTECTED_RECORD_REJECTED"),
            "{err2:?}"
        );

        seed_conflict(&vault, &identity, &mirror_id, &plain_id)?;
        let (gen3, revs3) = snapshot(&vault, &identity, &[&mirror_id, &plain_id])?;
        let resolve_mirror = PassBApplyRequest {
            expected_record_gen: gen3,
            expected_revisions: revs3,
            proposals: vec![proposal(
                "p-resolve-mirror",
                PassBKind::ResolveConflict,
                &[&mirror_id, &plain_id],
                Some("Mutated mirror via resolve."),
            )],
        };
        let err3 = vault
            .apply_pass_b_with_identity(&identity, &resolve_mirror)
            .expect_err("resolve_conflict overwriting companion-boundary mirror must be rejected");
        assert!(
            matches!(err3, T3Error::Protocol(ref m) if m == "PROTECTED_RECORD_REJECTED"),
            "{err3:?}"
        );
        assert_eq!(raw_state(&vault, &plain_id)?.0, "active");
        Ok(())
    }

    #[test]
    fn boundary_mirror_upsert_bypasses_migrated_dedup_and_lists_past_1000_records() -> T3Result<()>
    {
        let env = TestEnv::new("passb-mirror-uncapped");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let identity = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        // Seed a Migrated Constraints record with identical title & content.
        let migrated_id = vault
            .save_with_identity(
                &identity,
                &t3_protocol::memory::SaveRequest {
                    project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                    project_slug: None,
                    id: None,
                    module: Some(MemoryModule::Constraints),
                    kind: Some("constraint".to_owned()),
                    title: "Exact same title".to_owned(),
                    content: "Exact same boundary body.".to_owned(),
                    agent: Some("migrator".to_owned()),
                    tags: vec![],
                    scope: Some(MemoryScope::Shared),
                    worktree_id: None,
                    branch_name: None,
                    supersedes_id: None,
                    conflict_guard: None,
                    auto_evolve: Some(false),
                    record_history: None,
                    reject_protected_supersedes: None,
                    spec: RecordSpec {
                        source_origin: Some(SourceOrigin::Migrated),
                        ..RecordSpec::default()
                    },
                },
            )?
            .item
            .ok_or_else(|| T3Error::Other("missing migrated".into()))?
            .id;

        // Upsert mirror MUST create a distinct CompanionBoss record with evidence_ref
        // rather than returning the Migrated duplicate.
        let mirror_id = vault.upsert_companion_boundary_mirror_with_identity(
            &identity,
            "b-ancient",
            "Exact same title",
            "Exact same boundary body.",
            "red",
        )?;
        assert_ne!(mirror_id, migrated_id);

        // Insert 1005 newer ordinary verified memories directly into SQLite so
        // the ancient mirror falls far past any LIMIT 1000 window.
        {
            let db = vault.lock_db()?;
            let scope_key: String = db
                .conn()
                .query_row(
                    "SELECT scope_key FROM records WHERE id = ?1",
                    params![mirror_id],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            run_in_immediate_tx(db.conn(), |tx| {
                // Backdate the mirror so all 1005 synthetic records sort newer.
                tx.execute(
                    "UPDATE records SET updated_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
                    params![mirror_id],
                )
                .map_err(sqlite_err)?;
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO records \
                         (id, scope_key, legacy_module, kind, title, statement, agent, tags_json, \
                          norm_hash, raw_hash, created_at, updated_at, version, hit_count, \
                          history_json, branch_name, deleted, protected, current_rev_id, \
                          lifecycle_state, vault_tier, record_type, evidence_state, source_origin) \
                         VALUES (?1, ?2, 'topics', 'topic', ?3, ?4, 'test', '[]', \
                                 ?5, ?5, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', \
                                 1, 0, '[]', '', 0, 0, ?6, 'active', 'verified', 'decision', 'unverified', 'agent')",
                    )
                    .map_err(sqlite_err)?;
                for i in 0..1005usize {
                    let id = format!("mem_bulk_{i:04}");
                    let title = format!("Bulk topic {i}");
                    let body = format!("Bulk body {i}");
                    let hash = content_hash_for(&body);
                    let rev = format!("rev_bulk_{i:04}");
                    stmt.execute(params![id, scope_key, title, body, hash, rev])
                        .map_err(sqlite_err)?;
                }
                Ok(())
            })?;
        }

        let mirrors = vault.list_active_companion_boundary_mirrors_with_identity(&identity)?;
        assert_eq!(mirrors.len(), 1, "ancient mirror must survive >1000 rows");
        assert_eq!(mirrors[0].id, mirror_id);
        assert_eq!(
            mirrors[0].spec.evidence_ref.as_deref(),
            Some("companion-boundary:b-ancient")
        );
        Ok(())
    }

    #[test]
    fn pass_b_rejects_cross_scope_worktree_and_shared_targets() -> T3Result<()> {
        let env = TestEnv::new("passb-cross-scope");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let wt_identity = VerifiedProjectIdentity::bind(&env.worktree_a)?;
        assert!(
            !wt_identity.worktree().worktree_id.is_empty(),
            "worktree_a must bind a non-empty linked worktree id"
        );

        let shared_id = vault
            .save_with_identity_and_options(
                &wt_identity,
                &base_save(&env.worktree_a, "Shared rule alpha", "Shared body alpha."),
                crate::SaveOptions { auto_evolve: false },
            )?
            .item
            .ok_or_else(|| T3Error::Other("missing shared".into()))?
            .id;
        let mut wt_req = base_save(&env.worktree_a, "Worktree note beta", "Worktree body beta.");
        wt_req.scope = Some(MemoryScope::Worktree);
        let wt_id = vault
            .save_with_identity_and_options(
                &wt_identity,
                &wt_req,
                crate::SaveOptions { auto_evolve: false },
            )?
            .item
            .ok_or_else(|| T3Error::Other("missing wt".into()))?
            .id;

        let (gen1, revs) = snapshot(&vault, &wt_identity, &[&shared_id, &wt_id])?;
        // 1. Worktree trying to supersede Shared MUST be rejected cleanly.
        let sup_cross = PassBApplyRequest {
            expected_record_gen: gen1,
            expected_revisions: revs.clone(),
            proposals: vec![proposal(
                "p-cross-sup",
                PassBKind::Supersede,
                &[&wt_id, &shared_id],
                None,
            )],
        };
        let err1 = vault
            .apply_pass_b_with_identity(&wt_identity, &sup_cross)
            .expect_err("worktree superseding shared must fail closed");
        assert!(matches!(err1, T3Error::InvalidProjectScope(_)), "{err1:?}");

        // 2. Shared trying to merge Worktree private content MUST be rejected cleanly.
        let merge_cross = PassBApplyRequest {
            expected_record_gen: gen1,
            expected_revisions: revs,
            proposals: vec![proposal(
                "p-cross-merge",
                PassBKind::Merge,
                &[&shared_id, &wt_id],
                Some("Leaked private worktree body into shared."),
            )],
        };
        let err2 = vault
            .apply_pass_b_with_identity(&wt_identity, &merge_cross)
            .expect_err("shared merging worktree private record must fail closed");
        assert!(matches!(err2, T3Error::InvalidProjectScope(_)), "{err2:?}");

        assert_eq!(raw_state(&vault, &shared_id)?.0, "active");
        assert_eq!(raw_state(&vault, &wt_id)?.0, "active");
        let db = vault.lock_db()?;
        let edge_count: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM edges", [], |r| r.get(0))
            .map_err(sqlite_err)?;
        assert_eq!(edge_count, 0, "no cross-scope edge may be written");
        Ok(())
    }
}
