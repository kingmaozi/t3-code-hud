//! MCP tool catalog definitions, argument parsing, limit/scope clamping, and result helpers.

use serde_json::{Value, json};
use t3_core::{T3Error, T3Result};
use t3_protocol::mcp::{
    CallToolResult, TOOL_CODEGRAPH_CALLEES, TOOL_CODEGRAPH_CALLERS, TOOL_CODEGRAPH_IMPACT,
    TOOL_CODEGRAPH_SEARCH, TOOL_CODEGRAPH_STATUS, TOOL_CONTEXT_SEARCH,
    TOOL_MEMORY_CANDIDATE_REVIEW, TOOL_MEMORY_CONSOLIDATE, TOOL_MEMORY_EXPORT_SPEC,
    TOOL_MEMORY_READ, TOOL_MEMORY_ROLLBACK, TOOL_MEMORY_SEARCH, TOOL_MEMORY_STATUS,
    TOOL_MEMORY_TRANSCRIPT_SEARCH, TOOL_MEMORY_WRITE, TOOL_PLAN_UPDATE, TOOL_SKILL_READ,
    ToolContent, ToolDefinition,
};
use t3_protocol::memory::{MemoryScope, ScopeFilter, SearchDetailedResponse};

/// Default bounded memory search limit.
pub const DEFAULT_MEMORY_LIMIT: u32 = 6;

/// Minimum bounded memory search limit.
pub const MIN_MEMORY_LIMIT: u32 = 1;

/// Maximum bounded memory search limit.
pub const MAX_MEMORY_LIMIT: u32 = 20;

/// Maximum content characters returned per item in compact `memory_search` output.
pub(super) const SEARCH_CONTENT_MAX_CHARS: usize = 1000;

/// Returns `true` if `name` is permitted when [`super::McpServer`] runs in `--memory-only` mode.
#[must_use]
pub fn is_allowed_in_memory_only(name: &str) -> bool {
    matches!(
        name,
        TOOL_MEMORY_STATUS
            | TOOL_MEMORY_SEARCH
            | TOOL_MEMORY_READ
            | TOOL_MEMORY_WRITE
            | TOOL_MEMORY_CONSOLIDATE
            | TOOL_MEMORY_ROLLBACK
            | TOOL_MEMORY_EXPORT_SPEC
            | TOOL_MEMORY_CANDIDATE_REVIEW
            | TOOL_MEMORY_TRANSCRIPT_SEARCH
            | TOOL_CONTEXT_SEARCH
            | TOOL_CODEGRAPH_SEARCH
            | TOOL_CODEGRAPH_CALLERS
            | TOOL_CODEGRAPH_CALLEES
            | TOOL_CODEGRAPH_IMPACT
            | TOOL_CODEGRAPH_STATUS
            | TOOL_PLAN_UPDATE
    )
}

/// Clamps an optional memory query limit to `1..=20`, defaulting to `6` when absent
/// or non-positive.
///
/// Mirrors `boundedMemoryLimit` in `bin/t3-mcp-router`.
#[must_use]
pub fn bounded_memory_limit(raw: Option<i64>) -> u32 {
    match raw {
        Some(v) if v > 0 => u32::try_from(v)
            .unwrap_or(MAX_MEMORY_LIMIT)
            .clamp(MIN_MEMORY_LIMIT, MAX_MEMORY_LIMIT),
        _ => DEFAULT_MEMORY_LIMIT,
    }
}

/// Resolves the write scope for an agent `memory_write` call.
///
/// When `explicit` is `None`, classifies `kind` in `{"progress", "wip", "scratch"}`
/// or `tags` containing `"wip"` / `"worktree"` as [`MemoryScope::Worktree`], and
/// everything else as [`MemoryScope::Shared`].
///
/// Mirrors `agentWriteScope` in `bin/t3-mcp-router`.
#[must_use]
pub fn agent_write_scope(
    explicit: Option<MemoryScope>,
    kind: Option<&str>,
    tags: &[String],
) -> MemoryScope {
    explicit.unwrap_or_else(|| {
        match t3_core::infer_scope_from_kind_and_tags(kind.unwrap_or_default(), tags) {
            "worktree" => MemoryScope::Worktree,
            _ => MemoryScope::Shared,
        }
    })
}

/// Returns the concise, complete MCP tool definitions served by `tools/list`.
#[must_use]
pub fn tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: TOOL_MEMORY_STATUS.to_owned(),
            description: "Report Agent memory access and bound T3 project (no vault creation). Call first, confirm projectBound=true and projectRoot, then pass that exact projectRoot on every memory call; if unbound, stop.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDefinition {
            name: TOOL_MEMORY_SEARCH.to_owned(),
            description: "Search bound project memories (projectRoot from memory_status; no global). For truncated items, call memory_read with the ID for full text.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "module": { "type": "string", "enum": ["all", "constraints", "architecture", "pitfalls", "topics"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 6 },
                    "scope": { "type": "string", "enum": ["shared", "worktree"] },
                    "includeHistory":{"type":"boolean"},"includeCandidates":{"type":"boolean"},
                    "scopeFilter": { "type": "string", "enum": ["auto", "shared", "worktree", "all"] },
                    "projectRoot": { "type": "string" }
                },
                "required": ["query", "projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_MEMORY_READ.to_owned(),
            description: "Read memory by id with full content and revision history (projectRoot from memory_status).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "module": { "type": "string" },
                    "scope": { "type": "string", "enum": ["shared", "worktree"] },
                    "includeHistory":{"type":"boolean"},"includeCandidates":{"type":"boolean"},
                    "scopeFilter": { "type": "string", "enum": ["auto", "shared", "worktree", "all"] },
                    "projectRoot": { "type": "string" }
                },
                "required": ["id", "projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_MEMORY_WRITE.to_owned(),
            description: "Write or evolve a project memory (projectRoot from memory_status; no global; pinned/core human-only).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "module": { "type": "string", "enum": ["constraints", "architecture", "pitfalls", "topics"] },
                    "title": { "type": "string" },
                    "content": { "type": "string" },
                    "kind": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "agent": { "type": "string" },
                    "id": { "type": "string" },
                    "supersedesId": { "type": "string" },
                    "autoEvolve": { "type": "boolean" },
                    "recordType":{"enum":["contract","regression","decision"]},
                    "lifecycleState":{"enum":["active","superseded","retired"]},
                    "evidenceState":{"enum":["verified","drifted","unverified"]},
                    "vaultTier":{"enum":["verified","candidate"]},
                    "subsystem":{"type":"string"},"payload":{"type":"object"},
                    "anchors":{"type":"array","items":{"type":"object","required":["path"],"properties":{"path":{"type":"string"},"symbol":{"type":"string"},"testRef":{"type":"string"},"commit":{"type":"string"},"contentSha":{"type":"string"}}}},
                    "edges":{"type":"array","items":{"type":"object","required":["dstId","relType"],"properties":{"dstId":{"type":"string"},"relType":{"enum":["depends_on","supersedes","contradicts","references","subsystem_link"]}}}},
                    "conflictGuard": { "type": "boolean" },
                    "scope": { "type": "string", "enum": ["shared", "worktree"] },
                    "projectRoot": { "type": "string" }
                },
                "required": ["module", "title", "content", "projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_MEMORY_CONSOLIDATE.to_owned(),
            description: "Consolidate unprotected memories in the bound project (projectRoot from memory_status; no global).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "projectRoot": { "type": "string" },
                    "projectSlug": { "type": "string" },
                    "scope": { "type": "string", "enum": ["shared", "worktree"] },
                    "scopeFilter": { "type": "string", "enum": ["auto", "shared", "worktree", "all"] },
                    "dryRun": { "type": "boolean" },
                    "exactOnly": { "type": "boolean" }
                },
                "required": ["projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_MEMORY_ROLLBACK.to_owned(),
            description: "Roll back an unprotected memory record to a prior revision (projectRoot from memory_status; no global).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "revisionId": { "type": "string" },
                    "targetVersion": { "type": "integer", "minimum": 1 },
                    "projectRoot": { "type": "string" },
                    "projectSlug": { "type": "string" }
                },
                "required": ["id", "projectRoot"]
            }),
        },
        ToolDefinition {
            name:TOOL_MEMORY_EXPORT_SPEC.into(),description:"Export active subsystem specifications, dependency components, test oracles and coverage gaps.".into(),
            input_schema:json!({"type":"object","additionalProperties":false,"required":["projectRoot"],"properties":{
                "projectRoot":{"type":"string"},"subsystem":{"type":"string"},"includeTransitive":{"type":"boolean"},"maxDepth":{"type":"integer","minimum":0,"maximum":255},"includeCandidates":{"type":"boolean"}}}),
        },
        ToolDefinition {
            name:TOOL_MEMORY_CANDIDATE_REVIEW.into(),description:"List candidates, audit evidence, or approve/reject one unprotected candidate by id.".into(),
            input_schema:json!({"type":"object","additionalProperties":false,"required":["projectRoot","action"],"properties":{
                "projectRoot":{"type":"string"},"action":{"enum":["list","approve","reject","audit"]},"id":{"type":"string"}}}),
        },
        ToolDefinition {
            name:TOOL_MEMORY_TRANSCRIPT_SEARCH.into(),description:"Search locally authorized project transcript excerpts. Disabled by default.".into(),
            input_schema:json!({"type":"object","additionalProperties":false,"required":["projectRoot","query"],"properties":{
                "projectRoot":{"type":"string"},"query":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":20}}}),
        },
        ToolDefinition {
            name: TOOL_CONTEXT_SEARCH.to_owned(),
            description: "Fused fast search across project Memory Vault (protected constraints/pitfalls/architecture) and local CodeGraph symbols + direct callers in ONE call. Call first before grepping files (projectRoot from memory_status).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "projectRoot": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 8 },
                    "includeMemory": { "type": "boolean", "default": true },
                    "includeCode": { "type": "boolean", "default": true },
                    "includeCallers": { "type": "boolean", "default": true },
                    "kind": { "type": "string" },
                    "pathPrefix": { "type": "string" },
                    "scopeFilter": { "type": "string", "enum": ["auto", "shared", "worktree", "all"] }
                },
                "required": ["query", "projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_CODEGRAPH_SEARCH.to_owned(),
            description: "Search symbols (functions, methods, structs, classes, traits, tables) in the bound project's local Rust+Tree-sitter CodeGraph (incremental auto-sync, 0 LLM tokens).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "projectRoot": { "type": "string" },
                    "kind": { "type": "string" },
                    "pathPrefix": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 12 }
                },
                "required": ["query", "projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_CODEGRAPH_CALLERS.to_owned(),
            description: "Find incoming callers and references to a symbol in the bound project's local CodeGraph.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "symbol": { "type": "string" },
                    "projectRoot": { "type": "string" },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 4, "default": 2 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 20 }
                },
                "required": ["symbol", "projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_CODEGRAPH_CALLEES.to_owned(),
            description: "Find outgoing callees, imports, RPC endpoints, routes, and SQL tables referenced by a symbol in local CodeGraph.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "symbol": { "type": "string" },
                    "projectRoot": { "type": "string" },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 4, "default": 2 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 20 }
                },
                "required": ["symbol", "projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_CODEGRAPH_IMPACT.to_owned(),
            description: "Compute multi-hop reverse blast-radius impact analysis (affected callers, files, and modules) for changing a symbol.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "symbol": { "type": "string" },
                    "projectRoot": { "type": "string" },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 4, "default": 3 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 25 }
                },
                "required": ["symbol", "projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_CODEGRAPH_STATUS.to_owned(),
            description: "Report local CodeGraph index status, module skeleton, dependency cycles, and bloat summary for the bound project.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "projectRoot": { "type": "string" },
                    "refresh": { "type": "boolean", "default": false }
                },
                "required": ["projectRoot"]
            }),
        },
        ToolDefinition {
            name: TOOL_PLAN_UPDATE.to_owned(),
            description: "Update or clear the active chat's T3 Hub plan checklist.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "background": { "type": "string" },
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "text": { "type": "string" },
                                "status": { "type": "string" }
                            },
                            "required": ["text", "status"]
                        }
                    },
                    "clear": { "type": "boolean" },
                    "projectRoot": { "type": "string" },
                    "threadId": { "type": "string" }
                }
            }),
        },
        ToolDefinition {
            name: TOOL_SKILL_READ.to_owned(),
            description: "Read SKILL.md by slug or name, or a relative file inside that skill.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "relativePath": { "type": "string" },
                    "projectRoot": { "type": "string" }
                },
                "required": ["slug"]
            }),
        },
    ]
}

pub(super) fn json_text_result<T: serde::Serialize>(payload: &T) -> CallToolResult {
    match serde_json::to_string(payload) {
        Ok(text) => CallToolResult::text(text),
        Err(err) => CallToolResult::error(format!("failed to serialize tool response: {err}")),
    }
}

pub(super) fn json_error_result<T: serde::Serialize>(payload: &T) -> CallToolResult {
    match serde_json::to_string(payload) {
        Ok(text) => CallToolResult {
            content: vec![ToolContent::Text { text }],
            is_error: Some(true),
        },
        Err(err) => CallToolResult::error(format!("failed to serialize tool error: {err}")),
    }
}

pub(super) fn optional_string_arg(args: &Value, key: &str) -> T3Result<Option<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Some(_) => Err(T3Error::Protocol(format!("{key} must be a string"))),
    }
}

pub(super) fn optional_bool_arg(args: &Value, key: &str) -> T3Result<Option<bool>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(T3Error::Protocol(format!("{key} must be a boolean"))),
    }
}

pub(super) fn parse_tags_arg(args: &Value) -> T3Result<Vec<String>> {
    match args.get("tags") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut tags = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(T3Error::Protocol(
                        "tags must be an array of strings".to_owned(),
                    ));
                };
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    tags.push(trimmed.to_owned());
                }
            }
            Ok(tags)
        }
        Some(_) => Err(T3Error::Protocol(
            "tags must be an array of strings".to_owned(),
        )),
    }
}

pub(super) fn parse_scope_options(
    args: &Value,
) -> T3Result<(Option<MemoryScope>, Option<ScopeFilter>)> {
    if let Some(slug_val) = args.get("projectSlug")
        && !slug_val.is_null()
    {
        let Some(slug) = slug_val.as_str() else {
            return Err(T3Error::InvalidProjectScope(
                "projectSlug must be a string".to_owned(),
            ));
        };
        let lower = slug.trim().to_ascii_lowercase();
        if lower == "_global" || lower == "global" {
            return Err(T3Error::InvalidProjectScope(
                "global memory is unavailable".to_owned(),
            ));
        }
    }

    let scope = match args.get("scope") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(v) => match serde_json::from_value::<MemoryScope>(v.clone()) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                return Err(T3Error::InvalidProjectScope(format!(
                    "global or invalid memory scope is unavailable: {err}"
                )));
            }
        },
    };

    let scope_filter = match args.get("scopeFilter") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(v) => match serde_json::from_value::<ScopeFilter>(v.clone()) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                return Err(T3Error::InvalidProjectScope(format!(
                    "global or invalid memory scopeFilter is unavailable: {err}"
                )));
            }
        },
    };

    Ok((scope, scope_filter))
}

pub(super) const fn resolve_query_scope_filter(
    explicit_scope: Option<MemoryScope>,
    explicit_filter: Option<ScopeFilter>,
) -> ScopeFilter {
    if let Some(filter) = explicit_filter {
        return filter;
    }
    match explicit_scope {
        Some(MemoryScope::Shared) => ScopeFilter::Shared,
        Some(MemoryScope::Worktree) => ScopeFilter::Worktree,
        None => ScopeFilter::Auto,
    }
}

pub(super) fn parse_limit_value(val: Option<&Value>) -> u32 {
    match val {
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                bounded_memory_limit(Some(i))
            } else if let Some(u) = n.as_u64() {
                if u == 0 {
                    DEFAULT_MEMORY_LIMIT
                } else {
                    u32::try_from(u)
                        .unwrap_or(MAX_MEMORY_LIMIT)
                        .clamp(MIN_MEMORY_LIMIT, MAX_MEMORY_LIMIT)
                }
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f > 0.0 {
                    let floored = f.floor();
                    if floored >= f64::from(MAX_MEMORY_LIMIT) {
                        MAX_MEMORY_LIMIT
                    } else {
                        #[expect(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            reason = "floored is verified finite, non-negative, and strictly below MAX_MEMORY_LIMIT (20)"
                        )]
                        let as_u32 = floored as u32;
                        as_u32.clamp(MIN_MEMORY_LIMIT, MAX_MEMORY_LIMIT)
                    }
                } else {
                    DEFAULT_MEMORY_LIMIT
                }
            } else {
                DEFAULT_MEMORY_LIMIT
            }
        }
        _ => DEFAULT_MEMORY_LIMIT,
    }
}

pub(super) fn compact_search_response(mut result: SearchDetailedResponse) -> Value {
    let mut truncated = Vec::new();
    for (i, item) in result.response.items.iter_mut().enumerate() {
        item.history.clear();
        if let Some((end, _)) = item.content.char_indices().nth(SEARCH_CONTENT_MAX_CHARS) {
            item.content.truncate(end);
            truncated.push(i);
        }
    }
    let mut payload = json!(result);
    for i in truncated {
        payload["items"][i]["truncated"] = Value::Bool(true);
    }
    payload
}
