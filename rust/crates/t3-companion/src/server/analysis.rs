//! The queue owns the live database. Inference owns only a sanitized prompt,
//! its reference allowlist, immutable routing and a cancellation token.
use super::*;
use context::Purpose;
use store::Commit;

impl Service {
    pub(super) fn analyze(
        &self,
        action: &str,
        p: &Value,
        scope: &ScopeKey,
        mut cfg: Settings,
        queue: &Queue,
        cancel: &AtomicBool,
    ) -> Result<Value> {
        let auto = p["automatic"] == true;
        let intent = match p.get("intent") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_str()
                    .filter(|s| store::valid_id(s))
                    .ok_or(Error::Invalid)?,
            ),
        };
        if let Some(i) = intent
            && (auto
                || !(matches!(i, "grill" | "btw")
                    || prompts_v3::is_armory_intent(i)
                    || prompts_v3::bot_skill_prompt_for_intent(i, &cfg.bot_skills).is_some()))
        {
            return Err(Error::Invalid);
        }
        if p.get("protocolVersion").is_some_and(|v| v != 3) {
            return Err(Error::Invalid);
        }
        let mode = if action.ends_with(":rewrite") {
            AnalyzeMode::RewritePrompt
        } else {
            p.get("mode")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()?
                .unwrap_or(AnalyzeMode::Verdict)
        };
        let text = p["text"].as_str().unwrap_or_default();
        let local = scope.environment_id == "local";
        let request = match p.get("requestId") {
            Some(v) => v
                .as_str()
                .filter(|id| {
                    store::valid_id(id)
                        && !id.starts_with("legacy:")
                        && !id.starts_with("generated:")
                })
                .ok_or(Error::Invalid)?
                .to_owned(),
            None => format!(
                "generated:{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| Error::Unavailable)?
                    .as_nanos()
            ),
        };
        let ws = if local {
            p["projectRoot"].as_str().and_then(|r| {
                workspace::Workspace::local(
                    scope,
                    Path::new(r),
                    &self.hub,
                    Path::new(p["statePath"].as_str()?),
                )
            })
        } else {
            None
        };
        let root = ws.as_ref().map(workspace::Workspace::root);
        let context = ws.as_ref().map(workspace::Workspace::context).transpose()?;
        let mut state = lock(&queue.state)?;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        self.scoped(action, p, scope, &cfg, &mut state, cancel)?;
        if let Some(seq) = state.report["sequence"].as_i64().filter(|&s| s > 0) {
            queue.cancel_tab_if_older(seq)?;
        }
        if !local
            && state.report.is_null()
            && !matches!(mode, AnalyzeMode::RewritePrompt | AnalyzeMode::Ask)
            && (!matches!(mode, AnalyzeMode::PredictNext | AnalyzeMode::Director)
                || text.trim().is_empty())
        {
            return Err(Error::Unavailable);
        }
        let sequence = state.report["sequence"].as_i64().unwrap_or_default();
        let supervising = state.supervising();
        let purpose = if !auto {
            Purpose::Manual
        } else if cfg.supervision.l2_auto_send_experimental && state.l2_authorized() {
            Purpose::Execution
        } else {
            Purpose::Supervision
        };
        let db = state.store.as_mut().ok_or(Error::Unavailable)?;
        let mut session = Session::read(&db.db, scope)?;
        if !auto && let Some(analysis) = db.replay(scope, &request)? {
            return Ok(json!({
                "analysis": analysis,
                "executionDraft": Value::Null,
                "supervision": Value::Null,
                "replayed": true,
                "revision": db.revision(scope)?,
                "sessionRevision": session.revision,
                "rounds": session.rounds(),
                "grill": session.grill
            }));
        }
        if p.get("baseRevision")
            .is_some_and(|v| *v != session.revision)
        {
            return Err(Error::CasConflict);
        }
        if db.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_cursors WHERE scope_key=? AND blocked_count>0)",
            [scope.canonical()?],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::Blocked);
        }
        if auto
            && (!supervising
                || cfg.muted_threads.contains(&scope.thread_id)
                || (purpose == Purpose::Execution
                    && session.rounds() >= u64::from(cfg.supervision.max_rounds)))
        {
            return Err(Error::Invalid);
        }
        session.apply_model(&mut cfg)?;
        let strategy_revision = store::v3::card_revision(&db.db, scope)?;
        let prepared = Analysis {
            store: db,
            scope,
            project_root: root,
            workspace: context.as_ref(),
            diffs: &p["diffs"],
        }
        .prepare_with_intent(mode, text, purpose, intent, &cfg.bot_skills);
        let mut run = match prepared {
            Err(Error::ConstraintOverflow) => {
                if purpose == Purpose::Supervision || mode == AnalyzeMode::PredictNext {
                    let mut active = lock(&queue.active)?;
                    if cancel.load(Ordering::Acquire)
                        || !active
                            .as_ref()
                            .is_some_and(|(t, _)| std::ptr::eq(t.as_ref(), cancel))
                    {
                        return Err(Error::Unavailable);
                    }
                    db.clear_tab_suggestion_checked(scope, &session, strategy_revision)?;
                    queue.cancel_tab_if_at_or_older(sequence)?;
                    *active = None;
                }
                let normalized_grill = grill::normalize_value(&session.grill)
                    .unwrap_or_else(|_| grill::default_state_value());
                return Ok(json!({
                    "analysis": protocol::fallback(),
                    "executionDraft": Value::Null,
                    "supervision": Value::Null,
                    "sessionRevision": session.revision,
                    "revision": db.revision(scope)?,
                    "rounds": session.rounds(),
                    "grill": normalized_grill
                }));
            }
            other => other?,
        };
        drop(state);
        loop {
            let output = run.infer(self.runner.as_ref(), &cfg, cancel)?;
            let mut state = lock(&queue.state)?;
            if cancel.load(Ordering::Acquire)
                || state.report["sequence"].as_i64().unwrap_or_default() != sequence
            {
                return Err(Error::CasConflict);
            }
            let live_l2_authorized =
                state.l2_authorized() && cfg.supervision.l2_auto_send_experimental;
            let db = state.store.as_mut().ok_or(Error::Unavailable)?;
            let live = Session::read(&db.db, scope)?;
            if (live.generation, live.revision) != (session.generation, session.revision)
                || store::v3::card_revision(&db.db, scope)? != strategy_revision
            {
                return Err(Error::CasConflict);
            }
            let strategy_card = store::v3::card(&db.db, scope)?;
            let strategy_mode = strategy_card["mode"].as_str().unwrap_or("stable");
            let mut analysis = Analysis {
                store: db,
                scope,
                project_root: root,
                workspace: context.as_ref(),
                diffs: &p["diffs"],
            };
            let Some(mut result) = analysis.advance(&mut run, output)? else {
                continue;
            };
            if p["protocolVersion"] != 3 {
                result["execution_intent"] = Value::Null;
            }
            if auto || p["protocolVersion"] == 3 {
                result["primary_action"] = Value::Null;
            }
            if purpose == Purpose::Execution || mode == AnalyzeMode::TranslateQuestion {
                result["suggested_reply"] = Value::Null;
                result["primary_action"] = Value::Null;
            }
            let exec_intent: Option<ExecutionIntent> = if p["protocolVersion"] == 3 {
                serde_json::from_value(result["execution_intent"].clone()).ok()
            } else {
                None
            };
            let execution_draft = supervision::resolve_execution_draft(
                purpose,
                exec_intent,
                live_l2_authorized,
                cfg.muted_threads.contains(&scope.thread_id),
                session.rounds(),
                u64::from(cfg.supervision.max_rounds),
                strategy_mode,
                intent,
            );
            let through = ((mode == AnalyzeMode::Verdict
                || (mode == AnalyzeMode::Director && text.trim().is_empty()))
                && result["verdict"] != "insufficient_evidence")
                .then_some(sequence);
            let mut active = lock(&queue.active)?;
            if cancel.load(Ordering::Acquire)
                || !active
                    .as_ref()
                    .is_some_and(|(t, _)| std::ptr::eq(t.as_ref(), cancel))
            {
                return Err(Error::Unavailable);
            }
            if !auto
                && purpose == Purpose::Manual
                && mode == AnalyzeMode::Ask
                && intent != Some("btw")
                && !result["grill"].is_null()
            {
                let mut candidate_grill = session.grill.clone();
                let vault = db.session(scope)?;
                match grill::apply_cleaned_model_output_with_intent(
                    &mut candidate_grill,
                    &result["grill"],
                    intent,
                    vault,
                ) {
                    Ok(true) => {
                        session.grill = candidate_grill;
                    }
                    Ok(false) => {}
                    Err(Error::Blocked) => return Err(Error::Blocked),
                    Err(_) => {
                        result["grill"] = Value::Null;
                    }
                }
            }
            session.tab_suggestion_write =
                if purpose == Purpose::Supervision || (!auto && mode == AnalyzeMode::PredictNext) {
                    let verdict = result["verdict"].as_str();
                    let suggested = result["suggested_reply"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if sequence <= 0
                        || matches!(verdict, Some("waiting_user" | "insufficient_evidence"))
                    {
                        store::v3::TabSuggestionWrite::Clear
                    } else if let Some(raw_suggested) = suggested {
                        match db.session(scope)?.clean(raw_suggested) {
                            Ok(cleaned) if !cleaned.trim().is_empty() => {
                                store::v3::TabSuggestionWrite::Set {
                                    sequence,
                                    text: cleaned,
                                }
                            }
                            Ok(_) | Err(Error::Blocked) => store::v3::TabSuggestionWrite::Clear,
                            Err(e) => return Err(e),
                        }
                    } else if purpose == Purpose::Supervision
                        && matches!(verdict, Some("complete" | "missing_items"))
                    {
                        store::v3::TabSuggestionWrite::Keep
                    } else {
                        store::v3::TabSuggestionWrite::Clear
                    }
                } else {
                    store::v3::TabSuggestionWrite::Keep
                };
            let invalidate_fast_tab = matches!(
                session.tab_suggestion_write,
                store::v3::TabSuggestionWrite::Clear | store::v3::TabSuggestionWrite::Set { .. }
            );
            db.commit_analysis(
                scope,
                &mut session,
                Commit {
                    request_id: &request,
                    model_id: &cfg.model_id,
                    text,
                    result: &result,
                    manual: !auto,
                    through,
                    strategy_revision,
                },
            )?;
            if invalidate_fast_tab {
                queue.cancel_tab_if_at_or_older(sequence)?;
            }
            let supervision_outcome = if purpose != Purpose::Execution {
                let candidates = supervision::extract_model_candidates(&result, context.as_ref());
                let adjudicated = supervision::adjudicate(
                    db,
                    scope,
                    &supervision::AdjudicationInput {
                        mode: strategy_mode,
                        preferences: &strategy_card["preferences"],
                        sequence,
                        now_ms: t3_memory::time::now_epoch_ms(),
                        verdict: result["verdict"].as_str(),
                        workspace: context.as_ref(),
                        candidates: &candidates,
                    },
                )?;
                serde_json::to_value(adjudicated)?
            } else {
                Value::Null
            };
            *active = None;
            return Ok(json!({
                "analysis": result,
                "executionDraft": execution_draft,
                "supervision": supervision_outcome,
                "sessionRevision": session.revision,
                "revision": db.revision(scope)?,
                "rounds": session.rounds(),
                "grill": session.grill
            }));
        }
    }
}
