//! Memory save, deduplication, anti-pollution conflict guard, and auto-evolution.

use super::MemoryVault;
use super::helpers::{
    archive_revision, assert_project_rows_bound, assert_record_ownership_for_bound, embedding_text,
    is_near_duplicate, is_same_topic, merge_unique_tags, model_compatible, save_detailed_err,
};
use super::queries::{find_exact_hash_duplicate, load_scope_candidates};
use super::types::{
    BoundProject, ConflictCandidate, PendingProjection, SaveDetailedResponse, SaveOptions,
};
use crate::anti_pollution::{has_polarity_flip, is_auto_evolve_protected, jaccard, lexical_tokens};
use crate::schema::{
    delete_vector, get_scoped_record_by_id, inspect_record_ownership, put_vector, sqlite_err,
};
use crate::time::{generate_mem_id, now_iso};
use crate::vector_index::{dot_product_f32_8wide, normalize_f32};
use rusqlite::TransactionBehavior;
use t3_core::{
    SECRET_ERROR, T3Error, T3Result, VerifiedProjectIdentity, contains_secret, content_hash_for,
    infer_scope_from_kind_and_tags, kind_to_module, module_default_kind,
};
use t3_protocol::memory::{MemoryModule, MemoryRecord, MemoryScope, SaveRequest, SaveResponse};

impl MemoryVault {
    /// Saves, deduplicates, evolves, updates, or supersedes a project memory record.
    pub fn save(&self, req: &SaveRequest) -> T3Result<SaveResponse> {
        Ok(self.save_detailed(req, SaveOptions::default())?.response)
    }

    /// Saves a project memory record using a pre-verified [`VerifiedProjectIdentity`].
    pub fn save_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SaveRequest,
    ) -> T3Result<SaveResponse> {
        Ok(self
            .save_detailed_with_identity(identity, req, SaveOptions::default())?
            .response)
    }

    /// Saves a project memory record with explicit [`SaveOptions`].
    pub fn save_with_options(
        &self,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveResponse> {
        Ok(self.save_detailed(req, options)?.response)
    }

    /// Saves a project memory record using a pre-verified [`VerifiedProjectIdentity`] and [`SaveOptions`].
    pub fn save_with_identity_and_options(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveResponse> {
        Ok(self
            .save_detailed_with_identity(identity, req, options)?
            .response)
    }

    /// Saves a project memory record returning structured `conflictGuard` and outbox metadata.
    pub fn save_detailed(
        &self,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveDetailedResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.save_bound(&bound, req, options)
    }

    /// Saves a project memory record using a pre-verified [`VerifiedProjectIdentity`],
    /// returning structured `conflictGuard` and outbox metadata.
    pub fn save_detailed_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveDetailedResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.save_bound(&bound, req, options)
    }

    pub(super) fn save_bound(
        &self,
        bound: &BoundProject,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveDetailedResponse> {
        self.require_writable()?;
        crate::schema::engineering::validate(&req.spec)?;
        let structured = req.spec.record_type.is_some()
            || req.spec.subsystem.is_some()
            || req.spec.evidence_state.is_some()
            || req.spec.vault_tier.is_some()
            || req.spec.payload.is_some()
            || req.spec.anchors.is_some()
            || req.spec.edges.is_some();
        let title = req.title.trim().to_owned();
        let content = req.content.clone();
        if title.is_empty() {
            return Ok(save_detailed_err("title required"));
        }
        if content.trim().is_empty() {
            return Ok(save_detailed_err("content required"));
        }

        // Hard SECRET_PATTERN gate before acquiring any write lock or calling embedder.
        if contains_secret(&title)
            || contains_secret(&content)
            || req.tags.iter().any(|t| contains_secret(t))
            || req.kind.as_deref().is_some_and(contains_secret)
            || req.agent.as_deref().is_some_and(contains_secret)
            || req.branch_name.as_deref().is_some_and(contains_secret)
        {
            return Err(T3Error::SecretDetected {
                context: SECRET_ERROR.to_owned(),
            });
        }

        let explicit_id = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let supersedes_id = req
            .supersedes_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if explicit_id.is_some() && explicit_id == supersedes_id {
            return Ok(save_detailed_err("supersedesId cannot reference itself"));
        }
        if explicit_id.is_none()
            && supersedes_id.is_none()
            && req
                .worktree_id
                .as_deref()
                .is_some_and(|wid| wid != bound.worktree_id)
        {
            return Err(T3Error::InvalidProjectScope(
                "memory belongs to another worktree".to_owned(),
            ));
        }

        let inferred_scope =
            match infer_scope_from_kind_and_tags(req.kind.as_deref().unwrap_or(""), &req.tags) {
                "worktree" => MemoryScope::Worktree,
                _ => MemoryScope::Shared,
            };
        let mut save_scope = req.scope.unwrap_or(inferred_scope);
        if save_scope == MemoryScope::Worktree && bound.worktree_id.is_empty() {
            if req.scope == Some(MemoryScope::Worktree)
                && explicit_id.is_none()
                && supersedes_id.is_none()
            {
                return Err(T3Error::InvalidProjectScope(
                    "select a linked worktree for worktree memory".to_owned(),
                ));
            }
            save_scope = MemoryScope::Shared;
        }
        let save_wid = if save_scope == MemoryScope::Worktree {
            bound.worktree_id.clone()
        } else {
            String::new()
        };
        let save_branch = req
            .branch_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| bound.branch_name.clone());
        if contains_secret(&save_branch) {
            return Err(T3Error::SecretDetected {
                context: SECRET_ERROR.to_owned(),
            });
        }

        let module = req.module.unwrap_or_else(|| {
            req.kind
                .as_deref()
                .map(|k| crate::schema::parse_module(kind_to_module(k)))
                .unwrap_or(MemoryModule::Constraints)
        });
        let kind = req
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                module_default_kind(module.as_str())
                    .unwrap_or("constraint")
                    .to_owned()
            });
        let agent = req
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("user")
            .to_owned();

        let effective_auto_evolve = req.auto_evolve.unwrap_or(options.auto_evolve);
        let conflict_guard = req.conflict_guard == Some(true);

        // Pre-compute incoming embedding (and resolved model ID) BEFORE acquiring
        // `_state/vault.lock` + `dream-tx.lock` and BEFORE `BEGIN IMMEDIATE`, so
        // loopback HTTP latency never blocks other writers.
        let incoming_embed_text = embedding_text(&title, &content);
        let precomputed = self.embed_document(&incoming_embed_text);

        let _locks = self.acquire_write_locks()?;
        let _ = self.sync_under_lock(bound)?;

        let now = now_iso();
        let ch = content_hash_for(&content);
        let base_incoming = MemoryRecord {
            id: generate_mem_id(),
            project_slug: bound.slug.clone(),
            project_root: Some(bound.canonical_root_str.clone()),
            module,
            kind,
            title,
            content,
            agent,
            tags: req.tags.clone(),
            content_hash: Some(ch),
            created_at: now.clone(),
            updated_at: now,
            scope: save_scope,
            worktree_id: save_wid,
            branch_name: save_branch,
            version: 1,
            hit_count: 0,
            last_recalled_at: None,
            supersedes_id: None,
            history: Vec::new(),
            spec: Default::default(),
            score: Some(0.0),
        };

        enum VectorUpdate {
            Unchanged,
            Invalidate,
            Precomputed(Vec<f32>, String),
            Reembed,
        }

        struct CommittedSave {
            item: MemoryRecord,
            action: String,
            evolved_from_version: Option<u32>,
            vector_update: VectorUpdate,
            projection: PendingProjection,
        }

        enum SaveTxOutcome {
            EarlyReturn(Box<SaveDetailedResponse>),
            Committed(Box<CommittedSave>),
        }

        let mut db = self.lock_db()?;

        // Merge target read, ownership/protection/scope checks, duplicate/conflict check,
        // upsert, vector update, and transactional outbox marker in one transaction.
        let tx = db
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sqlite_err)?;

        let prior_generation = crate::schema::vector_generation(&tx, &bound.slug)?;
        let tx_res: T3Result<SaveTxOutcome> = (|| -> T3Result<SaveTxOutcome> {
            bound.identity.verify_unchanged()?;
            let _owners = assert_project_rows_bound(
                &tx,
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;

            let mut incoming = base_incoming.clone();
            let mut existing: Option<MemoryRecord> = None;
            let mut action = "created".to_owned();
            let mut reason: Option<&'static str> = None;

            if let Some(tid) = explicit_id.or(supersedes_id) {
                if let Some(own) = inspect_record_ownership(&tx, tid)? {
                    assert_record_ownership_for_bound(&own, bound)?;
                }
                let row = get_scoped_record_by_id(&tx, tid, &bound.slug, &bound.worktree_id)?;
                if let Some(found) = row {
                    if req.scope.is_some_and(|scope| scope != found.scope)
                        || req
                            .worktree_id
                            .as_deref()
                            .is_some_and(|wid| wid != found.worktree_id)
                    {
                        return Ok(SaveTxOutcome::EarlyReturn(Box::new(save_detailed_err(
                            if explicit_id.is_some() {
                                "cannot change memory scope on direct edit; use promote"
                            } else {
                                "supersedesId cannot change memory scope"
                            },
                        ))));
                    }
                    if (req.reject_protected_supersedes == Some(true) || supersedes_id.is_some())
                        && is_auto_evolve_protected(&found)
                    {
                        return Ok(SaveTxOutcome::EarlyReturn(Box::new(save_detailed_err(
                            "protected memory requires a human edit",
                        ))));
                    }
                    incoming.scope = found.scope;
                    incoming.worktree_id = found.worktree_id.clone();
                    if incoming.branch_name.is_empty() {
                        incoming.branch_name = found.branch_name.clone();
                    }
                    existing = Some(found);
                } else if supersedes_id.is_some() {
                    return Ok(SaveTxOutcome::EarlyReturn(Box::new(save_detailed_err(
                        format!("memory not found: {tid}"),
                    ))));
                } else if req.scope == Some(MemoryScope::Worktree) && bound.worktree_id.is_empty()
                    || req
                        .worktree_id
                        .as_deref()
                        .is_some_and(|wid| wid != bound.worktree_id)
                {
                    return Err(T3Error::InvalidProjectScope(
                        "invalid worktree for new memory".to_owned(),
                    ));
                }
                incoming.id = tid.to_owned();
                if let Some(sid) = supersedes_id {
                    if let Some(error) =
                        validate_supersession(&tx, bound, &incoming, explicit_id, sid)?
                    {
                        return Ok(SaveTxOutcome::EarlyReturn(Box::new(save_detailed_err(
                            error,
                        ))));
                    }
                    // A standalone supersession creates a revision of the target.
                    // Only two distinct IDs describe an edge between records.
                    if explicit_id.is_some() {
                        incoming.supersedes_id = Some(sid.to_owned());
                    }
                    action = "superseded".to_owned();
                    reason = Some("superseded");
                } else {
                    action = "updated".to_owned();
                    reason = Some("manual-edit");
                }
            } else if !structured || conflict_guard {
                // Exact content_hash dedup inside same (slug, module, scope, worktree_id).
                if !structured && let Some(mut dup) = find_exact_hash_duplicate(&tx, &incoming)? {
                    dup.score = Some(0.0);
                    return Ok(SaveTxOutcome::EarlyReturn(Box::new(SaveDetailedResponse {
                        response: SaveResponse {
                            ok: true,
                            action: Some("deduplicated".to_owned()),
                            deduplicated: Some(true),
                            evolved_from_version: None,
                            item: Some(dup),
                            error: None,
                        },
                        conflict: false,
                        saved: false,
                        existing_id: None,
                        conflict_reason: None,
                        candidates: Vec::new(),
                        markdown_pending: false,
                    })));
                }

                if effective_auto_evolve || conflict_guard {
                    let all_scope_candidates = load_scope_candidates(
                        &tx,
                        &bound.slug,
                        incoming.scope,
                        &incoming.worktree_id,
                    )?;
                    // When conflict_guard is enabled, check ALL candidates (including pinned/core)
                    // so agents cannot bypass conflict detection against protected rules;
                    // when auto-evolving without conflict_guard, Pin Shield excludes protected rows.
                    let candidates: Vec<MemoryRecord> = if conflict_guard {
                        all_scope_candidates
                    } else {
                        all_scope_candidates
                            .into_iter()
                            .filter(|item| !is_auto_evolve_protected(item))
                            .collect()
                    };

                    if !candidates.is_empty() {
                        let inc_unit_and_model = precomputed
                            .as_ref()
                            .and_then(|(v, mid)| normalize_f32(v).map(|u| (u, mid.as_str())));
                        let inc_title_toks = lexical_tokens(&incoming.title);
                        let inc_body_toks =
                            lexical_tokens(&format!("{} {}", incoming.title, incoming.content));
                        if inc_unit_and_model.is_some() {
                            self.refresh_vector_index_if_stale(&tx, &bound.slug)?;
                        }
                        let vec_guard = self.vector_index.read().ok();

                        struct RankedCand {
                            item: MemoryRecord,
                            cosine: Option<f64>,
                            title_sim: f64,
                            lexical_sim: f64,
                            polarity_flipped: bool,
                        }

                        let new_pair = format!("{}\n{}", incoming.title, incoming.content);
                        let mut ranked: Vec<RankedCand> = Vec::with_capacity(candidates.len());
                        for cand in candidates {
                            // Hash collisions already failed exact comparison above.
                            // Never silently auto-merge distinct titles or indentation.
                            if !conflict_guard && cand.content_hash == incoming.content_hash {
                                continue;
                            }
                            let cos = if let (Some((u_inc, active_model)), Some(vidx)) =
                                (inc_unit_and_model.as_ref(), vec_guard.as_ref())
                            {
                                vidx.get_unit_vector(&cand.id).and_then(|(bkey, u_cand)| {
                                    if model_compatible(&bkey.model_id, active_model, bkey.dim)
                                        && u_cand.len() == u_inc.len()
                                    {
                                        let d = f64::from(dot_product_f32_8wide(u_inc, u_cand));
                                        d.is_finite().then_some(d)
                                    } else {
                                        None
                                    }
                                })
                            } else {
                                None
                            };
                            let title_sim = jaccard(&inc_title_toks, &lexical_tokens(&cand.title));
                            let lexical_sim = jaccard(
                                &inc_body_toks,
                                &lexical_tokens(&format!("{} {}", cand.title, cand.content)),
                            );
                            let old_pair = format!("{}\n{}", cand.title, cand.content);
                            let polarity_flipped = has_polarity_flip(&old_pair, &new_pair);
                            ranked.push(RankedCand {
                                item: cand,
                                cosine: cos,
                                title_sim,
                                lexical_sim,
                                polarity_flipped,
                            });
                        }
                        drop(vec_guard);

                        ranked.sort_by(|a, b| {
                            let sa = a.cosine.unwrap_or(a.lexical_sim);
                            let sb = b.cosine.unwrap_or(b.lexical_sim);
                            sb.total_cmp(&sa)
                        });

                        let is_conflict_match = |c: &RankedCand| -> bool {
                            is_near_duplicate(c.cosine, c.lexical_sim)
                                || (c.item.module == module
                                    && is_same_topic(c.cosine, c.title_sim, c.lexical_sim))
                                || (conflict_guard
                                    && c.polarity_flipped
                                    && c.item.module == module
                                    && (c.title_sim >= 0.45
                                        || c.lexical_sim >= 0.30
                                        || c.cosine.is_some_and(|cos| cos >= 0.72)))
                        };

                        let matched = ranked
                            .iter()
                            .find(|c| is_near_duplicate(c.cosine, c.lexical_sim))
                            .or_else(|| {
                                ranked.iter().find(|c| {
                                    c.item.module == module
                                        && is_same_topic(c.cosine, c.title_sim, c.lexical_sim)
                                })
                            })
                            .or_else(|| {
                                if conflict_guard {
                                    ranked.iter().find(|c| is_conflict_match(c))
                                } else {
                                    None
                                }
                            });

                        if let Some(m) = matched {
                            if conflict_guard {
                                let conflict_reason = if m.polarity_flipped {
                                    "polarity-flip-conflict"
                                } else if is_near_duplicate(m.cosine, m.lexical_sim) {
                                    "near-duplicate-conflict"
                                } else {
                                    "similar-memory-conflict"
                                };
                                let mut cands: Vec<ConflictCandidate> = Vec::new();
                                cands.push(ConflictCandidate {
                                    id: m.item.id.clone(),
                                    title: m.item.title.clone(),
                                    module: m.item.module,
                                    excerpt: m.item.content.chars().take(160).collect(),
                                });
                                for other in &ranked {
                                    if other.item.id != m.item.id && is_conflict_match(other) {
                                        cands.push(ConflictCandidate {
                                            id: other.item.id.clone(),
                                            title: other.item.title.clone(),
                                            module: other.item.module,
                                            excerpt: other.item.content.chars().take(160).collect(),
                                        });
                                        if cands.len() >= 5 {
                                            break;
                                        }
                                    }
                                }
                                let existing_id = m.item.id.clone();
                                return Ok(SaveTxOutcome::EarlyReturn(Box::new(
                                    SaveDetailedResponse {
                                        response: SaveResponse {
                                            ok: false,
                                            action: Some("conflict".to_owned()),
                                            deduplicated: Some(false),
                                            evolved_from_version: None,
                                            item: Some(m.item.clone()),
                                            error: Some(format!(
                                                "conflict: {conflict_reason} (existingId={existing_id})"
                                            )),
                                        },
                                        conflict: true,
                                        saved: false,
                                        existing_id: Some(existing_id),
                                        conflict_reason: Some(conflict_reason.to_owned()),
                                        candidates: cands,
                                        markdown_pending: false,
                                    },
                                )));
                            }

                            if effective_auto_evolve {
                                let near_dup = is_near_duplicate(m.cosine, m.lexical_sim);
                                if near_dup && !m.polarity_flipped {
                                    action = "merged".to_owned();
                                    reason = Some("auto-merge");
                                } else {
                                    action = "evolved".to_owned();
                                    reason = Some("auto-evolve");
                                }
                                existing = Some(m.item.clone());
                            }
                        }
                    }
                }
            }

            let mut item = incoming.clone();
            let mut evolved_from_version: Option<u32> = None;

            if let Some(ref ex) = existing {
                item.id = ex.id.clone();
                item.created_at = ex.created_at.clone();
                item.version = ex.version.max(1);
                item.hit_count = ex.hit_count;
                item.last_recalled_at = ex.last_recalled_at.clone();
                if item.supersedes_id.is_none() {
                    item.supersedes_id = ex.supersedes_id.clone();
                }
                item.history = ex.history.clone();

                if action == "merged" {
                    item.module = ex.module;
                    item.kind = ex.kind.clone();
                    item.title = ex.title.clone();
                    item.tags = merge_unique_tags(&ex.tags, &incoming.tags);
                    if incoming.content.chars().count() <= ex.content.chars().count() {
                        item.content = ex.content.clone();
                    }
                }

                let changed = ex.title != item.title || ex.content != item.content;
                if !changed
                    && !structured
                    && action != "merged"
                    && item.module == ex.module
                    && item.kind == ex.kind
                    && item.tags == ex.tags
                    && item.agent == ex.agent
                    && item.scope == ex.scope
                    && item.worktree_id == ex.worktree_id
                    && item.supersedes_id == ex.supersedes_id
                {
                    let mut dedup_item = ex.clone();
                    dedup_item.score = Some(0.0);
                    return Ok(SaveTxOutcome::EarlyReturn(Box::new(SaveDetailedResponse {
                        response: SaveResponse {
                            ok: true,
                            action: Some("deduplicated".to_owned()),
                            deduplicated: Some(true),
                            evolved_from_version: None,
                            item: Some(dedup_item),
                            error: None,
                        },
                        conflict: false,
                        saved: false,
                        existing_id: None,
                        conflict_reason: None,
                        candidates: Vec::new(),
                        markdown_pending: false,
                    })));
                }

                if (changed && req.record_history != Some(false))
                    || action == "superseded"
                    || action == "evolved"
                {
                    evolved_from_version = Some(ex.version.max(1));
                    item.version = ex.version.max(1).saturating_add(1);
                    item.history = archive_revision(ex, reason);
                }
            }

            item.content_hash = Some(content_hash_for(&item.content));
            item.project_root = Some(bound.canonical_root_str.clone());

            let final_embed_text = embedding_text(&item.title, &item.content);
            let text_changed = existing
                .as_ref()
                .is_none_or(|ex| embedding_text(&ex.title, &ex.content) != final_embed_text);

            let mut affected_mods = vec![item.module];
            if let Some(ref ex) = existing
                && ex.module != item.module
            {
                affected_mods.push(ex.module);
            }
            if let Some(sid) = item.supersedes_id.as_ref()
                && let Some(old) =
                    get_scoped_record_by_id(&tx, sid, &bound.slug, &bound.worktree_id)?
                && !affected_mods.contains(&old.module)
            {
                affected_mods.push(old.module);
            }
            let mut deleted_wt_hints = Vec::new();
            if let Some(ref ex) = existing
                && ex.scope == MemoryScope::Worktree
                && item.scope != MemoryScope::Worktree
                && !ex.worktree_id.is_empty()
            {
                deleted_wt_hints.push(ex.worktree_id.clone());
            }
            let projection = PendingProjection {
                slug: bound.slug.clone(),
                project_root: bound.canonical_root_str.clone(),
                modules: affected_mods,
                worktree_id: bound.worktree_id.clone(),
                deleted_worktree_hints: deleted_wt_hints,
                updated_at: item.updated_at.clone(),
            };

            if existing.is_none()
                && tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM records WHERE id=?1)",
                        [&item.id],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(sqlite_err)?
            {
                return Err(T3Error::InvalidProjectScope("reserved record id".into()));
            }
            if existing.is_some() && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM records WHERE id=?1 AND vault_tier='candidate')",
                [&item.id],|r|r.get::<_,bool>(0)
            ).map_err(sqlite_err)? {
                return Err(T3Error::Protocol("candidate requires review".into()));
            }
            crate::schema::engineering::save(&tx, &item, &req.spec)?;
            crate::schema::engineering::hydrate(&tx, std::slice::from_mut(&mut item))?;
            let vector_update = if text_changed {
                delete_vector(&tx, &item.id)?;
                if final_embed_text != incoming_embed_text {
                    VectorUpdate::Reembed
                } else if let Some((vector, model)) = precomputed {
                    if put_vector(&tx, &item.id, &model, &vector, &item.updated_at)? {
                        VectorUpdate::Precomputed(vector, model)
                    } else {
                        VectorUpdate::Invalidate
                    }
                } else {
                    VectorUpdate::Invalidate
                }
            } else {
                VectorUpdate::Unchanged
            };
            Self::record_pending_projection_in_tx(&tx, &projection)?;

            Ok(SaveTxOutcome::Committed(Box::new(CommittedSave {
                item,
                action,
                evolved_from_version,
                vector_update,
                projection,
            })))
        })();

        let CommittedSave {
            mut item,
            action,
            evolved_from_version,
            vector_update,
            projection,
        } = match tx_res? {
            SaveTxOutcome::EarlyReturn(response) => return Ok(*response),
            SaveTxOutcome::Committed(committed) => *committed,
        };
        let committed_generation = crate::schema::vector_generation(&tx, &bound.slug)?;
        tx.commit().map_err(sqlite_err)?;

        if let Ok(mut idx) = self.vector_index.write() {
            match &vector_update {
                VectorUpdate::Precomputed(vector, model) => {
                    idx.remove(&item.id);
                    idx.upsert_scoped(
                        &bound.slug,
                        model,
                        &item.id,
                        item.scope,
                        &item.worktree_id,
                        vector,
                    );
                }
                VectorUpdate::Invalidate | VectorUpdate::Reembed => {
                    idx.remove(&item.id);
                }
                VectorUpdate::Unchanged => {
                    // A metadata-only update can still change the scope of the cached vector.
                    idx.update_scope(&item.id, item.scope, item.worktree_id.clone());
                }
            }
            // Only advance an already complete bucket. A concurrent writer's
            // generation must never be attributed to this one local update.
            if idx.generations.get(&bound.slug) == Some(&prior_generation) {
                idx.generations
                    .insert(bound.slug.clone(), committed_generation);
            }
        }

        let publish_warning = self
            .publish_projection_after_commit(db.conn(), &projection)
            .err()
            .map(|err| err.to_string());
        let markdown_pending = publish_warning.is_some();
        drop(db);
        drop(_locks);

        if matches!(vector_update, VectorUpdate::Reembed) {
            self.refresh_committed_embedding(&item);
        }

        item.score = Some(0.0);
        let is_merged = action == "merged";
        Ok(SaveDetailedResponse {
            response: SaveResponse {
                ok: true,
                action: Some(action),
                deduplicated: Some(is_merged),
                evolved_from_version,
                item: Some(item),
                error: publish_warning,
            },
            conflict: false,
            saved: true,
            existing_id: None,
            conflict_reason: None,
            candidates: Vec::new(),
            markdown_pending,
        })
    }
}

/// Follow only scoped, verified predecessors under the same immediate transaction.
fn validate_supersession(
    conn: &rusqlite::Connection,
    bound: &BoundProject,
    incoming: &MemoryRecord,
    explicit_id: Option<&str>,
    sid: &str,
) -> T3Result<Option<&'static str>> {
    let mut seen = std::collections::HashSet::new();
    let mut next = Some(sid.to_owned());
    while let Some(id) = next {
        if explicit_id == Some(id.as_str()) || !seen.insert(id.clone()) {
            return Ok(Some("supersedesId would create a cycle"));
        }
        let Some(owner) = inspect_record_ownership(conn, &id)? else {
            return Ok((id == sid).then_some("supersedesId target not found"));
        };
        assert_record_ownership_for_bound(&owner, bound)?;
        let Some(target) = get_scoped_record_by_id(conn, &id, &bound.slug, &bound.worktree_id)?
        else {
            return Ok(Some("supersedesId target not found"));
        };
        if target.scope != incoming.scope || target.worktree_id != incoming.worktree_id {
            return Ok(Some("supersedesId cannot change memory scope"));
        }
        if id == sid && is_auto_evolve_protected(&target) {
            return Ok(Some("protected memory requires a human edit"));
        }
        next = target.supersedes_id;
    }
    Ok(None)
}
