//! Standard MCP JSON-RPC 2.0 stdio server with dual framing (`Content-Length`
//! and newline-delimited JSON), strict project-binding invariants, live
//! `memory-access.json` enforcement, `Content-Length` body read timeouts, and
//! project-bound tool dispatch.

mod access_hints;
mod framing;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_security;
mod tool_defs;
mod tools;

pub use access_hints::{MemoryAccessStatus, read_memory_access, read_memory_feature_access};
pub use framing::{
    DEFAULT_FRAME_BODY_TIMEOUT, FrameMode, MAX_FRAME_BYTES, read_frame, read_frame_with_timeout,
    write_frame,
};
pub use tool_defs::{
    DEFAULT_MEMORY_LIMIT, MAX_MEMORY_LIMIT, MIN_MEMORY_LIMIT, agent_write_scope,
    bounded_memory_limit, is_allowed_in_memory_only, tool_definitions,
};

use crate::backend::{CodeGraphBackend, MemoryBackend, PlanBackend, SkillBackend};
use serde_json::{Map, Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;
use t3_core::{T3Result, VerifiedProjectIdentity};
use t3_protocol::mcp::{
    CallToolParams, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE,
    JSONRPC_VERSION, JsonRpcError, JsonRpcId, JsonRpcRequest, JsonRpcResponse,
    TOOL_CODEGRAPH_CALLEES, TOOL_CODEGRAPH_CALLERS, TOOL_CODEGRAPH_IMPACT, TOOL_CODEGRAPH_SEARCH,
    TOOL_CODEGRAPH_STATUS, TOOL_CONTEXT_SEARCH, TOOL_MEMORY_CANDIDATE_REVIEW,
    TOOL_MEMORY_CONSOLIDATE, TOOL_MEMORY_EXPORT_SPEC, TOOL_MEMORY_READ, TOOL_MEMORY_ROLLBACK,
    TOOL_MEMORY_SEARCH, TOOL_MEMORY_STATUS, TOOL_MEMORY_TRANSCRIPT_SEARCH, TOOL_MEMORY_WRITE,
    TOOL_PLAN_UPDATE, TOOL_SKILL_READ,
};

#[cfg(unix)]
use framing::{FdFrameReader, read_frame_with_fd_timeout};
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

/// Default MCP protocol version negotiated during `initialize`.
pub const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";

/// Default server identifier reported in `initialize.serverInfo.name`.
pub const DEFAULT_SERVER_NAME: &str = "t3-hub";

/// Zero-trust MCP JSON-RPC 2.0 server with pinned [`VerifiedProjectIdentity`].
pub struct McpServer {
    identity: Option<VerifiedProjectIdentity>,
    binding_source: Option<String>,
    binding_reason: String,
    memory: Box<dyn MemoryBackend>,
    codegraph: Option<Box<dyn CodeGraphBackend>>,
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
            codegraph: None,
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

    /// Attaches a [`CodeGraphBackend`] to handle `context_search` and `codegraph_*` tools.
    #[must_use]
    pub fn with_codegraph_backend(mut self, codegraph: Box<dyn CodeGraphBackend>) -> Self {
        self.codegraph = Some(codegraph);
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
    /// `memory_consolidate`, `memory_rollback`, export, review and transcript search)
    /// plus `plan_update`. Other tool calls (such as `skill_read`) fail closed.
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
            Some(dir) => read_memory_feature_access(dir),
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
        if let Some(identity) = &self.identity
            && identity.verify_unchanged().is_ok()
        {
            const MAX_INIT_CHARS: usize = 1800;
            const MAX_CG_BLOCK_CHARS: usize = 550;
            const CG_TIP: &str = "Tip: Call context_search(query, projectRoot) first for fused rules/pitfalls + symbol/caller lookup.";

            let truncate_chars = |s: &str, max_chars: usize| -> String {
                if let Some((end, _)) = s.char_indices().nth(max_chars) {
                    let slice = &s[..end];
                    slice
                        .rsplit_once('\n')
                        .map_or(slice, |(head, _)| head)
                        .to_owned()
                } else {
                    s.to_owned()
                }
            };

            let cg_block = self
                .codegraph
                .as_ref()
                .and_then(|cg| cg.readonly_skeleton_summary(identity))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(|skel| {
                    let skel_budget = MAX_CG_BLOCK_CHARS.saturating_sub(CG_TIP.chars().count() + 1);
                    let clipped = truncate_chars(&skel, skel_budget);
                    format!("{clipped}\n{CG_TIP}")
                });

            let mem_block = if access.enabled && access.state == "enabled" {
                self.memory
                    .micro_index(identity)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .map(|mem_idx| {
                        let mem_budget = match &cg_block {
                            Some(cg) => MAX_INIT_CHARS.saturating_sub(cg.chars().count() + 2),
                            None => MAX_INIT_CHARS,
                        };
                        truncate_chars(&mem_idx, mem_budget)
                    })
                    .filter(|s| !s.trim().is_empty())
            } else {
                None
            };

            let combined = match (mem_block, cg_block) {
                (Some(mem), Some(cg)) => format!("{mem}\n\n{cg}"),
                (Some(mem), None) => mem,
                (None, Some(cg)) => cg,
                (None, None) => String::new(),
            };
            if !combined.trim().is_empty() {
                result.insert("instructions".to_owned(), Value::String(combined));
            }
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
            TOOL_MEMORY_EXPORT_SPEC
            | TOOL_MEMORY_CANDIDATE_REVIEW
            | TOOL_MEMORY_TRANSCRIPT_SEARCH => self.call_engineering(&call_params.name, &args),
            TOOL_CONTEXT_SEARCH => self.call_context_search(&args),
            TOOL_CODEGRAPH_SEARCH => self.call_codegraph_search(&args),
            TOOL_CODEGRAPH_CALLERS => self.call_codegraph_callers(&args),
            TOOL_CODEGRAPH_CALLEES => self.call_codegraph_callees(&args),
            TOOL_CODEGRAPH_IMPACT => self.call_codegraph_impact(&args),
            TOOL_CODEGRAPH_STATUS => self.call_codegraph_status(&args),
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
}
