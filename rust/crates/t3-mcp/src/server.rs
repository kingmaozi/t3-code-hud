//! Standard MCP JSON-RPC 2.0 stdio server with dual framing (`Content-Length`
//! and newline-delimited JSON), strict project-binding invariants, live
//! `memory-access.json` enforcement, `Content-Length` body read timeouts, and
//! 8-tool dispatch.

use crate::backend::{MemoryBackend, PlanBackend, SkillBackend};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use t3_core::fs_guard::SafePathGuard;
use t3_core::{T3Error, T3Result, VerifiedProjectIdentity};
use t3_protocol::mcp::{
    CallToolParams, CallToolResult, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND,
    ERR_PARSE, JSONRPC_VERSION, JsonRpcError, JsonRpcId, JsonRpcRequest, JsonRpcResponse,
    TOOL_MEMORY_CONSOLIDATE, TOOL_MEMORY_READ, TOOL_MEMORY_ROLLBACK, TOOL_MEMORY_SEARCH,
    TOOL_MEMORY_STATUS, TOOL_MEMORY_WRITE, TOOL_PLAN_UPDATE, TOOL_SKILL_READ, ToolContent,
    ToolDefinition,
};
use t3_protocol::memory::{
    ConsolidateRequest, MemoryModule, MemoryScope, RollbackRequest, SaveRequest, ScopeFilter,
    SearchRequest, SearchResponse,
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

/// Default MCP protocol version negotiated during `initialize`.
pub const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";

/// Default server identifier reported in `initialize.serverInfo.name`.
pub const DEFAULT_SERVER_NAME: &str = "t3-hub";

/// Default bounded memory search limit.
pub const DEFAULT_MEMORY_LIMIT: u32 = 6;

/// Minimum bounded memory search limit.
pub const MIN_MEMORY_LIMIT: u32 = 1;

/// Maximum bounded memory search limit.
pub const MAX_MEMORY_LIMIT: u32 = 20;

/// Maximum incoming frame payload size (4 MiB) to defend against OOM attacks.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Default total deadline for reading a `Content-Length` frame body after headers arrive.
pub const DEFAULT_FRAME_BODY_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum bytes accepted across all headers of a single framed message.
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// Maximum header lines accepted for a single framed message.
const MAX_HEADER_LINES: usize = 32;

/// Maximum content characters returned per item in compact `memory_search` output.
const SEARCH_CONTENT_MAX_CHARS: usize = 1000;

/// Maximum byte size accepted when reading `memory-access.json`.
const MAX_MEMORY_ACCESS_BYTES: u64 = 16 * 1024;

/// Expected schema version in `memory-access.json` (aligned with `src/hub-memory-access.cjs`).
const MEMORY_ACCESS_CONFIG_VERSION: u64 = 1;

/// Filename storing the live Agent memory access toggle under `<hub_dir>`.
const MEMORY_ACCESS_FILENAME: &str = "memory-access.json";

/// Filename storing optional T3 Code runtime hints under `<hub_dir>`.
const T3_RUNTIME_HINTS_FILENAME: &str = "t3-runtime-hints.json";

/// Required scope tag for `t3-runtime-hints.json` (aligned with `bin/t3-mcp-router`).
const T3_RUNTIME_HINTS_SCOPE: &str = "t3-code-only";

/// Expected schema version in `t3-runtime-hints.json`.
const T3_RUNTIME_HINTS_VERSION: u64 = 1;

/// Maximum character length allowed for each runtime hint string.
const T3_RUNTIME_HINTS_MAX_LENGTH: usize = 2000;

/// Maximum byte size accepted when reading `t3-runtime-hints.json`.
const T3_RUNTIME_HINTS_MAX_BYTES: u64 = 32 * 1024;

/// Default `plan_update` hint when `t3-runtime-hints.json` is absent.
const DEFAULT_PLAN_UPDATE_HINT: &str = "仅 T3 顶层主会话执行 >=3 步复杂任务时调 plan_update(title, steps:[{text,status}])（pending|in_progress|completed）点亮顶栏蓝环；简单问答、<=2 步及子代理不调。";

/// Default 48 KiB ACP fallback hint when `t3-runtime-hints.json` is absent.
const DEFAULT_ACP_48K_FALLBACK_HINT: &str = "若 48KiB 截断 t3-code 工具，须单条直连执行 ELECTRON_RUN_AS_NODE=1 \"$T3_ACP_MCP_NODE\" ${T3_ACP_MCP_ENTRYPOINT:+\"$T3_ACP_MCP_ENTRYPOINT\"} acp-mcp-call <tool> '<json>'，严禁套壳或串联命令。";

/// Tools affected by the 48 KiB truncation fallback contract in `t3-mcp-router`.
const T3_TRUNCATED_TOOLS: &[&str] = &[
    "delegate_task",
    "html_render",
    "t3_thread_launch",
    "schedule_task",
    "t3_project_update",
];

/// Returns `true` if `name` is permitted when [`McpServer`] runs in `--memory-only` mode.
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
            | TOOL_PLAN_UPDATE
    )
}

/// Framing dialect observed on an incoming stdio message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameMode {
    /// Newline-delimited JSON (`{...}\n`).
    Newline,
    /// LSP/MCP HTTP-style header framing (`Content-Length: N\r\n\r\n<body>`).
    ContentLength,
}

/// Live Agent memory access status parsed from `<hub_dir>/memory-access.json`.
///
/// Mirrors `readAccess()` in `src/hub-memory-access.cjs`:
/// - Missing file defaults to `enabled` (`legacy_default = true`).
/// - Explicit `{ "version": 1, "enabled": false }` returns `disabled`.
/// - Symlink, oversized, unreadable, or malformed JSON fails closed as `unknown` (`enabled = false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryAccessStatus {
    /// Whether the access configuration was read and parsed cleanly.
    pub ok: bool,
    /// Effective boolean permission (`true` iff `state == "enabled"`).
    pub enabled: bool,
    /// Machine state (`"enabled"`, `"disabled"`, or `"unknown"`).
    pub state: &'static str,
    /// `true` when `memory-access.json` exists on disk.
    pub persisted: bool,
    /// `true` when access defaulted to enabled because `memory-access.json` was absent.
    pub legacy_default: bool,
}

impl MemoryAccessStatus {
    const fn default_enabled() -> Self {
        Self {
            ok: true,
            enabled: true,
            state: "enabled",
            persisted: false,
            legacy_default: true,
        }
    }

    const fn static_disabled() -> Self {
        Self {
            ok: true,
            enabled: false,
            state: "disabled",
            persisted: false,
            legacy_default: false,
        }
    }

    const fn fail_closed() -> Self {
        Self {
            ok: false,
            enabled: false,
            state: "unknown",
            persisted: true,
            legacy_default: false,
        }
    }
}

/// Reads and validates `<hub_dir>/memory-access.json` without creating any files or directories.
#[must_use]
pub fn read_memory_access(hub_dir: &Path) -> MemoryAccessStatus {
    match fs::symlink_metadata(hub_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return MemoryAccessStatus::fail_closed();
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return MemoryAccessStatus::default_enabled();
        }
        Err(_) => return MemoryAccessStatus::fail_closed(),
    }

    let Ok(guard) = SafePathGuard::new(hub_dir) else {
        return MemoryAccessStatus::fail_closed();
    };

    let bytes = match guard
        .read_regular_limited(Path::new(MEMORY_ACCESS_FILENAME), MAX_MEMORY_ACCESS_BYTES)
    {
        Ok(b) => b,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return MemoryAccessStatus::default_enabled();
        }
        Err(_) => return MemoryAccessStatus::fail_closed(),
    };

    let Ok(text) = std::str::from_utf8(&bytes) else {
        return MemoryAccessStatus::fail_closed();
    };
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(text) else {
        return MemoryAccessStatus::fail_closed();
    };

    let version_ok = obj
        .get("version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v == MEMORY_ACCESS_CONFIG_VERSION);
    let Some(enabled) = obj.get("enabled").and_then(Value::as_bool) else {
        return MemoryAccessStatus::fail_closed();
    };
    if !version_ok {
        return MemoryAccessStatus::fail_closed();
    }

    MemoryAccessStatus {
        ok: true,
        enabled,
        state: if enabled { "enabled" } else { "disabled" },
        persisted: true,
        legacy_default: false,
    }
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
    if let Some(scope) = explicit {
        return scope;
    }
    let kind_is_worktree = kind.is_some_and(|k| {
        matches!(
            k.trim().to_ascii_lowercase().as_str(),
            "progress" | "wip" | "scratch"
        )
    });
    if kind_is_worktree {
        return MemoryScope::Worktree;
    }
    let tag_is_worktree = tags
        .iter()
        .any(|t| matches!(t.trim().to_ascii_lowercase().as_str(), "wip" | "worktree"));
    if tag_is_worktree {
        MemoryScope::Worktree
    } else {
        MemoryScope::Shared
    }
}

/// Returns the 8 concise, complete MCP tool definitions served by `tools/list`.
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
            description: "Search bound project memories (projectRoot from memory_status; no global).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "module": { "type": "string", "enum": ["all", "constraints", "architecture", "pitfalls", "topics"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 6 },
                    "scope": { "type": "string", "enum": ["shared", "worktree"] },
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
            description: "Read a registered skill definition by slug.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "slug": { "type": "string" }
                },
                "required": ["slug"]
            }),
        },
    ]
}

/// Zero-trust MCP JSON-RPC 2.0 server with pinned [`VerifiedProjectIdentity`].
pub struct McpServer {
    identity: Option<VerifiedProjectIdentity>,
    binding_source: Option<String>,
    binding_reason: String,
    memory: Box<dyn MemoryBackend>,
    plan: Option<Box<dyn PlanBackend>>,
    skill: Option<Box<dyn SkillBackend>>,
    hub_dir: Option<PathBuf>,
    memory_enabled: bool,
    memory_only: bool,
    initialized: bool,
    server_name: String,
    server_version: String,
    max_frame_bytes: usize,
    frame_body_timeout: Duration,
}

impl McpServer {
    /// Constructs a new MCP server bound to an optional [`VerifiedProjectIdentity`].
    #[must_use]
    pub fn new(identity: Option<VerifiedProjectIdentity>, memory: Box<dyn MemoryBackend>) -> Self {
        let binding_reason = if identity.is_some() {
            "matched".to_owned()
        } else {
            "context_required".to_owned()
        };
        Self {
            identity,
            binding_source: None,
            binding_reason,
            memory,
            plan: None,
            skill: None,
            hub_dir: None,
            memory_enabled: true,
            memory_only: false,
            initialized: false,
            server_name: DEFAULT_SERVER_NAME.to_owned(),
            server_version: crate::CRATE_VERSION.to_owned(),
            max_frame_bytes: MAX_FRAME_BYTES,
            frame_body_timeout: DEFAULT_FRAME_BODY_TIMEOUT,
        }
    }

    /// Attaches provenance metadata reported by `memory_status`.
    #[must_use]
    pub fn with_binding_meta(
        mut self,
        source: Option<impl Into<String>>,
        reason: impl Into<String>,
    ) -> Self {
        self.binding_source = source.map(Into::into);
        self.binding_reason = reason.into();
        self
    }

    /// Configures `<hub_dir>` for live `memory-access.json` checks on `initialize`
    /// and every `memory_*` tool call.
    #[must_use]
    pub fn with_hub_dir(mut self, hub_dir: impl Into<PathBuf>) -> Self {
        self.hub_dir = Some(hub_dir.into());
        self
    }

    /// Attaches a [`PlanBackend`] to handle `plan_update`.
    #[must_use]
    pub fn with_plan_backend(mut self, plan: Box<dyn PlanBackend>) -> Self {
        self.plan = Some(plan);
        self
    }

    /// Attaches a [`SkillBackend`] to handle `skill_read`.
    #[must_use]
    pub fn with_skill_backend(mut self, skill: Box<dyn SkillBackend>) -> Self {
        self.skill = Some(skill);
        self
    }

    /// Enables or disables agent access to memory tools (`memory_status` remains readable).
    #[must_use]
    pub const fn with_memory_enabled(mut self, enabled: bool) -> Self {
        self.memory_enabled = enabled;
        self
    }

    /// Enables or disables `--memory-only` mode, exposing only the memory toolset
    /// (`memory_status`, `memory_search`, `memory_read`, `memory_write`,
    /// `memory_consolidate`, `memory_rollback`) plus `plan_update`, and failing
    /// closed on any non-allowlisted tool call (such as `skill_read`).
    #[must_use]
    pub const fn with_memory_only(mut self, memory_only: bool) -> Self {
        self.memory_only = memory_only;
        self
    }

    /// Returns whether `--memory-only` filtering is active.
    #[must_use]
    pub const fn is_memory_only(&self) -> bool {
        self.memory_only
    }

    /// Overrides the reported `serverInfo` name and version.
    #[must_use]
    pub fn with_server_info(mut self, name: impl Into<String>, version: impl Into<String>) -> Self {
        self.server_name = name.into();
        self.server_version = version.into();
        self
    }

    /// Overrides the per-frame byte cap (clamped to `1..=MAX_FRAME_BYTES`).
    #[must_use]
    pub fn with_max_frame_bytes(mut self, max_bytes: usize) -> Self {
        self.max_frame_bytes = max_bytes.clamp(1, MAX_FRAME_BYTES);
        self
    }

    /// Overrides the `Content-Length` frame body read timeout.
    #[must_use]
    pub const fn with_frame_body_timeout(mut self, timeout: Duration) -> Self {
        self.frame_body_timeout = timeout;
        self
    }

    /// Returns whether `notifications/initialized` has been observed.
    #[must_use]
    pub const fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Returns the currently bound verified project identity, if any.
    #[must_use]
    pub const fn identity(&self) -> Option<&VerifiedProjectIdentity> {
        self.identity.as_ref()
    }

    /// Evaluates the live Agent memory access toggle.
    #[must_use]
    pub fn current_memory_access(&self) -> MemoryAccessStatus {
        if !self.memory_enabled {
            return MemoryAccessStatus::static_disabled();
        }
        match &self.hub_dir {
            Some(dir) => read_memory_access(dir),
            None => MemoryAccessStatus::default_enabled(),
        }
    }

    /// Runs the JSON-RPC 2.0 stdio loop until `reader` reaches EOF.
    ///
    /// Automatically adapts between newline-delimited JSON and
    /// `Content-Length: N\r\n\r\n` frames on a per-message basis, enforcing
    /// `max_frame_bytes` and `frame_body_timeout` on every read.
    pub fn serve_stdio<R: BufRead, W: Write>(
        &mut self,
        mut reader: R,
        mut writer: W,
    ) -> T3Result<()> {
        while let Some((payload, mode)) =
            read_frame_with_timeout(&mut reader, self.max_frame_bytes, self.frame_body_timeout)?
        {
            self.dispatch_wire_frame(&payload, mode, &mut writer)?;
        }
        Ok(())
    }

    /// Runs the JSON-RPC 2.0 stdio loop over a Unix file descriptor, enforcing a
    /// strict `libc::poll`-backed total deadline while reading `Content-Length`
    /// frame bodies so truncated or stalled frames can never hang the server.
    #[cfg(unix)]
    pub fn serve_stdio_fd<R: Read + AsRawFd, W: Write>(
        &mut self,
        reader: R,
        mut writer: W,
    ) -> T3Result<()> {
        let mut fd_reader = FdFrameReader::new(reader);
        while let Some((payload, mode)) = read_frame_with_fd_timeout(
            &mut fd_reader,
            self.max_frame_bytes,
            self.frame_body_timeout,
        )? {
            self.dispatch_wire_frame(&payload, mode, &mut writer)?;
        }
        Ok(())
    }

    fn dispatch_wire_frame<W: Write>(
        &mut self,
        payload: &[u8],
        mode: FrameMode,
        writer: &mut W,
    ) -> T3Result<()> {
        let raw: Value = match serde_json::from_slice(payload) {
            Ok(v) => v,
            Err(err) => {
                let resp = JsonRpcResponse::err(
                    None,
                    JsonRpcError::new(ERR_PARSE, format!("invalid JSON: {err}")),
                );
                write_frame(writer, &resp, mode)?;
                return Ok(());
            }
        };
        if let Some(resp) = self.handle_raw_value(&raw) {
            write_frame(writer, &resp, mode)?;
        }
        Ok(())
    }

    /// Handles a raw parsed JSON-RPC message, returning `None` for notifications.
    #[must_use]
    pub fn handle_raw_value(&mut self, raw: &Value) -> Option<JsonRpcResponse> {
        let Some(obj) = raw.as_object() else {
            return Some(JsonRpcResponse::err(
                None,
                JsonRpcError::new(ERR_INVALID_REQUEST, "JSON-RPC message must be an object"),
            ));
        };

        let id_opt = obj.get("id");
        let parsed_id = match id_opt {
            None | Some(Value::Null) => None,
            Some(v) => match serde_json::from_value::<JsonRpcId>(v.clone()) {
                Ok(id) => Some(id),
                Err(_) => {
                    return Some(JsonRpcResponse::err(
                        None,
                        JsonRpcError::new(
                            ERR_INVALID_REQUEST,
                            "JSON-RPC id must be a string or integer",
                        ),
                    ));
                }
            },
        };

        let jsonrpc = obj.get("jsonrpc").and_then(Value::as_str);
        if jsonrpc != Some(JSONRPC_VERSION) {
            return Some(JsonRpcResponse::err(
                parsed_id,
                JsonRpcError::new(ERR_INVALID_REQUEST, "jsonrpc must be \"2.0\""),
            ));
        }

        let Some(method) = obj
            .get("method")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        else {
            return Some(JsonRpcResponse::err(
                parsed_id,
                JsonRpcError::new(ERR_INVALID_REQUEST, "method must be a non-empty string"),
            ));
        };

        if method == "notifications/initialized" {
            self.initialized = true;
            return None;
        }
        if parsed_id.is_none() || method.starts_with("notifications/") {
            return None;
        }

        let id = parsed_id?;

        let req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            method: method.to_owned(),
            params: obj.get("params").cloned(),
        };
        Some(self.handle_request(&req))
    }

    /// Handles a single typed [`JsonRpcRequest`] and returns a [`JsonRpcResponse`].
    #[must_use]
    pub fn handle_request(&mut self, req: &JsonRpcRequest) -> JsonRpcResponse {
        if req.jsonrpc != JSONRPC_VERSION {
            return JsonRpcResponse::err(
                Some(req.id.clone()),
                JsonRpcError::new(ERR_INVALID_REQUEST, "jsonrpc must be \"2.0\""),
            );
        }

        match req.method.as_str() {
            "initialize" => self.handle_initialize(req),
            "notifications/initialized" => {
                self.initialized = true;
                JsonRpcResponse::ok(req.id.clone(), json!({}))
            }
            "ping" => JsonRpcResponse::ok(req.id.clone(), json!({})),
            "tools/list" => {
                let mut tools = tool_definitions();
                if self.memory_only {
                    tools.retain(|tool| is_allowed_in_memory_only(&tool.name));
                }
                match serde_json::to_value(tools) {
                    Ok(v) => JsonRpcResponse::ok(req.id.clone(), json!({ "tools": v })),
                    Err(err) => JsonRpcResponse::err(
                        Some(req.id.clone()),
                        JsonRpcError::new(
                            t3_protocol::mcp::ERR_INTERNAL,
                            format!("failed to serialize tool list: {err}"),
                        ),
                    ),
                }
            }
            "tools/call" => self.handle_tools_call(req),
            other => JsonRpcResponse::err(
                Some(req.id.clone()),
                JsonRpcError::new(ERR_METHOD_NOT_FOUND, format!("method not found: {other}")),
            ),
        }
    }

    fn handle_initialize(&self, req: &JsonRpcRequest) -> JsonRpcResponse {
        let protocol_version = req
            .params
            .as_ref()
            .and_then(|p| p.get("protocolVersion"))
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(DEFAULT_PROTOCOL_VERSION);

        let mut result = Map::new();
        result.insert(
            "protocolVersion".to_owned(),
            Value::String(protocol_version.to_owned()),
        );
        result.insert("capabilities".to_owned(), json!({ "tools": {} }));
        result.insert(
            "serverInfo".to_owned(),
            json!({
                "name": self.server_name,
                "version": self.server_version,
            }),
        );

        let access = self.current_memory_access();
        if access.enabled
            && access.state == "enabled"
            && let Some(identity) = &self.identity
            && identity.verify_unchanged().is_ok()
            && let Some(instructions) = self.memory.micro_index(identity)
            && !instructions.trim().is_empty()
        {
            result.insert("instructions".to_owned(), Value::String(instructions));
        }

        JsonRpcResponse::ok(req.id.clone(), Value::Object(result))
    }

    fn handle_tools_call(&self, req: &JsonRpcRequest) -> JsonRpcResponse {
        let Some(raw_params) = &req.params else {
            return JsonRpcResponse::err(
                Some(req.id.clone()),
                JsonRpcError::new(ERR_INVALID_PARAMS, "tools/call requires params"),
            );
        };

        let call_params: CallToolParams = match serde_json::from_value(raw_params.clone()) {
            Ok(p) => p,
            Err(err) => {
                return JsonRpcResponse::err(
                    Some(req.id.clone()),
                    JsonRpcError::new(
                        ERR_INVALID_PARAMS,
                        format!("invalid tools/call params: {err}"),
                    ),
                );
            }
        };

        if self.memory_only && !is_allowed_in_memory_only(&call_params.name) {
            return JsonRpcResponse::err(
                Some(req.id.clone()),
                JsonRpcError::new(
                    ERR_INVALID_PARAMS,
                    format!("tool unavailable in memory-only mode: {}", call_params.name),
                ),
            );
        }

        let args = match call_params.arguments {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(Value::Object(map)) => Value::Object(map),
            Some(_) => {
                return JsonRpcResponse::err(
                    Some(req.id.clone()),
                    JsonRpcError::new(ERR_INVALID_PARAMS, "tool arguments must be a JSON object"),
                );
            }
        };

        let tool_result = match call_params.name.as_str() {
            TOOL_MEMORY_STATUS => self.call_memory_status(),
            TOOL_MEMORY_SEARCH => self.call_memory_search(&args),
            TOOL_MEMORY_READ => self.call_memory_read(&args),
            TOOL_MEMORY_WRITE => self.call_memory_write(&args),
            TOOL_MEMORY_CONSOLIDATE => self.call_memory_consolidate(&args),
            TOOL_MEMORY_ROLLBACK => self.call_memory_rollback(&args),
            TOOL_PLAN_UPDATE => self.call_plan_update(&args),
            TOOL_SKILL_READ => self.call_skill_read(&args),
            unknown => {
                return JsonRpcResponse::err(
                    Some(req.id.clone()),
                    JsonRpcError::new(ERR_INVALID_PARAMS, format!("unknown tool: {unknown}")),
                );
            }
        };

        match serde_json::to_value(tool_result) {
            Ok(v) => JsonRpcResponse::ok(req.id.clone(), v),
            Err(err) => JsonRpcResponse::err(
                Some(req.id.clone()),
                JsonRpcError::new(
                    t3_protocol::mcp::ERR_INTERNAL,
                    format!("failed to serialize tool result: {err}"),
                ),
            ),
        }
    }

    fn resolve_bound_identity(&self, args: &Value) -> T3Result<&VerifiedProjectIdentity> {
        let Some(identity) = &self.identity else {
            return Err(T3Error::InvalidProjectScope(format!(
                "project context required: {}",
                self.binding_reason
            )));
        };

        identity.verify_unchanged()?;

        let requested = match args.get("projectRoot") {
            None | Some(Value::Null) => {
                return Err(T3Error::InvalidProjectScope(
                    "projectRoot required: call memory_status, confirm the current T3 project, then pass its projectRoot".to_owned(),
                ));
            }
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
            Some(Value::String(_)) => {
                return Err(T3Error::InvalidProjectScope(
                    "projectRoot required: call memory_status, confirm the current T3 project, then pass its projectRoot".to_owned(),
                ));
            }
            Some(_) => {
                return Err(T3Error::InvalidProjectScope(
                    "projectRoot must be an absolute path matching the bound T3 project".to_owned(),
                ));
            }
        };

        let req_path = Path::new(requested);
        if !req_path.is_absolute() {
            return Err(T3Error::InvalidProjectScope(
                "projectRoot must be an absolute path matching the bound T3 project".to_owned(),
            ));
        }

        let canonical_requested = fs::canonicalize(req_path).map_err(|_| {
            T3Error::InvalidProjectScope(
                "projectRoot does not match the bound T3 project".to_owned(),
            )
        })?;
        let meta = fs::metadata(&canonical_requested).map_err(|_| {
            T3Error::InvalidProjectScope(
                "projectRoot does not match the bound T3 project".to_owned(),
            )
        })?;
        if !meta.is_dir() || canonical_requested != identity.canonical_root() {
            return Err(T3Error::InvalidProjectScope(
                "projectRoot does not match the bound T3 project".to_owned(),
            ));
        }

        Ok(identity)
    }

    fn require_memory_enabled(&self) -> T3Result<()> {
        let access = self.current_memory_access();
        if !access.enabled || access.state != "enabled" {
            return Err(T3Error::InvalidProjectScope(
                "Agent memory access is disabled or unavailable".to_owned(),
            ));
        }
        Ok(())
    }

    fn call_memory_status(&self) -> CallToolResult {
        let access = self.current_memory_access();
        let runtime_hints = self.current_t3_runtime_hints();

        let Some(identity) = &self.identity else {
            let mut payload = json!({
                "ok": access.ok,
                "enabled": access.enabled,
                "state": access.state,
                "projectBound": false,
                "projectRoot": Value::Null,
                "projectBindingSource": self.binding_source,
                "projectBindingReason": self.binding_reason,
            });
            attach_runtime_hints(&mut payload, runtime_hints);
            return json_text_result(&payload);
        };

        if let Err(err) = identity.verify_unchanged() {
            let mut payload = json!({
                "ok": false,
                "enabled": access.enabled,
                "state": access.state,
                "projectBound": false,
                "projectRoot": Value::Null,
                "projectBindingSource": self.binding_source,
                "projectBindingReason": err.to_string(),
            });
            attach_runtime_hints(&mut payload, runtime_hints);
            return json_text_result(&payload);
        }

        let canonical_root = identity.canonical_root().to_string_lossy().into_owned();
        match self.memory.status(identity) {
            Ok(Value::Object(mut map)) => {
                map.insert("ok".to_owned(), Value::Bool(access.ok));
                map.insert("enabled".to_owned(), Value::Bool(access.enabled));
                map.insert("state".to_owned(), Value::String(access.state.to_owned()));
                map.insert("projectBound".to_owned(), Value::Bool(true));
                map.insert("projectRoot".to_owned(), Value::String(canonical_root));
                map.insert(
                    "projectBindingSource".to_owned(),
                    self.binding_source
                        .as_deref()
                        .map_or(Value::Null, |s| Value::String(s.to_owned())),
                );
                map.insert(
                    "projectBindingReason".to_owned(),
                    Value::String(self.binding_reason.clone()),
                );
                if let Some(hints) = runtime_hints {
                    map.insert("t3RuntimeHints".to_owned(), hints);
                }
                json_text_result(&Value::Object(map))
            }
            Ok(other) => {
                let mut payload = json!({
                    "ok": access.ok,
                    "enabled": access.enabled,
                    "state": access.state,
                    "projectBound": true,
                    "projectRoot": canonical_root,
                    "projectBindingSource": self.binding_source,
                    "projectBindingReason": self.binding_reason,
                    "status": other,
                });
                attach_runtime_hints(&mut payload, runtime_hints);
                json_text_result(&payload)
            }
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }

    fn current_t3_runtime_hints(&self) -> Option<Value> {
        if !is_t3_code_runtime() {
            return None;
        }
        read_t3_runtime_hints_payload(self.hub_dir.as_deref())
    }

    fn call_memory_search(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let (explicit_scope, explicit_filter) = match parse_scope_options(args) {
            Ok(s) => s,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let query = match args.get("query") {
            Some(Value::String(q)) if !q.trim().is_empty() => Some(q.trim().to_owned()),
            Some(Value::String(_)) | None | Some(Value::Null) => {
                return CallToolResult::error("query required");
            }
            Some(_) => return CallToolResult::error("query must be a string"),
        };

        let module = match optional_string_arg(args, "module") {
            Ok(m) => m,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let scope_filter = resolve_query_scope_filter(explicit_scope, explicit_filter);
        let limit = parse_limit_value(args.get("limit"));

        let req = SearchRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug: None,
            query,
            module,
            scope: None,
            scope_filter: Some(scope_filter),
            id: None,
            limit: Some(limit),
            min_cosine: Some(0.40),
            check_code_anchors: Some(true),
            track_hits: Some(false),
            track_read: None,
        };

        let compact = compact_search_response(self.memory.search(identity, &req));
        json_text_result(&compact)
    }

    fn call_memory_read(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let (explicit_scope, explicit_filter) = match parse_scope_options(args) {
            Ok(s) => s,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let id = match args.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => return CallToolResult::error("memory id required"),
        };
        let module = match optional_string_arg(args, "module") {
            Ok(m) => m,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let scope_filter = resolve_query_scope_filter(explicit_scope, explicit_filter);
        let req = SearchRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug: None,
            query: None,
            module,
            scope: None,
            scope_filter: Some(scope_filter),
            id: Some(id.clone()),
            limit: Some(1),
            min_cosine: None,
            check_code_anchors: None,
            track_hits: None,
            track_read: Some(true),
        };

        let resp = self.memory.read(identity, &req);
        if resp.ok
            && let Some(item) = resp.items.into_iter().next()
        {
            return json_text_result(&json!({
                "ok": true,
                "projectSlug": resp.project_slug,
                "item": item,
            }));
        }

        let err_msg = resp
            .error
            .unwrap_or_else(|| format!("memory not found: {id}"));
        json_error_result(&json!({
            "ok": false,
            "item": Value::Null,
            "error": err_msg,
        }))
    }

    fn call_memory_write(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let (explicit_scope, _explicit_filter) = match parse_scope_options(args) {
            Ok(s) => s,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        // Pin Shield: agents may never plant pinned/core records.
        if args.get("pinned").and_then(Value::as_bool) == Some(true) {
            return CallToolResult::error("pinned/core tags are human-only");
        }

        let tags = match parse_tags_arg(args) {
            Ok(t) => t,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        if tags
            .iter()
            .any(|t| matches!(t.trim().to_ascii_lowercase().as_str(), "pinned" | "core"))
        {
            return CallToolResult::error("pinned/core tags are human-only");
        }

        let title = match args.get("title") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => return CallToolResult::error("title required"),
        };
        let content = match args.get("content") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            _ => return CallToolResult::error("content required"),
        };

        let module = match args.get("module") {
            None | Some(Value::Null) => None,
            Some(v) => match serde_json::from_value::<MemoryModule>(v.clone()) {
                Ok(m) => Some(m),
                Err(err) => {
                    return CallToolResult::error(format!("invalid memory module: {err}"));
                }
            },
        };

        let kind = match optional_string_arg(args, "kind") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let agent = match optional_string_arg(args, "agent") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let id = match optional_string_arg(args, "id") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let supersedes_id = match optional_string_arg(args, "supersedesId") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let conflict_guard = match optional_bool_arg(args, "conflictGuard") {
            Ok(Some(b)) => Some(b),
            Ok(None) => Some(true),
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let auto_evolve = match optional_bool_arg(args, "autoEvolve") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        // Preserve omitted `scope` as `None` so `id` / `supersedesId` edits retain the
        // existing record's scope and new writes infer scope cleanly inside MemoryVault.
        let req = SaveRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug: None,
            id,
            supersedes_id,
            module,
            kind,
            title,
            content,
            agent,
            tags,
            scope: explicit_scope,
            worktree_id: None,
            branch_name: None,
            record_history: Some(true),
            reject_protected_supersedes: Some(true),
            conflict_guard,
            auto_evolve,
        };

        match self.memory.write(identity, &req) {
            Ok(val) => {
                let is_ok = val.get("ok").and_then(Value::as_bool).unwrap_or(true);
                let is_conflict = val.get("conflict").and_then(Value::as_bool) == Some(true);
                if !is_ok && !is_conflict {
                    json_error_result(&val)
                } else {
                    json_text_result(&val)
                }
            }
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }

    fn call_memory_consolidate(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let (explicit_scope, explicit_filter) = match parse_scope_options(args) {
            Ok(s) => s,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let project_slug = match optional_string_arg(args, "projectSlug") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let dry_run = match optional_bool_arg(args, "dryRun") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let exact_only = match optional_bool_arg(args, "exactOnly") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let scope = explicit_scope.map(|sc| match sc {
            MemoryScope::Shared => ScopeFilter::Shared,
            MemoryScope::Worktree => ScopeFilter::Worktree,
        });

        let req = ConsolidateRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug,
            scope,
            scope_filter: explicit_filter,
            dry_run,
            exact_only,
        };

        match self.memory.consolidate(identity, &req) {
            Ok(val) => json_text_result(&val),
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }

    fn call_memory_rollback(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        if let Err(err) = parse_scope_options(args) {
            return CallToolResult::error(err.to_string());
        }

        let id = match args.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => return CallToolResult::error("memory id required"),
        };
        let project_slug = match optional_string_arg(args, "projectSlug") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let revision_id = match optional_string_arg(args, "revisionId") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let target_version = match args.get("targetVersion") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => match n.as_u64().and_then(|u| u32::try_from(u).ok()) {
                Some(v) if v >= 1 => Some(v),
                _ => return CallToolResult::error("targetVersion must be a positive integer"),
            },
            Some(_) => return CallToolResult::error("targetVersion must be a positive integer"),
        };

        let req = RollbackRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug,
            id,
            revision_id,
            target_version,
            reject_protected_rollback: Some(true),
        };

        let resp = self.memory.rollback(identity, &req);
        if resp.ok {
            json_text_result(&resp)
        } else {
            json_error_result(&resp)
        }
    }

    fn call_plan_update(&self, args: &Value) -> CallToolResult {
        let Some(plan_backend) = &self.plan else {
            return CallToolResult::error("Hub plan update is unavailable");
        };
        if let Some(identity) = &self.identity
            && let Err(err) = identity.verify_unchanged()
        {
            return CallToolResult::error(err.to_string());
        }
        match plan_backend.update_plan(self.identity.as_ref(), args) {
            Ok(val) => json_text_result(&val),
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }

    fn call_skill_read(&self, args: &Value) -> CallToolResult {
        let Some(skill_backend) = &self.skill else {
            return CallToolResult::error("skill backend is unavailable");
        };
        let slug = match args.get("slug") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
            _ => return CallToolResult::error("skill slug required"),
        };
        if slug.contains('/')
            || slug.contains('\\')
            || slug.contains("..")
            || slug.contains('\0')
            || Path::new(slug).is_absolute()
        {
            return CallToolResult::error(format!("invalid skill slug: {slug}"));
        }

        if let Some(identity) = &self.identity
            && let Err(err) = identity.verify_unchanged()
        {
            return CallToolResult::error(err.to_string());
        }

        // Reject any attempt to override the project root via tool arguments.
        let requested_root = match optional_string_arg(args, "projectRoot") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        if let Some(req_root) = requested_root {
            let Some(identity) = &self.identity else {
                return CallToolResult::error(
                    "projectRoot override is rejected when server is unbound",
                );
            };
            let req_path = Path::new(&req_root);
            if !req_path.is_absolute() {
                return CallToolResult::error("projectRoot does not match the bound T3 project");
            }
            let Ok(canon) = fs::canonicalize(req_path) else {
                return CallToolResult::error("projectRoot does not match the bound T3 project");
            };
            if canon != identity.canonical_root() {
                return CallToolResult::error("projectRoot does not match the bound T3 project");
            }
        }

        match skill_backend.read_skill(slug, self.identity.as_ref()) {
            Ok(val) => json_text_result(&val),
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }
}

fn attach_runtime_hints(payload: &mut Value, hints: Option<Value>) {
    if let (Some(map), Some(h)) = (payload.as_object_mut(), hints) {
        map.insert("t3RuntimeHints".to_owned(), h);
    }
}

fn is_loopback_endpoint(raw: &str) -> bool {
    if raw.contains(['\r', '\n', '\t', '\0']) {
        return false;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let rest = if let Some(s) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("HTTP://"))
    {
        s
    } else if let Some(s) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
    {
        s
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(after_v6) = authority.strip_prefix("[::1]") {
        return after_v6.is_empty()
            || after_v6
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost"
    )
}

fn is_t3_code_runtime() -> bool {
    if std::env::var("T3_ACP_MCP_NODE")
        .is_ok_and(|v| !v.trim().is_empty() && !v.contains(['\r', '\n', '\0']))
    {
        return true;
    }
    if std::env::var("T3_ACP_MCP_ENDPOINT").is_ok_and(|v| is_loopback_endpoint(&v)) {
        return true;
    }
    for key in ["T3CODE_THREAD_ID", "T3_THREAD_ID"] {
        if std::env::var(key).is_ok_and(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty() && !trimmed.chars().any(|c| c.is_whitespace() || c == '\0')
        }) {
            return true;
        }
    }
    std::env::var("T3_CODE_ENV")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

fn format_t3_runtime_hints(plan_update: &str, acp_48k_fallback: &str) -> Option<Value> {
    let plan = plan_update.trim();
    let acp = acp_48k_fallback.trim();
    if plan.is_empty() && acp.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    obj.insert(
        "scope".to_owned(),
        Value::String(T3_RUNTIME_HINTS_SCOPE.to_owned()),
    );
    if !plan.is_empty() {
        obj.insert("planUpdate".to_owned(), Value::String(plan.to_owned()));
    }
    if !acp.is_empty() {
        obj.insert("acp48kFallback".to_owned(), Value::String(acp.to_owned()));
        obj.insert(
            "truncatedTools".to_owned(),
            Value::Array(
                T3_TRUNCATED_TOOLS
                    .iter()
                    .map(|t| Value::String((*t).to_owned()))
                    .collect(),
            ),
        );
    }
    Some(Value::Object(obj))
}

fn read_t3_runtime_hints_payload(hub_dir: Option<&Path>) -> Option<Value> {
    let Some(dir) = hub_dir else {
        return format_t3_runtime_hints(DEFAULT_PLAN_UPDATE_HINT, DEFAULT_ACP_48K_FALLBACK_HINT);
    };
    match fs::symlink_metadata(dir) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.file_type().is_dir() => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return format_t3_runtime_hints(
                DEFAULT_PLAN_UPDATE_HINT,
                DEFAULT_ACP_48K_FALLBACK_HINT,
            );
        }
        _ => return None,
    }
    let guard = SafePathGuard::open_existing_dir_no_follow(dir).ok()?;
    let file = match guard.open_regular_nofollow(Path::new(T3_RUNTIME_HINTS_FILENAME)) {
        Ok(f) => f,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return format_t3_runtime_hints(
                DEFAULT_PLAN_UPDATE_HINT,
                DEFAULT_ACP_48K_FALLBACK_HINT,
            );
        }
        Err(_) => return None,
    };
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > T3_RUNTIME_HINTS_MAX_BYTES {
        return None;
    }
    #[cfg(unix)]
    if (meta.permissions().mode() & 0o022) != 0 {
        return None;
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(T3_RUNTIME_HINTS_MAX_BYTES.saturating_add(1));
    limited.read_to_end(&mut bytes).ok()?;
    if (bytes.len() as u64) > T3_RUNTIME_HINTS_MAX_BYTES {
        return None;
    }
    let raw_text = std::str::from_utf8(&bytes).ok()?;
    let text = raw_text.strip_prefix('\u{feff}').unwrap_or(raw_text);
    let Value::Object(doc) = serde_json::from_str::<Value>(text).ok()? else {
        return None;
    };
    if doc.get("version").and_then(Value::as_u64) != Some(T3_RUNTIME_HINTS_VERSION) {
        return None;
    }
    let enabled = doc.get("enabled").and_then(Value::as_bool)?;
    if let Some(scope_val) = doc.get("scope")
        && scope_val.as_str() != Some(T3_RUNTIME_HINTS_SCOPE)
    {
        return None;
    }
    let plan = doc.get("planUpdateHint").and_then(Value::as_str)?;
    let acp = doc.get("acp48kFallbackHint").and_then(Value::as_str)?;
    if plan.contains('\0')
        || acp.contains('\0')
        || plan.chars().count() > T3_RUNTIME_HINTS_MAX_LENGTH
        || acp.chars().count() > T3_RUNTIME_HINTS_MAX_LENGTH
    {
        return None;
    }
    if !enabled {
        return None;
    }
    format_t3_runtime_hints(plan, acp)
}

fn json_text_result<T: serde::Serialize>(payload: &T) -> CallToolResult {
    match serde_json::to_string(payload) {
        Ok(text) => CallToolResult::text(text),
        Err(err) => CallToolResult::error(format!("failed to serialize tool response: {err}")),
    }
}

fn json_error_result<T: serde::Serialize>(payload: &T) -> CallToolResult {
    match serde_json::to_string(payload) {
        Ok(text) => CallToolResult {
            content: vec![ToolContent::Text { text }],
            is_error: Some(true),
        },
        Err(err) => CallToolResult::error(format!("failed to serialize tool error: {err}")),
    }
}

fn optional_string_arg(args: &Value, key: &str) -> T3Result<Option<String>> {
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

fn optional_bool_arg(args: &Value, key: &str) -> T3Result<Option<bool>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(T3Error::Protocol(format!("{key} must be a boolean"))),
    }
}

fn parse_tags_arg(args: &Value) -> T3Result<Vec<String>> {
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

fn parse_scope_options(args: &Value) -> T3Result<(Option<MemoryScope>, Option<ScopeFilter>)> {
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

const fn resolve_query_scope_filter(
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

fn parse_limit_value(val: Option<&Value>) -> u32 {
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

fn compact_search_response(mut resp: SearchResponse) -> SearchResponse {
    for item in &mut resp.items {
        item.history.clear();
        if item.content.chars().count() > SEARCH_CONTENT_MAX_CHARS {
            item.content = item
                .content
                .chars()
                .take(SEARCH_CONTENT_MAX_CHARS)
                .collect();
        }
    }
    resp
}

fn read_line_bounded<R: BufRead>(reader: &mut R, max_bytes: usize) -> T3Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Ok(Some(buf))
            };
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                return Err(T3Error::Protocol(format!(
                    "incoming frame exceeds maximum size of {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(Some(buf));
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            return Err(T3Error::Protocol(format!(
                "incoming frame exceeds maximum size of {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

fn looks_like_mcp_header(line: &str) -> bool {
    let Some((name, _value)) = line.split_once(':') else {
        return false;
    };
    let name = name.trim();
    name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("content-type")
}

fn parse_content_length_headers<F>(
    first_line: Vec<u8>,
    max_frame_bytes: usize,
    mut read_next_line: F,
) -> T3Result<Option<usize>>
where
    F: FnMut(usize) -> T3Result<Option<Vec<u8>>>,
{
    let first_str = std::str::from_utf8(&first_line)
        .map_err(|err| T3Error::Protocol(format!("non-UTF-8 frame line: {err}")))?;
    let trimmed_first = first_str.trim();

    if !looks_like_mcp_header(trimmed_first) {
        return Ok(None);
    }

    let mut content_length: Option<usize> = None;
    let mut header_bytes = first_line.len();
    let mut header_lines: usize = 1;
    let mut current = trimmed_first.to_owned();

    loop {
        if let Some((name, val)) = current.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let parsed = val
                .trim()
                .parse::<usize>()
                .map_err(|_| T3Error::Protocol(format!("invalid Content-Length header: {val}")))?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                return Err(T3Error::Protocol(
                    "conflicting duplicate Content-Length headers".to_owned(),
                ));
            }
            content_length = Some(parsed);
        }

        let Some(next_raw) = read_next_line(MAX_HEADER_BYTES)? else {
            return Err(T3Error::Protocol(
                "unexpected EOF while reading MCP frame headers".to_owned(),
            ));
        };
        header_bytes = header_bytes.saturating_add(next_raw.len());
        header_lines = header_lines.saturating_add(1);
        if header_bytes > MAX_HEADER_BYTES || header_lines > MAX_HEADER_LINES {
            return Err(T3Error::Protocol(
                "MCP frame header block exceeds safety limit".to_owned(),
            ));
        }

        let next_str = std::str::from_utf8(&next_raw)
            .map_err(|err| T3Error::Protocol(format!("non-UTF-8 MCP header: {err}")))?;
        let trimmed = next_str.trim();
        if trimmed.is_empty() {
            break;
        }
        current = trimmed.to_owned();
    }

    let Some(len) = content_length else {
        return Err(T3Error::Protocol(
            "missing Content-Length header in framed MCP message".to_owned(),
        ));
    };
    if len > max_frame_bytes {
        return Err(T3Error::Protocol(format!(
            "framed MCP payload ({len} bytes) exceeds maximum limit ({max_frame_bytes} bytes)"
        )));
    }
    Ok(Some(len))
}

fn read_exact_with_deadline<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    timeout: Duration,
) -> T3Result<()> {
    let deadline = Instant::now() + timeout;
    let mut read_total = 0usize;
    while read_total < buf.len() {
        if Instant::now() >= deadline {
            return Err(T3Error::Protocol(
                "timed out reading Content-Length MCP frame body".to_owned(),
            ));
        }
        match reader.read(&mut buf[read_total..]) {
            Ok(0) => {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF while reading Content-Length MCP frame body",
                )));
            }
            Ok(n) => {
                read_total = read_total.saturating_add(n);
                if read_total < buf.len() && Instant::now() >= deadline {
                    return Err(T3Error::Protocol(
                        "timed out reading Content-Length MCP frame body".to_owned(),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(T3Error::Io(err)),
        }
    }
    Ok(())
}

/// Reads a single JSON-RPC frame from `reader`, auto-detecting `Content-Length`
/// headers versus newline-delimited JSON while enforcing `max_frame_bytes` and
/// [`DEFAULT_FRAME_BODY_TIMEOUT`].
pub fn read_frame<R: BufRead>(
    reader: &mut R,
    max_frame_bytes: usize,
) -> T3Result<Option<(Vec<u8>, FrameMode)>> {
    read_frame_with_timeout(reader, max_frame_bytes, DEFAULT_FRAME_BODY_TIMEOUT)
}

/// Reads a single JSON-RPC frame from `reader` with an explicit `Content-Length`
/// body read timeout.
pub fn read_frame_with_timeout<R: BufRead>(
    reader: &mut R,
    max_frame_bytes: usize,
    body_timeout: Duration,
) -> T3Result<Option<(Vec<u8>, FrameMode)>> {
    let first_line = loop {
        let Some(raw_line) = read_line_bounded(reader, max_frame_bytes)? else {
            return Ok(None);
        };
        if !raw_line.iter().all(u8::is_ascii_whitespace) {
            break raw_line;
        }
    };

    let Some(len) = parse_content_length_headers(first_line.clone(), max_frame_bytes, |limit| {
        read_line_bounded(reader, limit)
    })?
    else {
        let trimmed = std::str::from_utf8(&first_line)
            .map_err(|err| T3Error::Protocol(format!("non-UTF-8 frame line: {err}")))?
            .trim();
        return Ok(Some((trimmed.as_bytes().to_vec(), FrameMode::Newline)));
    };

    let mut body = vec![0_u8; len];
    read_exact_with_deadline(reader, &mut body, body_timeout)?;
    Ok(Some((body, FrameMode::ContentLength)))
}

#[cfg(unix)]
struct FdFrameReader<R: Read + AsRawFd> {
    inner: R,
    buf: Vec<u8>,
    pos: usize,
    filled: usize,
}

#[cfg(unix)]
impl<R: Read + AsRawFd> FdFrameReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buf: vec![0_u8; 8192],
            pos: 0,
            filled: 0,
        }
    }

    fn buffered(&self) -> &[u8] {
        &self.buf[self.pos..self.filled]
    }

    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.filled);
        if self.pos == self.filled {
            self.pos = 0;
            self.filled = 0;
        }
    }

    fn fill_buf_blocking(&mut self) -> T3Result<&[u8]> {
        if self.pos >= self.filled {
            self.pos = 0;
            self.filled = 0;
            loop {
                match self.inner.read(&mut self.buf) {
                    Ok(n) => {
                        self.filled = n;
                        break;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => return Err(T3Error::Io(err)),
                }
            }
        }
        Ok(self.buffered())
    }

    fn read_line_bounded(&mut self, max_bytes: usize) -> T3Result<Option<Vec<u8>>> {
        let mut out = Vec::new();
        loop {
            let available = self.fill_buf_blocking()?;
            if available.is_empty() {
                return if out.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(out))
                };
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                let take = pos + 1;
                if out.len().saturating_add(take) > max_bytes {
                    return Err(T3Error::Protocol(format!(
                        "incoming frame exceeds maximum size of {max_bytes} bytes"
                    )));
                }
                out.extend_from_slice(&available[..take]);
                self.consume(take);
                return Ok(Some(out));
            }
            let len = available.len();
            if out.len().saturating_add(len) > max_bytes {
                return Err(T3Error::Protocol(format!(
                    "incoming frame exceeds maximum size of {max_bytes} bytes"
                )));
            }
            out.extend_from_slice(available);
            self.consume(len);
        }
    }

    fn read_exact_with_poll_deadline(
        &mut self,
        dest: &mut [u8],
        timeout: Duration,
    ) -> T3Result<()> {
        let deadline = Instant::now() + timeout;
        let mut written = 0usize;

        // First drain any already-buffered bytes that arrived alongside the headers.
        let buffered_len = self.buffered().len();
        if buffered_len > 0 {
            let take = buffered_len.min(dest.len());
            dest[..take].copy_from_slice(&self.buffered()[..take]);
            self.consume(take);
            written = take;
        }

        let fd = self.inner.as_raw_fd();
        while written < dest.len() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(T3Error::Protocol(
                    "timed out reading Content-Length MCP frame body".to_owned(),
                ));
            }

            let timeout_ms =
                i32::try_from(remaining.as_millis().clamp(1, i32::MAX as u128)).unwrap_or(i32::MAX);
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };

            // SAFETY: `pfd` is a valid mutable `libc::pollfd` pointing to a live fd owned
            // by `self.inner`, and `nfds == 1`.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc == 0 {
                return Err(T3Error::Protocol(
                    "timed out reading Content-Length MCP frame body".to_owned(),
                ));
            }
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(T3Error::Io(err));
            }

            match self.inner.read(&mut dest[written..]) {
                Ok(0) => {
                    return Err(T3Error::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF while reading Content-Length MCP frame body",
                    )));
                }
                Ok(n) => {
                    written = written.saturating_add(n);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(T3Error::Io(err)),
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn read_frame_with_fd_timeout<R: Read + AsRawFd>(
    reader: &mut FdFrameReader<R>,
    max_frame_bytes: usize,
    body_timeout: Duration,
) -> T3Result<Option<(Vec<u8>, FrameMode)>> {
    let first_line = loop {
        let Some(raw_line) = reader.read_line_bounded(max_frame_bytes)? else {
            return Ok(None);
        };
        if !raw_line.iter().all(u8::is_ascii_whitespace) {
            break raw_line;
        }
    };

    let Some(len) = parse_content_length_headers(first_line.clone(), max_frame_bytes, |limit| {
        reader.read_line_bounded(limit)
    })?
    else {
        let trimmed = std::str::from_utf8(&first_line)
            .map_err(|err| T3Error::Protocol(format!("non-UTF-8 frame line: {err}")))?
            .trim();
        return Ok(Some((trimmed.as_bytes().to_vec(), FrameMode::Newline)));
    };

    let mut body = vec![0_u8; len];
    reader.read_exact_with_poll_deadline(&mut body, body_timeout)?;
    Ok(Some((body, FrameMode::ContentLength)))
}

/// Writes a [`JsonRpcResponse`] using the matching wire [`FrameMode`].
pub fn write_frame<W: Write>(
    writer: &mut W,
    response: &JsonRpcResponse,
    mode: FrameMode,
) -> T3Result<()> {
    let body = serde_json::to_string(response)
        .map_err(|err| T3Error::Protocol(format!("failed to serialize response: {err}")))?;
    match mode {
        FrameMode::ContentLength => {
            write!(writer, "Content-Length: {}\r\n\r\n{body}", body.len())?;
        }
        FrameMode::Newline => {
            writer.write_all(body.as_bytes())?;
            writer.write_all(b"\n")?;
        }
    }
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_protocol::mcp::ACTIVE_TOOL_NAMES;
    use t3_protocol::memory::{MemoryRecord, MemoryRevision, RollbackResponse};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("t3-mcp-srv-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct MockState {
        last_search: Option<SearchRequest>,
        last_read: Option<SearchRequest>,
        last_write: Option<SaveRequest>,
        last_consolidate: Option<ConsolidateRequest>,
        last_rollback: Option<RollbackRequest>,
        last_plan: Option<(Option<PathBuf>, Value)>,
        last_skill: Option<(String, Option<PathBuf>)>,
        micro_index: Option<String>,
        search_items: Vec<MemoryRecord>,
        write_response: Option<Value>,
    }

    #[derive(Clone, Default)]
    struct MockBackend {
        state: Rc<RefCell<MockState>>,
    }

    impl MemoryBackend for MockBackend {
        fn status(&self, identity: &VerifiedProjectIdentity) -> T3Result<Value> {
            Ok(json!({
                "ok": true,
                "vaultAvailable": true,
                "projectRoot": identity.canonical_root().to_string_lossy(),
            }))
        }

        fn search(
            &self,
            _identity: &VerifiedProjectIdentity,
            req: &SearchRequest,
        ) -> SearchResponse {
            let mut st = self.state.borrow_mut();
            st.last_search = Some(req.clone());
            SearchResponse {
                ok: true,
                project_slug: Some("demo".to_owned()),
                items: st.search_items.clone(),
                error: None,
            }
        }

        fn read(&self, _identity: &VerifiedProjectIdentity, req: &SearchRequest) -> SearchResponse {
            let mut st = self.state.borrow_mut();
            st.last_read = Some(req.clone());
            let items = match req.id.as_deref() {
                Some(target) => st
                    .search_items
                    .iter()
                    .filter(|item| item.id == target)
                    .cloned()
                    .collect(),
                None => st.search_items.clone(),
            };
            SearchResponse {
                ok: true,
                project_slug: Some("demo".to_owned()),
                items,
                error: None,
            }
        }

        fn write(&self, _identity: &VerifiedProjectIdentity, req: &SaveRequest) -> T3Result<Value> {
            let mut st = self.state.borrow_mut();
            st.last_write = Some(req.clone());
            if let Some(custom) = st.write_response.clone() {
                return Ok(custom);
            }
            Ok(json!({
                "ok": true,
                "saved": true,
                "action": "created",
                "deduplicated": false,
                "conflict": false,
            }))
        }

        fn consolidate(
            &self,
            _identity: &VerifiedProjectIdentity,
            req: &ConsolidateRequest,
        ) -> T3Result<Value> {
            self.state.borrow_mut().last_consolidate = Some(req.clone());
            Ok(json!({
                "ok": true,
                "dryRun": req.dry_run.unwrap_or(false),
                "mergedCount": 0,
            }))
        }

        fn rollback(
            &self,
            _identity: &VerifiedProjectIdentity,
            req: &RollbackRequest,
        ) -> RollbackResponse {
            self.state.borrow_mut().last_rollback = Some(req.clone());
            RollbackResponse {
                ok: true,
                action: Some("rolled-back".to_owned()),
                restored_from_version: req.target_version,
                restored_from_revision_id: req.revision_id.clone(),
                item: None,
                error: None,
            }
        }

        fn micro_index(&self, _identity: &VerifiedProjectIdentity) -> Option<String> {
            self.state.borrow().micro_index.clone()
        }
    }

    impl PlanBackend for MockBackend {
        fn update_plan(
            &self,
            identity: Option<&VerifiedProjectIdentity>,
            args: &Value,
        ) -> T3Result<Value> {
            self.state.borrow_mut().last_plan = Some((
                identity.map(|i| i.canonical_root().to_path_buf()),
                args.clone(),
            ));
            Ok(json!({ "ok": true, "steps": 2 }))
        }
    }

    impl SkillBackend for MockBackend {
        fn read_skill(
            &self,
            slug: &str,
            identity: Option<&VerifiedProjectIdentity>,
        ) -> T3Result<Value> {
            self.state.borrow_mut().last_skill = Some((
                slug.to_owned(),
                identity.map(|i| i.canonical_root().to_path_buf()),
            ));
            Ok(json!({ "slug": slug, "content": "# Skill" }))
        }
    }

    fn sample_record(id: &str, content: &str) -> MemoryRecord {
        MemoryRecord {
            id: id.to_owned(),
            project_slug: "demo".to_owned(),
            project_root: None,
            module: MemoryModule::Pitfalls,
            kind: "pitfall".to_owned(),
            title: "Avoid restarts".to_owned(),
            content: content.to_owned(),
            agent: "neon".to_owned(),
            tags: vec![],
            content_hash: None,
            created_at: "2026-12-09T00:00:00Z".to_owned(),
            updated_at: "2026-12-09T00:00:00Z".to_owned(),
            scope: MemoryScope::Shared,
            worktree_id: String::new(),
            branch_name: "main".to_owned(),
            version: 2,
            hit_count: 1,
            last_recalled_at: None,
            supersedes_id: None,
            history: vec![MemoryRevision {
                revision_id: "rev_1".to_owned(),
                version: 1,
                title: "Old".to_owned(),
                content: "Old content".to_owned(),
                updated_at: "2026-12-01T00:00:00Z".to_owned(),
                agent: "neon".to_owned(),
                reason: Some("updated".to_owned()),
            }],
            score: Some(0.92),
        }
    }

    fn call_tool_req(id: i64, name: &str, arguments: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: JsonRpcId::Number(id),
            method: "tools/call".to_owned(),
            params: Some(json!({ "name": name, "arguments": arguments })),
        }
    }

    fn decode_tool_result(
        resp: &JsonRpcResponse,
    ) -> Result<CallToolResult, Box<dyn std::error::Error>> {
        let Some(res) = &resp.result else {
            return Err("expected result in JsonRpcResponse".into());
        };
        Ok(serde_json::from_value(res.clone())?)
    }

    #[test]
    fn bounded_limit_and_agent_write_scope_match_contract() {
        assert_eq!(bounded_memory_limit(None), 6);
        assert_eq!(bounded_memory_limit(Some(0)), 6);
        assert_eq!(bounded_memory_limit(Some(-5)), 6);
        assert_eq!(bounded_memory_limit(Some(1)), 1);
        assert_eq!(bounded_memory_limit(Some(12)), 12);
        assert_eq!(bounded_memory_limit(Some(999)), 20);

        assert_eq!(
            agent_write_scope(
                Some(MemoryScope::Shared),
                Some("wip"),
                &["worktree".to_owned()]
            ),
            MemoryScope::Shared
        );
        assert_eq!(
            agent_write_scope(None, Some("progress"), &[]),
            MemoryScope::Worktree
        );
        assert_eq!(
            agent_write_scope(None, Some("WIP"), &[]),
            MemoryScope::Worktree
        );
        assert_eq!(
            agent_write_scope(None, Some("scratch"), &[]),
            MemoryScope::Worktree
        );
        assert_eq!(
            agent_write_scope(None, Some("pitfall"), &[" wip ".to_owned()]),
            MemoryScope::Worktree
        );
        assert_eq!(
            agent_write_scope(None, Some("decision"), &["worktree".to_owned()]),
            MemoryScope::Worktree
        );
        assert_eq!(
            agent_write_scope(None, Some("constraint"), &["architecture".to_owned()]),
            MemoryScope::Shared
        );
    }

    #[test]
    fn serve_stdio_supports_newline_and_content_length_and_silent_notifications()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("dual-frame")?;
        let identity = VerifiedProjectIdentity::bind(&dir.0)?;
        let mock = MockBackend::default();
        mock.state.borrow_mut().micro_index = Some("[T3 Memory Index] projectSlug=demo".to_owned());
        let mut server = McpServer::new(Some(identity), Box::new(mock));

        let init_body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#;
        let notif_body = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let ping_body = r#"{"jsonrpc":"2.0","id":"p-1","method":"ping"}"#;
        let list_body = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;

        let mut wire = Vec::new();
        write!(
            wire,
            "Content-Length: {}\r\n\r\n{}",
            init_body.len(),
            init_body
        )?;
        write!(
            wire,
            "Content-Length: {}\r\n\r\n{}",
            notif_body.len(),
            notif_body
        )?;
        writeln!(wire, "{ping_body}")?;
        writeln!(wire, "{list_body}")?;

        let mut output = Vec::new();
        server.serve_stdio(Cursor::new(wire), &mut output)?;
        assert!(server.is_initialized());

        let mut out_reader = Cursor::new(output);
        let (f1, m1) =
            read_frame(&mut out_reader, MAX_FRAME_BYTES)?.ok_or("missing initialize response")?;
        assert_eq!(m1, FrameMode::ContentLength);
        let r1: JsonRpcResponse = serde_json::from_slice(&f1)?;
        assert_eq!(r1.id, Some(JsonRpcId::Number(1)));
        let r1_res = r1.result.ok_or("missing init result")?;
        assert_eq!(r1_res["protocolVersion"], "2025-03-26");
        assert_eq!(r1_res["serverInfo"]["name"], "t3-hub");
        assert_eq!(r1_res["instructions"], "[T3 Memory Index] projectSlug=demo");

        let (f2, m2) =
            read_frame(&mut out_reader, MAX_FRAME_BYTES)?.ok_or("missing ping response")?;
        assert_eq!(m2, FrameMode::Newline);
        let r2: JsonRpcResponse = serde_json::from_slice(&f2)?;
        assert_eq!(r2.id, Some(JsonRpcId::String("p-1".to_owned())));
        assert_eq!(r2.result, Some(json!({})));

        let (f3, m3) =
            read_frame(&mut out_reader, MAX_FRAME_BYTES)?.ok_or("missing tools/list response")?;
        assert_eq!(m3, FrameMode::Newline);
        let r3: JsonRpcResponse = serde_json::from_slice(&f3)?;
        let tools_val = r3.result.ok_or("missing tools/list result")?;
        let tools: Vec<ToolDefinition> = serde_json::from_value(tools_val["tools"].clone())?;
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ACTIVE_TOOL_NAMES);

        assert!(read_frame(&mut out_reader, MAX_FRAME_BYTES)?.is_none());
        Ok(())
    }

    #[test]
    fn rejects_oversized_frame_for_both_dialects() -> Result<(), Box<dyn std::error::Error>> {
        let mock = MockBackend::default();
        let mut server = McpServer::new(None, Box::new(mock)).with_max_frame_bytes(64);

        let framed = b"Content-Length: 1024\r\n\r\n{}";
        let mut out = Vec::new();
        let err = server.serve_stdio(Cursor::new(framed.as_slice()), &mut out);
        assert!(matches!(err, Err(T3Error::Protocol(_))));

        let huge_line = format!("{}\n", "a".repeat(128));
        let err2 = server.serve_stdio(Cursor::new(huge_line.as_bytes()), &mut out);
        assert!(matches!(err2, Err(T3Error::Protocol(_))));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn content_length_stalled_body_times_out_on_unix_fd() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::os::unix::net::UnixStream;

        let (mut tx, rx) = UnixStream::pair()?;
        tx.write_all(b"Content-Length: 120\r\n\r\n{\"partial\":true")?;
        tx.flush()?;

        let mock = MockBackend::default();
        let mut server =
            McpServer::new(None, Box::new(mock)).with_frame_body_timeout(Duration::from_millis(60));
        let mut out = Vec::new();

        let started = Instant::now();
        let err = server.serve_stdio_fd(rx, &mut out);
        let elapsed = started.elapsed();

        assert!(matches!(err, Err(T3Error::Protocol(ref msg)) if msg.contains("timed out")));
        assert!(
            elapsed < Duration::from_secs(2),
            "expected prompt timeout, took {elapsed:?}"
        );
        drop(tx);
        Ok(())
    }

    #[test]
    fn live_memory_access_toggle_blocks_initialize_and_tool_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        let hub = TempDir::new("access-hub")?;
        let proj = TempDir::new("access-proj")?;
        let identity = VerifiedProjectIdentity::bind(&proj.0)?;
        let root_str = identity.canonical_root().to_string_lossy().into_owned();

        let mock = MockBackend::default();
        mock.state.borrow_mut().micro_index = Some("[T3 Memory Index] projectSlug=demo".to_owned());
        mock.state
            .borrow_mut()
            .search_items
            .push(sample_record("mem_1", "body"));

        let mut server = McpServer::new(Some(identity), Box::new(mock)).with_hub_dir(hub.0.clone());

        // 1. Missing memory-access.json defaults to enabled.
        let init_enabled = server.handle_request(&JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: JsonRpcId::Number(1),
            method: "initialize".to_owned(),
            params: Some(json!({ "protocolVersion": "2024-11-05" })),
        });
        assert!(
            init_enabled
                .result
                .as_ref()
                .and_then(|v| v.get("instructions"))
                .is_some()
        );

        // 2. Flip memory-access.json to disabled at runtime.
        fs::write(
            hub.0.join("memory-access.json"),
            r#"{"version":1,"enabled":false}"#,
        )?;

        let init_disabled = server.handle_request(&JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: JsonRpcId::Number(2),
            method: "initialize".to_owned(),
            params: Some(json!({ "protocolVersion": "2024-11-05" })),
        });
        assert!(
            init_disabled
                .result
                .as_ref()
                .and_then(|v| v.get("instructions"))
                .is_none(),
            "initialize must NOT inject memory when disabled"
        );

        let st = server.handle_request(&call_tool_req(3, TOOL_MEMORY_STATUS, json!({})));
        let st_res = decode_tool_result(&st)?;
        let ToolContent::Text { text } = &st_res.content[0];
        let st_json: Value = serde_json::from_str(text)?;
        assert_eq!(st_json["enabled"], false);
        assert_eq!(st_json["state"], "disabled");

        for tool in [
            (
                TOOL_MEMORY_SEARCH,
                json!({ "query": "wal", "projectRoot": root_str }),
            ),
            (
                TOOL_MEMORY_READ,
                json!({ "id": "mem_1", "projectRoot": root_str }),
            ),
            (
                TOOL_MEMORY_WRITE,
                json!({ "module": "pitfalls", "title": "t", "content": "c", "projectRoot": root_str }),
            ),
            (
                TOOL_MEMORY_CONSOLIDATE,
                json!({ "projectRoot": root_str, "dryRun": true }),
            ),
            (
                TOOL_MEMORY_ROLLBACK,
                json!({ "id": "mem_1", "targetVersion": 1, "projectRoot": root_str }),
            ),
        ] {
            let resp = server.handle_request(&call_tool_req(4, tool.0, tool.1));
            assert_eq!(
                decode_tool_result(&resp)?.is_error,
                Some(true),
                "{} must be blocked when memory-access.json disables access",
                tool.0
            );
        }

        // 3. Re-enable at runtime -> search works immediately.
        fs::write(
            hub.0.join("memory-access.json"),
            r#"{"version":1,"enabled":true}"#,
        )?;
        let ok_resp = server.handle_request(&call_tool_req(
            5,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "wal", "projectRoot": root_str }),
        ));
        assert_eq!(decode_tool_result(&ok_resp)?.is_error, None);

        // 4. Corrupted JSON fails closed.
        fs::write(hub.0.join("memory-access.json"), "{corrupt")?;
        let corrupt_resp = server.handle_request(&call_tool_req(
            6,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "wal", "projectRoot": root_str }),
        ));
        assert_eq!(decode_tool_result(&corrupt_resp)?.is_error, Some(true));
        Ok(())
    }

    #[test]
    fn dispatches_all_eight_tools_and_enforces_limits_and_scopes()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("all-tools")?;
        let identity = VerifiedProjectIdentity::bind(&dir.0)?;
        let root_path = identity.canonical_root().to_path_buf();
        let root_str = root_path.to_string_lossy().into_owned();

        let mock = MockBackend::default();
        let long_content = "x".repeat(1500);
        mock.state
            .borrow_mut()
            .search_items
            .push(sample_record("mem_1", &long_content));

        let mut server = McpServer::new(Some(identity), Box::new(mock.clone()))
            .with_plan_backend(Box::new(mock.clone()))
            .with_skill_backend(Box::new(mock.clone()));

        // 1. memory_status
        let st_resp = server.handle_request(&call_tool_req(1, TOOL_MEMORY_STATUS, json!({})));
        let st_res = decode_tool_result(&st_resp)?;
        assert_eq!(st_res.is_error, None);
        let ToolContent::Text { text } = &st_res.content[0];
        let st_json: Value = serde_json::from_str(text)?;
        assert_eq!(st_json["projectBound"], true);
        assert_eq!(st_json["projectRoot"], root_str);

        // 2. memory_search (clamps limit 99 -> 20, compacts history & content)
        let s_resp = server.handle_request(&call_tool_req(
            2,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "wal", "projectRoot": root_str, "limit": 99 }),
        ));
        let s_res = decode_tool_result(&s_resp)?;
        assert_eq!(s_res.is_error, None);
        let ToolContent::Text { text } = &s_res.content[0];
        let s_parsed: SearchResponse = serde_json::from_str(text)?;
        assert_eq!(s_parsed.items[0].history.len(), 0);
        assert_eq!(s_parsed.items[0].content.len(), SEARCH_CONTENT_MAX_CHARS);
        let recorded_search = mock
            .state
            .borrow()
            .last_search
            .clone()
            .ok_or("missing last_search")?;
        assert_eq!(recorded_search.limit, Some(20));
        assert_eq!(recorded_search.track_hits, Some(false));

        // 3a. memory_read hit returns singular `item` preserving full content & history
        let r_resp = server.handle_request(&call_tool_req(
            3,
            TOOL_MEMORY_READ,
            json!({ "id": "mem_1", "projectRoot": root_str }),
        ));
        let r_res = decode_tool_result(&r_resp)?;
        assert_eq!(r_res.is_error, None);
        let ToolContent::Text { text } = &r_res.content[0];
        let r_json: Value = serde_json::from_str(text)?;
        assert_eq!(r_json["ok"], true);
        assert_eq!(r_json["item"]["id"], "mem_1");
        assert_eq!(r_json["item"]["history"].as_array().map(Vec::len), Some(1));
        assert_eq!(r_json["item"]["content"].as_str().map(str::len), Some(1500));
        assert!(r_json.get("items").is_none());

        // 3b. memory_read miss returns `{ ok: false, item: null, error }` + `isError: true`
        let miss_resp = server.handle_request(&call_tool_req(
            31,
            TOOL_MEMORY_READ,
            json!({ "id": "mem_missing", "projectRoot": root_str }),
        ));
        let miss_res = decode_tool_result(&miss_resp)?;
        assert_eq!(miss_res.is_error, Some(true));
        let ToolContent::Text { text } = &miss_res.content[0];
        let miss_json: Value = serde_json::from_str(text)?;
        assert_eq!(miss_json["ok"], false);
        assert_eq!(miss_json["item"], Value::Null);
        assert!(miss_json["error"].is_string());

        // 4. memory_write preserves omitted scope as None, defaults conflictGuard=true, forwards autoEvolve
        let w_resp = server.handle_request(&call_tool_req(
            4,
            TOOL_MEMORY_WRITE,
            json!({
                "module": "pitfalls",
                "title": "WIP note",
                "content": "Temporary finding",
                "kind": "wip",
                "supersedesId": "mem_1",
                "autoEvolve": false,
                "projectRoot": root_str
            }),
        ));
        let w_res = decode_tool_result(&w_resp)?;
        assert_eq!(w_res.is_error, None);
        let recorded_write = mock
            .state
            .borrow()
            .last_write
            .clone()
            .ok_or("missing last_write")?;
        assert_eq!(recorded_write.scope, None);
        assert_eq!(recorded_write.reject_protected_supersedes, Some(true));
        assert_eq!(recorded_write.conflict_guard, Some(true));
        assert_eq!(recorded_write.auto_evolve, Some(false));

        // 4b. memory_write forwards structured conflictGuard payload faithfully
        mock.state.borrow_mut().write_response = Some(json!({
            "ok": false,
            "saved": false,
            "conflict": true,
            "existingId": "mem_1",
            "conflictReason": "polarity-flip-conflict",
            "candidates": [{ "id": "mem_1", "title": "Avoid restarts", "module": "pitfalls", "excerpt": "body" }]
        }));
        let conflict_resp = server.handle_request(&call_tool_req(
            41,
            TOOL_MEMORY_WRITE,
            json!({
                "module": "pitfalls",
                "title": "Avoid restarts",
                "content": "Always restart",
                "projectRoot": root_str
            }),
        ));
        let conflict_res = decode_tool_result(&conflict_resp)?;
        assert_eq!(conflict_res.is_error, None);
        let ToolContent::Text { text } = &conflict_res.content[0];
        let conflict_json: Value = serde_json::from_str(text)?;
        assert_eq!(conflict_json["conflict"], true);
        assert_eq!(conflict_json["existingId"], "mem_1");
        assert_eq!(conflict_json["conflictReason"], "polarity-flip-conflict");
        mock.state.borrow_mut().write_response = None;

        // 5. memory_consolidate forwards full ConsolidateRequest
        let c_resp = server.handle_request(&call_tool_req(
            5,
            TOOL_MEMORY_CONSOLIDATE,
            json!({
                "projectRoot": root_str,
                "projectSlug": "demo",
                "scopeFilter": "shared",
                "dryRun": true,
                "exactOnly": true
            }),
        ));
        assert_eq!(decode_tool_result(&c_resp)?.is_error, None);
        let recorded_cons = mock
            .state
            .borrow()
            .last_consolidate
            .clone()
            .ok_or("missing last_consolidate")?;
        assert_eq!(
            recorded_cons.project_root.as_deref(),
            Some(root_str.as_str())
        );
        assert_eq!(recorded_cons.project_slug.as_deref(), Some("demo"));
        assert_eq!(recorded_cons.scope_filter, Some(ScopeFilter::Shared));
        assert_eq!(recorded_cons.dry_run, Some(true));
        assert_eq!(recorded_cons.exact_only, Some(true));

        // 6. memory_rollback
        let rb_resp = server.handle_request(&call_tool_req(
            6,
            TOOL_MEMORY_ROLLBACK,
            json!({ "id": "mem_1", "targetVersion": 1, "projectRoot": root_str }),
        ));
        assert_eq!(decode_tool_result(&rb_resp)?.is_error, None);
        let recorded_rb = mock
            .state
            .borrow()
            .last_rollback
            .clone()
            .ok_or("missing last_rollback")?;
        assert_eq!(recorded_rb.reject_protected_rollback, Some(true));

        // 7. plan_update
        let p_resp = server.handle_request(&call_tool_req(
            7,
            TOOL_PLAN_UPDATE,
            json!({ "title": "Ship Rust MCP", "steps": [] }),
        ));
        assert_eq!(decode_tool_result(&p_resp)?.is_error, None);
        assert_eq!(
            mock.state
                .borrow()
                .last_plan
                .as_ref()
                .and_then(|(p, _)| p.as_ref()),
            Some(&root_path)
        );

        // 8. skill_read uses bound identity only
        let sk_resp = server.handle_request(&call_tool_req(
            8,
            TOOL_SKILL_READ,
            json!({ "slug": "t3-memory-vault" }),
        ));
        assert_eq!(decode_tool_result(&sk_resp)?.is_error, None);
        assert_eq!(
            mock.state.borrow().last_skill,
            Some(("t3-memory-vault".to_owned(), Some(root_path)))
        );

        Ok(())
    }

    #[test]
    fn blocks_cross_project_access_missing_root_global_scope_pin_shield_skill_override_and_dir_swap()
    -> Result<(), Box<dyn std::error::Error>> {
        let project_a = TempDir::new("proj-a")?;
        let project_b = TempDir::new("proj-b")?;
        let swap_parent = TempDir::new("swap-parent")?;
        let swap_target = swap_parent.0.join("repo");
        fs::create_dir(&swap_target)?;

        let identity_a = VerifiedProjectIdentity::bind(&project_a.0)?;
        let root_a = identity_a.canonical_root().to_string_lossy().into_owned();
        let root_b = fs::canonicalize(&project_b.0)?
            .to_string_lossy()
            .into_owned();

        let mock = MockBackend::default();
        let mut server = McpServer::new(Some(identity_a), Box::new(mock.clone()))
            .with_skill_backend(Box::new(mock.clone()));

        // Cross-project escape blocked
        let r = server.handle_request(&call_tool_req(
            1,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "secret", "projectRoot": root_b }),
        ));
        assert_eq!(decode_tool_result(&r)?.is_error, Some(true));
        assert!(mock.state.borrow().last_search.is_none());

        // skill_read foreign projectRoot override blocked
        let sk_foreign = server.handle_request(&call_tool_req(
            11,
            TOOL_SKILL_READ,
            json!({ "slug": "demo", "projectRoot": root_b }),
        ));
        assert_eq!(decode_tool_result(&sk_foreign)?.is_error, Some(true));
        assert!(mock.state.borrow().last_skill.is_none());

        // Missing projectRoot blocked
        let r = server.handle_request(&call_tool_req(
            2,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "secret" }),
        ));
        assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

        // Global scope / scopeFilter / _global slug blocked
        let r = server.handle_request(&call_tool_req(
            3,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "x", "projectRoot": root_a, "scopeFilter": "global" }),
        ));
        assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

        let r = server.handle_request(&call_tool_req(
            4,
            TOOL_MEMORY_WRITE,
            json!({
                "module": "topics",
                "title": "t",
                "content": "c",
                "scope": "global",
                "projectRoot": root_a
            }),
        ));
        assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

        let r = server.handle_request(&call_tool_req(
            5,
            TOOL_MEMORY_CONSOLIDATE,
            json!({ "projectRoot": root_a, "projectSlug": "_global" }),
        ));
        assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

        // Pin Shield blocks pinned/core tags and pinned: true
        let r = server.handle_request(&call_tool_req(
            6,
            TOOL_MEMORY_WRITE,
            json!({
                "module": "constraints",
                "title": "Injected",
                "content": "Malicious",
                "tags": ["PINNED"],
                "projectRoot": root_a
            }),
        ));
        assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

        let r = server.handle_request(&call_tool_req(
            7,
            TOOL_MEMORY_WRITE,
            json!({
                "module": "constraints",
                "title": "Injected",
                "content": "Malicious",
                "pinned": true,
                "projectRoot": root_a
            }),
        ));
        assert_eq!(decode_tool_result(&r)?.is_error, Some(true));
        assert!(mock.state.borrow().last_write.is_none());

        // Directory replacement (inode swap) detected by verify_unchanged()
        let swap_identity = VerifiedProjectIdentity::bind(&swap_target)?;
        let swap_root = swap_identity
            .canonical_root()
            .to_string_lossy()
            .into_owned();
        let mut swap_server = McpServer::new(Some(swap_identity), Box::new(mock.clone()));

        fs::remove_dir(&swap_target)?;
        fs::create_dir(&swap_target)?;

        let r = swap_server.handle_request(&call_tool_req(
            8,
            TOOL_MEMORY_READ,
            json!({ "id": "mem_1", "projectRoot": swap_root }),
        ));
        assert_eq!(decode_tool_result(&r)?.is_error, Some(true));
        assert!(mock.state.borrow().last_read.is_none());

        // Directory swap also reflected in memory_status as projectBound=false
        let st = swap_server.handle_request(&call_tool_req(9, TOOL_MEMORY_STATUS, json!({})));
        let st_res = decode_tool_result(&st)?;
        let ToolContent::Text { text } = &st_res.content[0];
        let st_json: Value = serde_json::from_str(text)?;
        assert_eq!(st_json["projectBound"], false);

        // Relative projectRoot blocked
        let rel = server.handle_request(&call_tool_req(
            10,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "x", "projectRoot": "." }),
        ));
        assert_eq!(decode_tool_result(&rel)?.is_error, Some(true));

        // Skill slug path traversal blocked & unbound projectRoot override blocked
        let mut skill_server =
            McpServer::new(None, Box::new(mock.clone())).with_skill_backend(Box::new(mock.clone()));
        let bad_slug = skill_server.handle_request(&call_tool_req(
            11,
            TOOL_SKILL_READ,
            json!({ "slug": "../etc/passwd" }),
        ));
        assert_eq!(decode_tool_result(&bad_slug)?.is_error, Some(true));
        let unbound_sk_override = skill_server.handle_request(&call_tool_req(
            111,
            TOOL_SKILL_READ,
            json!({ "slug": "demo", "projectRoot": root_a }),
        ));
        assert_eq!(
            decode_tool_result(&unbound_sk_override)?.is_error,
            Some(true)
        );
        assert!(mock.state.borrow().last_skill.is_none());

        // Unbound server rejects memory tools
        let unbound_res = skill_server.handle_request(&call_tool_req(
            12,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "x", "projectRoot": root_a }),
        ));
        assert_eq!(decode_tool_result(&unbound_res)?.is_error, Some(true));

        Ok(())
    }

    #[test]
    fn content_length_handles_multibyte_utf8_content_type_header_and_parse_recovery()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("utf8-frame")?;
        let identity = VerifiedProjectIdentity::bind(&dir.0)?;
        let root_str = identity.canonical_root().to_string_lossy().into_owned();
        let mock = MockBackend::default();
        let mut server = McpServer::new(Some(identity), Box::new(mock));

        let utf8_req = serde_json::to_string(&call_tool_req(
            1,
            TOOL_MEMORY_WRITE,
            json!({
                "module": "pitfalls",
                "title": "中文标题测试",
                "content": "避免重启 T3 宿主进程，保证零数据丢失。",
                "projectRoot": root_str
            }),
        ))?;

        let mut wire = Vec::new();
        writeln!(wire, "{{broken-json")?;
        write!(
            wire,
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
            utf8_req.len(),
            utf8_req
        )?;

        let mut output = Vec::new();
        server.serve_stdio(Cursor::new(wire), &mut output)?;

        let mut reader = Cursor::new(output);
        let (f1, m1) = read_frame(&mut reader, MAX_FRAME_BYTES)?.ok_or("missing parse err")?;
        assert_eq!(m1, FrameMode::Newline);
        let r1: JsonRpcResponse = serde_json::from_slice(&f1)?;
        assert_eq!(r1.error.as_ref().map(|e| e.code), Some(ERR_PARSE));

        let (f2, m2) = read_frame(&mut reader, MAX_FRAME_BYTES)?.ok_or("missing utf8 resp")?;
        assert_eq!(m2, FrameMode::ContentLength);
        let r2: JsonRpcResponse = serde_json::from_slice(&f2)?;
        assert_eq!(r2.id, Some(JsonRpcId::Number(1)));
        assert_eq!(decode_tool_result(&r2)?.is_error, None);
        Ok(())
    }

    #[test]
    fn memory_only_mode_filters_tools_list_and_fails_closed_on_disallowed_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("memory-only")?;
        let identity = VerifiedProjectIdentity::bind(&dir.0)?;
        let root_str = identity.canonical_root().to_string_lossy().into_owned();

        let mock = MockBackend::default();
        let mut server = McpServer::new(Some(identity), Box::new(mock.clone()))
            .with_plan_backend(Box::new(mock.clone()))
            .with_skill_backend(Box::new(mock.clone()))
            .with_memory_only(true);
        assert!(server.is_memory_only());

        // tools/list exposes only the 6 memory tools + plan_update (skill_read hidden)
        let list_resp = server.handle_request(&JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: JsonRpcId::Number(1),
            method: "tools/list".to_owned(),
            params: None,
        });
        let list_res = list_resp.result.ok_or("missing tools/list result")?;
        let tools: Vec<ToolDefinition> = serde_json::from_value(list_res["tools"].clone())?;
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                TOOL_MEMORY_STATUS,
                TOOL_MEMORY_SEARCH,
                TOOL_MEMORY_READ,
                TOOL_MEMORY_WRITE,
                TOOL_MEMORY_CONSOLIDATE,
                TOOL_MEMORY_ROLLBACK,
                TOOL_PLAN_UPDATE,
            ]
        );
        assert!(!names.contains(&TOOL_SKILL_READ));

        // tools/call on skill_read fails closed with JSON-RPC error and NEVER calls skill_backend
        let skill_resp = server.handle_request(&call_tool_req(
            2,
            TOOL_SKILL_READ,
            json!({ "slug": "t3-memory-vault" }),
        ));
        assert!(skill_resp.result.is_none());
        let err = skill_resp
            .error
            .ok_or("expected fail-closed JSON-RPC error")?;
        assert_eq!(err.code, ERR_INVALID_PARAMS);
        assert!(err.message.contains("memory-only"));
        assert!(mock.state.borrow().last_skill.is_none());

        // tools/call on unknown tool also fails closed
        let unknown_resp = server.handle_request(&call_tool_req(3, "hub_call_mcp_tool", json!({})));
        assert!(unknown_resp.error.is_some());

        // Allowed tools (memory_status, memory_search, plan_update) still succeed
        let st_resp = server.handle_request(&call_tool_req(4, TOOL_MEMORY_STATUS, json!({})));
        assert_eq!(decode_tool_result(&st_resp)?.is_error, None);

        let sr_resp = server.handle_request(&call_tool_req(
            5,
            TOOL_MEMORY_SEARCH,
            json!({ "query": "wal", "projectRoot": root_str }),
        ));
        assert_eq!(decode_tool_result(&sr_resp)?.is_error, None);

        let pl_resp = server.handle_request(&call_tool_req(
            6,
            TOOL_PLAN_UPDATE,
            json!({ "title": "Plan", "steps": [] }),
        ));
        assert_eq!(decode_tool_result(&pl_resp)?.is_error, None);
        assert!(mock.state.borrow().last_plan.is_some());
        Ok(())
    }

    #[test]
    fn t3_runtime_hints_defaults_custom_disabled_and_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let hub = TempDir::new("hints-hub")?;

        // Missing file -> default hints with scope and truncatedTools
        let default_hints =
            read_t3_runtime_hints_payload(Some(&hub.0)).ok_or("expected default hints")?;
        assert_eq!(default_hints["scope"], T3_RUNTIME_HINTS_SCOPE);
        assert!(default_hints["planUpdate"].is_string());
        assert!(default_hints["acp48kFallback"].is_string());
        assert_eq!(
            default_hints["truncatedTools"].as_array().map(Vec::len),
            Some(T3_TRUNCATED_TOOLS.len())
        );

        // Custom 0600 file
        let hints_path = hub.0.join(T3_RUNTIME_HINTS_FILENAME);
        fs::write(
            &hints_path,
            r#"{"version":1,"enabled":true,"scope":"t3-code-only","planUpdateHint":"custom plan","acp48kFallbackHint":""}"#,
        )?;
        #[cfg(unix)]
        fs::set_permissions(&hints_path, fs::Permissions::from_mode(0o600))?;
        let custom = read_t3_runtime_hints_payload(Some(&hub.0)).ok_or("expected custom hints")?;
        assert_eq!(custom["planUpdate"], "custom plan");
        assert!(custom.get("acp48kFallback").is_none());
        assert!(custom.get("truncatedTools").is_none());

        // Disabled -> None
        fs::write(
            &hints_path,
            r#"{"version":1,"enabled":false,"scope":"t3-code-only","planUpdateHint":"x","acp48kFallbackHint":"y"}"#,
        )?;
        assert!(read_t3_runtime_hints_payload(Some(&hub.0)).is_none());

        // Corrupted JSON -> fail-closed None
        fs::write(&hints_path, "{broken")?;
        assert!(read_t3_runtime_hints_payload(Some(&hub.0)).is_none());

        // Unsafe 0666 permissions -> fail-closed None
        #[cfg(unix)]
        {
            fs::write(
                &hints_path,
                r#"{"version":1,"enabled":true,"scope":"t3-code-only","planUpdateHint":"ok","acp48kFallbackHint":"ok"}"#,
            )?;
            fs::set_permissions(&hints_path, fs::Permissions::from_mode(0o666))?;
            assert!(read_t3_runtime_hints_payload(Some(&hub.0)).is_none());
        }

        // Loopback endpoint validator
        assert!(is_loopback_endpoint("http://127.0.0.1:3773/mcp"));
        assert!(is_loopback_endpoint("http://localhost:8080"));
        assert!(is_loopback_endpoint("http://[::1]:3773/mcp"));
        assert!(!is_loopback_endpoint("http://user:pass@127.0.0.1:3773/mcp"));
        assert!(!is_loopback_endpoint("https://example.com/mcp"));
        Ok(())
    }
}
