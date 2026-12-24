//! Fast-track dual-lane Tab suggestion prediction (`companion:tab:predict`).
//!
//! Uses a dedicated single-flight slot (`Queue::tab_inflight`) decoupled from
//! `Queue::active` and `Queue::generation` so switching threads (`companion:cancel`
//! or `companion:supervise:stop`) lets an in-flight fast prediction finish and
//! persist to SQLite for instant 0ms recovery when returning.
use super::*;
use serde::Deserialize;

const MAX_RECENT_MESSAGES: i64 = 5;
const MAX_STRATEGY_ITEMS: usize = 8;
const MAX_MESSAGES_BUDGET_BYTES: usize = 6 * 1024;
const INITIAL_MESSAGE_CLIP_BYTES: usize = 1800;
const MIN_MESSAGE_CLIP_BYTES: usize = 64;
const MAX_ITEM_TEXT_BYTES: usize = 512;
const MAX_WORKING_FIELD_BYTES: usize = 400;
const MAX_TAB_REPLY_BYTES: usize = 4000;

const TAB_PREDICT_SYSTEM_PROMPT: &str = "\
你是极速 Tab 下一步预测器。只输出严格符合 Schema 的 JSON：{\"suggested_reply\": \"...\", \"directions\": [{\"tag\": \"推进\", \"tone\": \"green\", \"label\": \"...\", \"prompt\": \"...\"}]} 或 {\"suggested_reply\": null, \"directions\": []}，禁止输出 Schema 之外的字段、解释或 Markdown。\
结合刚完成的结果、项目约束与硬禁止项，预测老板下一步最可能直接按 Tab 发送给主 AI 的一句中文大白话指令：\
1) 长度 25–120 字，具体可落地，严禁“继续吧/好的/下一步”等敷衍短词；\
2) 严禁出现文件路径、文件名、代码符号、行号、哈希或底层黑话；\
3) 只写一段连贯指令，严禁分两段或列清单；\
4) 严禁违背硬禁止项或已锁定约束；\
5) 若主 AI 在回复结尾给出多个可选推进方向或询问「先看哪一块/选哪个」，不要留 null，直接挑选其中最稳妥或 AI 推荐的方案写成一句大白话指令供老板按 Tab 确认或修改；仅当现场证据为空、或主 AI 明确索要私密凭据/验证码/不可逆外部资金或删除确认无法代填时，才返回 {\"suggested_reply\": null}。\
当 suggested_reply 非 null 时，同时输出 4 个互不重复的多方向后续需求 directions（依次为 green/推进 顺势落地、amber/优化 顺手查漏补边界、blue/探讨 换方向或先聊清细节、purple/土豆姐 借顶级工程师视角挑一条最应景的硬核建议——开工/重构前先定红线与查清影响面，卡方案时跳出原假设平行给 3 版对比，收尾时许愿式狠提性能或删掉一半冗余代码保留全部功能；label 为 6–16 字大白话短标题便于右侧放射条一眼扫读，prompt 为 25–120 字大白话可直接回填主输入框，严禁路径/文件名/代码符号或违背硬禁止项）；当 suggested_reply 为 null 时 directions 为 []。\n证据=";

#[derive(Default, Deserialize)]
struct RawTabDirection {
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    tone: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabReply {
    suggested_reply: Option<String>,
    #[serde(default)]
    directions: Vec<RawTabDirection>,
}

struct TabInflightGuard<'a> {
    queue: &'a Queue,
    token: Arc<AtomicBool>,
}

impl Drop for TabInflightGuard<'_> {
    fn drop(&mut self) {
        self.queue.finish_tab(&self.token);
    }
}

pub fn tab_schema() -> Value {
    json!({
        "type": "object",
        "required": ["suggested_reply", "directions"],
        "additionalProperties": false,
        "properties": {
            "suggested_reply": {
                "anyOf": [
                    { "type": "string" },
                    { "type": "null" }
                ]
            },
            "directions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["tag", "tone", "label", "prompt"],
                    "additionalProperties": false,
                    "properties": {
                        "tag": { "type": "string" },
                        "tone": { "type": "string", "enum": ["green", "amber", "blue", "purple"] },
                        "label": { "type": "string" },
                        "prompt": { "type": "string" }
                    }
                }
            }
        }
    })
}

pub(crate) fn contains_redaction_placeholder(s: &str) -> bool {
    !crate::redact::find_placeholders(s).is_empty()
}

pub(crate) fn sanitize_tab_directions_for_store(
    db: &mut Store,
    scope: &ScopeKey,
    raw: Vec<store::v3::TabDirection>,
) -> Result<Vec<store::v3::TabDirection>> {
    let mut cleaned_dirs = Vec::with_capacity(raw.len());
    for dir in raw {
        if dir.label.trim().is_empty() || dir.prompt.trim().is_empty() {
            continue;
        }
        if store::v3::is_forgotten_in_project_with_store(db, scope, &dir.tag)?
            || store::v3::is_forgotten_in_project_with_store(db, scope, &dir.label)?
            || store::v3::is_forgotten_in_project_with_store(db, scope, &dir.prompt)?
        {
            continue;
        }
        let cleaned_fields = {
            let vault = db.session(scope)?;
            let tag = match vault.clean(&dir.tag) {
                Ok(c) => c,
                Err(Error::Blocked) => continue,
                Err(e) => return Err(e),
            };
            let label = match vault.clean(&dir.label) {
                Ok(c) => c,
                Err(Error::Blocked) => continue,
                Err(e) => return Err(e),
            };
            let prompt = match vault.clean(&dir.prompt) {
                Ok(c) => c,
                Err(Error::Blocked) => continue,
                Err(e) => return Err(e),
            };
            (tag, label, prompt)
        };
        let (tag, label, prompt) = cleaned_fields;
        if store::v3::is_forgotten_in_project_with_store(db, scope, &tag)?
            || store::v3::is_forgotten_in_project_with_store(db, scope, &label)?
            || store::v3::is_forgotten_in_project_with_store(db, scope, &prompt)?
        {
            continue;
        }
        if contains_redaction_placeholder(&tag)
            || contains_redaction_placeholder(&label)
            || contains_redaction_placeholder(&prompt)
        {
            continue;
        }
        cleaned_dirs.push(store::v3::TabDirection {
            tag,
            tone: dir.tone,
            label,
            prompt,
        });
    }
    Ok(store::v3::normalize_tab_directions(cleaned_dirs))
}

fn has_blocked_messages(db: &Store, scope: &ScopeKey) -> Result<bool> {
    Ok(db.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_cursors WHERE scope_key=? AND blocked_count>0)",
        [scope.canonical()?],
        |r| r.get::<_, bool>(0),
    )?)
}

fn build_tab_prompt(db: &mut Store, scope: &ScopeKey, session: &Session) -> Result<String> {
    let key = scope.canonical()?;
    let claims = db.claims(scope)?;
    let card = store::v3::card(&db.db, scope)?;

    let mut raw_messages: Vec<(String, String, String)> = {
        let mut stmt = db.db.prepare(
            "SELECT role, actor, redacted_text FROM companion_messages \
             WHERE scope_key=?1 AND deleted=0 AND streaming_state=0 \
             ORDER BY seq DESC LIMIT ?2",
        )?;
        stmt.query_map(rusqlite::params![key, MAX_RECENT_MESSAGES], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    raw_messages.reverse();

    let mut visible_prohibitions = Vec::new();
    for claim in claims {
        if (claim.kind == Kind::Prohibition || claim.polarity == Polarity::Forbid)
            && !store::v3::is_forgotten_in_project_with_store(db, scope, &claim.text)?
        {
            visible_prohibitions.push(claim.text);
        }
    }

    let mut visible_locked = Vec::new();
    if let Some(items) = session.locked.as_array() {
        for item in items {
            let Some(raw) = item
                .as_str()
                .or_else(|| item.get("text").and_then(Value::as_str))
            else {
                continue;
            };
            if !store::v3::is_forgotten_in_project_with_store(db, scope, raw)? {
                visible_locked.push(raw);
            }
        }
    }

    let mut visible_redlines = Vec::new();
    let mut visible_others = Vec::new();
    if let Some(items) = card["items"].as_array() {
        for item in items {
            let kind = item["kind"].as_str().unwrap_or("goal");
            let Some(raw) = item["text"].as_str() else {
                continue;
            };
            if store::v3::is_forgotten_in_project_with_store(db, scope, raw)? {
                continue;
            }
            if kind == "redline" {
                visible_redlines.push((kind, raw));
            } else {
                visible_others.push((kind, raw));
            }
        }
    }

    let mut visible_working = Vec::new();
    for field in [
        "goal",
        "decisions",
        "constraints",
        "openQuestion",
        "nextStep",
    ] {
        let Some(raw) = session.working.get(field).and_then(Value::as_str) else {
            continue;
        };
        if raw.trim().is_empty() || store::v3::is_forgotten_in_project_with_store(db, scope, raw)? {
            continue;
        }
        visible_working.push((field, raw));
    }

    let mut visible_messages = Vec::with_capacity(raw_messages.len());
    for (role, actor, text) in raw_messages {
        if !store::v3::is_forgotten_in_project_with_store(db, scope, &text)? {
            visible_messages.push((role, actor, text));
        }
    }

    let vault = db.session(scope)?;

    let mut prohibitions = Vec::with_capacity(visible_prohibitions.len());
    for raw in visible_prohibitions {
        let cleaned = vault.clean(&raw)?;
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            prohibitions.push(context::clip(trimmed, MAX_ITEM_TEXT_BYTES, 60));
        }
    }

    let mut locked_constraints = Vec::with_capacity(visible_locked.len());
    for raw in visible_locked {
        let cleaned = vault.clean(raw)?;
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            locked_constraints.push(context::clip(trimmed, MAX_ITEM_TEXT_BYTES, 60));
        }
    }

    let mut strategy_items = Vec::with_capacity(MAX_STRATEGY_ITEMS);
    for (kind, raw) in visible_redlines.into_iter().chain(visible_others) {
        if strategy_items.len() >= MAX_STRATEGY_ITEMS {
            break;
        }
        let cleaned = vault.clean(raw)?;
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        strategy_items.push(json!({
            "kind": kind,
            "text": context::clip(trimmed, MAX_ITEM_TEXT_BYTES, 60),
        }));
    }

    let mut working_state = serde_json::Map::new();
    for (field, raw) in visible_working {
        let cleaned = vault.clean(raw)?;
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            working_state.insert(
                field.to_owned(),
                Value::String(context::clip(trimmed, MAX_WORKING_FIELD_BYTES, 60)),
            );
        }
    }

    let mut messages = Vec::with_capacity(visible_messages.len());
    for (role, actor, raw) in visible_messages {
        let cleaned = vault.clean(&raw)?;
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        messages.push(json!({
            "role": role,
            "actor": actor,
            "text": context::clip(trimmed, INITIAL_MESSAGE_CLIP_BYTES, 40),
        }));
    }

    let mut limit = INITIAL_MESSAGE_CLIP_BYTES;
    while serde_json::to_vec(&messages)?.len() > MAX_MESSAGES_BUDGET_BYTES {
        if limit <= MIN_MESSAGE_CLIP_BYTES {
            if messages.len() > 1 {
                messages.remove(0);
                continue;
            }
            break;
        }
        limit = (limit * 3 / 4).max(MIN_MESSAGE_CLIP_BYTES);
        for msg in &mut messages {
            if let Some(text) = msg["text"].as_str() {
                msg["text"] = Value::String(context::clip(text, limit, 40));
            }
        }
    }

    // 3-zone KV-cache ordering: stable constraints/strategy FIRST, volatile workingState/recentMessages LAST.
    let v_prohibitions = json!(prohibitions);
    let v_locked = json!(locked_constraints);
    let v_strategy = json!(strategy_items);
    let v_working = Value::Object(working_state);
    let v_messages = json!(messages);
    let evidence = crate::prompt_cache::format_ordered_json_object(&[
        ("prohibitions", &v_prohibitions),
        ("lockedConstraints", &v_locked),
        ("strategyItems", &v_strategy),
        ("workingState", &v_working),
        ("recentMessages", &v_messages),
    ]);
    Ok(format!("{TAB_PREDICT_SYSTEM_PROMPT}{evidence}"))
}

impl Service {
    pub(super) fn predict_tab(
        &self,
        p: &Value,
        scope: &ScopeKey,
        mut cfg: Settings,
        queue: &Queue,
        start_policy_epoch: u64,
    ) -> Result<Value> {
        let local = scope.environment_id == "local";
        let mirror_root = p["projectRoot"].as_str().map(PathBuf::from);
        let mirror_state = p["statePath"].as_str().map(PathBuf::from);

        // Stage 1: sync, cache/dedup check, and build sanitized prompt under queue.state lock.
        let mut state = lock(&queue.state)?;
        if self.tab_policy_epoch.load(Ordering::SeqCst) != start_policy_epoch {
            return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
        }
        if local {
            let state_path = string(p, "statePath")?;
            let report = self
                .store(scope, &cfg, &mut state.store)?
                .sync_local(scope, Path::new(state_path))?;
            if report.changed > 0 {
                state.cached_summary = None;
            }
            let synced_through = report.sequence;
            state.report = serde_json::to_value(&report)?;
            state.report["state"] = json!(state.lifecycle.observe(scope, &report, synced_through));
            queue.cancel_tab_if_older(report.sequence)?;
        } else if state.report.is_null() {
            return Err(Error::Unavailable);
        }

        if cfg.muted_threads.contains(&scope.thread_id) {
            return Ok(json!({"tabSuggestion": Value::Null, "skipped": "muted"}));
        }

        let sequence = state.report["sequence"].as_i64().unwrap_or_default();
        let sync_state = state.report["state"].as_str().unwrap_or("idle").to_owned();

        let db = self.store(scope, &cfg, &mut state.store)?;
        if has_blocked_messages(db, scope)? {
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
        if sequence <= 0 || matches!(sync_state.as_str(), "running" | "waiting_user") {
            return Ok(json!({"tabSuggestion": Value::Null, "skipped": sync_state}));
        }

        if let Some((cached_seq, raw_cached, raw_cached_dirs)) =
            store::v3::read_tab_suggestion_full(&db.db, scope)?
            && cached_seq == sequence
            && !store::v3::is_forgotten_in_project_with_store(db, scope, &raw_cached)?
        {
            if self.tab_policy_epoch.load(Ordering::SeqCst) != start_policy_epoch {
                return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
            }
            let cleaned_main = {
                let vault = db.session(scope)?;
                match vault.clean(&raw_cached) {
                    Ok(cleaned) if !cleaned.trim().is_empty() => Some(cleaned),
                    Ok(_) | Err(Error::Blocked) => None,
                    Err(e) => return Err(e),
                }
            };
            if let Some(cleaned) = cleaned_main
                && !store::v3::is_forgotten_in_project_with_store(db, scope, &cleaned)?
            {
                let cleaned_dirs = sanitize_tab_directions_for_store(db, scope, raw_cached_dirs)?;
                drop(state);
                if local {
                    self.queue_connect_mirror_with_cfg(
                        scope,
                        &cfg,
                        mirror_root.as_deref(),
                        mirror_state.as_deref(),
                    );
                }
                return Ok(json!({
                    "cached": true,
                    "tabSuggestion": {
                        "sequence": cached_seq,
                        "text": cleaned,
                        "directions": cleaned_dirs,
                    }
                }));
            }
        }

        let Some(tab_token) = queue.begin_tab(sequence)? else {
            return Ok(json!({"pending": true, "tabSuggestion": Value::Null}));
        };
        let _inflight_guard = TabInflightGuard {
            queue,
            token: tab_token.clone(),
        };

        if self.tab_policy_epoch.load(Ordering::SeqCst) != start_policy_epoch
            || tab_token.load(Ordering::Acquire)
        {
            return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
        }

        let session = Session::read(&db.db, scope)?;
        let prompt = build_tab_prompt(db, scope, &session)?;
        session.apply_model(&mut cfg)?;
        let fast_cfg = cfg.fast_tab_override();
        let start_generation = session.generation;
        let schema = tab_schema();
        drop(state);

        // Stage 2: lock-free fast-track inference.
        if self.tab_policy_epoch.load(Ordering::SeqCst) != start_policy_epoch
            || tab_token.load(Ordering::Acquire)
        {
            return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
        }
        let output = match self
            .runner
            .run_with_schema(&fast_cfg, &prompt, &schema, &tab_token)
        {
            Ok(out) => out,
            Err(_)
                if self.tab_policy_epoch.load(Ordering::SeqCst) != start_policy_epoch
                    || tab_token.load(Ordering::Acquire) =>
            {
                return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
            }
            Err(e) => return Err(e),
        };
        if self.tab_policy_epoch.load(Ordering::SeqCst) != start_policy_epoch
            || tab_token.load(Ordering::Acquire)
        {
            return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
        }

        let parsed: TabReply = serde_json::from_str(output.text.trim())?;
        let raw_reply = parsed
            .suggested_reply
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= MAX_TAB_REPLY_BYTES)
            .map(str::to_owned);
        let raw_directions: Vec<store::v3::TabDirection> = parsed
            .directions
            .into_iter()
            .map(|d| store::v3::TabDirection {
                tag: d.tag.unwrap_or_default(),
                tone: d.tone.unwrap_or_default(),
                label: d.label.unwrap_or_default(),
                prompt: d.prompt.unwrap_or_default(),
            })
            .collect();

        // Stage 3: re-verify invariants (config -> drop -> queue.state) and persist atomically.
        let muted = lock(&self.config)?.muted_threads.contains(&scope.thread_id);
        let mut state = lock(&queue.state)?;
        if self.tab_policy_epoch.load(Ordering::SeqCst) != start_policy_epoch
            || tab_token.load(Ordering::Acquire)
            || muted
            || state.report["sequence"].as_i64().unwrap_or_default() != sequence
        {
            return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
        }
        let db = state.store.as_mut().ok_or(Error::Unavailable)?;
        if Session::read(&db.db, scope)?.generation != start_generation {
            return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
        }
        if has_blocked_messages(db, scope)? {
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

        let Some(raw) = raw_reply else {
            return Ok(json!({"tabSuggestion": Value::Null}));
        };
        if store::v3::is_forgotten_in_project_with_store(db, scope, &raw)? {
            return Ok(json!({"tabSuggestion": Value::Null}));
        }
        let cleaned = {
            let vault = db.session(scope)?;
            match vault.clean(&raw) {
                Ok(c) => c,
                Err(Error::Blocked) => return Ok(json!({"tabSuggestion": Value::Null})),
                Err(e) => return Err(e),
            }
        };
        let cleaned = cleaned.trim().to_owned();
        if cleaned.is_empty() || store::v3::is_forgotten_in_project_with_store(db, scope, &cleaned)?
        {
            return Ok(json!({"tabSuggestion": Value::Null}));
        }
        let cleaned_dirs = sanitize_tab_directions_for_store(db, scope, raw_directions)?;
        // Re-check policy epoch / cancel token after the SQLite write lock is held so a
        // mute or Block rule landing during the BEGIN IMMEDIATE wait cannot persist.
        let still_valid = || {
            self.tab_policy_epoch.load(Ordering::SeqCst) == start_policy_epoch
                && !tab_token.load(Ordering::Acquire)
        };
        let persisted = if cleaned_dirs.is_empty() {
            db.upsert_tab_suggestion_checked(
                scope,
                start_generation,
                sequence,
                &cleaned,
                still_valid,
            )?
        } else {
            db.upsert_tab_suggestion_with_directions_checked(
                scope,
                start_generation,
                sequence,
                &cleaned,
                &cleaned_dirs,
                still_valid,
            )?
        };
        if !persisted {
            return Ok(json!({"tabSuggestion": Value::Null, "stale": true}));
        }
        drop(state);
        if local {
            self.queue_connect_mirror_with_cfg(
                scope,
                &cfg,
                mirror_root.as_deref(),
                mirror_state.as_deref(),
            );
        }
        Ok(json!({
            "cached": false,
            "tabSuggestion": {
                "sequence": sequence,
                "text": cleaned,
                "directions": cleaned_dirs,
            }
        }))
    }
}
