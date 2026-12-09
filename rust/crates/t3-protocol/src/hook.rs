//! Read-only silent recall hook wire contracts for AGY and Claude Code hosts.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Payload received by a `SessionStart` silent-recall hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStartPayload {
    /// Host session or thread identifier.
    #[serde(alias = "session_id")]
    pub session_id: String,
    /// Working directory reported by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Explicit bound project root if supplied by the host.
    #[serde(
        default,
        alias = "project_root",
        skip_serializing_if = "Option::is_none"
    )]
    pub project_root: Option<String>,
    /// Session start trigger source (e.g., `"startup"`, `"resume"`, `"compact"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Host harness identifier (e.g., `"claude"`, `"antigravity"`, `"codex"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Hook event name (`"SessionStart"`).
    #[serde(
        default,
        alias = "hook_event_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub hook_event_name: Option<String>,
}

/// Payload received before a user prompt or tool invocation (`UserPromptSubmit` / `PreToolUse`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreInvocationPayload {
    /// Host session or thread identifier.
    #[serde(alias = "session_id")]
    pub session_id: String,
    /// Working directory reported by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Explicit bound project root if supplied by the host.
    #[serde(
        default,
        alias = "project_root",
        skip_serializing_if = "Option::is_none"
    )]
    pub project_root: Option<String>,
    /// User prompt text when triggered on `UserPromptSubmit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Tool name when triggered on `PreToolUse`.
    #[serde(default, alias = "tool_name", skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Tool arguments JSON when triggered on `PreToolUse`.
    #[serde(default, alias = "tool_input", skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<Value>,
    /// Hook event name (`"UserPromptSubmit"` or `"PreToolUse"`).
    #[serde(
        default,
        alias = "hook_event_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub hook_event_name: Option<String>,
}

/// Event-scoped context injection block compatible with Claude Code / AGY hooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookSpecificOutput {
    /// Event name matching the incoming hook trigger.
    pub hook_event_name: String,
    /// Read-only memory context injected silently for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
}

/// Output emitted to stdout by a read-only silent recall hook.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookInjectOutput {
    /// Whether the host should continue normal execution (`true` for read-only recall).
    #[serde(default, rename = "continue", skip_serializing_if = "Option::is_none")]
    pub continue_execution: Option<bool>,
    /// Suppress hook output from user-visible transcript (`true` for silent recall).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppress_output: Option<bool>,
    /// Optional concise system notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_message: Option<String>,
    /// Top-level additional context for hosts that read it directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    /// Event-scoped context payload for hosts expecting `hookSpecificOutput`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_specific_output: Option<HookSpecificOutput>,
    /// IDs of memory records included in this recall injection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recalled_ids: Vec<String>,
}

impl HookInjectOutput {
    /// Returns a silent no-op output when no memories matched.
    #[must_use]
    pub const fn silent_noop() -> Self {
        Self {
            continue_execution: Some(true),
            suppress_output: Some(true),
            system_message: None,
            additional_context: None,
            hook_specific_output: None,
            recalled_ids: Vec::new(),
        }
    }

    /// Returns a silent context-injection output for `event_name`.
    #[must_use]
    pub fn inject_context(
        event_name: impl Into<String>,
        context: impl Into<String>,
        recalled_ids: Vec<String>,
    ) -> Self {
        let ctx = context.into();
        Self {
            continue_execution: Some(true),
            suppress_output: Some(true),
            system_message: None,
            additional_context: Some(ctx.clone()),
            hook_specific_output: Some(HookSpecificOutput {
                hook_event_name: event_name.into(),
                additional_context: Some(ctx),
            }),
            recalled_ids,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_start_and_pre_invocation_accept_snake_and_camel_case() {
        let s_raw = r#"{
            "session_id": "sess-1",
            "cwd": "/repo",
            "project_root": "/repo",
            "hook_event_name": "SessionStart",
            "host": "antigravity"
        }"#;
        let s: SessionStartPayload = serde_json::from_str(s_raw).unwrap();
        assert_eq!(s.session_id, "sess-1");
        assert_eq!(s.project_root.as_deref(), Some("/repo"));
        assert_eq!(s.hook_event_name.as_deref(), Some("SessionStart"));

        let s_val = serde_json::to_value(&s).unwrap();
        assert_eq!(s_val["sessionId"], "sess-1");
        assert_eq!(s_val["projectRoot"], "/repo");
        assert!(s_val.get("source").is_none());

        let pre_raw = json!({
            "session_id": "sess-1",
            "cwd": "/repo",
            "tool_name": "read_file",
            "tool_input": {"path": "/repo/Cargo.toml"},
            "hook_event_name": "PreToolUse"
        });
        let pre: PreInvocationPayload = serde_json::from_value(pre_raw).unwrap();
        assert_eq!(pre.tool_name.as_deref(), Some("read_file"));
        let pre_val = serde_json::to_value(&pre).unwrap();
        assert_eq!(pre_val["toolName"], "read_file");
        assert!(pre_val.get("prompt").is_none());
        assert_eq!(
            serde_json::from_value::<PreInvocationPayload>(pre_val).unwrap(),
            pre
        );
    }

    #[test]
    fn hook_inject_output_roundtrips_cleanly() {
        let noop = HookInjectOutput::silent_noop();
        let nv = serde_json::to_value(&noop).unwrap();
        assert_eq!(nv["continue"], true);
        assert_eq!(nv["suppressOutput"], true);
        assert!(nv.get("additionalContext").is_none());
        assert!(nv.get("recalledIds").is_none());
        assert_eq!(
            serde_json::from_value::<HookInjectOutput>(nv).unwrap(),
            noop
        );

        let injected = HookInjectOutput::inject_context(
            "SessionStart",
            "Remember: never restart T3.",
            vec!["mem_abc".to_owned()],
        );
        let iv = serde_json::to_value(&injected).unwrap();
        assert_eq!(iv["continue"], true);
        assert_eq!(iv["suppressOutput"], true);
        assert_eq!(iv["hookSpecificOutput"]["hookEventName"], "SessionStart");
        assert_eq!(
            iv["hookSpecificOutput"]["additionalContext"],
            "Remember: never restart T3."
        );
        assert_eq!(iv["recalledIds"][0], "mem_abc");
        assert_eq!(
            serde_json::from_value::<HookInjectOutput>(iv).unwrap(),
            injected
        );
    }
}
