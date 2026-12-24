//! Three-direction anti-leak prompt enrichment (`companion:rewrite` + `mode == "enrich"`).
//!
//! Reuses the cancellable manual `companion:rewrite` queue slot without writing side-chat
//! history (`companion_exchanges`), injecting sanitized project context and enforcing strict
//! field-level redaction, placeholder dropping, and forgotten-rule filtering.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

const MAX_RECENT_MESSAGES: i64 = 6;
const MAX_SUMMARY_NODES: usize = 6;
const MAX_STRATEGY_ITEMS: usize = 12;
const MAX_WORKSPACE_TREE_ITEMS: usize = 40;
const MAX_WORKSPACE_DOCS: usize = 4;
const MAX_DOC_NAME_BYTES: usize = 80;
const MAX_DOC_CLIP_BYTES: usize = 600;
const MAX_TREE_ENTRY_BYTES: usize = 160;
const MAX_ITEM_TEXT_BYTES: usize = 512;
const MAX_WORKING_FIELD_BYTES: usize = 400;
const MAX_SUMMARY_NODE_BYTES: usize = 600;
const MAX_MESSAGES_BUDGET_BYTES: usize = 6 * 1024;
const INITIAL_MESSAGE_CLIP_BYTES: usize = 1600;
const MIN_MESSAGE_CLIP_BYTES: usize = 64;
const MAX_USER_INPUT_BYTES: usize = 16 * 1024;

const MAX_SUMMARY_CHARS: usize = 160;
const MAX_GAP_CATEGORY_CHARS: usize = 16;
const MAX_GAP_POINT_CHARS: usize = 140;
const MAX_GAPS: usize = 6;
const MAX_VARIANT_LABEL_CHARS: usize = 28;
const MAX_VARIANT_FOCUS_CHARS: usize = 80;
const MAX_VARIANT_PROMPT_CHARS: usize = 1800;
const MAX_VARIANTS: usize = 3;

const DEFAULT_SAFE_SUMMARY: &str = "已结合当前项目补齐关键边界与验收要点。";

const VARIANT_SLOTS: [(&str, &str); MAX_VARIANTS] = [
    ("recommended", "green"),
    ("rigorous", "amber"),
    ("quick", "blue"),
];

const PROMPT_ENRICH_SYSTEM_PROMPT: &str = "\
你是当前项目的资深技术参谋，负责帮用户把原始需求补充为可直接交给主 AI 执行的完整中文提示词。\
必须全部使用中文输出，且只输出一个严格符合下述 JSON Schema 的 JSON 对象，严禁输出任何 JSON 之外的解释或额外字段：\n\
{\"summary\": \"1句大白话总结帮用户补齐了哪些关键坑（不超过160字）\", \
\"gaps\": [{\"category\": \"分类短词（不超过16字）\", \"point\": \"具体缺口与防漏要点（不超过140字）\"}], \
\"variants\": [\
{\"id\": \"recommended\", \"tone\": \"green\", \"label\": \"稳妥落地版（推荐）\", \"focus\": \"贴合当前项目架构、守住红线边界、补齐关键验证\", \"prompt\": \"完整可执行中文提示词\"}, \
{\"id\": \"rigorous\", \"tone\": \"amber\", \"label\": \"严谨防漏版\", \"focus\": \"强化极端边界、并发/状态机异常、安全校验与回归单测门槛\", \"prompt\": \"完整可执行中文提示词\"}, \
{\"id\": \"quick\", \"tone\": \"blue\", \"label\": \"精简快验版\", \"focus\": \"最小可运行闭环、严防过度设计与范围蔓延、快速验证出效果\", \"prompt\": \"完整可执行中文提示词\"}\
]}\n\
补充要求：\
1) 深度结合下方提供的当前项目上下文（战略目标与偏好、锁定红线与禁止项、项目概览/Wiki 热上下文、最近会话摘要与消息），严禁泛泛而谈，严禁违背任何锁定红线或禁止项；\
2) 围绕用户原始需求重点排查并补齐：边界条件（空值/超长/异常输入）、防 Bug 与逻辑漏洞（竞态/幂等/空分支/错误吞没）、防实现偏离（复用既有架构与约定、不改无关范围）、验收门槛与回滚安全；\
3) gaps 列出最关键的 3-6 条查缺补漏项；\
4) variants 按顺序给出 3 个不同侧重的完整可执行提示词（recommended/green 稳妥落地版、rigorous/amber 严谨防漏版、quick/blue 精简快验版），每条 prompt 必须是自包含、可直接发送的正文（不超过1800字，不要在 prompt 外层包裹 Markdown 代码块围栏），绝不输出或编造任何形如 {{...}} 的脱敏占位符。";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEnrichGap {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    point: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEnrichVariant {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    tone: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    focus: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPromptEnrichReply {
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    gaps: Vec<RawEnrichGap>,
    variants: Vec<RawEnrichVariant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct EnrichGap {
    category: String,
    point: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct EnrichVariant {
    id: String,
    tone: String,
    label: String,
    focus: String,
    prompt: String,
}

pub fn prompt_enrich_schema() -> Value {
    json!({
        "type": "object",
        "required": ["summary", "gaps", "variants"],
        "additionalProperties": false,
        "properties": {
            "summary": {
                "type": "string"
            },
            "gaps": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["category", "point"],
                    "additionalProperties": false,
                    "properties": {
                        "category": { "type": "string" },
                        "point": { "type": "string" }
                    }
                }
            },
            "variants": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "tone", "label", "focus", "prompt"],
                    "additionalProperties": false,
                    "properties": {
                        "id": {
                            "type": "string",
                            "enum": ["recommended", "rigorous", "quick"]
                        },
                        "tone": {
                            "type": "string",
                            "enum": ["green", "amber", "blue"]
                        },
                        "label": { "type": "string" },
                        "focus": { "type": "string" },
                        "prompt": { "type": "string" }
                    }
                }
            }
        }
    })
}

fn has_blocked_cursor(db: &rusqlite::Connection, scope: &ScopeKey) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_cursors WHERE scope_key=? AND blocked_count>0)",
        [scope.canonical()?],
        |r| r.get::<_, bool>(0),
    )?)
}

fn strip_outer_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
    if ticks < 3 || trimmed.len() < ticks * 2 {
        return trimmed;
    }
    let fence = &trimmed[..ticks];
    if !trimmed.ends_with(fence) {
        return trimmed;
    }
    let between = &trimmed[ticks..trimmed.len() - ticks];
    if let Some((first_line, rest)) = between.split_once('\n') {
        let lang = first_line.trim();
        let valid_lang = lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'));
        if valid_lang && !rest.contains(fence) {
            return rest.trim();
        }
        return trimmed;
    }
    let inline = ["json", "JSON", "markdown", "MARKDOWN", "md", "text", "txt"]
        .into_iter()
        .find_map(|tag| {
            between
                .strip_prefix(tag)
                .filter(|r| r.starts_with(char::is_whitespace))
        })
        .unwrap_or(between)
        .trim();
    if !inline.contains(fence) {
        inline
    } else {
        trimmed
    }
}

fn unfence_outer_json(raw: &str) -> &str {
    let trimmed = raw.trim();
    let ticks = trimmed.bytes().take_while(|&b| b == b'`').count();
    if ticks < 3 || trimmed.len() < ticks * 2 {
        return trimmed;
    }
    let fence = &trimmed[..ticks];
    let Some(between) = trimmed
        .strip_prefix(fence)
        .and_then(|s| s.strip_suffix(fence))
    else {
        return trimmed;
    };
    if let Some((first_line, rest)) = between.split_once('\n') {
        let lang = first_line.trim();
        if lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
        {
            return rest.trim();
        }
        return trimmed;
    }
    between
        .strip_prefix("json")
        .or_else(|| between.strip_prefix("JSON"))
        .filter(|r| r.starts_with(char::is_whitespace) || r.trim_start().starts_with('{'))
        .unwrap_or(between)
        .trim()
}

fn extract_fenced_json_block(raw: &str) -> Option<&str> {
    let start = raw.find("```")?;
    let after_open = &raw[start + 3..];
    let body = if let Some((first_line, rest)) = after_open.split_once('\n') {
        let lang = first_line.trim();
        if lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
        {
            rest
        } else {
            after_open
        }
    } else {
        after_open
            .strip_prefix("json")
            .or_else(|| after_open.strip_prefix("JSON"))
            .unwrap_or(after_open)
    };
    let end = body.rfind("```")?;
    Some(body[..end].trim())
}

fn decode_enrich_reply(raw: &str) -> Result<RawPromptEnrichReply> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::Unavailable);
    }
    let unfenced = unfence_outer_json(trimmed);
    if let Ok(parsed) = serde_json::from_str::<RawPromptEnrichReply>(unfenced) {
        return Ok(parsed);
    }
    if matches!(
        serde_json::from_str::<Value>(unfenced),
        Ok(Value::Object(_))
    ) {
        return Err(Error::Unavailable);
    }
    if let Some(fenced) = extract_fenced_json_block(trimmed) {
        if let Ok(parsed) = serde_json::from_str::<RawPromptEnrichReply>(fenced) {
            return Ok(parsed);
        }
        if matches!(serde_json::from_str::<Value>(fenced), Ok(Value::Object(_))) {
            return Err(Error::Unavailable);
        }
    }
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && start < end
    {
        return serde_json::from_str::<RawPromptEnrichReply>(&trimmed[start..=end])
            .map_err(|_| Error::Unavailable);
    }
    Err(Error::Unavailable)
}

fn has_partial_placeholder_tail(s: &str) -> bool {
    let from = s.ceil_char_boundary(s.len().saturating_sub(64));
    if let Some(rel_open) = s[from..].rfind("{{") {
        let tail = &s[from + rel_open + 2..];
        if !tail.contains("}}")
            && !tail.is_empty()
            && tail.bytes().all(|b| {
                b.is_ascii_uppercase()
                    || b.is_ascii_digit()
                    || b == b'_'
                    || matches!(b, b'a'..=b'f')
            })
        {
            return true;
        }
    }
    false
}

fn truncate_chars_no_partial_placeholder(s: &str, max_chars: usize) -> String {
    let Some((mut cut_byte, _)) = s.char_indices().nth(max_chars) else {
        return s.to_owned();
    };
    for (tok, _) in crate::redact::find_placeholders(s) {
        let start = tok.as_ptr() as usize - s.as_ptr() as usize;
        let end = start + tok.len();
        if start < cut_byte && cut_byte < end {
            cut_byte = start;
            break;
        }
    }
    let window_start = s.ceil_char_boundary(cut_byte.saturating_sub(64));
    if let Some(rel_open) = s[window_start..cut_byte].rfind("{{") {
        let open_idx = window_start + rel_open;
        if !s[open_idx..cut_byte].contains("}}") {
            cut_byte = open_idx;
        }
    }
    s[..cut_byte].to_owned()
}

fn resolve_variant_slot(
    idx: usize,
    raw_id: Option<&str>,
    raw_tone: Option<&str>,
) -> (String, String) {
    let (expected_id, expected_tone) = VARIANT_SLOTS[idx];
    let id = match raw_id.map(str::trim) {
        Some(candidate) if candidate == expected_id => candidate,
        _ => expected_id,
    };
    let tone = match raw_tone.map(str::trim) {
        Some(candidate) if candidate == expected_tone => candidate,
        _ => expected_tone,
    };
    (id.to_owned(), tone.to_owned())
}

fn clean_context_str(db: &mut Store, scope: &ScopeKey, raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || store::v3::is_forgotten_in_project_with_store(db, scope, trimmed)? {
        return Ok(None);
    }
    let cleaned = db.session(scope)?.clean(trimmed)?;
    let cleaned_trimmed = cleaned.trim();
    if cleaned_trimmed.is_empty()
        || store::v3::is_forgotten_in_project_with_store(db, scope, cleaned_trimmed)?
    {
        return Ok(None);
    }
    Ok(Some(cleaned_trimmed.to_owned()))
}

fn build_prompt_enrich_prompt(
    db: &mut Store,
    scope: &ScopeKey,
    session: &Session,
    workspace: Option<&workspace::WorkspaceContext>,
    cleaned_user_text: &str,
    schema: &Value,
) -> Result<String> {
    let key = scope.canonical()?;
    let claims = db.claims(scope)?;
    let card = store::v3::card(&db.db, scope)?;
    let summary_nodes = db.summary_roots(scope)?;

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

    let mut prohibitions = Vec::new();
    for claim in claims {
        if (claim.kind == Kind::Prohibition || claim.polarity == Polarity::Forbid)
            && let Some(cleaned) = clean_context_str(db, scope, &claim.text)?
        {
            prohibitions.push(context::clip(&cleaned, MAX_ITEM_TEXT_BYTES, 60));
        }
    }

    let mut locked_constraints = Vec::new();
    if let Some(items) = session.locked.as_array() {
        for item in items {
            let Some(raw) = item
                .as_str()
                .or_else(|| item.get("text").and_then(Value::as_str))
            else {
                continue;
            };
            if let Some(cleaned) = clean_context_str(db, scope, raw)? {
                locked_constraints.push(context::clip(&cleaned, MAX_ITEM_TEXT_BYTES, 60));
            }
        }
    }

    let strategy_mode = card["mode"].as_str().unwrap_or("stable").to_owned();
    let mut raw_redlines = Vec::new();
    let mut raw_others = Vec::new();
    if let Some(items) = card["items"].as_array() {
        for item in items {
            let kind = item["kind"].as_str().unwrap_or("goal").to_owned();
            let Some(raw) = item["text"].as_str() else {
                continue;
            };
            if kind == "redline" {
                raw_redlines.push((kind, raw.to_owned()));
            } else {
                raw_others.push((kind, raw.to_owned()));
            }
        }
    }
    let mut strategy_items = Vec::with_capacity(MAX_STRATEGY_ITEMS);
    for (kind, raw) in raw_redlines.into_iter().chain(raw_others) {
        if strategy_items.len() >= MAX_STRATEGY_ITEMS {
            break;
        }
        if let Some(cleaned) = clean_context_str(db, scope, &raw)? {
            strategy_items.push(json!({
                "kind": kind,
                "text": context::clip(&cleaned, MAX_ITEM_TEXT_BYTES, 60),
            }));
        }
    }

    let mut working_state = serde_json::Map::new();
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
        if let Some(cleaned) = clean_context_str(db, scope, raw)? {
            working_state.insert(
                field.to_owned(),
                Value::String(context::clip(&cleaned, MAX_WORKING_FIELD_BYTES, 60)),
            );
        }
    }

    let hot_wiki = wiki::hot(db, scope)?;

    let mut workspace_overview = Value::Null;
    if let Some(ws) = workspace {
        let mut tree = Vec::new();
        for entry in ws.tree.iter().take(MAX_WORKSPACE_TREE_ITEMS) {
            if let Some(cleaned) = clean_context_str(db, scope, entry)? {
                tree.push(context::clip(&cleaned, MAX_TREE_ENTRY_BYTES, 70));
            }
        }
        let mut docs = Vec::new();
        for (name, body) in ws.docs.iter().take(MAX_WORKSPACE_DOCS) {
            let clean_name = clean_context_str(db, scope, name)?;
            let clean_body = clean_context_str(db, scope, body)?;
            if let (Some(n), Some(b)) = (clean_name, clean_body) {
                docs.push(json!({
                    "name": context::clip(&n, MAX_DOC_NAME_BYTES, 80),
                    "excerpt": context::clip(&b, MAX_DOC_CLIP_BYTES, 70),
                }));
            }
        }
        let plan_val = if let Some(plan) = ws.plan.as_ref() {
            let title = clean_context_str(db, scope, &plan.title)?.unwrap_or_default();
            json!({
                "title": context::clip(&title, MAX_TREE_ENTRY_BYTES, 70),
                "completed": plan.completed,
                "total": plan.total,
            })
        } else {
            Value::Null
        };
        workspace_overview = json!({
            "tree": tree,
            "docs": docs,
            "plan": plan_val,
        });
    }

    let mut session_summaries = Vec::new();
    for node in summary_nodes.into_iter().rev().take(MAX_SUMMARY_NODES) {
        if let Some(cleaned) = clean_context_str(db, scope, &node.summary_text)? {
            session_summaries.push(context::clip(&cleaned, MAX_SUMMARY_NODE_BYTES, 60));
        }
    }

    let mut messages = Vec::with_capacity(raw_messages.len());
    for (role, actor, raw) in raw_messages {
        if let Some(cleaned) = clean_context_str(db, scope, &raw)? {
            messages.push(json!({
                "role": role,
                "actor": actor,
                "text": context::clip(&cleaned, INITIAL_MESSAGE_CLIP_BYTES, 40),
            }));
        }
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

    let user_clipped = context::clip(cleaned_user_text.trim(), MAX_USER_INPUT_BYTES, 70);
    // 3-zone KV-cache ordering: stable project context FIRST, volatile messages & userRawPrompt LAST.
    let v_mode = json!(strategy_mode);
    let v_prohibitions = json!(prohibitions);
    let v_locked = json!(locked_constraints);
    let v_strategy = json!(strategy_items);
    let v_wiki = json!(hot_wiki);
    let v_workspace = json!(workspace_overview);
    let v_working = Value::Object(working_state);
    let v_summaries = json!(session_summaries);
    let v_messages = json!(messages);
    let v_user = json!(user_clipped);
    let evidence = crate::prompt_cache::format_ordered_json_object(&[
        ("strategyMode", &v_mode),
        ("prohibitions", &v_prohibitions),
        ("lockedConstraints", &v_locked),
        ("strategyItems", &v_strategy),
        ("privateWiki", &v_wiki),
        ("workspaceOverview", &v_workspace),
        ("workingState", &v_working),
        ("sessionSummaries", &v_summaries),
        ("recentMessages", &v_messages),
        ("userRawPrompt", &v_user),
    ]);

    Ok(format!(
        "{PROMPT_ENRICH_SYSTEM_PROMPT}\nSchema={schema}\n项目上下文与待补充原始需求={evidence}"
    ))
}

fn sanitize_optional_text_field(
    db: &mut Store,
    scope: &ScopeKey,
    raw: &str,
    max_chars: usize,
) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Some(String::new()));
    }
    if tab_predict::contains_redaction_placeholder(trimmed)
        || has_partial_placeholder_tail(trimmed)
        || store::v3::is_forgotten_in_project_with_store(db, scope, trimmed)?
    {
        return Ok(None);
    }
    let cleaned = match db.session(scope)?.clean(trimmed) {
        Ok(c) => c,
        Err(Error::Blocked) => return Ok(None),
        Err(e) => return Err(e),
    };
    let cleaned_trimmed = cleaned.trim();
    if tab_predict::contains_redaction_placeholder(cleaned_trimmed)
        || has_partial_placeholder_tail(cleaned_trimmed)
        || store::v3::is_forgotten_in_project_with_store(db, scope, cleaned_trimmed)?
    {
        return Ok(None);
    }
    let truncated = truncate_chars_no_partial_placeholder(cleaned_trimmed, max_chars)
        .trim()
        .to_owned();
    if tab_predict::contains_redaction_placeholder(&truncated)
        || has_partial_placeholder_tail(&truncated)
        || (!truncated.is_empty()
            && store::v3::is_forgotten_in_project_with_store(db, scope, &truncated)?)
    {
        return Ok(None);
    }
    Ok(Some(truncated))
}

fn sanitize_required_text_field(
    db: &mut Store,
    scope: &ScopeKey,
    raw: &str,
    max_chars: usize,
) -> Result<Option<String>> {
    let Some(val) = sanitize_optional_text_field(db, scope, raw, max_chars)? else {
        return Ok(None);
    };
    if val.is_empty() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

fn sanitize_enrich_reply(
    db: &mut Store,
    scope: &ScopeKey,
    parsed: RawPromptEnrichReply,
) -> Result<Value> {
    let summary = match parsed.summary.as_deref() {
        Some(raw) => sanitize_required_text_field(db, scope, raw, MAX_SUMMARY_CHARS)?
            .unwrap_or_else(|| DEFAULT_SAFE_SUMMARY.to_owned()),
        None => DEFAULT_SAFE_SUMMARY.to_owned(),
    };

    let mut gaps = Vec::with_capacity(parsed.gaps.len().min(MAX_GAPS));
    let mut seen_gap_points = HashSet::new();
    for raw_gap in parsed.gaps {
        if gaps.len() >= MAX_GAPS {
            break;
        }
        let Some(raw_category) = raw_gap.category.as_deref() else {
            continue;
        };
        let Some(raw_point) = raw_gap.point.as_deref() else {
            continue;
        };
        if raw_category.trim().is_empty() || raw_point.trim().is_empty() {
            continue;
        }
        let Some(category) =
            sanitize_required_text_field(db, scope, raw_category, MAX_GAP_CATEGORY_CHARS)?
        else {
            continue;
        };
        let Some(point) = sanitize_required_text_field(db, scope, raw_point, MAX_GAP_POINT_CHARS)?
        else {
            continue;
        };
        if !seen_gap_points.insert(point.clone()) {
            continue;
        }
        gaps.push(EnrichGap { category, point });
    }

    let mut variants = Vec::with_capacity(parsed.variants.len().min(MAX_VARIANTS));
    let mut seen_prompts = HashSet::new();
    for raw_variant in parsed.variants {
        if variants.len() >= MAX_VARIANTS {
            break;
        }
        let Some(raw_label) = raw_variant.label.as_deref() else {
            continue;
        };
        let Some(raw_prompt) = raw_variant.prompt.as_deref() else {
            continue;
        };
        let unfenced_prompt = strip_outer_code_fence(raw_prompt).trim();
        if raw_label.trim().is_empty() || unfenced_prompt.is_empty() {
            continue;
        }
        let Some(label) =
            sanitize_required_text_field(db, scope, raw_label, MAX_VARIANT_LABEL_CHARS)?
        else {
            continue;
        };
        let raw_focus = raw_variant.focus.as_deref().unwrap_or_default();
        let Some(focus) =
            sanitize_optional_text_field(db, scope, raw_focus, MAX_VARIANT_FOCUS_CHARS)?
        else {
            continue;
        };
        let Some(cleaned_prompt) =
            sanitize_required_text_field(db, scope, unfenced_prompt, MAX_VARIANT_PROMPT_CHARS)?
        else {
            continue;
        };
        let final_prompt = strip_outer_code_fence(&cleaned_prompt).trim().to_owned();
        if final_prompt.is_empty()
            || tab_predict::contains_redaction_placeholder(&final_prompt)
            || has_partial_placeholder_tail(&final_prompt)
            || store::v3::is_forgotten_in_project_with_store(db, scope, &final_prompt)?
        {
            continue;
        }
        if !seen_prompts.insert(final_prompt.clone()) {
            continue;
        }
        let idx = variants.len();
        let (id, tone) =
            resolve_variant_slot(idx, raw_variant.id.as_deref(), raw_variant.tone.as_deref());
        variants.push(EnrichVariant {
            id,
            tone,
            label,
            focus,
            prompt: final_prompt,
        });
    }

    if variants.is_empty() {
        return Err(Error::Unavailable);
    }

    Ok(json!({
        "ok": true,
        "enrich": {
            "summary": summary,
            "gaps": gaps,
            "variants": variants,
        }
    }))
}

pub(super) fn run_prompt_enrich(
    service: &Service,
    p: &Value,
    scope: &ScopeKey,
    mut cfg: Settings,
    queue: &Queue,
    cancel: &AtomicBool,
) -> Result<Value> {
    if p.get("protocolVersion").is_some_and(|v| v != 3) {
        return Err(Error::Invalid);
    }
    let text = match p.get("text").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s,
        _ => return Err(Error::Invalid),
    };
    if cancel.load(Ordering::Acquire) {
        return Ok(json!({"ok": false, "code": "CANCELLED"}));
    }

    let local = scope.environment_id == "local";
    let ws = if local {
        p["projectRoot"].as_str().and_then(|r| {
            workspace::Workspace::local(
                scope,
                Path::new(r),
                &service.hub,
                Path::new(p["statePath"].as_str()?),
            )
        })
    } else {
        None
    };
    let mirror_root = ws
        .as_ref()
        .map(|w| w.root().to_path_buf())
        .or_else(|| p["projectRoot"].as_str().map(PathBuf::from));
    let mirror_state = p["statePath"].as_str().map(PathBuf::from);
    let ws_context = ws.as_ref().map(workspace::Workspace::context).transpose()?;

    // Stage 1: sync read-only state, clean user input & assemble project context under lock.
    let (prompt, schema) = {
        let mut state = lock(&queue.state)?;
        if cancel.load(Ordering::Acquire) {
            return Ok(json!({"ok": false, "code": "CANCELLED"}));
        }
        service.scoped("companion:rewrite", p, scope, &cfg, &mut state, cancel)?;
        if let Some(seq) = state.report["sequence"].as_i64().filter(|&s| s > 0) {
            queue.cancel_tab_if_older(seq)?;
        }
        let db = state.store.as_mut().ok_or(Error::Unavailable)?;
        let session = Session::read(&db.db, scope)?;
        if p.get("baseRevision")
            .is_some_and(|v| *v != session.revision)
        {
            return Err(Error::CasConflict);
        }
        if has_blocked_cursor(&db.db, scope)? {
            drop(state);
            if local {
                service.queue_connect_mirror_with_cfg(
                    scope,
                    &cfg,
                    mirror_root.as_deref(),
                    mirror_state.as_deref(),
                );
            }
            return Err(Error::Blocked);
        }
        session.apply_model(&mut cfg)?;
        let cleaned_user_text = db.session(scope)?.clean(text)?;
        if cleaned_user_text.trim().is_empty() {
            return Err(Error::Invalid);
        }
        let schema = prompt_enrich_schema();
        let prompt = build_prompt_enrich_prompt(
            db,
            scope,
            &session,
            ws_context.as_ref(),
            &cleaned_user_text,
            &schema,
        )?;
        (prompt, schema)
    };

    // Stage 2: lock-free LLM inference with strict JSON schema & cancellation token.
    if cancel.load(Ordering::Acquire) {
        return Ok(json!({"ok": false, "code": "CANCELLED"}));
    }
    let output = service
        .runner
        .run_with_schema(&cfg, &prompt, &schema, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Ok(json!({"ok": false, "code": "CANCELLED"}));
    }

    let parsed = decode_enrich_reply(&output.text)?;

    // Stage 3: re-acquire state lock for live vault cleaning & forgotten-rule filtering, zero chat writes.
    let mut state = lock(&queue.state)?;
    if cancel.load(Ordering::Acquire) {
        return Ok(json!({"ok": false, "code": "CANCELLED"}));
    }
    let db = state.store.as_mut().ok_or(Error::Unavailable)?;
    if has_blocked_cursor(&db.db, scope)? {
        drop(state);
        if local {
            service.queue_connect_mirror_with_cfg(
                scope,
                &cfg,
                mirror_root.as_deref(),
                mirror_state.as_deref(),
            );
        }
        return Err(Error::Blocked);
    }

    let response = sanitize_enrich_reply(db, scope, parsed)?;
    drop(state);
    if local {
        service.queue_connect_mirror_with_cfg(
            scope,
            &cfg,
            mirror_root.as_deref(),
            mirror_state.as_deref(),
        );
    }
    Ok(response)
}
