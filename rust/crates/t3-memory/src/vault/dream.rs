//! Single-source Dreaming (Pass A deterministic reconciler), Boss Conflict Queue,
//! and High-Risk Skipped-Bug / Release-Blocker lifecycle on Vault A.

use super::MemoryVault;
use super::helpers::{assert_project_rows_bound, record_matches_scope_filter};
use super::queries::load_visible_records_ordered;
use crate::anti_pollution::{
    extract_clauses_with_polarity, has_polarity_flip, is_auto_evolve_protected, jaccard,
    lexical_tokens, polarity_conflicts,
};
use crate::schema::{
    delete_fts_entry_by_id, delete_vector, get_scoped_record_by_id, run_in_immediate_tx, sqlite_err,
};
use crate::time::{now_epoch_ms, now_iso};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use t3_core::{
    SECRET_ERROR, T3Error, T3Result, VerifiedProjectIdentity, contains_secret, content_hash_for,
    sha256_hex,
};
use t3_protocol::memory::{
    ConflictEntry, ConflictStatus, DefectSeverity, DefectState, DreamState, MemoryRecord,
    ReleaseBlockerDefect, ScopeFilter, SourceOrigin,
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

fn scope_key_for_project(slug: &str, worktree_id: &str) -> String {
    if worktree_id.is_empty() {
        format!("{slug}::shared")
    } else {
        format!("{slug}::wt::{worktree_id}")
    }
}

fn visible_scope_keys(slug: &str, worktree_id: &str) -> Vec<String> {
    let mut keys = vec![format!("{slug}::shared")];
    if !worktree_id.is_empty() {
        keys.push(format!("{slug}::wt::{worktree_id}"));
    }
    keys
}

fn sum_scope_record_gen(conn: &Connection, slug: &str, worktree_id: &str) -> T3Result<i64> {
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
            "SELECT COUNT(*) FROM conflict_queue WHERE scope_key = ?1 AND status = 'open'",
            params![scope_key],
            |r| r.get(0),
        )
        .map_err(sqlite_err)?;
    Ok(u64::try_from(cnt).unwrap_or(0))
}

fn read_dream_state_conn(conn: &Connection, slug: &str, worktree_id: &str) -> T3Result<DreamState> {
    let scope_key = scope_key_for_project(slug, worktree_id);
    let current_record_gen = sum_scope_record_gen(conn, slug, worktree_id)?;
    let open_conflict_count = count_open_conflicts(conn, &scope_key)?;

    if !conn.table_exists(None, "dream_state").map_err(sqlite_err)? {
        return Ok(DreamState {
            scope_key,
            auto_enabled: true,
            cooldown_secs: DEFAULT_DREAM_COOLDOWN_SECS,
            last_run_at_ms: 0,
            last_source_hash: String::new(),
            last_record_gen: 0,
            current_record_gen,
            open_conflict_count,
            updated_at: String::new(),
        });
    }

    let row = conn
        .query_row(
            "SELECT last_run_at_ms, last_source_hash, last_record_gen, auto_enabled, cooldown_secs, updated_at \
             FROM dream_state WHERE scope_key = ?1",
            params![scope_key],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    u64::try_from(r.get::<_, i64>(4)?).unwrap_or(DEFAULT_DREAM_COOLDOWN_SECS),
                    r.get::<_, String>(5)?,
                ))
            },
        )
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
        }),
        None => Ok(DreamState {
            scope_key,
            auto_enabled: true,
            cooldown_secs: DEFAULT_DREAM_COOLDOWN_SECS,
            last_run_at_ms: 0,
            last_source_hash: String::new(),
            last_record_gen: 0,
            current_record_gen,
            open_conflict_count,
            updated_at: String::new(),
        }),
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

fn is_boss_or_protected(r: &MemoryRecord) -> bool {
    is_auto_evolve_protected(r) || r.spec.source_origin == Some(SourceOrigin::CompanionBoss)
}

/// Returns `true` for any record carrying active/unresolved defect or high-risk
/// release-gate governance metadata. Pass A exact dedup must NEVER auto-retire these.
fn is_defect_or_release_governed(r: &MemoryRecord) -> bool {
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
                 (scope_key, last_run_at_ms, last_source_hash, last_record_gen, auto_enabled, cooldown_secs, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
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
        {
            let db = self.lock_db()?;
            let state = read_dream_state_conn(db.conn(), &bound.slug, &bound.worktree_id)?;
            if !opts.force {
                if !state.auto_enabled {
                    return Ok(DreamPassResult {
                        ok: true,
                        ran: false,
                        skipped_reason: Some("disabled".to_owned()),
                        next_eligible_in_secs: None,
                        merged_exact_duplicates: 0,
                        conflicts_queued: 0,
                        open_conflicts: state.open_conflict_count,
                        state,
                    });
                }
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
                    return Ok(DreamPassResult {
                        ok: true,
                        ran: false,
                        skipped_reason: Some("cooldown".to_owned()),
                        next_eligible_in_secs: Some(rem_secs),
                        merged_exact_duplicates: 0,
                        conflicts_queued: 0,
                        open_conflicts: state.open_conflict_count,
                        state,
                    });
                }
            }
        }

        let _locks = self.acquire_write_locks()?;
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
            return Ok(DreamPassResult {
                ok: true,
                ran: false,
                skipped_reason: Some("no_delta".to_owned()),
                next_eligible_in_secs: None,
                merged_exact_duplicates: 0,
                conflicts_queued: 0,
                open_conflicts: cur_state.open_conflict_count,
                state: cur_state,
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

        run_in_immediate_tx(db.conn(), |tx| {
            // 1. Retire exact non-protected, non-defect duplicates cleanly with supersedes edge.
            //    SQL guard duplicates the Rust invariant as defense in depth so an open/deferred
            //    or high-risk/release-blocking defect can never be retired by exact dedup.
            for (keeper_id, dup_id) in &exact_retire_pairs {
                let changed = tx
                    .execute(
                        "UPDATE records SET lifecycle_state = 'superseded', redirect_to = ?1, updated_at = ?2 \
                         WHERE id = ?3 \
                           AND protected = 0 \
                           AND lifecycle_state = 'active' \
                           AND COALESCE(defect_state, '') NOT IN ('open', 'deferred') \
                           AND COALESCE(release_blocker, 0) = 0 \
                           AND COALESCE(severity, '') NOT IN ('critical', 'high')",
                        params![keeper_id, now, dup_id],
                    )
                    .map_err(sqlite_err)?;
                if changed == 1 {
                    let _ = tx.execute(
                        "INSERT INTO edges(src_id, dst_id, rel_type, valid_from) \
                         VALUES(?1, ?2, 'supersedes', ?3) \
                         ON CONFLICT(src_id, dst_id, rel_type) DO UPDATE SET valid_until = NULL",
                        params![keeper_id, dup_id, now],
                    );
                    let _ = delete_fts_entry_by_id(tx, dup_id);
                    let _ = delete_vector(tx, dup_id);
                    merged_exact_duplicates += 1;
                }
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
                let _ = tx.execute(
                    "INSERT INTO edges(src_id, dst_id, rel_type, valid_from) \
                     VALUES(?1, ?2, 'contradicts', ?3) \
                     ON CONFLICT(src_id, dst_id, rel_type) DO UPDATE SET valid_until = NULL",
                    params![newer.id, older.id, now],
                );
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
            let final_fp = compute_records_fingerprint(
                &all_visible,
                final_gen,
                opts.extra_source_hash.as_deref(),
            );
            tx.execute(
                "INSERT INTO dream_state \
                 (scope_key, last_run_at_ms, last_source_hash, last_record_gen, auto_enabled, cooldown_secs, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(scope_key) DO UPDATE SET \
                 last_run_at_ms = excluded.last_run_at_ms, \
                 last_source_hash = excluded.last_source_hash, \
                 last_record_gen = excluded.last_record_gen, \
                 updated_at = excluded.updated_at",
                params![
                    scope_key,
                    now_ms,
                    final_fp,
                    final_gen,
                    i64::from(cur_state.auto_enabled),
                    i64::try_from(cur_state.cooldown_secs).unwrap_or(600),
                    now,
                ],
            )
            .map_err(sqlite_err)?;
            Ok(())
        })?;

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
            "AND q.status = 'open'"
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
        let db = self.lock_db()?;
        let now = now_iso();
        let allowed_scopes: HashSet<String> = visible_scope_keys(&bound.slug, &bound.worktree_id)
            .into_iter()
            .collect();

        let entry = run_in_immediate_tx(db.conn(), |tx| {
            let existing_row: Option<(String, String, String, String, String, String)> = tx
                .query_row(
                    "SELECT scope_key, existing_record_id, proposed_record_id, conflict_reason, summary, created_at \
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
                        ))
                    },
                )
                .optional()
                .map_err(sqlite_err)?;
            let Some((scope_key, existing_id, proposed_id, reason, summary, created_at)) =
                existing_row
            else {
                return Err(T3Error::Other(format!("conflict not found: {conflict_id}")));
            };
            if !allowed_scopes.contains(&scope_key) {
                return Err(T3Error::InvalidProjectScope(
                    "conflict belongs to another project or worktree".to_owned(),
                ));
            }

            match resolution {
                ConflictStatus::ResolvedKeepOld => {
                    tx.execute(
                        "UPDATE records SET lifecycle_state = 'retired', updated_at = ?1 \
                         WHERE id = ?2 AND protected = 0",
                        params![now, proposed_id],
                    )
                    .map_err(sqlite_err)?;
                    let _ = delete_fts_entry_by_id(tx, &proposed_id);
                    let _ = delete_vector(tx, &proposed_id);
                }
                ConflictStatus::ResolvedAcceptNew => {
                    // Explicit boss authorization supersedes the older record (even if protected).
                    tx.execute(
                        "UPDATE records SET lifecycle_state = 'superseded', redirect_to = ?1, updated_at = ?2 \
                         WHERE id = ?3",
                        params![proposed_id, now, existing_id],
                    )
                    .map_err(sqlite_err)?;
                    tx.execute(
                        "UPDATE records SET lifecycle_state = 'active', vault_tier = 'verified', updated_at = ?1 \
                         WHERE id = ?2",
                        params![now, proposed_id],
                    )
                    .map_err(sqlite_err)?;
                    let _ = tx.execute(
                        "INSERT INTO edges(src_id, dst_id, rel_type, valid_from) \
                         VALUES(?1, ?2, 'supersedes', ?3) \
                         ON CONFLICT(src_id, dst_id, rel_type) DO UPDATE SET valid_until = NULL",
                        params![proposed_id, existing_id, now],
                    );
                }
                ConflictStatus::ResolvedMerged => {
                    let text = merged_content.map(str::trim).unwrap_or("");
                    let norm = content_hash_for(text);
                    let raw = sha256_hex(text.as_bytes());
                    let new_rev = crate::time::generate_revision_id();
                    tx.execute(
                        "UPDATE records SET statement = ?1, norm_hash = ?2, raw_hash = ?3, \
                         version = version + 1, current_rev_id = ?4, updated_at = ?5, source_origin = 'companion_boss' \
                         WHERE id = ?6",
                        params![text, norm, raw, new_rev, now, existing_id],
                    )
                    .map_err(sqlite_err)?;
                    tx.execute(
                        "UPDATE records SET lifecycle_state = 'superseded', redirect_to = ?1, updated_at = ?2 \
                         WHERE id = ?3 AND protected = 0",
                        params![existing_id, now, proposed_id],
                    )
                    .map_err(sqlite_err)?;
                    let _ = delete_fts_entry_by_id(tx, &proposed_id);
                    let _ = delete_vector(tx, &proposed_id);
                }
                ConflictStatus::Dismissed | ConflictStatus::Open => {}
            }

            // Close the contradicts edge cleanly.
            let _ = tx.execute(
                "UPDATE edges SET valid_until = ?1 \
                 WHERE src_id = ?2 AND dst_id = ?3 AND rel_type = 'contradicts' AND valid_until IS NULL",
                params![now, proposed_id, existing_id],
            );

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
            let auto_blocker = release_blocker.unwrap_or(
                matches!(defect_state, DefectState::Open | DefectState::Deferred)
                    && matches!(
                        severity,
                        Some(DefectSeverity::Critical | DefectSeverity::High)
                    ),
            );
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
                    severity.map(DefectSeverity::as_str),
                    i64::from(auto_blocker),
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
        let db = self.lock_db()?;
        let now = now_iso();

        run_in_immediate_tx(db.conn(), |tx| {
            let changed = tx
                .execute(
                    "UPDATE records SET lifecycle_state = 'retired', updated_at = ?1 \
                     WHERE scope_key IN ( \
                       SELECT scope_key FROM scopes \
                       WHERE project_slug = ?2 AND (worktree_id = '' OR worktree_id = ?3) \
                     ) \
                     AND source_origin = 'companion_boss' \
                     AND evidence_ref = ?4 \
                     AND lifecycle_state = 'active' \
                     AND NOT deleted",
                    params![now, bound.slug, bound.worktree_id, evidence_ref.trim()],
                )
                .map_err(sqlite_err)?;
            if changed > 0 {
                tx.execute(
                    "UPDATE scopes SET record_gen = record_gen + 1, updated_at = ?1 \
                     WHERE project_slug = ?2 AND (worktree_id = '' OR worktree_id = ?3)",
                    params![now, bound.slug, bound.worktree_id],
                )
                .map_err(sqlite_err)?;
            }
            Ok(changed)
        })
    }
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
}
