//! Standard JSON-RPC 2.0 and Model Context Protocol (MCP) contracts plus
//! active T3 Hub tool name constants.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// JSON-RPC protocol version constant (`"2.0"`).
pub const JSONRPC_VERSION: &str = "2.0";

/// Standard JSON-RPC 2.0 error codes.
pub const ERR_PARSE: i64 = -32700;
/// Invalid JSON-RPC request object.
pub const ERR_INVALID_REQUEST: i64 = -32600;
/// Requested method does not exist.
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
/// Invalid method parameters.
pub const ERR_INVALID_PARAMS: i64 = -32602;
/// Internal server error.
pub const ERR_INTERNAL: i64 = -32603;

/// Active T3 Hub MCP tool names.
pub const TOOL_MEMORY_STATUS: &str = "memory_status";
/// Search project memory vault.
pub const TOOL_MEMORY_SEARCH: &str = "memory_search";
/// Read full detail of a specific memory record.
pub const TOOL_MEMORY_READ: &str = "memory_read";
/// Save, update, or supersede a project memory record.
pub const TOOL_MEMORY_WRITE: &str = "memory_write";
/// Consolidate duplicate or fragmented memories in the bound project.
pub const TOOL_MEMORY_CONSOLIDATE: &str = "memory_consolidate";
/// Roll back a memory record to a prior revision.
pub const TOOL_MEMORY_ROLLBACK: &str = "memory_rollback";
/// Update or clear the active chat's T3 Hub plan checklist.
pub const TOOL_PLAN_UPDATE: &str = "plan_update";
/// Read a registered skill definition.
pub const TOOL_SKILL_READ: &str = "skill_read";

pub const TOOL_MEMORY_EXPORT_SPEC: &str = "memory_export_spec";
pub const TOOL_MEMORY_CANDIDATE_REVIEW: &str = "memory_candidate_review";
pub const TOOL_MEMORY_TRANSCRIPT_SEARCH: &str = "memory_transcript_search";
/// Unified fused search across project Memory Vault and local CodeGraph.
pub const TOOL_CONTEXT_SEARCH: &str = "context_search";
/// Search code symbols (functions, structs, classes, traits, tables) in local CodeGraph.
pub const TOOL_CODEGRAPH_SEARCH: &str = "codegraph_search";
/// Find incoming callers/references for a symbol in local CodeGraph.
pub const TOOL_CODEGRAPH_CALLERS: &str = "codegraph_callers";
/// Find outgoing callees/imports/RPC/SQL targets from a symbol in local CodeGraph.
pub const TOOL_CODEGRAPH_CALLEES: &str = "codegraph_callees";
/// Compute multi-hop blast-radius impact analysis for a symbol in local CodeGraph.
pub const TOOL_CODEGRAPH_IMPACT: &str = "codegraph_impact";
/// Report local CodeGraph index status, module skeleton, and structural health signals.
pub const TOOL_CODEGRAPH_STATUS: &str = "codegraph_status";
/// Complete list of active T3 Hub MCP tool names.
pub const ACTIVE_TOOL_NAMES: [&str; 17] = [
    TOOL_MEMORY_STATUS,
    TOOL_MEMORY_SEARCH,
    TOOL_MEMORY_READ,
    TOOL_MEMORY_WRITE,
    TOOL_MEMORY_CONSOLIDATE,
    TOOL_MEMORY_ROLLBACK,
    TOOL_MEMORY_EXPORT_SPEC,
    TOOL_MEMORY_CANDIDATE_REVIEW,
    TOOL_MEMORY_TRANSCRIPT_SEARCH,
    TOOL_CONTEXT_SEARCH,
    TOOL_CODEGRAPH_SEARCH,
    TOOL_CODEGRAPH_CALLERS,
    TOOL_CODEGRAPH_CALLEES,
    TOOL_CODEGRAPH_IMPACT,
    TOOL_CODEGRAPH_STATUS,
    TOOL_PLAN_UPDATE,
    TOOL_SKILL_READ,
];

/// JSON-RPC 2.0 request/response identifier (integer or string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    /// Numeric identifier.
    Number(i64),
    /// String identifier.
    String(String),
}

/// JSON-RPC 2.0 request message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    /// Protocol version (`"2.0"`).
    pub jsonrpc: String,
    /// Request correlation ID.
    pub id: JsonRpcId,
    /// Method name (e.g., `"tools/call"`).
    pub method: String,
    /// Optional structured parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 notification message (no `id` field, expects no response).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcNotification {
    /// Protocol version (`"2.0"`).
    pub jsonrpc: String,
    /// Notification method name.
    pub method: String,
    /// Optional structured parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    /// Numeric error code.
    pub code: i64,
    /// Concise error description.
    pub message: String,
    /// Optional structured diagnostic details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    /// Constructs a JSON-RPC error object without extra data.
    #[must_use]
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// JSON-RPC 2.0 response message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    /// Protocol version (`"2.0"`).
    pub jsonrpc: String,
    /// Matching request ID (`None` only when request ID could not be parsed).
    pub id: Option<JsonRpcId>,
    /// Successful result payload (mutually exclusive with `error`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Error payload (mutually exclusive with `result`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    /// Constructs a successful JSON-RPC 2.0 response.
    #[must_use]
    pub fn ok(id: JsonRpcId, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id),
            result: Some(result),
            error: None,
        }
    }

    /// Constructs an error JSON-RPC 2.0 response.
    #[must_use]
    pub fn err(id: Option<JsonRpcId>, error: JsonRpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// MCP tool descriptor returned by `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    /// Unique tool name.
    pub name: String,
    /// Human/model-readable tool description.
    pub description: String,
    /// JSON Schema object describing accepted arguments.
    pub input_schema: Value,
}

/// MCP `tools/call` request parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolParams {
    /// Name of the tool to invoke.
    pub name: String,
    /// Optional JSON object of tool arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
}

/// Content item inside an MCP [`CallToolResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ToolContent {
    /// UTF-8 text block.
    Text {
        /// Text body.
        text: String,
    },
}

/// Result returned by MCP `tools/call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    /// One or more content blocks returned to the host model.
    pub content: Vec<ToolContent>,
    /// Optional flag indicating a tool-level error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl CallToolResult {
    /// Builds a successful text tool result.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::Text { text: text.into() }],
            is_error: None,
        }
    }

    /// Builds an error text tool result (`isError: true`).
    #[must_use]
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::Text { text: text.into() }],
            is_error: Some(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jsonrpc_request_response_notification_roundtrip() {
        let req = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: JsonRpcId::Number(42),
            method: "tools/call".to_owned(),
            params: Some(json!({"name": TOOL_MEMORY_SEARCH, "arguments": {"query": "wal"}})),
        };
        let encoded = serde_json::to_string(&req).unwrap();
        let decoded: JsonRpcRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, req);

        let resp = JsonRpcResponse::ok(JsonRpcId::String("req-1".to_owned()), json!({"ok": true}));
        let rv = serde_json::to_value(&resp).unwrap();
        assert_eq!(rv["jsonrpc"], "2.0");
        assert_eq!(rv["id"], "req-1");
        assert!(rv.get("error").is_none());
        assert_eq!(serde_json::from_value::<JsonRpcResponse>(rv).unwrap(), resp);

        let err_resp = JsonRpcResponse::err(None, JsonRpcError::new(ERR_PARSE, "parse error"));
        let ev = serde_json::to_value(&err_resp).unwrap();
        assert_eq!(ev["error"]["code"], -32700);
        assert!(ev.get("result").is_none());
        assert_eq!(
            serde_json::from_value::<JsonRpcResponse>(ev).unwrap(),
            err_resp
        );

        let note = JsonRpcNotification {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: "notifications/initialized".to_owned(),
            params: None,
        };
        let nv = serde_json::to_value(&note).unwrap();
        assert!(nv.get("params").is_none());
        assert_eq!(
            serde_json::from_value::<JsonRpcNotification>(nv).unwrap(),
            note
        );
    }

    #[test]
    fn mcp_tool_contracts_and_constants_match() {
        assert_eq!(
            ACTIVE_TOOL_NAMES,
            [
                "memory_status",
                "memory_search",
                "memory_read",
                "memory_write",
                "memory_consolidate",
                "memory_rollback",
                "memory_export_spec",
                "memory_candidate_review",
                "memory_transcript_search",
                "context_search",
                "codegraph_search",
                "codegraph_callers",
                "codegraph_callees",
                "codegraph_impact",
                "codegraph_status",
                "plan_update",
                "skill_read",
            ]
        );

        let def = ToolDefinition {
            name: TOOL_PLAN_UPDATE.to_owned(),
            description: "Update T3 Hub checklist".to_owned(),
            input_schema: json!({"type": "object"}),
        };
        let dv = serde_json::to_value(&def).unwrap();
        assert_eq!(dv["inputSchema"]["type"], "object");
        assert_eq!(serde_json::from_value::<ToolDefinition>(dv).unwrap(), def);

        let params = CallToolParams {
            name: TOOL_MEMORY_STATUS.to_owned(),
            arguments: None,
        };
        let pv = serde_json::to_value(&params).unwrap();
        assert!(pv.get("arguments").is_none());
        assert_eq!(
            serde_json::from_value::<CallToolParams>(pv).unwrap(),
            params
        );

        let ok_res = CallToolResult::text("bound");
        let ov = serde_json::to_value(&ok_res).unwrap();
        assert_eq!(ov["content"][0]["type"], "text");
        assert_eq!(ov["content"][0]["text"], "bound");
        assert!(ov.get("isError").is_none());

        let err_res = CallToolResult::error("forbidden");
        let ev = serde_json::to_value(&err_res).unwrap();
        assert_eq!(ev["isError"], true);
        assert_eq!(
            serde_json::from_value::<CallToolResult>(ev).unwrap(),
            err_res
        );
    }
}
