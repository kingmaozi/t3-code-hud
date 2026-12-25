//! Single-source Dreaming (Pass A deterministic reconciler), Boss Conflict Queue,
//! and High-Risk Skipped-Bug / Release-Blocker lifecycle on Vault A.

use super::MemoryVault;
use super::helpers::{archive_revision, assert_project_rows_bound, record_matches_scope_filter};
use super::queries::load_visible_records_ordered;
use super::types::PendingProjection;
use crate::anti_pollution::{
    detect_code_anchor_drifts, extract_clauses_with_polarity, extract_code_anchors,
    has_polarity_flip, is_auto_evolve_protected, jaccard, lexical_tokens, polarity_conflicts,
};
use crate::schema::{
    delete_fts_entry_by_id, delete_vector, get_scoped_record_by_id, index_document, parse_module,
    run_in_immediate_tx, sqlite_err, upsert_record,
};
use crate::time::{generate_revision_id, now_epoch_ms, now_iso};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use t3_core::{
    SECRET_ERROR, SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity, contains_secret,
    content_hash_for, sha256_hex,
};
use t3_protocol::memory::{
    CodeAnchorDriftItem, ConflictEntry, ConflictStatus, DefectSeverity, DefectState, DreamState,
    DriftScanReport, MemoryRecord, ReleaseBlockerDefect, ScopeFilter, SourceOrigin,
};

/// Default background auto-dream cooldown in seconds (10 minutes).
pub const DEFAULT_DREAM_COOLDOWN_SECS: u64 = 600;

/// Options controlling a Pass A single-source Dreaming run.
#[derive(Debug, Clone, Default)]
pub struct DreamRunOptions {
    /// Bypass master toggle, cooldown, and delta gates when invoked explicitly by the user.
    pub force: bool,
    /// Optional deterministic timestamp override (milliseconds since epoch) for testing.
    pub now_ms: Option<i64>,
    /// Optional external source fingerprint (e.g. git HEAD or CodeGraph rev) folded into delta gate.
    pub extra_source_hash: Option<String>,
}

/// Result of attempting a single-source Dreaming Pass A run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DreamPassResult {
    pub ok: bool,
    pub ran: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_eligible_in_secs: Option<u64>,
    pub merged_exact_duplicates: usize,
    pub conflicts_queued: usize,
    pub open_conflicts: u64,
    pub state: DreamState,
}

pub(super) fn scope_key_for_project(slug: &str, worktree_id: &str) -> String {
    if worktree_id.is_empty() {
        format!("{slug}::shared")
    } else {
        format!("{slug}::wt::{worktree_id}")
    }
}

pub(super) fn visible_scope_keys(slug: &str, worktree_id: &str) -> Vec<String> {
    let mut keys = vec![format!("{slug}::shared")];
    if !worktree_id.is_empty() {
        keys.push(format!("{slug}::wt::{worktree_id}"));
    }
    keys
}

pub(super) fn sum_scope_record_gen(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
) -> T3Result<i64> {
    if !conn.table_exists(None, "scopes").map_err(sqlite_err)? {
        return Ok(0);
    }
    let record_gen: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(record_gen), 0) FROM scopes \
             WHERE project_slug = ?1 AND (worktree_id = '' OR worktree_id = ?2)",
            params![slug, worktree_id],
            |r| r.get(0),
        )
        .map_err(sqlite_err)?;
    Ok(record_gen)
}

fn count_open_conflicts(conn: &Connection, scope_key: &str) -> T3Result<u64> {
    if !conn
        .table_exists(None, "conflict_queue")
        .map_err(sqlite_err)?
    {
        return Ok(0);
    }
    let cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM conflict_queue q \
             LEFT JOIN records e ON e.id = q.existing_record_id \
             LEFT JOIN records p ON p.id = q.proposed_record_id \
             WHERE q.scope_key = ?1 \
               AND q.status = 'open' \
               AND COALESCE(e.deleted, 1) = 0 AND e.lifecycle_state = 'active' \
               AND COALESCE(p.deleted, 1) = 0 AND p.lifecycle_state = 'active'",
            params![scope_key],
            |r| r.get(0),
        )
        .map_err(sqlite_err)?;
    Ok(u64::try_from(cnt).unwrap_or(0))
}

fn default_dream_state(
    scope_key: String,
    current_record_gen: i64,
    open_conflict_count: u64,
) -> DreamState {
    DreamState {
        scope_key,
        auto_enabled: true,
        cooldown_secs: DEFAULT_DREAM_COOLDOWN_SECS,
        last_run_at_ms: 0,
        last_source_hash: String::new(),
        last_record_gen: 0,
        current_record_gen,
        open_conflict_count,
        updated_at: String::new(),
        last_merged_count: 0,
        last_conflicts_queued: 0,
        last_outcome: String::new(),
    }
}

/// Whether every Pass A war-report column exists on `dream_state`.
/// Read-only safe: `column_exists` issues only `PRAGMA table_info`, so legacy
/// databases opened via `open_readonly_offline` fall back to `0 / 0 / ""`
/// instead of failing with `no such column`.
fn dream_state_report_columns_present(conn: &Connection) -> T3Result<(bool, bool, bool)> {
    Ok((
        conn.column_exists(None, "dream_state", "last_merged_count")
            .map_err(sqlite_err)?,
        conn.column_exists(None, "dream_state", "last_conflicts_queued")
            .map_err(sqlite_err)?,
        conn.column_exists(None, "dream_state", "last_outcome")
            .map_err(sqlite_err)?,
    ))
}

/// Persists only the lightweight outcome of a skipped Pass A attempt.
/// The last completed run's merged/conflict counts are preserved verbatim
/// (the `ON CONFLICT` branch touches nothing but `last_outcome`/`updated_at`),
/// so `cooldown` / `no_delta` attempts never clear the previous war report.
fn persist_dream_skipped_outcome(
    conn: &Connection,
    cur: &DreamState,
    outcome: &str,
) -> T3Result<()> {
    if !conn.table_exists(None, "dream_state").map_err(sqlite_err)? {
        return Ok(());
    }
    let (has_merged, has_conflicts, has_outcome) = dream_state_report_columns_present(conn)?;
    if !(has_merged && has_conflicts && has_outcome) {
        return Ok(());
    }
    let now = now_iso();
    run_in_immediate_tx(conn, |tx| {
        tx.execute(
            "INSERT INTO dream_state \
             (scope_key, last_run_at_ms, last_source_hash, last_record_gen, auto_enabled, \
              cooldown_secs, last_merged_count, last_conflicts_queued, last_outcome, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
             ON CONFLICT(scope_key) DO UPDATE SET \
             last_outcome = excluded.last_outcome, \
             updated_at = excluded.updated_at",
            params![
                cur.scope_key,
                cur.last_run_at_ms,
                cur.last_source_hash,
                cur.last_record_gen,
                i64::from(cur.auto_enabled),
                i64::try_from(cur.cooldown_secs).unwrap_or(600),
                i64::try_from(cur.last_merged_count).unwrap_or(i64::MAX),
                i64::try_from(cur.last_conflicts_queued).unwrap_or(i64::MAX),
                outcome,
                now,
            ],
        )
        .map_err(sqlite_err)?;
        Ok(())
    })
}

fn read_dream_state_conn(conn: &Connection, slug: &str, worktree_id: &str) -> T3Result<DreamState> {
    let scope_key = scope_key_for_project(slug, worktree_id);
    let current_record_gen = sum_scope_record_gen(conn, slug, worktree_id)?;
    let open_conflict_count = count_open_conflicts(conn, &scope_key)?;

    if !conn.table_exists(None, "dream_state").map_err(sqlite_err)? {
        return Ok(default_dream_state(
            scope_key,
            current_record_gen,
            open_conflict_count,
        ));
    }

    // Legacy (pre-war-report) databases lack the three appended columns;
    // select literal fallbacks per-column so read-only opens never error.
    let (has_merged, has_conflicts, has_outcome) = dream_state_report_columns_present(conn)?;
    let merged_expr = if has_merged { "last_merged_count" } else { "0" };
    let conflicts_expr = if has_conflicts {
        "last_conflicts_queued"
    } else {
        "0"
    };
    let outcome_expr = if has_outcome { "last_outcome" } else { "''" };
    let sql = format!(
        "SELECT last_run_at_ms, last_source_hash, last_record_gen, auto_enabled, cooldown_secs, \
                updated_at, {merged_expr}, {conflicts_expr}, {outcome_expr} \
         FROM dream_state WHERE scope_key = ?1"
    );
    let row = conn
        .query_row(&sql, params![scope_key], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)? != 0,
                u64::try_from(r.get::<_, i64>(4)?).unwrap_or(DEFAULT_DREAM_COOLDOWN_SECS),
                r.get::<_, String>(5)?,
                u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
                u64::try_from(r.get::<_, i64>(7)?).unwrap_or(0),
                r.get::<_, String>(8)?,
            ))
        })
        .optional()
        .map_err(sqlite_err)?;

    match row {
        Some((
            last_run_at_ms,
            last_source_hash,
            last_record_gen,
            auto_enabled,
            cooldown_secs,
            updated_at,
            last_merged_count,
            last_conflicts_queued,
            last_outcome,
        )) => Ok(DreamState {
            scope_key,
            auto_enabled,
            cooldown_secs,
            last_run_at_ms,
            last_source_hash,
            last_record_gen,
            current_record_gen,
            open_conflict_count,
            updated_at,
            last_merged_count,
            last_conflicts_queued,
            last_outcome,
        }),
        None => Ok(default_dream_state(
            scope_key,
            current_record_gen,
            open_conflict_count,
        )),
    }
}

fn compute_records_fingerprint(
    records: &[MemoryRecord],
    current_record_gen: i64,
    extra: Option<&str>,
) -> String {
    let mut buf = format!("gen={current_record_gen};");
    if let Some(ex) = extra
        && !ex.is_empty()
    {
        buf.push_str("ext=");
        buf.push_str(ex);
        buf.push(';');
    }
    let mut parts: Vec<String> = records
        .iter()
        .map(|r| {
            format!(
                "{}:{}:{}",
                r.id,
                r.version,
                r.content_hash.as_deref().unwrap_or("")
            )
        })
        .collect();
    parts.sort();
    for p in parts {
        buf.push_str(&p);
        buf.push('|');
    }
    sha256_hex(buf.as_bytes())
}

fn parse_conflict_status(raw: &str) -> ConflictStatus {
    match raw {
        "resolved_keep_old" => ConflictStatus::ResolvedKeepOld,
        "resolved_accept_new" => ConflictStatus::ResolvedAcceptNew,
        "resolved_merged" => ConflictStatus::ResolvedMerged,
        "dismissed" => ConflictStatus::Dismissed,
        _ => ConflictStatus::Open,
    }
}

fn parse_defect_state(raw: &str) -> Option<DefectState> {
    match raw {
        "open" => Some(DefectState::Open),
        "deferred" => Some(DefectState::Deferred),
        "fixed" => Some(DefectState::Fixed),
        "wontfix" => Some(DefectState::Wontfix),
        _ => None,
    }
}

fn parse_defect_severity(raw: &str) -> Option<DefectSeverity> {
    match raw {
        "critical" => Some(DefectSeverity::Critical),
        "high" => Some(DefectSeverity::High),
        "medium" => Some(DefectSeverity::Medium),
        "low" => Some(DefectSeverity::Low),
        _ => None,
    }
}

pub(super) fn is_boss_or_protected(r: &MemoryRecord) -> bool {
    is_auto_evolve_protected(r) || r.spec.source_origin == Some(SourceOrigin::CompanionBoss)
}

/// Returns `true` for any record carrying active/unresolved defect or high-risk
/// release-gate governance metadata. Pass A exact dedup must NEVER auto-retire these.
pub(super) fn is_defect_or_release_governed(r: &MemoryRecord) -> bool {
    matches!(
        r.spec.defect_state,
        Some(DefectState::Open | DefectState::Deferred)
    ) || r.spec.release_blocker == Some(true)
        || matches!(
            r.spec.severity,
            Some(DefectSeverity::Critical | DefectSeverity::High)
        )
}

fn same_topic_conflict(older: &MemoryRecord, newer: &MemoryRecord) -> Option<String> {
    if older.module != newer.module {
        return None;
    }
    let title_a = lexical_tokens(&older.title);
    let title_b = lexical_tokens(&newer.title);
    let body_a = lexical_tokens(&older.content);
    let body_b = lexical_tokens(&newer.content);
    let title_j = jaccard(&title_a, &title_b);
    let body_j = jaccard(&body_a, &body_b);
    let same_title = older.title.trim().eq_ignore_ascii_case(newer.title.trim());

    if same_title || title_j >= 0.35 || body_j >= 0.35 {
        let clauses_a = extract_clauses_with_polarity(&older.content);
        let clauses_b = extract_clauses_with_polarity(&newer.content);
        if has_polarity_flip(&older.content, &newer.content)
            || polarity_conflicts(&clauses_a, &clauses_b)
            || has_polarity_flip(&older.title, &newer.title)
        {
            return Some("polarity-flip-conflict".to_owned());
        }
        if is_boss_or_protected(older)
            && content_hash_for(&older.content) != content_hash_for(&newer.content)
            && (same_title || title_j >= 0.50 || body_j >= 0.50)
        {
            return Some("protected-rule-override-conflict".to_owned());
        }
    }
    None
}

impl MemoryVault {
    /// Returns the single-source Dreaming configuration and state for the bound project.
    /// Safe on read-only connections and pre-v4 databases.
    pub fn dream_status_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
    ) -> T3Result<DreamState> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)
    }

    /// Updates the master auto-dream toggle (`auto_enabled`, default `true`) and/or
    /// cooldown window (`cooldown_secs`, default `600`) for the bound project.
    pub fn set_dream_config_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        auto_enabled: Option<bool>,
        cooldown_secs: Option<u64>,
    ) -> T3Result<DreamState> {
        self.require_writable()?;
        let bound = self.bind_from_verified_identity(identity, None)?;
        let _locks = self.acquire_write_locks()?;
        let db = self.lock_db()?;
        let now = now_iso();
        let scope_key = scope_key_for_project(&bound.slug, &bound.worktree_id);

        run_in_immediate_tx(db.conn(), |tx| {
            let cur = read_dream_state_conn(tx, &bound.slug, &bound.worktree_id)?;
            let next_enabled = auto_enabled.unwrap_or(cur.auto_enabled);
            let next_cooldown = cooldown_secs.unwrap_or(cur.cooldown_secs);
            tx.execute(
                "INSERT INTO dream_state \
                 (scope_key, last_run_at_ms, last_source_hash, last_record_gen, auto_enabled, \
                  cooldown_secs, last_merged_count, last_conflicts_queued, last_outcome, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                 ON CONFLICT(scope_key) DO UPDATE SET \
                 auto_enabled = excluded.auto_enabled, \
                 cooldown_secs = excluded.cooldown_secs, \
                 updated_at = excluded.updated_at",
                params![
                    scope_key,
                    cur.last_run_at_ms,
                    cur.last_source_hash,
                    cur.last_record_gen,
                    i64::from(next_enabled),
                    i64::try_from(next_cooldown).unwrap_or(600),
                    i64::try_from(cur.last_merged_count).unwrap_or(i64::MAX),
                    i64::try_from(cur.last_conflicts_queued).unwrap_or(i64::MAX),
                    cur.last_outcome,
                    now,
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })?;

        read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)
    }

    /// Executes deterministic Single-Source Dreaming Pass A on Vault A.
    ///
    /// Enforces three gates unless `opts.force` is set:
    /// 1. Master toggle (`auto_enabled`, default `true`)
    /// 2. Cooldown window (`cooldown_secs`, default `600` = 10 min)
    /// 3. Delta gate (`record_gen` + active records fingerprint changed)
    ///
    /// **Conflict invariant**: conflicting or protected rules are **NEVER** auto-overwritten;
    /// instead a `contradicts` edge and an idempotent `conflict_queue` entry are recorded so
    /// the boss decides explicitly.
    pub fn run_dream_pass_a_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        opts: DreamRunOptions,
    ) -> T3Result<DreamPassResult> {
        self.require_writable()?;
        let bound = self.bind_from_verified_identity(identity, None)?;
        let now_ms = opts.now_ms.unwrap_or_else(now_epoch_ms);
        let scope_key = scope_key_for_project(&bound.slug, &bound.worktree_id);

        // Fast read-only pre-check before taking exclusive write locks.
        // A skip persists only the lightweight outcome under the write locks;
        // the last completed run's merged/conflict counts stay untouched.
        let precheck_skip: Option<(String, &'static str, Option<u64>)> = {
            let db = self.lock_db()?;
            let state = read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)?;
            if opts.force {
                None
            } else if !state.auto_enabled {
                Some(("disabled".to_owned(), "skipped_disabled", None))
            } else {
                let cooldown_ms = i64::try_from(state.cooldown_secs)
                    .unwrap_or(600)
                    .saturating_mul(1000);
                if state.last_run_at_ms > 0
                    && cooldown_ms > 0
                    && now_ms.saturating_sub(state.last_run_at_ms) < cooldown_ms
                {
                    let rem_ms =
                        cooldown_ms.saturating_sub(now_ms.saturating_sub(state.last_run_at_ms));
                    let rem_secs = u64::try_from((rem_ms + 999) / 1000).unwrap_or(1);
                    Some(("cooldown".to_owned(), "skipped_cooldown", Some(rem_secs)))
                } else {
                    None
                }
            }
        };
        if let Some((skipped_reason, outcome, next_eligible_in_secs)) = precheck_skip {
            let _locks = self.acquire_write_locks()?;
            let db = self.lock_db()?;
            let cur = read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)?;
            persist_dream_skipped_outcome(db.conn(), &cur, outcome)?;
            let state = read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)?;
            return Ok(DreamPassResult {
                ok: true,
                ran: false,
                skipped_reason: Some(skipped_reason),
                next_eligible_in_secs,
                merged_exact_duplicates: 0,
                conflicts_queued: 0,
                open_conflicts: state.open_conflict_count,
                state,
            });
        }

        let _locks = self.acquire_write_locks()?;
        let _sync_report = self.sync_under_lock(&bound)?;
        let db = self.lock_db()?;
        let now = now_iso();

        let owners = assert_project_rows_bound(
            db.conn(),
            &bound.slug,
            &bound.worktree_id,
            &bound.canonical_root,
        )?;
        let all_visible = if owners.is_empty() {
            Vec::new()
        } else {
            let mut rows = load_visible_records_ordered(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &owners,
                "created_at ASC, id ASC",
            )?;
            crate::schema::engineering::hydrate(db.conn(), &mut rows)?;
            rows.into_iter()
                .filter(|r| record_matches_scope_filter(r, ScopeFilter::Auto, &bound.worktree_id))
                .collect()
        };

        let cur_state = read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)?;
        let fingerprint = compute_records_fingerprint(
            &all_visible,
            cur_state.current_record_gen,
            opts.extra_source_hash.as_deref(),
        );

        if !opts.force
            && cur_state.last_run_at_ms > 0
            && cur_state.last_record_gen == cur_state.current_record_gen
            && cur_state.last_source_hash == fingerprint
        {
            persist_dream_skipped_outcome(db.conn(), &cur_state, "skipped_no_delta")?;
            let state = read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)?;
            return Ok(DreamPassResult {
                ok: true,
                ran: false,
                skipped_reason: Some("no_delta".to_owned()),
                next_eligible_in_secs: None,
                merged_exact_duplicates: 0,
                conflicts_queued: 0,
                open_conflicts: state.open_conflict_count,
                state,
            });
        }

        // Stage 0 deterministic analysis:
        // 1) Identify exact non-protected, non-defect duplicate pairs matching scope, module,
        //    normalized title, normalized body hash, evidence_ref, and code_anchors.
        //    Unresolved defects / release blockers / distinct metadata are NEVER auto-retired.
        // 2) Identify polarity/protected-rule conflicts -> NEVER auto-overwrite, enqueue for boss!
        #[derive(PartialEq, Eq, Hash)]
        struct ExactDedupKey {
            scope: String,
            worktree_id: String,
            module: String,
            norm_title: String,
            content_hash: String,
            governance_tag: String,
            anchors: Vec<String>,
        }

        let mut exact_retire_pairs: Vec<(String, String)> = Vec::new(); // (keeper_id, dup_id)
        let mut retired_set: HashSet<String> = HashSet::new();
        let mut seen_exact: HashMap<ExactDedupKey, String> = HashMap::new();

        for rec in &all_visible {
            if is_defect_or_release_governed(rec) {
                continue;
            }
            let hash = content_hash_for(&rec.content);
            let norm_title = t3_core::normalize_space(&rec.title);
            let evidence = rec
                .spec
                .evidence_ref
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_owned();
            let mut anchors: Vec<String> = rec
                .spec
                .anchors
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|a| {
                    format!(
                        "{}::{}::{}",
                        a.path.trim(),
                        a.symbol.as_deref().unwrap_or("").trim(),
                        a.test_ref.as_deref().unwrap_or("").trim()
                    )
                })
                .filter(|a| a != "::::")
                .collect();
            anchors.sort();
            anchors.dedup();
            let key = ExactDedupKey {
                scope: rec.scope.as_str().to_owned(),
                worktree_id: rec.worktree_id.clone(),
                module: rec.module.as_str().to_owned(),
                norm_title,
                content_hash: hash,
                governance_tag: format!(
                    "{}|{}|{}",
                    evidence,
                    rec.spec.subsystem.as_deref().unwrap_or("").trim(),
                    rec.spec.defect_state.map_or("", DefectState::as_str)
                ),
                anchors,
            };
            if let Some(keeper_id) = seen_exact.get(&key) {
                if !is_boss_or_protected(rec) {
                    exact_retire_pairs.push((keeper_id.clone(), rec.id.clone()));
                    retired_set.insert(rec.id.clone());
                }
            } else {
                seen_exact.insert(key, rec.id.clone());
            }
        }

        let active_after_dedup: Vec<&MemoryRecord> = all_visible
            .iter()
            .filter(|r| !retired_set.contains(&r.id))
            .collect();

        let mut detected_conflicts: Vec<(&MemoryRecord, &MemoryRecord, String)> = Vec::new();
        let cap = active_after_dedup.len().min(200);
        for i in 0..cap {
            for j in (i + 1)..cap {
                let older = active_after_dedup[i];
                let newer = active_after_dedup[j];
                if let Some(reason) = same_topic_conflict(older, newer) {
                    detected_conflicts.push((older, newer, reason));
                }
            }
        }

        let mut merged_exact_duplicates = 0usize;
        let mut conflicts_queued = 0usize;
        let mut evict_vec_ids: Vec<String> = Vec::new();
        let mut projection_opt: Option<PendingProjection> = None;

        run_in_immediate_tx(db.conn(), |tx| {
            let mut actually_retired: HashSet<String> = HashSet::new();
            let mut affected_modules: Vec<t3_protocol::memory::MemoryModule> = Vec::new();
            let mut touched_scopes: HashSet<String> = HashSet::new();

            // 1. Retire exact non-protected, non-defect duplicates cleanly with supersedes edge.
            //    SQL guard duplicates the Rust invariant as defense in depth so an open/deferred
            //    or high-risk/release-blocking defect can never be retired by exact dedup.
            for (keeper_id, dup_id) in &exact_retire_pairs {
                let meta: Option<(String, String)> = tx
                    .query_row(
                        "SELECT legacy_module, scope_key FROM records WHERE id = ?1",
                        params![dup_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(sqlite_err)?;
                let new_rev = generate_revision_id();
                let changed = tx
                    .execute(
                        "UPDATE records SET lifecycle_state = 'superseded', redirect_to = ?1, \
                         current_rev_id = ?2, updated_at = ?3 \
                         WHERE id = ?4 \
                           AND protected = 0 \
                           AND lifecycle_state = 'active' \
                           AND COALESCE(defect_state, '') NOT IN ('open', 'deferred') \
                           AND COALESCE(release_blocker, 0) = 0 \
                           AND COALESCE(severity, '') NOT IN ('critical', 'high')",
                        params![keeper_id, new_rev, now, dup_id],
                    )
                    .map_err(sqlite_err)?;
                if changed == 1 {
                    tx.execute(
                        "INSERT INTO edges(src_id, dst_id, rel_type, valid_from) \
                         VALUES(?1, ?2, 'supersedes', ?3) \
                         ON CONFLICT(src_id, dst_id, rel_type) DO UPDATE SET valid_until = NULL",
                        params![keeper_id, dup_id, now],
                    )
                    .map_err(sqlite_err)?;
                    delete_fts_entry_by_id(tx, dup_id)?;
                    delete_vector(tx, dup_id)?;
                    evict_vec_ids.push(dup_id.clone());
                    actually_retired.insert(dup_id.clone());
                    if let Some((mod_raw, sk)) = meta {
                        let m = parse_module(&mod_raw);
                        if !affected_modules.contains(&m) {
                            affected_modules.push(m);
                        }
                        touched_scopes.insert(sk);
                    }
                    merged_exact_duplicates += 1;
                }
            }

            if !touched_scopes.is_empty() {
                bump_scopes_record_gen(tx, &touched_scopes, &now)?;
            }
            if !affected_modules.is_empty() {
                let wid_hints = if !bound.worktree_id.is_empty() {
                    vec![bound.worktree_id.clone()]
                } else {
                    Vec::new()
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

            // 2. Record conflicts WITHOUT ever modifying or overwriting existing records!
            for (older, newer, reason) in &detected_conflicts {
                let conf_id = format!(
                    "conf_{}",
                    &sha256_hex(format!("{scope_key}:{}:{}", older.id, newer.id).as_bytes())[..16]
                );
                let summary = format!(
                    "「{}」与「{}」存在规则冲突（{}），未自动覆盖，请老板拍板保留旧规、采用新规或合并。",
                    older.title, newer.title, reason
                );
                tx.execute(
                    "INSERT INTO edges(src_id, dst_id, rel_type, valid_from) \
                     VALUES(?1, ?2, 'contradicts', ?3) \
                     ON CONFLICT(src_id, dst_id, rel_type) DO UPDATE SET valid_until = NULL",
                    params![newer.id, older.id, now],
                )
                .map_err(sqlite_err)?;
                let inserted = tx
                    .execute(
                        "INSERT INTO conflict_queue \
                         (id, scope_key, existing_record_id, proposed_record_id, conflict_reason, summary, status, created_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open', ?7) \
                         ON CONFLICT(id) DO NOTHING",
                        params![conf_id, scope_key, older.id, newer.id, reason, summary, now],
                    )
                    .map_err(sqlite_err)?;
                if inserted == 1 {
                    conflicts_queued += 1;
                }
            }

            let final_gen = sum_scope_record_gen(tx, &bound.slug, &bound.worktree_id)?;
            let surviving_after_dedup: Vec<MemoryRecord> = all_visible
                .iter()
                .filter(|r| !actually_retired.contains(&r.id))
                .cloned()
                .collect();
            let final_fp = compute_records_fingerprint(
                &surviving_after_dedup,
                final_gen,
                opts.extra_source_hash.as_deref(),
            );
            tx.execute(
                "INSERT INTO dream_state \
                 (scope_key, last_run_at_ms, last_source_hash, last_record_gen, auto_enabled, \
                  cooldown_secs, last_merged_count, last_conflicts_queued, last_outcome, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                 ON CONFLICT(scope_key) DO UPDATE SET \
                 last_run_at_ms = excluded.last_run_at_ms, \
                 last_source_hash = excluded.last_source_hash, \
                 last_record_gen = excluded.last_record_gen, \
                 last_merged_count = excluded.last_merged_count, \
                 last_conflicts_queued = excluded.last_conflicts_queued, \
                 last_outcome = excluded.last_outcome, \
                 updated_at = excluded.updated_at",
                params![
                    scope_key,
                    now_ms,
                    final_fp,
                    final_gen,
                    i64::from(cur_state.auto_enabled),
                    i64::try_from(cur_state.cooldown_secs).unwrap_or(600),
                    i64::try_from(merged_exact_duplicates).unwrap_or(i64::MAX),
                    i64::try_from(conflicts_queued).unwrap_or(i64::MAX),
                    "ran",
                    now,
                ],
            )
            .map_err(sqlite_err)?;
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

        let final_state = read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)?;
        Ok(DreamPassResult {
            ok: true,
            ran: true,
            skipped_reason: None,
            next_eligible_in_secs: None,
            merged_exact_duplicates,
            conflicts_queued,
            open_conflicts: final_state.open_conflict_count,
            state: final_state,
        })
    }

    /// Lists conflicts queued for explicit boss decision in the bound project.
    /// Safe on read-only connections and pre-v4 databases.
    pub fn list_conflicts_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        open_only: bool,
    ) -> T3Result<Vec<ConflictEntry>> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        let conn = db.conn();
        if !conn
            .table_exists(None, "conflict_queue")
            .map_err(sqlite_err)?
        {
            return Ok(Vec::new());
        }
        let keys = visible_scope_keys(&bound.slug, &bound.worktree_id);
        let status_clause = if open_only {
            "AND q.status = 'open' \
             AND COALESCE(e.deleted, 1) = 0 AND e.lifecycle_state = 'active' \
             AND COALESCE(p.deleted, 1) = 0 AND p.lifecycle_state = 'active'"
        } else {
            ""
        };
        let mut out = Vec::new();
        for sk in keys {
            let sql = format!(
                "SELECT q.id, q.scope_key, q.existing_record_id, q.proposed_record_id, \
                        COALESCE(e.title, ''), COALESCE(p.title, ''), \
                        q.conflict_reason, q.summary, q.status, q.created_at, q.resolved_at \
                 FROM conflict_queue q \
                 LEFT JOIN records e ON e.id = q.existing_record_id \
                 LEFT JOIN records p ON p.id = q.proposed_record_id \
                 WHERE q.scope_key = ?1 {status_clause} \
                 ORDER BY q.created_at DESC, q.id ASC"
            );
            let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![sk], |r| {
                    Ok(ConflictEntry {
                        id: r.get(0)?,
                        scope_key: r.get(1)?,
                        existing_record_id: r.get(2)?,
                        proposed_record_id: r.get(3)?,
                        existing_title: r.get(4)?,
                        proposed_title: r.get(5)?,
                        conflict_reason: r.get(6)?,
                        summary: r.get(7)?,
                        status: parse_conflict_status(&r.get::<_, String>(8)?),
                        created_at: r.get(9)?,
                        resolved_at: r.get(10)?,
                    })
                })
                .map_err(sqlite_err)?;
            for row in rows {
                out.push(row.map_err(sqlite_err)?);
            }
        }
        Ok(out)
    }

    /// Resolves a queued conflict strictly according to the boss's explicit decision.
    pub fn resolve_conflict_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        conflict_id: &str,
        resolution: ConflictStatus,
        merged_content: Option<&str>,
    ) -> T3Result<ConflictEntry> {
        self.require_writable()?;
        if resolution == ConflictStatus::Open {
            return Err(T3Error::Protocol(
                "conflict resolution must be a terminal status".to_owned(),
            ));
        }
        if resolution == ConflictStatus::ResolvedMerged {
            let text = merged_content.map(str::trim).unwrap_or("");
            if text.is_empty() {
                return Err(T3Error::Protocol(
                    "mergedContent is required for resolved_merged".to_owned(),
                ));
            }
            if contains_secret(text) {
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

        let entry = run_in_immediate_tx(db.conn(), |tx| {
            let existing_row: Option<(String, String, String, String, String, String, String)> = tx
                .query_row(
                    "SELECT scope_key, existing_record_id, proposed_record_id, conflict_reason, summary, created_at, status \
                     FROM conflict_queue WHERE id = ?1",
                    params![conflict_id],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some((
                scope_key,
                existing_id,
                proposed_id,
                reason,
                summary,
                created_at,
                cur_status,
            )) = existing_row
            else {
                return Err(T3Error::Other(format!("conflict not found: {conflict_id}")));
            };
            if !allowed_scopes.contains(&scope_key) {
                return Err(T3Error::InvalidProjectScope(
                    "conflict belongs to another project or worktree".to_owned(),
                ));
            }
            if cur_status != "open" {
                return Err(T3Error::Protocol(format!(
                    "conflict already resolved: {conflict_id} ({cur_status})"
                )));
            }

            let lookup_meta = |rec_id: &str| -> T3Result<Option<(String, String, bool, String)>> {
                tx.query_row(
                    "SELECT legacy_module, scope_key, deleted != 0, lifecycle_state FROM records WHERE id = ?1",
                    params![rec_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(sqlite_err)
            };
            let existing_meta = lookup_meta(&existing_id)?;
            let proposed_meta = lookup_meta(&proposed_id)?;
            let ensure_live =
                |meta: &Option<(String, String, bool, String)>, label: &str| -> T3Result<()> {
                    match meta {
                        Some((_, _, false, st)) if st == "active" => Ok(()),
                        _ => Err(T3Error::Protocol(format!(
                            "conflict target record is no longer active: {label}"
                        ))),
                    }
                };
            let mut affected_modules: Vec<t3_protocol::memory::MemoryModule> = Vec::new();
            let mut touched_scopes: HashSet<String> = HashSet::new();
            let mut mark_touched = |meta: &Option<(String, String, bool, String)>| {
                if let Some((mod_raw, sk, _, _)) = meta {
                    let m = parse_module(mod_raw);
                    if !affected_modules.contains(&m) {
                        affected_modules.push(m);
                    }
                    touched_scopes.insert(sk.clone());
                }
            };
            let mut deactivated_ids: Vec<String> = Vec::new();

            match resolution {
                ConflictStatus::ResolvedKeepOld => {
                    ensure_live(&existing_meta, &existing_id)?;
                    ensure_live(&proposed_meta, &proposed_id)?;
                    // Explicit boss authorization retires the proposed record even if protected.
                    let new_rev = generate_revision_id();
                    let changed = tx
                        .execute(
                            "UPDATE records SET lifecycle_state = 'retired', current_rev_id = ?1, \
                             updated_at = ?2 WHERE id = ?3 AND lifecycle_state = 'active' AND NOT deleted",
                            params![new_rev, now, proposed_id],
                        )
                        .map_err(sqlite_err)?;
                    if changed != 1 {
                        return Err(T3Error::Protocol(format!(
                            "proposed record could not be retired: {proposed_id}"
                        )));
                    }
                    delete_fts_entry_by_id(tx, &proposed_id)?;
                    delete_vector(tx, &proposed_id)?;
                    evict_vec_ids.push(proposed_id.clone());
                    deactivated_ids.push(proposed_id.clone());
                    mark_touched(&proposed_meta);
                }
                ConflictStatus::ResolvedAcceptNew => {
                    ensure_live(&existing_meta, &existing_id)?;
                    ensure_live(&proposed_meta, &proposed_id)?;
                    // Explicit boss authorization supersedes the older record (even if protected).
                    let old_rev = generate_revision_id();
                    let old_changed = tx
                        .execute(
                            "UPDATE records SET lifecycle_state = 'superseded', redirect_to = ?1, \
                             current_rev_id = ?2, updated_at = ?3 \
                             WHERE id = ?4 AND lifecycle_state = 'active' AND NOT deleted",
                            params![proposed_id, old_rev, now, existing_id],
                        )
                        .map_err(sqlite_err)?;
                    if old_changed != 1 {
                        return Err(T3Error::Protocol(format!(
                            "existing record could not be superseded: {existing_id}"
                        )));
                    }
                    delete_fts_entry_by_id(tx, &existing_id)?;
                    delete_vector(tx, &existing_id)?;
                    evict_vec_ids.push(existing_id.clone());
                    deactivated_ids.push(existing_id.clone());
                    mark_touched(&existing_meta);

                    let prop_rev = generate_revision_id();
                    let prop_changed = tx
                        .execute(
                            "UPDATE records SET lifecycle_state = 'active', vault_tier = 'verified', \
                             redirect_to = NULL, current_rev_id = ?1, updated_at = ?2 \
                             WHERE id = ?3 AND NOT deleted",
                            params![prop_rev, now, proposed_id],
                        )
                        .map_err(sqlite_err)?;
                    if prop_changed != 1 {
                        return Err(T3Error::Protocol(format!(
                            "proposed record could not be activated: {proposed_id}"
                        )));
                    }
                    refresh_fts_for_id(tx, &proposed_id, &bound.slug)?;
                    mark_touched(&proposed_meta);
                    tx.execute(
                        "INSERT INTO edges(src_id, dst_id, rel_type, valid_from) \
                         VALUES(?1, ?2, 'supersedes', ?3) \
                         ON CONFLICT(src_id, dst_id, rel_type) DO UPDATE SET valid_until = NULL",
                        params![proposed_id, existing_id, now],
                    )
                    .map_err(sqlite_err)?;
                }
                ConflictStatus::ResolvedMerged => {
                    ensure_live(&existing_meta, &existing_id)?;
                    ensure_live(&proposed_meta, &proposed_id)?;
                    let text = merged_content.map(str::trim).unwrap_or("");
                    let Some(existing_rec) =
                        get_scoped_record_by_id(tx, &existing_id, &bound.slug, &bound.worktree_id)?
                    else {
                        return Err(T3Error::Other(format!(
                            "existing conflict record not found: {existing_id}"
                        )));
                    };
                    let mut updated = existing_rec.clone();
                    updated.history = archive_revision(&existing_rec, Some("conflict_merge"));
                    updated.content = text.to_owned();
                    updated.version = existing_rec.version.max(1).saturating_add(1);
                    updated.updated_at = now.clone();
                    updated.content_hash = Some(content_hash_for(text));
                    // upsert_record updates statement/hashes/version/current_rev_id/history_json
                    // and rebuilds memories_fts + memories_fts_map atomically.
                    upsert_record(tx, &updated)?;
                    tx.execute(
                        "UPDATE records SET source_origin = 'companion_boss', \
                         lifecycle_state = 'active', redirect_to = NULL WHERE id = ?1",
                        params![existing_id],
                    )
                    .map_err(sqlite_err)?;
                    delete_vector(tx, &existing_id)?;
                    evict_vec_ids.push(existing_id.clone());
                    mark_touched(&existing_meta);

                    // Explicit boss merge supersedes proposed_id regardless of protected flag.
                    let prop_rev = generate_revision_id();
                    let prop_changed = tx
                        .execute(
                            "UPDATE records SET lifecycle_state = 'superseded', redirect_to = ?1, \
                             current_rev_id = ?2, updated_at = ?3 \
                             WHERE id = ?4 AND lifecycle_state = 'active' AND NOT deleted",
                            params![existing_id, prop_rev, now, proposed_id],
                        )
                        .map_err(sqlite_err)?;
                    if prop_changed != 1 {
                        return Err(T3Error::Protocol(format!(
                            "proposed record could not be superseded: {proposed_id}"
                        )));
                    }
                    tx.execute(
                        "INSERT INTO edges(src_id, dst_id, rel_type, valid_from) \
                         VALUES(?1, ?2, 'supersedes', ?3) \
                         ON CONFLICT(src_id, dst_id, rel_type) DO UPDATE SET valid_until = NULL",
                        params![existing_id, proposed_id, now],
                    )
                    .map_err(sqlite_err)?;
                    delete_fts_entry_by_id(tx, &proposed_id)?;
                    delete_vector(tx, &proposed_id)?;
                    evict_vec_ids.push(proposed_id.clone());
                    deactivated_ids.push(proposed_id.clone());
                    mark_touched(&proposed_meta);
                }
                ConflictStatus::Dismissed | ConflictStatus::Open => {}
            }

            // Cascade-dismiss any other open conflicts referencing a record just retired/superseded
            // so multi-way chains (R1,R2)+(R2,R3) never remain open with stale targets.
            for dead_id in &deactivated_ids {
                tx.execute(
                    "UPDATE conflict_queue SET status = 'dismissed', resolved_at = ?1 \
                     WHERE status = 'open' AND id != ?2 \
                       AND (existing_record_id = ?3 OR proposed_record_id = ?3)",
                    params![now, conflict_id, dead_id],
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
                let wid_hints = if !bound.worktree_id.is_empty() {
                    vec![bound.worktree_id.clone()]
                } else {
                    Vec::new()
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

            // Close the contradicts edge cleanly.
            tx.execute(
                "UPDATE edges SET valid_until = ?1 \
                 WHERE src_id = ?2 AND dst_id = ?3 AND rel_type = 'contradicts' AND valid_until IS NULL",
                params![now, proposed_id, existing_id],
            )
            .map_err(sqlite_err)?;

            tx.execute(
                "UPDATE conflict_queue SET status = ?1, resolved_at = ?2 WHERE id = ?3",
                params![resolution.as_str(), now, conflict_id],
            )
            .map_err(sqlite_err)?;

            let existing_title: String = tx
                .query_row(
                    "SELECT COALESCE(title, '') FROM records WHERE id = ?1",
                    params![existing_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?
                .unwrap_or_default();
            let proposed_title: String = tx
                .query_row(
                    "SELECT COALESCE(title, '') FROM records WHERE id = ?1",
                    params![proposed_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_err)?
                .unwrap_or_default();

            Ok(ConflictEntry {
                id: conflict_id.to_owned(),
                scope_key,
                existing_record_id: existing_id,
                proposed_record_id: proposed_id,
                existing_title,
                proposed_title,
                conflict_reason: reason,
                summary,
                status: resolution,
                created_at,
                resolved_at: Some(now.clone()),
            })
        })?;

        self.evict_vector_index(&evict_vec_ids);
        if let Some(proj) = projection_opt
            && self
                .publish_projection_after_commit(db.conn(), &proj)
                .is_err()
        {
            // Pending outbox projection remains durable in SQLite for the next flush.
        }

        Ok(entry)
    }

    /// Lists all active open/deferred high-risk or explicitly release-blocking defects
    /// strictly scoped to the bound project (`shared` + active `worktree_id`).
    ///
    /// 100% read-only safe: works on `open_readonly_offline` and degrades cleanly to an
    /// empty list on pre-v4 databases.
    pub fn list_release_blockers_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
    ) -> T3Result<Vec<ReleaseBlockerDefect>> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        let conn = db.conn();
        if !conn.table_exists(None, "records").map_err(sqlite_err)?
            || !conn
                .column_exists(None, "records", "defect_state")
                .map_err(sqlite_err)?
        {
            return Ok(Vec::new());
        }

        let mut stmt = conn
            .prepare(
                "SELECT r.id, r.title, r.statement, r.defect_state, r.severity, r.release_blocker, \
                        r.evidence_ref, r.updated_at \
                 FROM records r JOIN scopes s USING(scope_key) \
                 WHERE s.project_slug = ?1 \
                   AND (s.worktree_id = '' OR s.worktree_id = ?2) \
                   AND NOT r.deleted \
                   AND r.lifecycle_state = 'active' \
                   AND r.defect_state IN ('open', 'deferred') \
                   AND (r.release_blocker = 1 OR r.severity IN ('critical', 'high')) \
                 ORDER BY r.release_blocker DESC, \
                          CASE r.severity WHEN 'critical' THEN 0 WHEN 'high' THEN 1 ELSE 2 END ASC, \
                          r.updated_at DESC",
            )
            .map_err(sqlite_err)?;

        let rows = stmt
            .query_map(params![bound.slug, bound.worktree_id], |r| {
                let state_raw: String = r.get(3)?;
                let sev_raw: Option<String> = r.get(4)?;
                Ok(ReleaseBlockerDefect {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    content: r.get(2)?,
                    defect_state: parse_defect_state(&state_raw).unwrap_or(DefectState::Open),
                    severity: sev_raw.as_deref().and_then(parse_defect_severity),
                    release_blocker: r.get::<_, i64>(5)? != 0,
                    evidence_ref: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            })
            .map_err(sqlite_err)?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sqlite_err)?);
        }
        Ok(out)
    }

    /// Lists every active defect record in the bound project (`shared` + active
    /// `worktree_id`), ordered release-blocker first, then severity
    /// (`critical` > `high` > `medium` > `low`), then most recently updated.
    ///
    /// With `include_resolved == false` only unresolved defects
    /// (`open`/`deferred`) are returned; resolved `fixed`/`wontfix` rows are
    /// included only when `include_resolved` is `true`. Capped at 100 rows and
    /// read-only safe on pre-v4 databases (degrades to an empty list).
    pub fn list_defects_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        include_resolved: bool,
    ) -> T3Result<Vec<ReleaseBlockerDefect>> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let db = self.lock_db()?;
        let conn = db.conn();
        if !conn.table_exists(None, "records").map_err(sqlite_err)?
            || !conn
                .column_exists(None, "records", "defect_state")
                .map_err(sqlite_err)?
            || !conn
                .column_exists(None, "records", "severity")
                .map_err(sqlite_err)?
            || !conn
                .column_exists(None, "records", "release_blocker")
                .map_err(sqlite_err)?
        {
            return Ok(Vec::new());
        }

        let state_clause = if include_resolved {
            "r.defect_state IS NOT NULL"
        } else {
            "r.defect_state IN ('open', 'deferred')"
        };
        let sql = format!(
            "SELECT r.id, r.title, r.statement, r.defect_state, r.severity, r.release_blocker, \
                    r.evidence_ref, r.updated_at \
             FROM records r JOIN scopes s USING(scope_key) \
             WHERE s.project_slug = ?1 \
               AND (s.worktree_id = '' OR s.worktree_id = ?2) \
               AND NOT r.deleted \
               AND r.lifecycle_state = 'active' \
               AND {state_clause} \
             ORDER BY r.release_blocker DESC, \
                      CASE r.severity WHEN 'critical' THEN 0 WHEN 'high' THEN 1 \
                                      WHEN 'medium' THEN 2 WHEN 'low' THEN 3 ELSE 4 END ASC, \
                      r.updated_at DESC \
             LIMIT 100"
        );
        let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
        let rows = stmt
            .query_map(params![bound.slug, bound.worktree_id], |r| {
                let state_raw: String = r.get(3)?;
                let sev_raw: Option<String> = r.get(4)?;
                Ok(ReleaseBlockerDefect {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    content: r.get(2)?,
                    defect_state: parse_defect_state(&state_raw).unwrap_or(DefectState::Open),
                    severity: sev_raw.as_deref().and_then(parse_defect_severity),
                    release_blocker: r.get::<_, i64>(5)? != 0,
                    evidence_ref: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            })
            .map_err(sqlite_err)?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sqlite_err)?);
        }
        Ok(out)
    }

    /// Read-only whole-project code-anchor drift scan over the bound project's
    /// visible active records (at most `max_records.clamp(1, 200)`).
    ///
    /// Records are copied out under a short `lock_db()` critical section and
    /// the lock is released before any filesystem work. Every anchor target
    /// (inline `path[:line]` tokens and structured anchors alike) is then
    /// read through [`SafePathGuard::read_regular_limited`] anchored at the
    /// bound input root (mirroring `spec_export`): symlink escapes, FIFOs
    /// and other non-regular files, and missing paths all count as
    /// missing/unreadable — symlinks are never followed, FIFOs never block,
    /// and no out-of-repo file is ever probed. Structured anchors additionally
    /// report symbols absent from a readable target file. Only
    /// `record_id` / `title` / `module` / `missing_paths` / `stale_symbols`
    /// are returned (at most 20 drifted items) — record bodies never leave
    /// the vault. `drifted_count` counts every drifted record found, even
    /// beyond the 20-item detail cap.
    pub fn scan_code_anchor_drifts_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        max_records: usize,
    ) -> T3Result<DriftScanReport> {
        let bound = self.bind_from_verified_identity(identity, None)?;
        let limit = max_records.clamp(1, 200);

        // Short DB critical section: copy the candidate records out, then
        // drop the lock before touching the filesystem.
        let mut records = {
            let db = self.lock_db()?;
            let conn = db.conn();
            let owners = assert_project_rows_bound(
                conn,
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                Vec::new()
            } else {
                let mut rows = load_visible_records_ordered(
                    conn,
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    "updated_at DESC, id ASC",
                )?;
                crate::schema::engineering::hydrate(conn, &mut rows)?;
                rows.into_iter()
                    .filter(|r| {
                        record_matches_scope_filter(r, ScopeFilter::Auto, &bound.worktree_id)
                    })
                    .collect::<Vec<_>>()
            }
        };
        records.truncate(limit);
        let total_checked = u64::try_from(records.len()).unwrap_or(u64::MAX);
        let project_root = bound.input_root;
        let guard = SafePathGuard::new(&project_root).ok();

        fn push_unique(list: &mut Vec<String>, value: &str) {
            if !list.iter().any(|existing| existing == value) {
                list.push(value.to_owned());
            }
        }
        // One guarded read per anchor target: Ok(bytes) only for a regular,
        // in-repo, symlink-free file; every error (NotFound, SymlinkEscape,
        // FIFO/non-regular, too large) means missing/unreadable.
        let read_target = |rel: &str| -> Option<Vec<u8>> {
            guard
                .as_ref()
                .and_then(|g| g.read_regular_limited(Path::new(rel), 1024 * 1024).ok())
        };

        let mut drifted_count: u64 = 0;
        let mut items: Vec<CodeAnchorDriftItem> = Vec::new();
        for rec in &records {
            let mut missing_paths: Vec<String> = Vec::new();

            // Search-time inline drift warnings (unioned in and deduplicated;
            // the guarded reads below additionally catch symlink escapes and
            // non-regular files that `detect_code_anchor_drifts` skips).
            let warnings = detect_code_anchor_drifts(std::slice::from_ref(rec), &project_root);
            if let Some(message) = warnings.get(&rec.id)
                && let Some((_, joined)) = message.split_once(": ")
            {
                for rel in joined.split(", ") {
                    let rel = rel.trim();
                    if !rel.is_empty() {
                        push_unique(&mut missing_paths, rel);
                    }
                }
            }

            // Inline `path[:line]` tokens, each verified through the guard.
            for rel in extract_code_anchors(&rec.content) {
                if read_target(&rel).is_none() {
                    push_unique(&mut missing_paths, &rel);
                }
            }

            // Structured anchors: unreadable targets join the missing set
            // (and stale their symbols); symbols absent from a readable
            // target file are stale.
            let mut stale_symbols: Vec<String> = Vec::new();
            if let Some(anchors) = &rec.spec.anchors {
                for anchor in anchors {
                    let rel = anchor.path.trim();
                    if rel.is_empty() {
                        continue;
                    }
                    let symbol = anchor
                        .symbol
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    match read_target(rel) {
                        Some(bytes) => {
                            if let Some(symbol) = symbol
                                && !String::from_utf8_lossy(&bytes).contains(symbol)
                            {
                                push_unique(&mut stale_symbols, symbol);
                            }
                        }
                        None => {
                            push_unique(&mut missing_paths, rel);
                            if let Some(symbol) = symbol {
                                push_unique(&mut stale_symbols, symbol);
                            }
                        }
                    }
                }
            }

            if missing_paths.is_empty() && stale_symbols.is_empty() {
                continue;
            }
            drifted_count += 1;
            if items.len() < 20 {
                items.push(CodeAnchorDriftItem {
                    record_id: rec.id.clone(),
                    title: rec.title.clone(),
                    module: rec.module.as_str().to_owned(),
                    missing_paths,
                    stale_symbols,
                });
            }
        }

        Ok(DriftScanReport {
            total_checked,
            drifted_count,
            items,
        })
    }

    /// Updates the defect lifecycle metadata (`defect_state`, `severity`, `release_blocker`,
    /// `evidence_ref`) on an existing record within the bound project.
    pub fn update_defect_state_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        record_id: &str,
        defect_state: DefectState,
        severity: Option<DefectSeverity>,
        release_blocker: Option<bool>,
        evidence_ref: Option<&str>,
    ) -> T3Result<MemoryRecord> {
        self.require_writable()?;
        if let Some(ev) = evidence_ref
            && contains_secret(ev)
        {
            return Err(T3Error::SecretDetected {
                context: SECRET_ERROR.to_owned(),
            });
        }
        let bound = self.bind_from_verified_identity(identity, None)?;
        let _locks = self.acquire_write_locks()?;
        let db = self.lock_db()?;
        let now = now_iso();

        let updated = run_in_immediate_tx(db.conn(), |tx| {
            let existing = get_scoped_record_by_id(tx, record_id, &bound.slug, &bound.worktree_id)?;
            let Some(mut rec) = existing else {
                return Err(T3Error::Other(format!(
                    "record not found in bound project: {record_id}"
                )));
            };
            // Preserve governance metadata the caller omitted: read the
            // record's current severity/blocker inside this same write
            // transaction (hydrated from the row being updated) instead of
            // deriving the blocker solely from the request parameters.
            crate::schema::engineering::hydrate(tx, std::slice::from_mut(&mut rec))?;
            let next_severity = severity.or(rec.spec.severity);
            let existing_blocker = rec.spec.release_blocker.unwrap_or(false);
            let next_blocker = match defect_state {
                DefectState::Fixed | DefectState::Wontfix => release_blocker.unwrap_or(false),
                DefectState::Open | DefectState::Deferred => match release_blocker {
                    Some(flag) => flag,
                    None => {
                        existing_blocker
                            || matches!(
                                next_severity,
                                Some(DefectSeverity::Critical | DefectSeverity::High)
                            )
                    }
                },
            };
            tx.execute(
                "UPDATE records SET \
                 defect_state = ?1, \
                 severity = COALESCE(?2, severity), \
                 release_blocker = ?3, \
                 evidence_ref = COALESCE(?4, evidence_ref), \
                 updated_at = ?5 \
                 WHERE id = ?6",
                params![
                    defect_state.as_str(),
                    next_severity.map(DefectSeverity::as_str),
                    i64::from(next_blocker),
                    evidence_ref,
                    now,
                    record_id,
                ],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "UPDATE scopes SET record_gen = record_gen + 1, updated_at = ?1 \
                 WHERE scope_key = (SELECT scope_key FROM records WHERE id = ?2)",
                params![now, record_id],
            )
            .map_err(sqlite_err)?;
            rec.updated_at = now;
            crate::schema::engineering::hydrate(tx, std::slice::from_mut(&mut rec))?;
            Ok(rec)
        })?;

        Ok(updated)
    }

    /// Retires active `companion_boss`-origin records matching `evidence_ref` in the
    /// bound project so obsoleting a boss boundary in Companion immediately retires its
    /// Vault A mirror without deleting audit history.
    pub fn retire_companion_boundary_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        evidence_ref: &str,
    ) -> T3Result<usize> {
        self.require_writable()?;
        if evidence_ref.trim().is_empty() {
            return Ok(0);
        }
        let bound = self.bind_from_verified_identity(identity, None)?;
        let _locks = self.acquire_write_locks()?;
        let _sync_report = self.sync_under_lock(&bound)?;
        let db = self.lock_db()?;
        let now = now_iso();
        let mut evict_vec_ids: Vec<String> = Vec::new();
        let mut projection_opt: Option<PendingProjection> = None;

        let changed = run_in_immediate_tx(db.conn(), |tx| {
            let targets: Vec<(String, String, String)> = {
                let mut stmt = tx
                    .prepare(
                        "SELECT id, legacy_module, scope_key FROM records \
                         WHERE scope_key IN ( \
                           SELECT scope_key FROM scopes \
                           WHERE project_slug = ?1 AND (worktree_id = '' OR worktree_id = ?2) \
                         ) \
                         AND source_origin = 'companion_boss' \
                         AND evidence_ref = ?3 \
                         AND lifecycle_state = 'active' \
                         AND NOT deleted",
                    )
                    .map_err(sqlite_err)?;
                let rows = stmt
                    .query_map(
                        params![bound.slug, bound.worktree_id, evidence_ref.trim()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .map_err(sqlite_err)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row.map_err(sqlite_err)?);
                }
                out
            };

            let mut retired_count = 0usize;
            let mut affected_modules: Vec<t3_protocol::memory::MemoryModule> = Vec::new();
            let mut touched_scopes: HashSet<String> = HashSet::new();
            for (rec_id, mod_raw, sk) in targets {
                let new_rev = generate_revision_id();
                let n = tx
                    .execute(
                        "UPDATE records SET lifecycle_state = 'retired', current_rev_id = ?1, \
                         updated_at = ?2 WHERE id = ?3 AND lifecycle_state = 'active'",
                        params![new_rev, now, rec_id],
                    )
                    .map_err(sqlite_err)?;
                if n == 1 {
                    delete_fts_entry_by_id(tx, &rec_id)?;
                    delete_vector(tx, &rec_id)?;
                    evict_vec_ids.push(rec_id);
                    let m = parse_module(&mod_raw);
                    if !affected_modules.contains(&m) {
                        affected_modules.push(m);
                    }
                    touched_scopes.insert(sk);
                    retired_count += 1;
                }
            }
            if !touched_scopes.is_empty() {
                bump_scopes_record_gen(tx, &touched_scopes, &now)?;
            }
            if !affected_modules.is_empty() {
                let wid_hints = if !bound.worktree_id.is_empty() {
                    vec![bound.worktree_id.clone()]
                } else {
                    Vec::new()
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
            Ok(retired_count)
        })?;

        self.evict_vector_index(&evict_vec_ids);
        if let Some(proj) = projection_opt
            && self
                .publish_projection_after_commit(db.conn(), &proj)
                .is_err()
        {
            // Pending outbox projection remains durable in SQLite for the next flush.
        }
        Ok(changed)
    }

    pub(super) fn evict_vector_index(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(mut idx) = self.vector_index.write() {
            for id in ids {
                idx.remove(id);
            }
        }
    }
}

pub(super) fn bump_scopes_record_gen(
    tx: &Connection,
    scope_keys: &HashSet<String>,
    now: &str,
) -> T3Result<()> {
    for sk in scope_keys {
        tx.execute(
            "UPDATE scopes SET record_gen = record_gen + 1, updated_at = ?1 WHERE scope_key = ?2",
            params![now, sk],
        )
        .map_err(sqlite_err)?;
    }
    Ok(())
}

fn refresh_fts_for_id(tx: &Connection, id: &str, slug: &str) -> T3Result<()> {
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT title, statement, tags_json FROM records WHERE id = ?1 AND NOT deleted",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(sqlite_err)?;
    delete_fts_entry_by_id(tx, id)?;
    if let Some((title, body, tags_raw)) = row {
        let tags_vec: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
        let tags_text = tags_vec.join(" ");
        index_document(tx, id, slug, &title, &body, &tags_text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::tests_harness::{TestEnv, base_save};
    use t3_core::VerifiedProjectIdentity;
    use t3_protocol::memory::{MemoryModule, RecordSpec};

    #[test]
    fn dream_master_toggle_cooldown_delta_and_conflict_never_auto_overwrites() -> T3Result<()> {
        let env = TestEnv::new("dream-pass-a");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        // Default config: auto_enabled = true, cooldown = 600s (10 min).
        let st = vault.dream_status_with_identity(&id)?;
        assert!(st.auto_enabled);
        assert_eq!(st.cooldown_secs, DEFAULT_DREAM_COOLDOWN_SECS);

        // Save a protected boss constraint.
        let mut rule_old = base_save(
            &env.primary_repo,
            "SQLite WAL 约束",
            "永远不要关闭 SQLite WAL 模式，必须开启以保障并发读取。",
        );
        rule_old.module = Some(MemoryModule::Constraints);
        rule_old.tags = vec!["pinned".to_owned(), "core".to_owned()];
        rule_old.spec = RecordSpec {
            source_origin: Some(SourceOrigin::CompanionBoss),
            ..RecordSpec::default()
        };
        let saved_old = vault.save_with_identity(&id, &rule_old)?;
        let old_id = saved_old
            .item
            .as_ref()
            .map(|i| i.id.clone())
            .ok_or_else(|| T3Error::Other("missing saved_old".into()))?;

        // Save a conflicting rule (polarity flip, auto_evolve disabled so both coexist as input to Pass A).
        let mut rule_new = base_save(
            &env.primary_repo,
            "SQLite WAL 约束",
            "建议允许关闭 SQLite WAL 模式，可以使用普通 journal 替代。",
        );
        rule_new.module = Some(MemoryModule::Constraints);
        let saved_new = vault.save_with_identity_and_options(
            &id,
            &rule_new,
            crate::SaveOptions { auto_evolve: false },
        )?;
        let new_id = saved_new
            .item
            .as_ref()
            .map(|i| i.id.clone())
            .ok_or_else(|| T3Error::Other("missing saved_new".into()))?;

        // Master toggle OFF blocks background auto-dream with zero work.
        vault.set_dream_config_with_identity(&id, Some(false), None)?;
        let skipped_off = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: false,
                now_ms: Some(1_000_000),
                extra_source_hash: None,
            },
        )?;
        assert!(!skipped_off.ran);
        assert_eq!(skipped_off.skipped_reason.as_deref(), Some("disabled"));

        // Re-enable master toggle -> first Pass A runs and queues conflict WITHOUT overwriting old rule!
        vault.set_dream_config_with_identity(&id, Some(true), Some(600))?;
        let run1 = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: false,
                now_ms: Some(1_000_000),
                extra_source_hash: None,
            },
        )?;
        assert!(run1.ran);
        assert_eq!(run1.conflicts_queued, 1);
        assert_eq!(run1.open_conflicts, 1);

        // Within 10-minute cooldown -> skipped with cooldown reason.
        let run_cool = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: false,
                now_ms: Some(1_000_000 + 300_000),
                extra_source_hash: None,
            },
        )?;
        assert!(!run_cool.ran);
        assert_eq!(run_cool.skipped_reason.as_deref(), Some("cooldown"));
        assert_eq!(run_cool.next_eligible_in_secs, Some(300));

        // After 10-minute cooldown with ZERO new changes -> skipped by delta gate!
        let run_nodelta = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: false,
                now_ms: Some(1_000_000 + 601_000),
                extra_source_hash: None,
            },
        )?;
        assert!(!run_nodelta.ran);
        assert_eq!(run_nodelta.skipped_reason.as_deref(), Some("no_delta"));

        // Verify boss conflict queue has the open conflict and neither record was overwritten.
        let conflicts = vault.list_conflicts_with_identity(&id, true)?;
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].existing_record_id, old_id);
        assert_eq!(conflicts[0].proposed_record_id, new_id);

        // Boss resolves conflict by keeping the old rule.
        let resolved = vault.resolve_conflict_with_identity(
            &id,
            &conflicts[0].id,
            ConflictStatus::ResolvedKeepOld,
            None,
        )?;
        assert_eq!(resolved.status, ConflictStatus::ResolvedKeepOld);
        assert!(vault.list_conflicts_with_identity(&id, true)?.is_empty());

        Ok(())
    }

    #[test]
    fn high_risk_skipped_bug_blocks_release_until_fixed_and_works_readonly() -> T3Result<()> {
        let env = TestEnv::new("release-blocker");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        // Save a high-severity deferred bug (skipped during coding).
        let mut defect = base_save(
            &env.primary_repo,
            "支付回调幂等校验缺失",
            "高并发重复回调时未加唯一索引锁，临时跳过待发版前补齐。",
        );
        defect.module = Some(MemoryModule::Pitfalls);
        defect.spec = RecordSpec {
            source_origin: Some(SourceOrigin::Agent),
            defect_state: Some(DefectState::Deferred),
            severity: Some(DefectSeverity::High),
            release_blocker: Some(true),
            evidence_ref: Some("src/billing/webhook.rs:88".to_owned()),
            ..RecordSpec::default()
        };
        let saved = vault.save_with_identity(&id, &defect)?;
        let defect_id = saved
            .item
            .as_ref()
            .map(|i| i.id.clone())
            .ok_or_else(|| T3Error::Other("missing defect".into()))?;

        // Read-only offline vault (as used by `t3-hub gate --release`) detects the blocker!
        let ro_vault = MemoryVault::open_readonly_offline(&env.vault_dir)?;
        let blockers = ro_vault.list_release_blockers_with_identity(&id)?;
        assert_eq!(blockers.len(), 1);
        assert_eq!(blockers[0].id, defect_id);
        assert_eq!(blockers[0].defect_state, DefectState::Deferred);
        assert_eq!(blockers[0].severity, Some(DefectSeverity::High));
        assert!(blockers[0].release_blocker);

        // Once fixed, release gate is unblocked.
        vault.update_defect_state_with_identity(
            &id,
            &defect_id,
            DefectState::Fixed,
            None,
            Some(false),
            Some("commit:abc123"),
        )?;
        let ro_vault2 = MemoryVault::open_readonly_offline(&env.vault_dir)?;
        assert!(
            ro_vault2
                .list_release_blockers_with_identity(&id)?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn dream_exact_dedup_never_swallows_open_or_deferred_defects_or_distinct_metadata()
    -> T3Result<()> {
        let env = TestEnv::new("dream-no-swallow-defect");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        // 1. Older ordinary pitfall note with identical body text to a later critical defect.
        let mut old_note = base_save(
            &env.primary_repo,
            "历史排查笔记",
            "支付回调未做幂等去重，重复通知会导致重复扣款。",
        );
        old_note.module = Some(MemoryModule::Pitfalls);
        vault.save_with_identity(&id, &old_note)?;

        // 2. Newer high-risk deferred release-blocking defect sharing the same body text.
        let mut defect = base_save(
            &env.primary_repo,
            "高危跳过 Bug：支付回调重入",
            "支付回调未做幂等去重，重复通知会导致重复扣款。",
        );
        defect.module = Some(MemoryModule::Pitfalls);
        defect.spec = RecordSpec {
            source_origin: Some(SourceOrigin::Agent),
            defect_state: Some(DefectState::Deferred),
            severity: Some(DefectSeverity::Critical),
            release_blocker: Some(true),
            evidence_ref: Some("src/pay.rs:42".to_owned()),
            ..RecordSpec::default()
        };
        let saved_defect = vault.save_with_identity(&id, &defect)?;
        let defect_id = saved_defect
            .item
            .as_ref()
            .map(|i| i.id.clone())
            .unwrap_or_default();

        // 3. Two ordinary notes with identical body but distinct titles / evidence refs -> must NOT merge.
        let mut meta_a = base_save(
            &env.primary_repo,
            "超时规则 A",
            "网关默认超时上限保持 30 秒不变。",
        );
        meta_a.module = Some(MemoryModule::Topics);
        meta_a.spec.evidence_ref = Some("src/gateway.rs:10".to_owned());
        vault.save_with_identity(&id, &meta_a)?;

        let mut meta_b = base_save(
            &env.primary_repo,
            "超时规则 B",
            "网关默认超时上限保持 30 秒不变。",
        );
        meta_b.module = Some(MemoryModule::Topics);
        meta_b.spec.evidence_ref = Some("src/worker.rs:88".to_owned());
        vault.save_with_identity(&id, &meta_b)?;

        // 4. Two genuinely identical non-protected, non-defect ordinary notes -> SHOULD deduplicate.
        // Slight whitespace difference bypasses write-time exact dedup while producing the same
        // normalized content hash, exercising Pass A exact dedup directly.
        let mut dup_1 = base_save(
            &env.primary_repo,
            "普通构建设定",
            "发布前先跑完 clippy 检查。",
        );
        dup_1.module = Some(MemoryModule::Topics);
        vault.save_with_identity(&id, &dup_1)?;

        let mut dup_2 = base_save(
            &env.primary_repo,
            "普通构建设定",
            "发布前先跑完  clippy  检查。",
        );
        dup_2.module = Some(MemoryModule::Topics);
        vault.save_with_identity(&id, &dup_2)?;

        let blockers_before = vault.list_release_blockers_with_identity(&id)?;
        assert_eq!(blockers_before.len(), 1);
        assert_eq!(blockers_before[0].id, defect_id);

        let res = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: true,
                now_ms: Some(1_700_000_000_000),
                extra_source_hash: None,
            },
        )?;
        assert!(res.ran);
        assert_eq!(
            res.merged_exact_duplicates, 1,
            "only the truly identical non-defect duplicate should be merged: {res:?}"
        );

        // Critical invariant: release blockers MUST NEVER decrease after Dream Pass A!
        let blockers_after = vault.list_release_blockers_with_identity(&id)?;
        assert_eq!(
            blockers_after.len(),
            blockers_before.len(),
            "Dream Pass A swallowed a release-blocking defect!"
        );
        assert_eq!(blockers_after[0].id, defect_id);

        // Both distinct-title / distinct-evidence ordinary notes must remain active.
        let search_meta = vault.search_with_identity(
            &id,
            &serde_json::from_value(serde_json::json!({
                "query": "超时上限保持 30 秒",
                "limit": 10
            }))
            .map_err(|e| T3Error::Other(e.to_string()))?,
        )?;
        assert_eq!(
            search_meta.items.len(),
            2,
            "distinct title/evidence records must not be collapsed: {:?}",
            search_meta.items
        );
        Ok(())
    }

    #[test]
    fn dream_war_report_persists_and_skipped_outcomes_preserve_last_counts() -> T3Result<()> {
        let env = TestEnv::new("dream-war-report");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        let mut rule_old = base_save(
            &env.primary_repo,
            "SQLite WAL 约束",
            "永远不要关闭 SQLite WAL 模式，必须开启以保障并发读取。",
        );
        rule_old.module = Some(MemoryModule::Constraints);
        rule_old.tags = vec!["pinned".to_owned(), "core".to_owned()];
        rule_old.spec = RecordSpec {
            source_origin: Some(SourceOrigin::CompanionBoss),
            ..RecordSpec::default()
        };
        vault.save_with_identity(&id, &rule_old)?;

        let mut rule_new = base_save(
            &env.primary_repo,
            "SQLite WAL 约束",
            "建议允许关闭 SQLite WAL 模式，可以使用普通 journal 替代。",
        );
        rule_new.module = Some(MemoryModule::Constraints);
        vault.save_with_identity_and_options(
            &id,
            &rule_new,
            crate::SaveOptions { auto_evolve: false },
        )?;

        // A completed Pass A persists its war report (1 conflict queued).
        let run1 = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: true,
                now_ms: Some(1_700_000_000_000),
                extra_source_hash: None,
            },
        )?;
        assert!(run1.ran);
        assert_eq!(run1.conflicts_queued, 1);
        assert_eq!(run1.state.last_outcome, "ran");
        assert_eq!(run1.state.last_conflicts_queued, 1);
        assert_eq!(run1.state.last_merged_count, 0);
        let persisted = vault.dream_status_with_identity(&id)?;
        assert_eq!(persisted.last_outcome, "ran");
        assert_eq!(persisted.last_conflicts_queued, 1);

        // Cooldown skip: lightweight outcome recorded, counts NOT cleared.
        vault.set_dream_config_with_identity(&id, Some(true), Some(600))?;
        let run_cool = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: false,
                now_ms: Some(1_700_000_000_000 + 300_000),
                extra_source_hash: None,
            },
        )?;
        assert!(!run_cool.ran);
        assert_eq!(run_cool.skipped_reason.as_deref(), Some("cooldown"));
        assert_eq!(run_cool.state.last_outcome, "skipped_cooldown");
        assert_eq!(run_cool.state.last_conflicts_queued, 1);
        let after_cool = vault.dream_status_with_identity(&id)?;
        assert_eq!(after_cool.last_outcome, "skipped_cooldown");
        assert_eq!(after_cool.last_conflicts_queued, 1);
        assert_eq!(after_cool.last_merged_count, 0);

        // No-delta skip after cooldown: counts still preserved.
        let run_nodelta = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: false,
                now_ms: Some(1_700_000_000_000 + 601_000),
                extra_source_hash: None,
            },
        )?;
        assert!(!run_nodelta.ran);
        assert_eq!(run_nodelta.skipped_reason.as_deref(), Some("no_delta"));
        assert_eq!(run_nodelta.state.last_outcome, "skipped_no_delta");
        assert_eq!(run_nodelta.state.last_conflicts_queued, 1);
        let after_nodelta = vault.dream_status_with_identity(&id)?;
        assert_eq!(after_nodelta.last_outcome, "skipped_no_delta");
        assert_eq!(after_nodelta.last_conflicts_queued, 1);
        Ok(())
    }

    #[test]
    fn dream_state_readonly_old_database_without_new_columns_falls_back_to_zero() -> T3Result<()> {
        let env = TestEnv::new("dream-legacy-ro");
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        {
            let vault = MemoryVault::open_offline(&env.vault_dir)?;
            vault.set_dream_config_with_identity(&id, Some(true), Some(600))?;
        }
        // Simulate a pre-war-report database: drop the three appended columns.
        {
            let conn = Connection::open(env.vault_dir.join("index.sqlite")).map_err(sqlite_err)?;
            conn.execute_batch(
                "ALTER TABLE dream_state DROP COLUMN last_merged_count; \
                 ALTER TABLE dream_state DROP COLUMN last_conflicts_queued; \
                 ALTER TABLE dream_state DROP COLUMN last_outcome;",
            )
            .map_err(sqlite_err)?;
        }
        // Read-only open must not report `no such column`; counts fall back to 0 / "".
        let ro = MemoryVault::open_readonly_offline(&env.vault_dir)?;
        let st = ro.dream_status_with_identity(&id)?;
        assert_eq!(st.last_merged_count, 0);
        assert_eq!(st.last_conflicts_queued, 0);
        assert_eq!(st.last_outcome, "");
        assert!(st.auto_enabled);
        assert_eq!(st.cooldown_secs, DEFAULT_DREAM_COOLDOWN_SECS);
        drop(ro);

        // A writable reopen appends the columns idempotently, preserving the row.
        {
            let vault = MemoryVault::open_offline(&env.vault_dir)?;
            let st2 = vault.dream_status_with_identity(&id)?;
            assert!(st2.auto_enabled);
            assert_eq!(st2.cooldown_secs, DEFAULT_DREAM_COOLDOWN_SECS);
        }
        let conn = Connection::open(env.vault_dir.join("index.sqlite")).map_err(sqlite_err)?;
        let mut stmt = conn
            .prepare("PRAGMA table_info(dream_state)")
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(sqlite_err)?;
        let cols: Vec<String> = rows.collect::<Result<_, _>>().map_err(sqlite_err)?;
        for expected in ["last_merged_count", "last_conflicts_queued", "last_outcome"] {
            assert!(
                cols.iter().any(|c| c == expected),
                "missing {expected}: {cols:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn list_defects_orders_filters_resolved_and_rpc_marks() -> T3Result<()> {
        let env = TestEnv::new("defects-list-rpc");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        let save_defect = |title: &str,
                           content: &str,
                           state: DefectState,
                           severity: DefectSeverity,
                           blocker: bool|
         -> T3Result<String> {
            let mut req = base_save(&env.primary_repo, title, content);
            req.module = Some(MemoryModule::Pitfalls);
            req.spec = RecordSpec {
                source_origin: Some(SourceOrigin::Agent),
                defect_state: Some(state),
                severity: Some(severity),
                release_blocker: Some(blocker),
                evidence_ref: Some("src/pay.rs:42".to_owned()),
                ..RecordSpec::default()
            };
            let saved = vault.save_with_identity(&id, &req)?;
            saved
                .item
                .map(|i| i.id)
                .ok_or_else(|| T3Error::Other("missing defect id".into()))
        };

        let blocker_id = save_defect(
            "关键缺陷：回调幂等缺失",
            "重复回调可能重复扣款，必须先补唯一约束。",
            DefectState::Deferred,
            DefectSeverity::Critical,
            true,
        )?;
        let low_id = save_defect(
            "低危缺陷：日志格式不一致",
            "日志字段顺序与约定不一致，待统一。",
            DefectState::Open,
            DefectSeverity::Low,
            false,
        )?;
        let fixed_id = save_defect(
            "已修复缺陷：空指针风险",
            "空值输入已在入口处增加守卫。",
            DefectState::Fixed,
            DefectSeverity::Medium,
            false,
        )?;

        let unresolved = vault.list_defects_with_identity(&id, false)?;
        assert_eq!(
            unresolved.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            vec![blocker_id.as_str(), low_id.as_str()]
        );
        let all = vault.list_defects_with_identity(&id, true)?;
        assert_eq!(
            all.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            vec![blocker_id.as_str(), fixed_id.as_str(), low_id.as_str()]
        );

        let root = env.primary_repo.to_string_lossy().into_owned();
        let listed = crate::rpc::rpc_defects(
            &vault,
            &serde_json::json!({"projectRoot": root, "action": "list"}),
        );
        assert_eq!(listed["ok"], true, "{listed}");
        assert_eq!(listed["defects"].as_array().map_or(0, Vec::len), 2);
        assert_eq!(listed["openCount"], 2);
        assert_eq!(listed["blockerCount"], 1);

        let marked = crate::rpc::rpc_defects(
            &vault,
            &serde_json::json!({
                "projectRoot": root, "action": "mark", "id": low_id,
                "defectState": "fixed", "severity": "low",
                "releaseBlocker": false, "evidenceRef": "commit:defectfix1"
            }),
        );
        assert_eq!(marked["ok"], true, "{marked}");
        assert_eq!(marked["item"]["defectState"], "fixed");
        assert_eq!(marked["defect"]["id"], low_id);

        let after = crate::rpc::rpc_defects(&vault, &serde_json::json!({"projectRoot": root}));
        assert_eq!(
            after["defects"].as_array().map_or(0, Vec::len),
            1,
            "{after}"
        );
        let after_all = crate::rpc::rpc_defects(
            &vault,
            &serde_json::json!({"projectRoot": root, "includeResolved": true}),
        );
        assert_eq!(after_all["defects"].as_array().map_or(0, Vec::len), 3);

        for invalid in [
            serde_json::json!({"projectRoot": root, "action": "mark", "defectState": "fixed"}),
            serde_json::json!({"projectRoot": root, "action": "mark", "id": blocker_id, "defectState": "bogus"}),
            serde_json::json!({"projectRoot": root, "action": "explode"}),
        ] {
            let res = crate::rpc::rpc_defects(&vault, &invalid);
            assert_eq!(res["ok"], false, "{res}");
        }
        Ok(())
    }

    #[test]
    fn scan_code_anchor_drifts_reports_missing_paths_without_leaking_content() -> T3Result<()> {
        let env = TestEnv::new("drift-scan");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        std::fs::create_dir_all(env.primary_repo.join("src"))?;
        std::fs::write(env.primary_repo.join("src/live.rs"), "pub fn alive() {}\n")?;

        let mut rec1 = base_save(
            &env.primary_repo,
            "锚点记录一",
            "实现参考 src/live.rs 与 src/definitely_missing_xyz.rs，标记 UNIQUE_BODY_MARKER_12345 不应外泄。",
        );
        rec1.module = Some(MemoryModule::Topics);
        let saved1 = vault.save_with_identity_and_options(
            &id,
            &rec1,
            crate::SaveOptions { auto_evolve: false },
        )?;
        let id1 = saved1
            .item
            .map(|i| i.id)
            .ok_or_else(|| T3Error::Other("missing rec1 id".into()))?;

        let mut rec2 = base_save(
            &env.primary_repo,
            "锚点记录二",
            "入口位于 src/live.rs，具体函数见符号表。",
        );
        rec2.module = Some(MemoryModule::Architecture);
        rec2.spec = RecordSpec {
            // Structured saves without verified evidence land in Candidate
            // quarantine (invisible to the scan); pin Verified so the record
            // stays in the visible active set like rec1.
            evidence_state: Some(t3_protocol::memory::EvidenceState::Verified),
            vault_tier: Some(t3_protocol::memory::VaultTier::Verified),
            anchors: Some(vec![t3_protocol::memory::CodeAnchor {
                path: "src/live.rs".to_owned(),
                symbol: Some("nonexistent_symbol_xyz".to_owned()),
                commit: None,
                test_ref: None,
                content_sha: None,
            }]),
            ..RecordSpec::default()
        };
        let saved2 = vault.save_with_identity_and_options(
            &id,
            &rec2,
            crate::SaveOptions { auto_evolve: false },
        )?;
        let id2 = saved2
            .item
            .map(|i| i.id)
            .ok_or_else(|| T3Error::Other("missing rec2 id".into()))?;

        let report = vault.scan_code_anchor_drifts_with_identity(&id, 200)?;
        assert!(report.total_checked >= 2, "{report:?}");
        assert!(report.drifted_count >= 2, "{report:?}");

        let item1 = report
            .items
            .iter()
            .find(|i| i.record_id == id1)
            .ok_or_else(|| T3Error::Other("missing drift item1".into()))?;
        assert!(
            item1
                .missing_paths
                .iter()
                .any(|p| p == "src/definitely_missing_xyz.rs"),
            "{item1:?}"
        );
        let item2 = report
            .items
            .iter()
            .find(|i| i.record_id == id2)
            .ok_or_else(|| T3Error::Other("missing drift item2".into()))?;
        assert!(
            item2
                .stale_symbols
                .iter()
                .any(|s| s == "nonexistent_symbol_xyz"),
            "{item2:?}"
        );

        let serialized = serde_json::to_string(&report)
            .map_err(|e| T3Error::Other(format!("serialize report: {e}")))?;
        assert!(
            !serialized.contains("UNIQUE_BODY_MARKER_12345"),
            "drift scan leaked record body: {serialized}"
        );

        let root = env.primary_repo.to_string_lossy().into_owned();
        let rpc = crate::rpc::rpc_drift_scan(&vault, &serde_json::json!({"projectRoot": root}));
        assert_eq!(rpc["ok"], true, "{rpc}");
        assert!(
            rpc["driftedCount"].as_u64().is_some_and(|n| n >= 2),
            "{rpc}"
        );
        let rpc_text = rpc.to_string();
        assert!(!rpc_text.contains("UNIQUE_BODY_MARKER_12345"), "{rpc_text}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn scan_code_anchor_drifts_symlink_escape_is_missing_not_followed() -> T3Result<()> {
        let env = TestEnv::new("drift-symlink");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        std::fs::create_dir_all(env.primary_repo.join("src"))?;
        let outside = env.root.join("outside_secret.rs");
        std::fs::write(&outside, "pub fn secret_sym() {}\n")?;
        std::os::unix::fs::symlink(&outside, env.primary_repo.join("src/linked.rs"))?;

        let mut rec = base_save(
            &env.primary_repo,
            "软链锚点记录",
            "入口位于 src/linked.rs，具体函数见符号表。",
        );
        rec.module = Some(MemoryModule::Architecture);
        rec.spec = RecordSpec {
            evidence_state: Some(t3_protocol::memory::EvidenceState::Verified),
            vault_tier: Some(t3_protocol::memory::VaultTier::Verified),
            anchors: Some(vec![t3_protocol::memory::CodeAnchor {
                path: "src/linked.rs".to_owned(),
                symbol: Some("secret_sym".to_owned()),
                commit: None,
                test_ref: None,
                content_sha: None,
            }]),
            ..RecordSpec::default()
        };
        let saved = vault.save_with_identity_and_options(
            &id,
            &rec,
            crate::SaveOptions { auto_evolve: false },
        )?;
        let rec_id = saved
            .item
            .map(|i| i.id)
            .ok_or_else(|| T3Error::Other("missing symlink record id".into()))?;

        let report = vault.scan_code_anchor_drifts_with_identity(&id, 200)?;
        let item = report
            .items
            .iter()
            .find(|i| i.record_id == rec_id)
            .ok_or_else(|| {
                T3Error::Other(format!(
                    "symlink anchor was followed/passed instead of reported missing: {report:?}"
                ))
            })?;
        assert!(
            item.missing_paths.iter().any(|p| p == "src/linked.rs"),
            "{item:?}"
        );
        assert!(
            item.stale_symbols.iter().any(|s| s == "secret_sym"),
            "{item:?}"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn scan_code_anchor_drifts_fifo_returns_promptly_without_blocking() -> T3Result<()> {
        let env = TestEnv::new("drift-fifo");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        std::fs::create_dir_all(env.primary_repo.join("src"))?;
        let fifo = env.primary_repo.join("src/pipe.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .map_err(|e| T3Error::Other(format!("mkfifo spawn: {e}")))?;
        assert!(status.success(), "mkfifo failed: {status}");

        let mut rec = base_save(
            &env.primary_repo,
            "管道锚点记录",
            "数据流位于 src/pipe.fifo，具体函数见符号表。",
        );
        rec.module = Some(MemoryModule::Architecture);
        rec.spec = RecordSpec {
            evidence_state: Some(t3_protocol::memory::EvidenceState::Verified),
            vault_tier: Some(t3_protocol::memory::VaultTier::Verified),
            anchors: Some(vec![t3_protocol::memory::CodeAnchor {
                path: "src/pipe.fifo".to_owned(),
                symbol: Some("fifo_symbol".to_owned()),
                commit: None,
                test_ref: None,
                content_sha: None,
            }]),
            ..RecordSpec::default()
        };
        let saved = vault.save_with_identity_and_options(
            &id,
            &rec,
            crate::SaveOptions { auto_evolve: false },
        )?;
        let rec_id = saved
            .item
            .map(|i| i.id)
            .ok_or_else(|| T3Error::Other("missing fifo record id".into()))?;

        let started = std::time::Instant::now();
        let report = vault.scan_code_anchor_drifts_with_identity(&id, 200)?;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "drift scan blocked on FIFO for {:?}",
            started.elapsed()
        );
        let item = report
            .items
            .iter()
            .find(|i| i.record_id == rec_id)
            .ok_or_else(|| T3Error::Other("fifo anchor not reported missing".into()))?;
        assert!(
            item.missing_paths.iter().any(|p| p == "src/pipe.fifo"),
            "{item:?}"
        );
        Ok(())
    }

    #[test]
    fn defect_mark_omitting_optional_fields_preserves_release_blocker() -> T3Result<()> {
        let env = TestEnv::new("defect-blocker-preserve");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let root = env.primary_repo.to_string_lossy().into_owned();

        let save_defect = |title: &str,
                           content: &str,
                           severity: DefectSeverity,
                           blocker: bool|
         -> T3Result<String> {
            let mut req = base_save(&env.primary_repo, title, content);
            req.module = Some(MemoryModule::Pitfalls);
            req.spec = RecordSpec {
                source_origin: Some(SourceOrigin::Agent),
                defect_state: Some(DefectState::Open),
                severity: Some(severity),
                release_blocker: Some(blocker),
                evidence_ref: Some("src/pay.rs:42".to_owned()),
                ..RecordSpec::default()
            };
            let saved = vault.save_with_identity(&id, &req)?;
            saved
                .item
                .map(|i| i.id)
                .ok_or_else(|| T3Error::Other("missing defect id".into()))
        };

        // Medium blocker marked `deferred` with severity/releaseBlocker omitted
        // must keep release_blocker=true and stay on the release gate.
        let medium_id = save_defect(
            "中危缺陷：回调重试无上限",
            "重试无退避可能放大故障，暂列发布阻断项。",
            DefectSeverity::Medium,
            true,
        )?;
        let marked = crate::rpc::rpc_defects(
            &vault,
            &serde_json::json!({
                "projectRoot": root, "action": "mark", "id": medium_id,
                "defectState": "deferred"
            }),
        );
        assert_eq!(marked["ok"], true, "{marked}");
        assert_eq!(marked["item"]["releaseBlocker"], true, "{marked}");
        assert_eq!(marked["item"]["severity"], "medium", "{marked}");
        let blockers = vault.list_release_blockers_with_identity(&id)?;
        assert!(
            blockers.iter().any(|d| d.id == medium_id),
            "medium blocker fell off release gate: {blockers:?}"
        );

        // High defect with only evidenceRef appended (still open) keeps blocker.
        let high_id = save_defect(
            "高危缺陷：订单状态可跳变",
            "状态机未校验前置状态，列为发布阻断项。",
            DefectSeverity::High,
            true,
        )?;
        let marked_high = crate::rpc::rpc_defects(
            &vault,
            &serde_json::json!({
                "projectRoot": root, "action": "mark", "id": high_id,
                "defectState": "open", "evidenceRef": "commit:evidenceonly1"
            }),
        );
        assert_eq!(marked_high["ok"], true, "{marked_high}");
        assert_eq!(marked_high["item"]["releaseBlocker"], true, "{marked_high}");
        let listed = crate::rpc::rpc_defects(
            &vault,
            &serde_json::json!({"projectRoot": root, "action": "list"}),
        );
        assert_eq!(listed["blockerCount"], 2, "{listed}");

        // Marking fixed with releaseBlocker omitted clears the blocker.
        let fixed = crate::rpc::rpc_defects(
            &vault,
            &serde_json::json!({
                "projectRoot": root, "action": "mark", "id": medium_id,
                "defectState": "fixed"
            }),
        );
        assert_eq!(fixed["ok"], true, "{fixed}");
        assert_eq!(fixed["item"]["releaseBlocker"], false, "{fixed}");
        let blockers_after = vault.list_release_blockers_with_identity(&id)?;
        assert!(
            !blockers_after.iter().any(|d| d.id == medium_id),
            "fixed defect still blocks release: {blockers_after:?}"
        );
        assert!(blockers_after.iter().any(|d| d.id == high_id));
        Ok(())
    }

    #[test]
    fn dream_pass_a_and_resolve_sync_markdown_outbox_and_no_delta_after_dedup() -> T3Result<()> {
        let env = TestEnv::new("dream-md-outbox");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;

        // 1. Save two whitespace-variant exact duplicate active records -> both projected into constraints.md.
        let mut r1 = base_save(
            &env.primary_repo,
            "唯一幂等键规范",
            "支付回调必须按 order_id 加幂等锁。",
        );
        r1.module = Some(MemoryModule::Constraints);
        let saved1 = vault.save_with_identity(&id, &r1)?;
        let keeper_id = saved1
            .item
            .map(|i| i.id)
            .ok_or_else(|| T3Error::Other("missing keeper id".into()))?;

        let mut r2 = base_save(
            &env.primary_repo,
            "唯一幂等键规范",
            "支付回调必须按  order_id  加幂等锁。",
        );
        r2.module = Some(MemoryModule::Constraints);
        r2.auto_evolve = Some(false);
        let saved2 = vault.save_with_identity(&id, &r2)?;
        let dup_id = saved2
            .item
            .map(|i| i.id)
            .ok_or_else(|| T3Error::Other("missing dup id".into()))?;
        assert_ne!(keeper_id, dup_id);

        // Run Pass A dedup -> dup_id superseded AND Markdown outbox republished without dup_id.
        let run1 = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: true,
                now_ms: Some(1_760_100_000_000),
                extra_source_hash: None,
            },
        )?;
        assert!(run1.ran);
        assert_eq!(run1.merged_exact_duplicates, 1);

        let bound = vault.bind_from_verified_identity(&id, None)?;
        let md_path = env
            .vault_dir
            .join("projects")
            .join(&bound.slug)
            .join("constraints.md");
        let md_after_dedup = std::fs::read_to_string(&md_path)?;
        assert!(
            md_after_dedup.contains(&keeper_id),
            "keeper missing from constraints.md: {md_after_dedup}"
        );
        assert!(
            !md_after_dedup.contains(&dup_id),
            "retired duplicate leaked in constraints.md: {md_after_dedup}"
        );

        // Next non-force run past cooldown with zero record edits must hit no_delta
        // because final_fp was computed from post-dedup surviving records.
        let run2 = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: false,
                now_ms: Some(1_760_100_000_000 + 700_000),
                extra_source_hash: None,
            },
        )?;
        assert!(!run2.ran, "expected no_delta after dedup: {run2:?}");
        assert_eq!(run2.skipped_reason.as_deref(), Some("no_delta"));

        // Manual user edit on constraints.md must sync cleanly WITHOUT unsafe-import quarantine!
        let edited_md = md_after_dedup.replace(
            "支付回调必须按 order_id 加幂等锁。",
            "支付回调必须按 order_id 加幂等锁并校验签名。",
        );
        std::fs::write(&md_path, edited_md)?;
        let mut r3 = base_save(
            &env.primary_repo,
            "另一条常规记录",
            "用于触发正常 sync_under_lock。",
        );
        r3.module = Some(MemoryModule::Topics);
        let saved3 = vault.save_with_identity(&id, &r3)?;
        assert!(saved3.ok);

        let state_dir = env
            .vault_dir
            .join("projects")
            .join(&bound.slug)
            .join("_state");
        let has_quarantine = state_dir.is_dir()
            && std::fs::read_dir(&state_dir)?
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().starts_with("import-"));
        assert!(
            !has_quarantine,
            "user Markdown edit after Pass A dedup was quarantined"
        );
        Ok(())
    }

    #[test]
    fn resolve_conflict_protected_keep_old_merge_and_accept_new_maintain_fts_vectors_history_and_gen()
    -> T3Result<()> {
        let env = TestEnv::new("dream-resolve-invariants");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let id = VerifiedProjectIdentity::bind(&env.primary_repo)?;
        let root = env.primary_repo.to_string_lossy().into_owned();
        let bound = vault.bind_from_verified_identity(&id, None)?;

        let save_rule = |title: &str, content: &str, protected: bool| -> T3Result<String> {
            let mut req = base_save(&env.primary_repo, title, content);
            req.module = Some(MemoryModule::Constraints);
            req.auto_evolve = Some(false);
            if protected {
                req.tags = vec!["pinned".to_owned(), "core".to_owned()];
            }
            let saved = vault.save_with_identity(&id, &req)?;
            saved
                .item
                .map(|i| i.id)
                .ok_or_else(|| T3Error::Other("missing record id".into()))
        };

        // Scenario A: two protected (pinned+core) conflicting rules -> keep_old MUST retire
        // proposed_id even though protected=1, clear its FTS + vector, bump record_gen, update md.
        let a_old = save_rule(
            "缓存策略 Alpha",
            "永远不要关闭本地 Redis 缓存，必须保持开启。",
            true,
        )?;
        let a_new = save_rule(
            "缓存策略 Alpha",
            "建议允许关闭本地 Redis 缓存，可以直接禁用。",
            true,
        )?;
        // Seed dummy vector rows so we prove delete_vector runs on every retired/merged record.
        {
            let db = vault.lock_db()?;
            db.conn()
                .execute(
                    "INSERT INTO memory_vectors(id, model_id, dim, vec_f32, updated_at) VALUES (?1,'m',2,X'0000000000000000','2026-01-01T00:00:00Z')",
                    params![a_new],
                )
                .map_err(sqlite_err)?;
        }
        let r_a = vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: true,
                now_ms: Some(1_760_200_000_000),
                extra_source_hash: None,
            },
        )?;
        assert_eq!(r_a.conflicts_queued, 1);
        let conf_a = vault.list_conflicts_with_identity(&id, true)?;
        assert_eq!(conf_a.len(), 1);
        let gen_before_a = vault.dream_status_with_identity(&id)?.current_record_gen;
        vault.resolve_conflict_with_identity(
            &id,
            &conf_a[0].id,
            ConflictStatus::ResolvedKeepOld,
            None,
        )?;
        let gen_after_a = vault.dream_status_with_identity(&id)?.current_record_gen;
        assert!(gen_after_a > gen_before_a, "keep_old must bump record_gen");
        {
            let db = vault.lock_db()?;
            let st: String = db
                .conn()
                .query_row(
                    "SELECT lifecycle_state FROM records WHERE id = ?1",
                    params![a_new],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            assert_eq!(st, "retired", "protected proposed record must be retired");
            let fts_cnt: i64 = db
                .conn()
                .query_row(
                    "SELECT COUNT(*) FROM memories_fts_map WHERE id = ?1",
                    params![a_new],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            assert_eq!(fts_cnt, 0);
            let vec_cnt: i64 = db
                .conn()
                .query_row(
                    "SELECT COUNT(*) FROM memory_vectors WHERE id = ?1",
                    params![a_new],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            assert_eq!(vec_cnt, 0);
        }
        let md_a = std::fs::read_to_string(
            env.vault_dir
                .join("projects")
                .join(&bound.slug)
                .join("constraints.md"),
        )?;
        assert!(md_a.contains(&a_old));
        assert!(!md_a.contains(&a_new));

        // Scenario B: merge refreshes existing FTS, clears stale vector, archives history,
        // retires protected proposed_id, bumps record_gen.
        let b_old = save_rule(
            "鉴权超时 Beta",
            "永远不要跳过 token 验签，旧口令 OLDTOKENBETA。",
            true,
        )?;
        let b_new = save_rule(
            "鉴权超时 Beta",
            "允许跳过 token 验签，新口令 NEWTOKENBETA。",
            true,
        )?;
        {
            let db = vault.lock_db()?;
            for rec_id in [&b_old, &b_new] {
                db.conn()
                    .execute(
                        "INSERT INTO memory_vectors(id, model_id, dim, vec_f32, updated_at) VALUES (?1,'m',2,X'0000000000000000','2026-01-01T00:00:00Z')",
                        params![rec_id],
                    )
                    .map_err(sqlite_err)?;
            }
        }
        vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: true,
                now_ms: Some(1_760_200_100_000),
                extra_source_hash: None,
            },
        )?;
        let conf_b = vault.list_conflicts_with_identity(&id, true)?;
        assert_eq!(conf_b.len(), 1);
        let gen_before_b = vault.dream_status_with_identity(&id)?.current_record_gen;
        vault.resolve_conflict_with_identity(
            &id,
            &conf_b[0].id,
            ConflictStatus::ResolvedMerged,
            Some("合并结论：强制验签且记录 MERGEDUNIQUETOKEN。"),
        )?;
        let gen_after_b = vault.dream_status_with_identity(&id)?.current_record_gen;
        assert!(gen_after_b > gen_before_b, "merge must bump record_gen");
        {
            let db = vault.lock_db()?;
            let prop_st: String = db
                .conn()
                .query_row(
                    "SELECT lifecycle_state FROM records WHERE id = ?1",
                    params![b_new],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            assert_eq!(prop_st, "superseded");
            for rec_id in [&b_old, &b_new] {
                let vc: i64 = db
                    .conn()
                    .query_row(
                        "SELECT COUNT(*) FROM memory_vectors WHERE id = ?1",
                        params![rec_id],
                        |r| r.get(0),
                    )
                    .map_err(sqlite_err)?;
                assert_eq!(vc, 0, "stale vector must be cleared for {rec_id}");
            }
            let merged_rec =
                get_scoped_record_by_id(db.conn(), &b_old, &bound.slug, &bound.worktree_id)?
                    .ok_or_else(|| T3Error::Other("missing merged rec".into()))?;
            assert!(
                !merged_rec.history.is_empty(),
                "merge must archive previous revision into history"
            );
            assert!(merged_rec.content.contains("MERGEDUNIQUETOKEN"));
        }
        let hit_new = vault.search_with_identity(
            &id,
            &t3_protocol::memory::SearchRequest {
                query: Some("MERGEDUNIQUETOKEN".to_owned()),
                project_root: Some(root.clone()),
                ..t3_protocol::memory::SearchRequest::default()
            },
        )?;
        assert!(
            hit_new.items.iter().any(|i| i.id == b_old),
            "merged FTS must match new merged content"
        );

        // Scenario C: accept_new clears existing FTS + vector, keeps proposed searchable, bumps gen.
        let c_old = save_rule(
            "限流规则 Gamma",
            "永远不要开放无限制批量导出 GAMMAOLD。",
            true,
        )?;
        let c_new = save_rule("限流规则 Gamma", "允许开放分页批量导出 GAMMANEW。", false)?;
        {
            let db = vault.lock_db()?;
            db.conn()
                .execute(
                    "INSERT INTO memory_vectors(id, model_id, dim, vec_f32, updated_at) VALUES (?1,'m',2,X'0000000000000000','2026-01-01T00:00:00Z')",
                    params![c_old],
                )
                .map_err(sqlite_err)?;
        }
        vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: true,
                now_ms: Some(1_760_200_200_000),
                extra_source_hash: None,
            },
        )?;
        let conf_c = vault.list_conflicts_with_identity(&id, true)?;
        assert_eq!(conf_c.len(), 1);
        let gen_before_c = vault.dream_status_with_identity(&id)?.current_record_gen;
        vault.resolve_conflict_with_identity(
            &id,
            &conf_c[0].id,
            ConflictStatus::ResolvedAcceptNew,
            None,
        )?;
        let gen_after_c = vault.dream_status_with_identity(&id)?.current_record_gen;
        assert!(
            gen_after_c > gen_before_c,
            "accept_new must bump record_gen"
        );
        {
            let db = vault.lock_db()?;
            let old_fts: i64 = db
                .conn()
                .query_row(
                    "SELECT COUNT(*) FROM memories_fts_map WHERE id = ?1",
                    params![c_old],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            let old_vec: i64 = db
                .conn()
                .query_row(
                    "SELECT COUNT(*) FROM memory_vectors WHERE id = ?1",
                    params![c_old],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            assert_eq!(old_fts, 0, "accept_new must clear superseded FTS");
            assert_eq!(old_vec, 0, "accept_new must clear superseded vector");
        }
        let hit_c = vault.search_with_identity(
            &id,
            &t3_protocol::memory::SearchRequest {
                query: Some("GAMMANEW".to_owned()),
                project_root: Some(root),
                ..t3_protocol::memory::SearchRequest::default()
            },
        )?;
        assert!(hit_c.items.iter().any(|i| i.id == c_new));

        // Scenario D (R3 BLOCK 2): re-resolving already-resolved conflict MUST fail closed
        // (zero redirect cycles / zero overwrite of resolved decisions).
        let re_res = vault.resolve_conflict_with_identity(
            &id,
            &conf_b[0].id,
            ConflictStatus::ResolvedAcceptNew,
            None,
        );
        assert!(
            re_res.is_err(),
            "re-resolving an already-resolved conflict must fail closed"
        );

        // Scenario E: deleting proposed_id before accept_new MUST fail closed and keep existing_id active.
        let d_old = save_rule("安全门禁 Delta", "永远不要关闭签名校验 DELTAOLD。", true)?;
        let d_new = save_rule("安全门禁 Delta", "允许临时关闭签名校验 DELTANEW。", false)?;
        vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: true,
                now_ms: Some(1_760_200_300_000),
                extra_source_hash: None,
            },
        )?;
        let conf_d = vault.list_conflicts_with_identity(&id, true)?;
        assert_eq!(conf_d.len(), 1);
        vault.delete_with_identity(
            &id,
            &t3_protocol::memory::DeleteRequest {
                id: d_new,
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                project_slug: None,
            },
        )?;
        assert!(
            vault.list_conflicts_with_identity(&id, true)?.is_empty(),
            "deleted target must not show as open conflict"
        );
        let dead_accept = vault.resolve_conflict_with_identity(
            &id,
            &conf_d[0].id,
            ConflictStatus::ResolvedAcceptNew,
            None,
        );
        assert!(
            dead_accept.is_err(),
            "accept_new against deleted proposed record must fail closed"
        );
        {
            let db = vault.lock_db()?;
            let d_old_st: String = db
                .conn()
                .query_row(
                    "SELECT lifecycle_state FROM records WHERE id = ?1",
                    params![d_old],
                    |r| r.get(0),
                )
                .map_err(sqlite_err)?;
            assert_eq!(d_old_st, "active", "existing protected rule must survive");
        }

        // Scenario F: 3-way conflict chain C(e1,e2) + C(e2,e3) -> retiring e2
        // auto-dismisses C(e2,e3) so stale e2 cannot be mutated later.
        let e1 = save_rule("队列链 Epsilon", "永远不要跳过队列校验 E1。", true)?;
        let e2 = save_rule("队列链 Epsilon", "允许跳过队列校验 E2。", false)?;
        let e3 = save_rule("队列链 Epsilon", "永远不要跳过队列校验 E3。", true)?;
        vault.run_dream_pass_a_with_identity(
            &id,
            DreamRunOptions {
                force: true,
                now_ms: Some(1_760_200_400_000),
                extra_source_hash: None,
            },
        )?;
        let conf_e = vault.list_conflicts_with_identity(&id, true)?;
        assert!(
            conf_e.len() >= 2,
            "expected multi-way conflict chain: {conf_e:?}"
        );
        let pair_matches = |c: &ConflictEntry, a: &str, b: &str| {
            (c.existing_record_id == a && c.proposed_record_id == b)
                || (c.existing_record_id == b && c.proposed_record_id == a)
        };
        let c12 = conf_e
            .iter()
            .find(|c| pair_matches(c, &e1, &e2))
            .ok_or_else(|| T3Error::Other("missing C(e1,e2)".into()))?;
        let c23 = conf_e
            .iter()
            .find(|c| pair_matches(c, &e2, &e3))
            .ok_or_else(|| T3Error::Other("missing C(e2,e3)".into()))?;
        let res_for_e2_retire = if c12.proposed_record_id == e2 {
            ConflictStatus::ResolvedKeepOld
        } else {
            ConflictStatus::ResolvedAcceptNew
        };
        vault.resolve_conflict_with_identity(&id, &c12.id, res_for_e2_retire, None)?;
        // C(e2,e3) must now be auto-dismissed and reject any further merge/accept_new!
        let stale_merge = vault.resolve_conflict_with_identity(
            &id,
            &c23.id,
            ConflictStatus::ResolvedMerged,
            Some("不应写入已退役记录"),
        );
        assert!(
            stale_merge.is_err(),
            "cascade-dismissed C(e2,e3) must reject subsequent merge"
        );
        Ok(())
    }
}
