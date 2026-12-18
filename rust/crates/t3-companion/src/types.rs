use crate::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeKey {
    pub environment_id: String,
    pub project_id: String,
    pub worktree_id: String,
    pub thread_id: String,
}
impl ScopeKey {
    pub fn new(environment: &str, project: &str, worktree: &str, thread: &str) -> Result<Self> {
        let key = Self {
            environment_id: environment.into(),
            project_id: project.into(),
            worktree_id: worktree.into(),
            thread_id: thread.into(),
        };
        key.canonical()?;
        Ok(key)
    }
    pub fn canonical(&self) -> Result<String> {
        let ids = [
            &self.environment_id,
            &self.project_id,
            &self.worktree_id,
            &self.thread_id,
        ];
        if ids.iter().any(|s| {
            s.trim().is_empty() || s.trim() != s.as_str() || s.chars().any(char::is_control)
        }) {
            return Err(Error::Invalid);
        }
        Ok(serde_json::to_string(&ids)?)
    }
}

macro_rules! enums {
    ($($name:ident { $($v:ident),+ })+) => {$(
        #[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
        #[serde(rename_all="snake_case")]
        pub enum $name { $($v),+ }
    )+}
}
enums! {
    ExecutionIntent{RequestExistingVerification,FillMissingResult,RecheckPublicAcceptance}
    Kind{Goal,DoneWhen,Correction,Prohibition,OpenQuestion,Gap}
    Polarity{Allow,Forbid,Require}
    Actor{Human,MainAssistant,SubagentCallback,AgentCallback,CompanionAuto,System}
    ClaimStatus{Anchored,Confirmed,Inferred,Revoked}
    NodeStatus{Active,Invalidated}
    TurnLifecycleState{Running,WaitingUser,CandidateDone,Verifying,Idle,Interrupted}
    CompanionBackend{MuseCode,ClaudeCode,Codex}
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claim {
    pub id: String,
    pub scope_key: ScopeKey,
    pub kind: Kind,
    pub polarity: Polarity,
    pub text: String,
    pub source_message_id: String,
    pub source_version: i64,
    /// UTF-8 byte range, end exclusive, relative to the redacted source.
    pub source_span: (usize, usize),
    pub source_hash: String,
    pub actor: Actor,
    pub status: ClaimStatus,
    pub supersedes_id: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub evidence_ids: Vec<String>,
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryNode {
    pub node_id: String,
    pub scope_key: ScopeKey,
    pub level: u32,
    pub parent_id: Option<String>,
    pub msg_seq_start: i64,
    pub msg_seq_end: i64,
    pub turn_count: u32,
    pub summary_text: String,
    pub verbatim_sha256: String,
    pub status: NodeStatus,
}

/// Trusted host projection metadata. Never deserialize actor from model output.
pub struct Incoming {
    pub message_id: String,
    pub version: i64,
    pub role: String,
    pub actor: Actor,
    pub text: String,
    pub created_at_ms: i64,
    pub streaming: bool,
    pub deleted: bool,
    /// File name and MIME type only. Media contents are never accepted here.
    pub attachments: Vec<(String, String)>,
}
impl Incoming {
    pub fn human(id: &str, created_at_ms: i64, text: &str) -> Self {
        Self {
            message_id: id.into(),
            version: 1,
            role: "user".into(),
            actor: Actor::Human,
            text: text.into(),
            created_at_ms,
            streaming: false,
            deleted: false,
            attachments: vec![],
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub seq: i64,
    pub message_id: String,
    pub version: i64,
    pub content_hash: String,
    pub role: String,
    pub actor: Actor,
    pub streaming: bool,
    pub created_at_ms: i64,
    pub redacted_text: String,
    pub attachments_meta_json: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionModelConfig {
    pub backend: CompanionBackend,
    pub model: String,
    pub reasoning_effort: String,
    pub allow_api_key_fallback: bool,
}
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPreset {
    pub backend: CompanionBackend,
    pub model: &'static str,
    pub reasoning_effort: &'static str,
}
impl ModelPreset {
    pub fn config(self) -> CompanionModelConfig {
        CompanionModelConfig {
            backend: self.backend,
            model: self.model.into(),
            reasoning_effort: self.reasoning_effort.into(),
            allow_api_key_fallback: false,
        }
    }
}
pub const PRESETS: [ModelPreset; 5] = [
    ModelPreset {
        backend: CompanionBackend::MuseCode,
        model: "muse-ember-1.1",
        reasoning_effort: "max",
    },
    ModelPreset {
        backend: CompanionBackend::ClaudeCode,
        model: "muse/muse-ember-1.1[1m]",
        reasoning_effort: "max",
    },
    ModelPreset {
        backend: CompanionBackend::ClaudeCode,
        model: "claude-sonnet-5-5",
        reasoning_effort: "high",
    },
    ModelPreset {
        backend: CompanionBackend::ClaudeCode,
        model: "claude-haiku-5-5",
        reasoning_effort: "medium",
    },
    ModelPreset {
        backend: CompanionBackend::ClaudeCode,
        model: "claude-opus-5-5",
        reasoning_effort: "high",
    },
];
impl Default for CompanionModelConfig {
    fn default() -> Self {
        PRESETS[0].config()
    }
}
