//! The queue owns the live database. Inference owns only a sanitized prompt,
//! its reference allowlist, immutable routing and a cancellation token.
use super::*;
use context::Purpose;
use rusqlite::OptionalExtension;
use store::Commit;

fn remove_ascii_case_insensitive(haystack: &str, needle: &str) -> String {
    if needle.is_empty() || needle.len() > haystack.len() {
        return haystack.to_owned();
    }
    let needle_bytes = needle.as_bytes();
    let hay_bytes = haystack.as_bytes();
    let mut out = String::with_capacity(haystack.len());
    let mut i = 0;
    while i < hay_bytes.len() {
        if i + needle_bytes.len() <= hay_bytes.len()
            && haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + needle_bytes.len())
            && hay_bytes[i..i + needle_bytes.len()].eq_ignore_ascii_case(needle_bytes)
        {
            out.push(' ');
            i += needle_bytes.len();
        } else if let Some(ch) = haystack[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn read_project_forgotten_terms(
    db: &rusqlite::Connection,
    scope: &ScopeKey,
) -> Result<Vec<String>> {
    let scope_key = scope.canonical()?;
    if scope.environment_id == "local" {
        let mut stmt = db.prepare(
            "SELECT term FROM forgotten_rules \
             WHERE json_valid(scope_key)=1 \
               AND json_extract(scope_key,'$[0]')='local' \
               AND json_extract(scope_key,'$[1]')=?1 \
               AND raw_len=0",
        )?;
        let terms = stmt
            .query_map(rusqlite::params![scope.project_id], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        return Ok(terms);
    }
    let mut stmt =
        db.prepare("SELECT term FROM forgotten_rules WHERE scope_key=?1 AND raw_len=0")?;
    let terms = stmt
        .query_map(rusqlite::params![scope_key], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(terms)
}

fn scrub_scout_input(
    db: &mut Store,
    scope: &ScopeKey,
    raw: &str,
    forgotten_terms: &[String],
    fail_on_block: bool,
) -> Result<String> {
    let mut scrubbed = raw.to_owned();
    for term in forgotten_terms {
        if !term.is_empty() {
            scrubbed = remove_ascii_case_insensitive(&scrubbed, term);
        }
    }
    let mut kept_words = Vec::new();
    for word in scrubbed.split_whitespace() {
        if store::v3::is_forgotten_in_project_with_store(db, scope, word)? {
            continue;
        }
        kept_words.push(word);
    }
    if kept_words.is_empty() {
        return Ok(String::new());
    }
    let joined = kept_words.join(" ");
    if store::v3::is_forgotten_in_project_with_store(db, scope, &joined)? {
        return Ok(String::new());
    }
    match db.session(scope)?.clean(&joined) {
        Ok(cleaned) => {
            if store::v3::is_forgotten_in_project_with_store(db, scope, &cleaned)? {
                Ok(String::new())
            } else {
                Ok(cleaned)
            }
        }
        Err(Error::Blocked) if !fail_on_block => Ok(String::new()),
        Err(e) => Err(e),
    }
}

fn has_blocked_cursor(db: &rusqlite::Connection, scope: &ScopeKey) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_cursors WHERE scope_key=? AND blocked_count>0)",
        [scope.canonical()?],
        |r| r.get::<_, bool>(0),
    )?)
}

fn cursor_sequence(db: &rusqlite::Connection, scope: &ScopeKey) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT sequence FROM sync_cursors WHERE scope_key=?",
            [scope.canonical()?],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or_default())
}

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
        let strict_cas = auto || p.get("baseRevision").is_some();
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
                || !(matches!(i, "grill" | "btw" | "scout")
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
        if matches!(mode, AnalyzeMode::RewritePrompt | AnalyzeMode::Ask) && text.trim().is_empty() {
            return Err(Error::Invalid);
        }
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
        if cancel.load(Ordering::Acquire) {
            return Ok(json!({"ok":false,"code":"CANCELLED"}));
        }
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
        let mirror_root = root
            .map(Path::to_path_buf)
            .or_else(|| p["projectRoot"].as_str().map(PathBuf::from));
        let mirror_state = p["statePath"].as_str().map(PathBuf::from);
        let context = ws.as_ref().map(workspace::Workspace::context).transpose()?;
        let scout_triggered = !auto
            && local
            && (p["scoutGithub"] == true
                || intent == Some("scout")
                || text.trim_start().starts_with("/scout"));

        let mut state = lock(&queue.state)?;
        if cancel.load(Ordering::Acquire) {
            return Ok(json!({"ok":false,"code":"CANCELLED"}));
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
        let mut session = {
            let db = state.store.as_mut().ok_or(Error::Unavailable)?;
            let session = Session::read(&db.db, scope)?;
            if !auto && let Some(analysis) = db.replay(scope, &request)? {
                return Ok(json!({
                    "analysis": analysis,
                    "executionDraft": Value::Null,
                    "supervision": Value::Null,
                    "replayed": true,
                    "revision": db.revision(scope)?,
                    "sessionRevision": session.revision,
                    "rounds": session.rounds(),
                    "grill": session.grill,
                    "githubScout": Value::Null
                }));
            }
            if p.get("baseRevision")
                .is_some_and(|v| *v != session.revision)
            {
                return Err(Error::CasConflict);
            }
            if has_blocked_cursor(&db.db, scope)? {
                drop(state);
                if local {
                    self.queue_connect_mirror_with_cfg(
                        scope,
                        &cfg,
                        mirror_root.as_deref(),
                        mirror_state.as_deref(),
                    );
                }
                return Err(Error::Blocked);
            }
            session
        };
        if auto
            && (!supervising
                || cfg.muted_threads.contains(&scope.thread_id)
                || (purpose == Purpose::Execution
                    && session.rounds() >= u64::from(cfg.supervision.max_rounds)))
        {
            return Err(Error::Invalid);
        }
        session.apply_model(&mut cfg)?;
        let initial_generation = session.generation;
        let initial_grill = session.grill.clone();
        let (strategy_revision, pre_forgotten_digest, initial_project_clear_gen) = {
            let db = state.store.as_ref().ok_or(Error::Unavailable)?;
            (
                store::v3::card_revision(&db.db, scope)?,
                wiki_compiler::forgotten_digest(&db.db, scope)?,
                Store::project_clear_generation(&db.db, scope)?,
            )
        };

        let (scout_meta, effective_text) = if scout_triggered {
            let (clean_hints, clean_user_hint) = {
                let db = state.store.as_mut().ok_or(Error::Unavailable)?;
                // Verify input text passes redaction policy before any outbound scout request.
                db.session(scope)?.clean(text)?;
                let forgotten_terms = read_project_forgotten_terms(&db.db, scope)?;
                let mut raw_hints = Vec::new();
                if let Some(arr) = p["stackHints"].as_array() {
                    for item in arr.iter().filter_map(Value::as_str).take(16) {
                        let clipped = &item[..item.floor_char_boundary(128.min(item.len()))];
                        if !clipped.trim().is_empty() {
                            raw_hints.push(clipped.to_owned());
                        }
                    }
                }
                if let Some(ctx) = context.as_ref() {
                    if !ctx.tree.is_empty() {
                        let joined = ctx.tree.join(" ");
                        let clipped = &joined[..joined.floor_char_boundary(1024.min(joined.len()))];
                        raw_hints.push(clipped.to_owned());
                    }
                    for (name, body) in ctx.docs.iter().take(6) {
                        let clipped_name = &name[..name.floor_char_boundary(64.min(name.len()))];
                        let clipped_body = &body[..body.floor_char_boundary(512.min(body.len()))];
                        raw_hints.push(format!("{clipped_name} {clipped_body}"));
                    }
                }
                let mut clean_hints = Vec::with_capacity(raw_hints.len());
                for raw_hint in &raw_hints {
                    let cleaned = scrub_scout_input(db, scope, raw_hint, &forgotten_terms, false)?;
                    if !cleaned.trim().is_empty() {
                        clean_hints.push(cleaned);
                    }
                }
                let trimmed_text = text.trim_start();
                let raw_user_hint = trimmed_text
                    .strip_prefix("/scout")
                    .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
                    .unwrap_or(trimmed_text)
                    .trim();
                let clean_user_hint =
                    scrub_scout_input(db, scope, raw_user_hint, &forgotten_terms, true)?;
                (clean_hints, clean_user_hint)
            };
            let mut scout_vault = SessionVault::new(cfg.policy()?)?;
            // Release queue.state before any outbound network / CLI invocation.
            drop(state);

            let r = github_scout::scout_github(
                self.scout_fetcher.as_ref(),
                &clean_hints,
                &clean_user_hint,
                &mut scout_vault,
                cancel,
            );
            if cancel.load(Ordering::Acquire) {
                return Ok(json!({"ok":false,"code":"CANCELLED"}));
            }
            let meta = json!({
                "query": r.query,
                "repoCount": r.repos.len(),
                "degraded": r.degraded,
            });
            let extra = if !r.degraded {
                let mut repo_lines = Vec::with_capacity(r.repos.len());
                for repo in &r.repos {
                    let desc_clipped: String = repo.description.chars().take(200).collect();
                    let safe_desc = scout_vault.clean(&desc_clipped).unwrap_or_default();
                    repo_lines.push(format!(
                        "- {}（star {}，{}）：{} {}",
                        repo.full_name, repo.stargazers_count, repo.language, safe_desc, repo.url
                    ));
                }
                let body = if repo_lines.is_empty() {
                    String::new()
                } else {
                    format!("{}\n", repo_lines.join("\n"))
                };
                format!(
                    "[GitHub 高星方案查阅结果（仅公开仓库摘要）]\n{body}请用老板大白话对比当前项目做法与上述高星方案，列出最值得吸收的 2–3 个亮点并注明改造成本与红线风险，可附可选行动草稿；不要把项目内部路径、名称或密钥写进结论。"
                )
            } else {
                "[GitHub 方案检索暂时不可用，不要编造任何仓库信息，直接基于本地证据回答，并说明本次检索失败。]"
                    .to_owned()
            };

            state = lock(&queue.state)?;
            if cancel.load(Ordering::Acquire) {
                return Ok(json!({"ok":false,"code":"CANCELLED"}));
            }
            if strict_cas && state.report["sequence"].as_i64().unwrap_or_default() != sequence {
                return Err(Error::CasConflict);
            }
            {
                let db = state.store.as_mut().ok_or(Error::Unavailable)?;
                if !strict_cas && has_blocked_cursor(&db.db, scope)? {
                    return Err(Error::Blocked);
                }
                let live = Session::read(&db.db, scope)?;
                let clear_gen_changed =
                    Store::project_clear_generation(&db.db, scope)? != initial_project_clear_gen;
                if strict_cas {
                    if clear_gen_changed
                        || (live.generation, live.revision)
                            != (session.generation, session.revision)
                        || store::v3::card_revision(&db.db, scope)? != strategy_revision
                        || wiki_compiler::forgotten_digest(&db.db, scope)? != pre_forgotten_digest
                    {
                        return Err(Error::CasConflict);
                    }
                    if has_blocked_cursor(&db.db, scope)? {
                        return Err(Error::Blocked);
                    }
                } else if clear_gen_changed
                    || live.generation != initial_generation
                    || wiki_compiler::forgotten_digest(&db.db, scope)? != pre_forgotten_digest
                {
                    return Err(Error::CasConflict);
                }
                session = live;
            }
            (meta, format!("{text}\n{extra}"))
        } else {
            (Value::Null, text.to_owned())
        };

        let pre_live_seq = state.report["sequence"].as_i64().unwrap_or_default();
        let db = state.store.as_mut().ok_or(Error::Unavailable)?;
        let prepared = Analysis {
            store: db,
            scope,
            project_root: root,
            workspace: context.as_ref(),
            diffs: &p["diffs"],
        }
        .prepare_with_intent(mode, &effective_text, purpose, intent, &cfg.bot_skills);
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
                    let current_seq = pre_live_seq.max(cursor_sequence(&db.db, scope)?);
                    if !(!strict_cas && mode == AnalyzeMode::PredictNext && current_seq > sequence)
                    {
                        db.clear_tab_suggestion_checked(scope, &session, strategy_revision)?;
                        queue.cancel_tab_if_at_or_older(sequence)?;
                    }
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
                    "grill": normalized_grill,
                    "githubScout": scout_meta
                }));
            }
            other => other?,
        };
        drop(state);
        loop {
            let output = run.infer(self.runner.as_ref(), &cfg, cancel)?;
            let mut state = lock(&queue.state)?;
            if cancel.load(Ordering::Acquire) {
                return Ok(json!({"ok":false,"code":"CANCELLED"}));
            }
            let live_seq = state.report["sequence"].as_i64().unwrap_or_default();
            if strict_cas && live_seq != sequence {
                return Err(Error::CasConflict);
            }
            let live_l2_authorized =
                state.l2_authorized() && cfg.supervision.l2_auto_send_experimental;
            let db = state.store.as_mut().ok_or(Error::Unavailable)?;
            if !strict_cas && has_blocked_cursor(&db.db, scope)? {
                return Err(Error::Blocked);
            }
            let current_seq = live_seq.max(cursor_sequence(&db.db, scope)?);
            let stale_predict_next =
                !strict_cas && mode == AnalyzeMode::PredictNext && current_seq > sequence;
            let live = Session::read(&db.db, scope)?;
            let clear_gen_changed =
                Store::project_clear_generation(&db.db, scope)? != initial_project_clear_gen;
            if strict_cas {
                if clear_gen_changed
                    || (live.generation, live.revision) != (session.generation, session.revision)
                    || store::v3::card_revision(&db.db, scope)? != strategy_revision
                    || wiki_compiler::forgotten_digest(&db.db, scope)? != pre_forgotten_digest
                {
                    return Err(Error::CasConflict);
                }
                if has_blocked_cursor(&db.db, scope)? {
                    return Err(Error::Blocked);
                }
            } else {
                if clear_gen_changed
                    || live.generation != initial_generation
                    || wiki_compiler::forgotten_digest(&db.db, scope)? != pre_forgotten_digest
                {
                    return Err(Error::CasConflict);
                }
                session = live;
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
            let mut grill_updated = false;
            if !auto
                && purpose == Purpose::Manual
                && mode == AnalyzeMode::Ask
                && intent != Some("btw")
                && !result["grill"].is_null()
            {
                if !strict_cas && session.grill != initial_grill {
                    result["grill"] = Value::Null;
                } else {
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
                            grill_updated = true;
                        }
                        Ok(false) => {}
                        Err(Error::Blocked) => return Err(Error::Blocked),
                        Err(_) => {
                            result["grill"] = Value::Null;
                        }
                    }
                }
            }
            session.tab_suggestion_write = if stale_predict_next {
                store::v3::TabSuggestionWrite::Keep
            } else if purpose == Purpose::Supervision || (!auto && mode == AnalyzeMode::PredictNext)
            {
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
            let committed_grill = grill_updated.then(|| session.grill.clone());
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
                    source_sequence: sequence,
                    strategy_revision,
                    strict_cas,
                    project_clear_generation: initial_project_clear_gen,
                    expected_grill: grill_updated.then_some(&initial_grill),
                },
            )?;
            if let Some(expected_committed) = committed_grill
                && session.grill != expected_committed
            {
                result["grill"] = Value::Null;
            }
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
                        sequence: if !strict_cas {
                            current_seq.max(sequence)
                        } else {
                            sequence
                        },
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
            let out = json!({
                "analysis": result,
                "executionDraft": execution_draft,
                "supervision": supervision_outcome,
                "sessionRevision": session.revision,
                "revision": db.revision(scope)?,
                "rounds": session.rounds(),
                "grill": session.grill,
                "githubScout": scout_meta
            });
            drop(active);
            drop(state);
            if local {
                self.queue_connect_mirror_with_cfg(
                    scope,
                    &cfg,
                    mirror_root.as_deref(),
                    mirror_state.as_deref(),
                );
            }
            return Ok(out);
        }
    }
}
