//! Dot channel transport, health evaluation, and upstream payload error inspection.

pub use super::classify::{
    classify_message, compare_slack_ts, extract_target_issue_number, ingest_message_fragment,
    normalize_slack_ts,
};

use super::proc_exec::{
    BoundedExecError, BoundedExecOptions, DEFAULT_CLI_MAX_BYTES, run_command_bounded,
};
use super::socket_client::call_code_dot_socket;
use super::util::{resolve_dot_socket_path, sanitize_code, sanitize_short_reason};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub const CHANNEL_BLOCKED_CODES: &[&str] = &[
    "DAEMON_UNAVAILABLE",
    "CONNECTION_BLOCKED",
    "SLACK_START_BLOCKED",
    "SLACK_NOT_READY",
    "LOGIN_REQUIRED",
    "SESSION_EXPIRED",
    "DAEMON_UPGRADE_REQUIRED",
    "CHANNEL_UNAVAILABLE",
    "DOT_CLI_NOT_FOUND",
];

const ALLOWED_CHAT_MESSAGES_STATES: &[&str] =
    &["ok", "ready", "confirmed", "completed", "idle", "empty"];

const ALLOWED_CHAT_WAIT_STATES: &[&str] = &[
    "timeout",
    "ok",
    "ready",
    "message",
    "messages",
    "new_message",
    "updated",
    "event",
    "wakeup",
    "completed",
    "confirmed",
    "idle",
];

#[derive(Debug, Clone)]
pub struct TransportError {
    pub code: String,
    pub message: String,
    pub is_channel_blocked: bool,
    pub upstream: Option<Value>,
}

impl TransportError {
    pub fn channel_blocked(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            is_channel_blocked: true,
            upstream: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct UpstreamErrorInfo {
    pub is_channel_blocked: bool,
    pub upstream_state: Option<String>,
    pub upstream_code: String,
    pub upstream_reason: String,
}

#[derive(Debug, Clone)]
pub struct PayloadCheck {
    pub is_error: bool,
    pub is_channel_blocked: bool,
    pub upstream_state: Option<String>,
    pub upstream_code: String,
    pub upstream_reason: String,
}

pub trait DotTransport {
    fn kind(&self) -> &str;
    fn health(&mut self, timeout_ms: u64) -> Result<Value, TransportError>;
    fn chat_send(
        &mut self,
        snapshot_path: &Path,
        message_text: &str,
        key: &str,
        conversation_id: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Value, TransportError>;
    fn chat_messages(
        &mut self,
        conversation_id: &str,
        cursor: Option<&str>,
        limit: usize,
        timeout_ms: u64,
    ) -> Result<Value, TransportError>;
    fn chat_wait(
        &mut self,
        conversation_id: &str,
        after_ts: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Value, TransportError>;
}

pub fn is_dot_healthy(health: &Value) -> (bool, String) {
    let Some(obj) = health.as_object() else {
        return (false, "INVALID_HEALTH_PAYLOAD".to_owned());
    };
    if obj.get("ready").and_then(Value::as_bool) == Some(false)
        || obj.get("ok").and_then(Value::as_bool) == Some(false)
    {
        let raw = obj
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| obj.get("reason").and_then(Value::as_str));
        return (false, sanitize_code(raw, "HEALTH_NOT_READY"));
    }
    if let Some(code) = obj
        .get("slackStartupCode")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return (
            false,
            format!(
                "SLACK_START_BLOCKED:{}",
                sanitize_code(Some(code), "BLOCKED")
            ),
        );
    }
    if let Some(err) = obj.get("error")
        && !err.is_null()
        && err != &Value::Bool(false)
        && err.as_str() != Some("")
    {
        let msg = err
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| err.to_string());
        return (false, sanitize_short_reason(&msg, 160));
    }
    let daemon = obj.get("daemon").and_then(Value::as_str);
    if daemon != Some("running") {
        return (
            false,
            format!("DAEMON_{}", sanitize_code(daemon, "NOT_RUNNING")),
        );
    }
    let slack = obj.get("slack").and_then(Value::as_str);
    if slack != Some("ready") {
        return (
            false,
            format!("SLACK_{}", sanitize_code(slack, "NOT_READY")),
        );
    }
    let conn_field = obj.get("connection");
    let login_field = obj.get("login");
    if let Some(c) = conn_field
        && !c.is_null()
        && !c.is_object()
    {
        return (false, "CONNECTION_BLOCKED".to_owned());
    }
    if let Some(l) = login_field
        && !l.is_null()
        && !l.is_object()
    {
        return (false, "LOGIN_BLOCKED".to_owned());
    }
    let conn_state_val = conn_field
        .and_then(Value::as_object)
        .and_then(|c| c.get("state"));
    let login_state_val = login_field
        .and_then(Value::as_object)
        .and_then(|l| l.get("state"));
    let conn_ready = conn_state_val.and_then(Value::as_str) == Some("ready");
    let login_ready = login_state_val.and_then(Value::as_str) == Some("ready");
    if !conn_ready && !login_ready {
        return (false, "CONNECTION_OR_LOGIN_NOT_READY".to_owned());
    }
    if let Some(csv) = conn_state_val
        && csv.as_str() != Some("ready")
    {
        return (
            false,
            format!("CONNECTION_{}", sanitize_code(csv.as_str(), "BLOCKED")),
        );
    }
    if let Some(lsv) = login_state_val
        && lsv.as_str() != Some("ready")
    {
        return (
            false,
            format!("LOGIN_{}", sanitize_code(lsv.as_str(), "BLOCKED")),
        );
    }
    let chat_ok = obj
        .get("capabilities")
        .and_then(|c| c.get("chat"))
        .and_then(Value::as_object)
        .is_some_and(|chat| {
            chat.get("available").and_then(Value::as_bool) == Some(true)
                && chat.get("send").and_then(Value::as_bool) == Some(true)
                && chat.get("messages").and_then(Value::as_bool) == Some(true)
                && chat.get("wait").and_then(Value::as_bool) == Some(true)
        });
    if !chat_ok {
        return (false, "CHAT_CAPABILITY_MISSING".to_owned());
    }
    (true, "OK".to_owned())
}

pub fn parse_json_loose(raw: &str) -> Option<Value> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    serde_json::from_str(s).ok()
}

pub fn classify_upstream_error(
    err_code: Option<&str>,
    err_msg: Option<&str>,
    parsed_payload: Option<&Value>,
) -> UpstreamErrorInfo {
    static BLOCKED_MSG_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let raw_code = parsed_payload
        .and_then(|p| p.get("code").and_then(Value::as_str))
        .or(err_code)
        .or_else(|| parsed_payload.and_then(|p| p.get("reason").and_then(Value::as_str)));
    let code = sanitize_code(raw_code, "UPSTREAM_ERROR");
    let state = parsed_payload
        .and_then(|p| p.get("state"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let raw_msg = parsed_payload
        .and_then(|p| {
            p.get("message")
                .and_then(Value::as_str)
                .or_else(|| p.get("error").and_then(Value::as_str))
        })
        .or(err_msg)
        .unwrap_or("");

    let is_channel_blocked = state.as_deref() == Some("blocked")
        || CHANNEL_BLOCKED_CODES.contains(&code.as_str())
        || BLOCKED_MSG_RE
            .get_or_init(|| {
                Regex::new(r"(?i)(?:DAEMON_UNAVAILABLE|CONNECTION_BLOCKED|SLACK_START_BLOCKED|SLACK_NOT_READY|LOGIN_REQUIRED|SESSION_EXPIRED|ECONNREFUSED|ENOTSOCK)").ok()
            })
            .as_ref()
            .is_some_and(|re| re.is_match(raw_msg));

    let upstream_code = if is_channel_blocked && code == "UPSTREAM_ERROR" {
        "DOT_CHANNEL_BLOCKED".to_owned()
    } else {
        code
    };
    let upstream_reason = if raw_msg.is_empty() {
        sanitize_short_reason(&upstream_code, 160)
    } else {
        sanitize_short_reason(raw_msg, 160)
    };
    UpstreamErrorInfo {
        is_channel_blocked,
        upstream_state: state,
        upstream_code,
        upstream_reason,
    }
}

pub fn inspect_upstream_payload_error(payload: &Value, kind: &str) -> PayloadCheck {
    let Some(obj) = payload.as_object() else {
        return PayloadCheck {
            is_error: true,
            is_channel_blocked: false,
            upstream_state: None,
            upstream_code: "UPSTREAM_PROTOCOL_ERROR".to_owned(),
            upstream_reason: format!("Malformed non-object response from {kind}"),
        };
    };
    let state_field = obj.get("state");
    let has_invalid_state_type = state_field.is_some_and(|v| !v.is_string());
    let raw_state = state_field
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let lower_state = raw_state.to_ascii_lowercase();
    if lower_state == "blocked" {
        let info = classify_upstream_error(None, None, Some(payload));
        return PayloadCheck {
            is_error: true,
            is_channel_blocked: true,
            upstream_state: Some("blocked".to_owned()),
            upstream_code: info.upstream_code,
            upstream_reason: info.upstream_reason,
        };
    }
    let has_explicit_error = obj.get("ok").and_then(Value::as_bool) == Some(false)
        || obj
            .get("error")
            .is_some_and(|e| !e.is_null() && e != &Value::Bool(false) && e.as_str() != Some(""));
    let allowed = if kind == "chatMessages" {
        ALLOWED_CHAT_MESSAGES_STATES
    } else {
        ALLOWED_CHAT_WAIT_STATES
    };
    let has_disallowed_state = has_invalid_state_type
        || (!raw_state.is_empty() && !allowed.contains(&lower_state.as_str()));
    let missing_messages =
        kind == "chatMessages" && obj.get("messages").and_then(Value::as_array).is_none();

    if has_explicit_error || has_disallowed_state || missing_messages {
        let info = classify_upstream_error(None, None, Some(payload));
        let derived_code = if info.is_channel_blocked {
            "DOT_CHANNEL_BLOCKED".to_owned()
        } else if info.upstream_code != "UPSTREAM_ERROR" {
            info.upstream_code
        } else {
            "UPSTREAM_PROTOCOL_ERROR".to_owned()
        };
        let derived_reason = if missing_messages && !has_explicit_error && !has_disallowed_state {
            "chatMessages response is missing a valid messages array".to_owned()
        } else if has_invalid_state_type && !has_explicit_error {
            format!(
                "Invalid non-string upstream state in {kind}: {}",
                state_field.map_or_else(|| "null".to_owned(), Value::to_string)
            )
        } else if !info.upstream_reason.is_empty() {
            info.upstream_reason
        } else if has_disallowed_state {
            format!("Unexpected upstream state: {raw_state}")
        } else {
            derived_code.clone()
        };
        return PayloadCheck {
            is_error: true,
            is_channel_blocked: info.is_channel_blocked,
            upstream_state: if raw_state.is_empty() {
                None
            } else {
                Some(raw_state.to_owned())
            },
            upstream_code: derived_code,
            upstream_reason: sanitize_short_reason(&derived_reason, 160),
        };
    }

    PayloadCheck {
        is_error: false,
        is_channel_blocked: false,
        upstream_state: None,
        upstream_code: String::new(),
        upstream_reason: String::new(),
    }
}

/// Fail-closed transport:
/// - When `DOT_CLI` is NOT explicitly overridden, communicates directly with `code-dot.sock`
///   over Unix domain socket NDJSON RPC (read-only health probe; NEVER launches or restarts
///   `dot-dev` or Chrome).
/// - When `DOT_CLI` IS explicitly overridden (e.g., isolated unit/parity mocks), executes
///   `node <DOT_CLI>` with parent-enforced wall-clock timeout and output byte limits.
pub struct CliDotTransport {
    cli_path: Option<PathBuf>,
    is_custom_cli: bool,
    socket_path: PathBuf,
}

impl CliDotTransport {
    pub fn from_env(dot_cli: Option<&Path>) -> Self {
        let is_custom_cli = env::var("DOT_CLI")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        Self {
            cli_path: dot_cli.map(Path::to_path_buf),
            is_custom_cli,
            socket_path: resolve_dot_socket_path(),
        }
    }

    #[cfg(test)]
    pub fn direct_socket(socket_path: PathBuf) -> Self {
        Self {
            cli_path: None,
            is_custom_cli: false,
            socket_path,
        }
    }

    fn ensure_cli_ready(&self) -> Result<&Path, TransportError> {
        let Some(cli) = self.cli_path.as_deref() else {
            return Err(TransportError::channel_blocked(
                "DOT_CLI_NOT_FOUND",
                "dot-dev CLI path not found",
            ));
        };
        if !cli.exists() {
            return Err(TransportError::channel_blocked(
                "DOT_CLI_NOT_FOUND",
                "dot-dev CLI path not found",
            ));
        }
        if env::var("DOT_SOCKET_PATH")
            .ok()
            .is_some_and(|s| !s.trim().is_empty())
            && !self.socket_path.exists()
        {
            return Err(TransportError::channel_blocked(
                "DAEMON_UNAVAILABLE",
                "Configured DOT_SOCKET_PATH does not exist",
            ));
        }
        Ok(cli)
    }

    fn exec_cli_json(&self, args: &[String], timeout_ms: u64) -> Result<Value, TransportError> {
        let cli = self.ensure_cli_ready()?;
        let mut cmd = Command::new("node");
        cmd.arg(cli).args(args);
        let output = run_command_bounded(
            &mut cmd,
            BoundedExecOptions {
                timeout_ms: timeout_ms.max(100),
                max_stdout_bytes: DEFAULT_CLI_MAX_BYTES,
                max_stderr_bytes: DEFAULT_CLI_MAX_BYTES,
            },
        )
        .map_err(|err| match err {
            BoundedExecError::SpawnFailed(msg) => TransportError::channel_blocked(
                "DOT_CHANNEL_UNAVAILABLE",
                format!("Failed to execute DOT_CLI: {msg}"),
            ),
            BoundedExecError::TimedOut { timeout_ms, .. } => TransportError {
                code: "ETIMEDOUT".to_owned(),
                message: format!("DOT_CLI timed out after {timeout_ms}ms"),
                is_channel_blocked: false,
                upstream: None,
            },
            BoundedExecError::OutputLimitExceeded {
                stream,
                limit_bytes,
                ..
            } => TransportError {
                code: "UPSTREAM_OUTPUT_TOO_LARGE".to_owned(),
                message: format!("DOT_CLI {stream} exceeded {limit_bytes} byte limit"),
                is_channel_blocked: false,
                upstream: None,
            },
        })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            return parse_json_loose(&stdout).ok_or_else(|| TransportError {
                code: "INVALID_UPSTREAM_JSON".to_owned(),
                message: "Non-JSON response from dot-dev CLI".to_owned(),
                is_channel_blocked: false,
                upstream: None,
            });
        }
        let parsed = parse_json_loose(&stdout).or_else(|| parse_json_loose(&stderr));
        let err_msg = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        let info = classify_upstream_error(None, Some(err_msg), parsed.as_ref());
        Err(TransportError {
            code: info.upstream_code,
            message: info.upstream_reason,
            is_channel_blocked: info.is_channel_blocked,
            upstream: parsed,
        })
    }
}

impl DotTransport for CliDotTransport {
    fn kind(&self) -> &str {
        if self.is_custom_cli {
            "cli-exec"
        } else {
            "direct-socket-client"
        }
    }

    fn health(&mut self, timeout_ms: u64) -> Result<Value, TransportError> {
        if !self.is_custom_cli {
            return call_code_dot_socket(&self.socket_path, "health", json!({}), timeout_ms);
        }
        self.exec_cli_json(&["health".to_owned()], timeout_ms)
    }

    fn chat_send(
        &mut self,
        snapshot_path: &Path,
        message_text: &str,
        key: &str,
        conversation_id: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Value, TransportError> {
        if !self.is_custom_cli {
            let mut params = Map::new();
            params.insert("message".to_owned(), json!(message_text));
            params.insert("idempotencyKey".to_owned(), json!(key));
            if let Some(conv) = conversation_id {
                params.insert("conversationId".to_owned(), json!(conv));
            }
            return call_code_dot_socket(
                &self.socket_path,
                "chat_send",
                Value::Object(params),
                timeout_ms,
            );
        }
        let mut args = vec![
            "chat".to_owned(),
            "send".to_owned(),
            "--message-file".to_owned(),
            snapshot_path.to_string_lossy().into_owned(),
            "--key".to_owned(),
            key.to_owned(),
        ];
        if let Some(conv) = conversation_id {
            args.push("--conversation".to_owned());
            args.push(conv.to_owned());
        }
        self.exec_cli_json(&args, timeout_ms)
    }

    fn chat_messages(
        &mut self,
        conversation_id: &str,
        cursor: Option<&str>,
        limit: usize,
        timeout_ms: u64,
    ) -> Result<Value, TransportError> {
        if !self.is_custom_cli {
            let mut params = Map::new();
            params.insert("conversationId".to_owned(), json!(conversation_id));
            params.insert("limit".to_owned(), json!(limit));
            if let Some(cur) = cursor {
                params.insert("cursor".to_owned(), json!(cur));
            }
            return call_code_dot_socket(
                &self.socket_path,
                "chat_messages",
                Value::Object(params),
                timeout_ms,
            );
        }
        let mut args = vec![
            "chat".to_owned(),
            "messages".to_owned(),
            "--conversation".to_owned(),
            conversation_id.to_owned(),
            "--limit".to_owned(),
            limit.to_string(),
        ];
        if let Some(cur) = cursor {
            args.push("--cursor".to_owned());
            args.push(cur.to_owned());
        }
        self.exec_cli_json(&args, timeout_ms)
    }

    fn chat_wait(
        &mut self,
        conversation_id: &str,
        after_ts: Option<&str>,
        timeout_ms: u64,
    ) -> Result<Value, TransportError> {
        if !self.is_custom_cli {
            let mut params = Map::new();
            params.insert("conversationId".to_owned(), json!(conversation_id));
            params.insert("timeoutMs".to_owned(), json!(timeout_ms));
            if let Some(ts) = after_ts {
                params.insert("afterTs".to_owned(), json!(ts));
            }
            return call_code_dot_socket(
                &self.socket_path,
                "chat_wait",
                Value::Object(params),
                timeout_ms.saturating_add(500),
            );
        }
        let mut args = vec![
            "chat".to_owned(),
            "wait".to_owned(),
            "--conversation".to_owned(),
            conversation_id.to_owned(),
            "--timeout-ms".to_owned(),
            timeout_ms.to_string(),
        ];
        if let Some(ts) = after_ts {
            args.push("--after-ts".to_owned());
            args.push(ts.to_owned());
        }
        self.exec_cli_json(&args, timeout_ms.saturating_add(500).max(250))
    }
}

pub fn probe_dot_health_with_transport(
    transport: &mut dyn DotTransport,
    cli_path: Option<&Path>,
    timeout_ms: u64,
) -> Value {
    let cli_val = cli_path
        .map(|p| Value::String(p.to_string_lossy().into_owned()))
        .unwrap_or(Value::Null);
    match transport.health(timeout_ms) {
        Ok(parsed) => {
            let (ready, reason) = is_dot_healthy(&parsed);
            json!({
                "ready": ready,
                "cliPath": cli_val,
                "transport": transport.kind(),
                "reason": reason,
                "health": parsed,
                "fallback": if ready { Value::Null } else { json!("normal") },
            })
        }
        Err(err) => {
            let info =
                classify_upstream_error(Some(&err.code), Some(&err.message), err.upstream.as_ref());
            let reason = if err.code == "ETIMEDOUT" {
                "HEALTH_TIMEOUT".to_owned()
            } else {
                info.upstream_code
            };
            json!({
                "ready": false,
                "cliPath": cli_val,
                "reason": reason,
                "detail": info.upstream_reason,
                "fallback": "normal",
            })
        }
    }
}

pub fn probe_dot_health(dot_cli: Option<&Path>, timeout_ms: u64) -> Value {
    let is_custom_cli = env::var("DOT_CLI")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let has_socket_override = env::var("DOT_SOCKET_PATH")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let socket_path = resolve_dot_socket_path();

    if !is_custom_cli
        && !has_socket_override
        && std::fs::symlink_metadata(&socket_path).is_err()
        && dot_cli.filter(|p| p.exists()).is_none()
    {
        return json!({
            "ready": false,
            "cliPath": dot_cli.map(|p| p.to_string_lossy().into_owned()),
            "reason": "DOT_CLI_NOT_FOUND",
            "fallback": "normal",
        });
    }
    if is_custom_cli && dot_cli.filter(|p| p.exists()).is_none() {
        return json!({
            "ready": false,
            "cliPath": dot_cli.map(|p| p.to_string_lossy().into_owned()),
            "reason": "DOT_CLI_NOT_FOUND",
            "fallback": "normal",
        });
    }
    let mut transport = CliDotTransport::from_env(dot_cli);
    probe_dot_health_with_transport(&mut transport, dot_cli, timeout_ms)
}
