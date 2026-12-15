//! Project-scoped memory consolidation with dry-run, polarity shields, and reference retention.

use super::helpers::{
    assert_project_rows_bound, is_near_duplicate, make_revision_snapshot, merge_unique_tags,
    model_compatible, normalize_crlf, project_references, record_matches_scope_filter,
};
use super::queries::load_visible_records_ordered;
use super::types::{BoundProject, ConsolidatePair, ConsolidateResponse, PendingProjection};
use super::{MAX_HISTORY_REVISIONS, MemoryVault};
use crate::anti_pollution::{
    PolarClause, extract_clauses_with_polarity, is_auto_evolve_protected, jaccard, lexical_tokens,
    polarity_conflicts,
};
use crate::schema::{
    delete_record_by_id, delete_vector, get_scoped_record_by_id, put_vector, run_in_immediate_tx,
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
        self.consolidate_bound(&bound, req, false)
    }

    /// Consolidates memories using a pre-verified [`VerifiedProjectIdentity`].
    pub fn consolidate_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ConsolidateRequest,
    ) -> T3Result<ConsolidateResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.consolidate_bound(&bound, req, true)
    }

    pub(super) fn consolidate_bound(
        &self,
        bound: &BoundProject,
        req: &ConsolidateRequest,
        review_approximate: bool,
    ) -> T3Result<ConsolidateResponse> {
        let dry_run = req.dry_run.unwrap_or(true);
        let exact_only = req.exact_only.unwrap_or(false);
        let scope_filter = req
            .effective_scope_filter()
            .map_err(T3Error::InvalidProjectScope)?;

        let active_model = if exact_only {
            String::new()
        } else {
            self.active_embed_model_id()
        };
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
        if !exact_only {
            self.refresh_vector_index_if_stale(db.conn(), &bound.slug)?;
        }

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
                markdown_pending: false,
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
        let referenced_ids = project_references(db.conn(), bound, &all_visible)?;

        // Strictly apply `effective_scope_filter()` and exclude pinned/core/secret protected rows.
        let items: Vec<MemoryRecord> = all_visible
            .into_iter()
            .filter(|r| record_matches_scope_filter(r, scope_filter, &bound.worktree_id))
            .filter(|r| !is_auto_evolve_protected(r))
            .collect();

        let mut features = HashMap::new();
        if !exact_only {
            features.extend(
                items
                    .iter()
                    .map(|item| (item.id.clone(), Features::new(item))),
            );
        }
        let mut cached_vecs: HashMap<String, Vec<f32>> = HashMap::new();
        if !exact_only && let Ok(idx) = self.vector_index.read() {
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
                             features: &HashMap<String, Features>,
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
                if polarity_conflicts(&features[&a.id].clauses, &features[&b.id].clauses) {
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
        let (mut history_limit, mut protected_refs) = (0, 0);
        if exact_only {
            (history_limit, protected_refs) = exact_groups(&items, &referenced_ids, &mut pairs);
        } else {
            for i in 0..items.len() {
                for j in (i + 1)..items.len() {
                    let a = &items[i];
                    let b = &items[j];
                    // Strict scope + worktree isolation: never merge across worktrees!
                    if a.scope != b.scope || a.worktree_id != b.worktree_id {
                        continue;
                    }
                    let sim = similarity(a, b, &features, &cached_vecs);
                    if check_overlap(
                        a,
                        b,
                        sim,
                        &features,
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
        }
        if dry_run || pairs.is_empty() {
            return Ok(ConsolidateResponse {
                ok: true,
                dry_run,
                merged_count: 0,
                retained_exact_duplicates: history_limit + retained_exact_pairs.len(),
                retained_referenced_duplicates: protected_refs + retained_referenced_pairs.len(),
                pairs,
                items: Vec::new(),
                markdown_pending: false,
                error: None,
            });
        }

        let originals: HashMap<String, MemoryRecord> =
            items.iter().cloned().map(|r| (r.id.clone(), r)).collect();
        let mut active: HashMap<String, MemoryRecord> = items
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect();
        let mut changed: HashMap<String, MemoryRecord> = HashMap::new();
        let mut affected_mods: Vec<MemoryModule> = Vec::new();
        let mut vector_changes: HashMap<String, Option<(MemoryScope, String, Vec<f32>)>> =
            HashMap::new();
        let mut merged_count = 0usize;
        let mut projection_opt: Option<PendingProjection> = None;

        run_in_immediate_tx(db.conn(), |conn| {
            bound.identity.verify_unchanged()?;
            let live_owners = assert_project_rows_bound(
                conn,
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            let live_visible = load_visible_records_ordered(
                conn,
                &bound.slug,
                &bound.worktree_id,
                &live_owners,
                "created_at ASC, id ASC",
            )?;
            let live_refs = project_references(conn, bound, &live_visible)?;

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
                            && live.title == orig.title
                            && live.content == orig.content
                            && live.module == orig.module
                            && live.kind == orig.kind
                            && live.supersedes_id == orig.supersedes_id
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
                if !row_still_matches(conn, &keep, changed.contains_key(&keep.id))?
                    || !row_still_matches(conn, &remove, changed.contains_key(&remove.id))?
                {
                    if exact_only {
                        retained_exact_pairs.insert(pair_key(&keep.id, &remove.id));
                    }
                    continue;
                }
                let sim = if exact_only {
                    (None, 1.0, 1.0)
                } else {
                    similarity(&keep, &remove, &features, &cached_vecs)
                };
                if !check_overlap(
                    &keep,
                    &remove,
                    sim,
                    &features,
                    &live_refs,
                    &mut retained_exact_pairs,
                    &mut retained_referenced_pairs,
                ) {
                    continue;
                }

                // Similar topics remain suggestions. Never trust a title or a
                // model score alone when the actual bodies are unrelated.
                if !exact_only
                    && (keep.module != remove.module
                        || keep.kind != remove.kind
                        || keep.supersedes_id != remove.supersedes_id
                        || !is_near_duplicate(sim.0, sim.2)
                        || !compatible_bodies(
                            &keep.content,
                            &remove.content,
                            &features[&keep.id].body,
                            &features[&remove.id].body,
                        ))
                {
                    continue;
                }
                let source = if remove.content.chars().count() > keep.content.chars().count() {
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
                    spec: Default::default(),
                    score: None,
                };

                // Only legacy, explicitly applied library calls may retain
                // the v1 additive merge. Every RPC and structured record goes
                // through review, including direct calls with v2 metadata.
                if !exact_only && (keep.title != remove.title || keep.content != remove.content)
                    && (review_approximate || conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM records WHERE id IN (?1,?2) AND
                          (subsystem!='core' OR evidence_state!='unverified' OR payload_json!='{}' OR anchors_json!='[]'))",
                        [&keep.id,&remove.id], |r|r.get::<_,bool>(0)).map_err(crate::schema::sqlite_err)?)
                {
                    let mut proposal = merged;
                    let key = serde_json::json!({"proposal":"merge","sources":[keep.id,remove.id],"versions":[keep.version,remove.version]});
                    proposal.id = format!(
                        "mem_{}",
                        &t3_core::sha256_hex(key.to_string().as_bytes())[..24]
                    );
                    proposal.history.clear();
                    proposal.version = 1;
                    proposal.supersedes_id = None;
                    super::candidate_audit::proposal(conn, &proposal, key)?;
                    continue;
                }
                let source_vec = cached_vecs.get(&source.id).cloned();
                upsert_record(conn, &merged)?;
                if exact_only {
                    // Equal normalized bodies need no re-embedding. Preserve the existing
                    // model and raw BLOB, or copy the duplicate's if the keeper lacks one.
                    conn.execute(
                        "INSERT OR IGNORE INTO memory_vectors(id,model_id,dim,vec_f32,updated_at)
                        SELECT ?1,model_id,dim,vec_f32,updated_at FROM memory_vectors WHERE id=?2",
                        [&keep.id, &remove.id],
                    )
                    .map_err(crate::schema::sqlite_err)?;
                } else {
                    if let Some(source_features) = features.remove(&source.id) {
                        features.insert(keep.id.clone(), source_features);
                    }

                    delete_vector(conn, &keep.id)?;
                    if let Some(ref sv) = source_vec
                        && put_vector(conn, &keep.id, &active_model, sv, &merged.updated_at)?
                    {
                        cached_vecs.insert(keep.id.clone(), sv.clone());
                        vector_changes.insert(
                            keep.id.clone(),
                            Some((merged.scope, merged.worktree_id.clone(), sv.clone())),
                        );
                    } else {
                        cached_vecs.remove(&keep.id);
                        vector_changes.insert(keep.id.clone(), None);
                    }
                    cached_vecs.remove(&remove.id);
                }
                delete_record_by_id(conn, &remove.id)?;
                vector_changes.insert(remove.id.clone(), None);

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
                Self::record_pending_projection_in_tx(conn, &proj)?;
                projection_opt = Some(proj);
            }
            Ok(())
        })?;

        // Update in-memory VectorIndex ONLY AFTER SQLite COMMIT succeeded!
        if let Ok(mut idx) = self.vector_index.write() {
            for (id, state) in vector_changes {
                if let Some((scope, wid, vec)) = state {
                    idx.upsert_scoped(&bound.slug, &active_model, id, scope, wid, &vec);
                } else {
                    idx.remove(&id);
                }
            }
        }
        let warning = projection_opt
            .and_then(|proj| self.publish_projection_after_commit(db.conn(), &proj).err())
            .map(|err| err.to_string());

        Ok(ConsolidateResponse {
            ok: true,
            dry_run: false,
            merged_count,
            retained_exact_duplicates: history_limit + retained_exact_pairs.len(),
            retained_referenced_duplicates: protected_refs + retained_referenced_pairs.len(),
            pairs,
            items: changed.into_values().collect(),
            markdown_pending: warning.is_some(),
            error: warning,
        })
    }
}

fn compatible_bodies(a: &str, b: &str, left: &HashSet<String>, right: &HashSet<String>) -> bool {
    let a = normalize_crlf(a);
    let b = normalize_crlf(b);
    if a == b {
        return true;
    }
    // Only an additive extension can be merged without discarding a
    // competing instruction. In particular, "5" is not a prefix of "50"
    // at a token boundary, even if the embedding is identical.
    let (short, long) = if a.len() < b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    let Some(extra) = long.strip_prefix(short.as_str()) else {
        return false;
    };
    if extra.trim().is_empty() || extra.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
    {
        return false;
    }
    !left.is_empty() && jaccard(left, right) >= 0.60
}

struct Features {
    title: HashSet<String>,
    body: HashSet<String>,
    text: HashSet<String>,
    clauses: Vec<PolarClause>,
}

impl Features {
    fn new(item: &MemoryRecord) -> Self {
        let text = format!("{}\n{}", item.title, item.content);
        Self {
            title: lexical_tokens(&item.title),
            body: lexical_tokens(&item.content),
            text: lexical_tokens(&text),
            clauses: extract_clauses_with_polarity(&text),
        }
    }
}

fn similarity(
    a: &MemoryRecord,
    b: &MemoryRecord,
    features: &HashMap<String, Features>,
    vectors: &HashMap<String, Vec<f32>>,
) -> (Option<f64>, f64, f64) {
    let cosine = match (vectors.get(&a.id), vectors.get(&b.id)) {
        (Some(x), Some(y)) if x.len() == y.len() => {
            Some(f64::from(crate::vector_index::dot_product_f32_8wide(x, y)).clamp(-1., 1.))
        }
        _ => None,
    };
    let (x, y) = (&features[&a.id], &features[&b.id]);
    (
        cosine,
        jaccard(&x.title, &y.title),
        jaccard(&x.text, &y.text),
    )
}

// Plan at most one removal per record, even if every document is identical.
// The history cap bounds the number of queues scanned per candidate.
fn exact_groups(
    items: &[MemoryRecord],
    refs: &HashSet<String>,
    pairs: &mut Vec<ConsolidatePair>,
) -> (usize, usize) {
    let mut groups = HashMap::new();
    for (i, r) in items.iter().enumerate() {
        let key = (
            r.scope.as_str(),
            &r.worktree_id,
            &r.project_root,
            r.module,
            &r.kind,
            &r.branch_name,
            &r.supersedes_id,
            normalize_crlf(&r.title),
            normalize_crlf(&r.content),
        );
        groups.entry(key).or_insert_with(Vec::new).push(i);
    }
    let (mut history, mut referenced) = (0, 0);
    let mut plan = vec![None; items.len()];
    for group in groups.values().filter(|g| g.len() > 1) {
        let mut queues: [std::collections::VecDeque<usize>; MAX_HISTORY_REVISIONS + 1] =
            Default::default();
        let mut seen = [0usize; MAX_HISTORY_REVISIONS + 1];
        let mut protected = 0;
        for (j, &i) in group.iter().enumerate() {
            let row = &items[i];
            if refs.contains(&row.id) {
                referenced += j;
                protected += 1;
                continue;
            }
            referenced += protected;
            let len = row.history.len().min(MAX_HISTORY_REVISIONS);
            let eligible = (MAX_HISTORY_REVISIONS + 1).saturating_sub(len + 2);
            history += seen[eligible..].iter().sum::<usize>();
            seen[len] += 1;
            let first = queues[..eligible]
                .iter()
                .enumerate()
                .filter_map(|(n, q)| q.front().map(|&idx| (idx, n)))
                .min();
            if let Some((keeper, size)) = first {
                plan[i] = Some(keeper);
                queues[size].pop_front();
                queues[size + len + 2].push_back(keeper);
            } else {
                queues[len].push_back(i);
            }
        }
    }
    for (i, keeper) in plan.into_iter().enumerate() {
        if let Some(k) = keeper {
            pairs.push(ConsolidatePair {
                id: items[k].id.clone(),
                merge_id: items[i].id.clone(),
                cosine: None,
                title_sim: 1.,
                lexical_sim: 1.,
            });
        }
    }
    (history, referenced)
}
