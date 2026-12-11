use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use t3_core::SafePathGuard;

use super::parse::system_now_ms;

/// Normalized plan step status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Step completed.
    Completed,
    /// Step currently executing.
    InProgress,
    /// Step waiting to start.
    Pending,
    /// Step cancelled / skipped / failed.
    Cancelled,
}

impl StepStatus {
    /// Returns the wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::InProgress => "in_progress",
            Self::Pending => "pending",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Single step in a task board plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanStep {
    /// Step identifier (e.g. `step-1`).
    pub id: String,
    /// Human-readable step text.
    pub text: String,
    /// Normalized step status.
    pub status: StepStatus,
    /// Optional status note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Optional duration in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Aggregated plan progress metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanProgress {
    /// Completed step count.
    pub completed: usize,
    /// In-progress step count.
    pub in_progress: usize,
    /// Pending or other step count.
    pub pending: usize,
    /// Total step count.
    pub total: usize,
    /// Compact `completed/total` label.
    pub label: String,
    /// Rounded completion percentage (`0..=100`).
    pub percent: u8,
}

/// Subagent status record displayed in the task board snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentSummary {
    /// Subagent child thread ID.
    pub thread_id: String,
    /// Display title.
    pub title: String,
    /// Normalized status.
    pub status: StepStatus,
    /// Raw status from SQLite.
    pub raw_status: String,
    /// Provider instance identifier.
    pub provider_instance_id: String,
    /// Model name if known.
    pub model: String,
    /// Creation timestamp.
    pub created_at: String,
    /// Last update timestamp.
    pub updated_at: String,
    /// Elapsed wall seconds.
    pub elapsed_sec: u64,
}

/// Pinned inode/device identity of a single path segment along an artifact chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactEntityEntry {
    /// Lexical path of this segment.
    pub path: PathBuf,
    /// Device ID.
    pub dev: u64,
    /// Inode number.
    pub ino: u64,
    /// Whether this entry is a directory.
    pub directory: bool,
}

/// Full symlink-free entity chain pinning an artifact from anchor to leaf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactIdentity {
    /// Trusted anchor directory.
    pub anchor: PathBuf,
    /// Scoped root directory (e.g. session or provider root).
    pub root: PathBuf,
    /// Canonical real path of `root`.
    pub real_root: PathBuf,
    /// Ordered entity chain from `anchor` down to the artifact leaf.
    pub entries: Vec<ArtifactEntityEntry>,
}

/// Artifact entry listed in a [`BoardSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardArtifact {
    /// Display filename.
    pub name: String,
    /// Absolute path to the artifact.
    pub path: String,
    /// Optional summary text from `.metadata.json`.
    pub summary: String,
    /// Last modification timestamp.
    pub updated_at: String,
    /// File byte size if regular file.
    pub size_bytes: Option<u64>,
    /// Whether this artifact is a directory.
    pub is_directory: bool,
    /// Lowercased file extension (e.g. `.md`).
    pub ext: String,
    /// Pinned entity chain captured during enumeration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_identity: Option<ArtifactIdentity>,
}

/// Query parameters for [`TaskBoard::board_get`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardQuery {
    /// Optional thread ID (`"__NEW__"` for isolated draft).
    pub thread_id: Option<String>,
    /// Optional absolute project root path.
    pub project_root: Option<String>,
    /// Require strict thread matching without global fallback.
    #[serde(default)]
    pub strict_thread_match: bool,
    /// Disable subagent-inferred fallback steps.
    #[serde(default)]
    pub exclude_subagent_inference: bool,
}

/// Unified task board snapshot returned by `board:get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardSnapshot {
    /// Resolved thread ID.
    pub thread_id: String,
    /// Requested project root.
    pub project_root: String,
    /// Plan or thread title.
    pub title: String,
    /// Plan explanation / background text.
    pub background: String,
    /// Normalized plan steps.
    pub steps: Vec<PlanStep>,
    /// Optional raw Markdown plan text.
    pub plan_markdown: String,
    /// Optional native plan status.
    pub plan_status: String,
    /// Optional plan read error code.
    pub plan_read_error: String,
    /// Whether progress steps are known (`!steps.is_empty()`).
    pub progress_known: bool,
    /// Optional reason when no steps are present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty_plan_reason: Option<String>,
    /// Observed subagents for this thread.
    pub subagents: Vec<SubagentSummary>,
    /// Scoped artifacts discovered for this thread.
    pub artifacts: Vec<BoardArtifact>,
    /// Optional scope verification error (`"mismatch"` or `"unknown"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_scope_error: Option<String>,
    /// Winning plan source (`"hub-mcp"`, `"t3-native"`, `"agy-brain"`, `"subagents-inferred"`).
    pub source: String,
    /// Canonical SHA-256 revision of the Hub plan scope (or `""`).
    pub plan_revision: String,
    /// Aggregated progress summary.
    pub progress: PlanProgress,
    /// Last updated ISO-8601 UTC timestamp.
    pub updated_at: String,
}

/// Input step accepted by [`TaskBoard::board_update`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanStepInput {
    /// Optional explicit step ID.
    pub id: Option<String>,
    /// Step text.
    pub text: String,
    /// Status string (normalized via [`normalize_step_status`]).
    pub status: String,
    /// Optional note.
    pub note: Option<String>,
    /// Optional duration in milliseconds.
    pub duration_ms: Option<u64>,
}

/// Request payload for [`TaskBoard::board_update`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardUpdateRequest {
    /// Optional thread ID.
    pub thread_id: Option<String>,
    /// Optional absolute project root.
    pub project_root: Option<String>,
    /// Optional plan title.
    pub title: Option<String>,
    /// Optional plan background.
    pub background: Option<String>,
    /// Steps to save.
    pub steps: Vec<PlanStepInput>,
    /// Optional CAS expected revision (`""` asserts no existing manual plan).
    pub expected_revision: Option<String>,
    /// Optional CAS expected `updatedAt` timestamp.
    pub expected_updated_at: Option<String>,
}

/// Result returned by [`TaskBoard::board_update`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardUpdateResult {
    /// Thread ID stored in the plan record.
    pub thread_id: String,
    /// Project root stored in the plan record.
    pub project_root: String,
    /// Plan title.
    pub title: String,
    /// Plan background.
    pub background: String,
    /// Saved steps.
    pub steps: Vec<PlanStep>,
    /// Updated ISO-8601 UTC timestamp.
    pub updated_at: String,
    /// New canonical SHA-256 `planRevision`.
    pub plan_revision: String,
}

/// Request payload for [`TaskBoard::board_clear`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardClearRequest {
    /// Optional thread ID.
    pub thread_id: Option<String>,
    /// Optional absolute project root.
    pub project_root: Option<String>,
    /// Optional CAS expected revision.
    pub expected_revision: Option<String>,
    /// Optional CAS expected `updatedAt` timestamp.
    pub expected_updated_at: Option<String>,
}

/// Result returned by [`TaskBoard::board_clear`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardClearResult {
    /// Number of deleted plan files.
    pub deleted: usize,
}

/// Result of [`TaskBoard::verify_artifact_scope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactScopeResult {
    /// Whether ownership was verified.
    pub ok: bool,
    /// Reason when not verified (`"unknown"` or `"mismatch"`).
    pub reason: Option<&'static str>,
}

/// Configuration for [`TaskBoard`].
#[derive(Clone)]
pub struct TaskBoardConfig {
    /// Home directory root used for anchoring and default paths.
    pub home_dir: PathBuf,
    /// Directory storing Hub JSON plans (`~/.t3/hub/task-plans`).
    pub hub_plans_dir: PathBuf,
    /// Optional path to T3 `statev2.sqlite`.
    pub t3_db_path: PathBuf,
    /// Antigravity brain root directories.
    pub agy_brain_dirs: Vec<PathBuf>,
    /// Injectable wall-clock returning epoch milliseconds.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl std::fmt::Debug for TaskBoardConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskBoardConfig")
            .field("home_dir", &self.home_dir)
            .field("hub_plans_dir", &self.hub_plans_dir)
            .field("t3_db_path", &self.t3_db_path)
            .field("agy_brain_dirs", &self.agy_brain_dirs)
            .finish()
    }
}

impl TaskBoardConfig {
    /// Creates a config rooted under `home_dir` using standard T3 Hub subdirectories.
    #[must_use]
    pub fn with_home_dir(home_dir: impl AsRef<Path>) -> Self {
        let home = home_dir.as_ref().to_path_buf();
        Self {
            hub_plans_dir: home.join(".t3").join("hub").join("task-plans"),
            t3_db_path: home.join(".t3").join("userdata").join("statev2.sqlite"),
            agy_brain_dirs: default_agy_brain_roots(&home),
            home_dir: home,
            clock: Arc::new(system_now_ms),
        }
    }
}

fn default_agy_brain_roots(home_dir: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let Ok(home_guard) = SafePathGuard::new(home_dir) else {
        return roots;
    };
    let acp_rel = PathBuf::from(".t3")
        .join("userdata")
        .join("providers")
        .join("antigravity");
    if verify_dir_in_guard(&home_guard, &acp_rel) {
        let acp_base = home_dir.join(&acp_rel);
        if let Ok(entries) = fs::read_dir(&acp_base) {
            for entry in entries.flatten() {
                if entry
                    .file_type()
                    .is_ok_and(|ft| !ft.is_symlink() && ft.is_dir())
                {
                    let brain_rel = acp_rel
                        .join(entry.file_name())
                        .join("antigravity-acp")
                        .join("brain");
                    if verify_dir_in_guard(&home_guard, &brain_rel) {
                        roots.push(home_dir.join(brain_rel));
                    }
                }
            }
        }
    }
    let gemini_rel = PathBuf::from(".gemini").join("antigravity").join("brain");
    if verify_dir_in_guard(&home_guard, &gemini_rel) {
        roots.push(home_dir.join(gemini_rel));
    }
    roots
}

pub(super) fn verify_dir_in_guard(guard: &SafePathGuard, rel: &Path) -> bool {
    #[cfg(unix)]
    {
        guard.open_verified_dir(rel, false).is_ok()
    }
    #[cfg(not(unix))]
    {
        guard
            .assert_no_symlink_segments(rel, false)
            .ok()
            .and_then(|p| fs::symlink_metadata(p).ok())
            .is_some_and(|m| !m.file_type().is_symlink() && m.is_dir())
    }
}

#[derive(Debug, Clone)]
pub(super) struct LoadedHubPlan {
    pub(super) file_name: String,
    pub(super) data: Value,
    pub(super) thread_id: String,
    pub(super) project_root: String,
    pub(super) updated_at: String,
}

#[derive(Debug, Clone)]
pub(super) struct PlanCandidate {
    pub(super) steps: Vec<PlanStep>,
    pub(super) title: String,
    pub(super) background: String,
    pub(super) plan_markdown: String,
    pub(super) plan_status: String,
    pub(super) plan_read_error: String,
    pub(super) updated_at: String,
    pub(super) source: String,
    pub(super) plan_revision: String,
    pub(super) cleared: bool,
    pub(super) artifacts: Vec<BoardArtifact>,
}

impl PlanCandidate {
    pub(super) fn freshness_score(&self) -> Option<i64> {
        let has_content = self.cleared
            || !self.steps.is_empty()
            || !self.plan_markdown.trim().is_empty()
            || !self.plan_read_error.is_empty();
        if !has_content {
            return None;
        }
        Some(crate::parse_iso_utc_ms(&self.updated_at).unwrap_or(0))
    }
}

/// Supported artifact access operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArtifactOperation {
    /// Preview Markdown or reveal/degrade non-Markdown.
    Open,
    /// Preview Markdown strictly (`<= 256 KiB`, `.md` only).
    Preview,
    /// Reveal in Finder/file manager.
    Reveal,
    /// Reveal folder.
    Folder,
    /// Open with default app, degrading executables to `safe-degraded`.
    OpenDefault,
    /// List trusted applications able to open the artifact.
    ListApps,
    /// Open with an explicit trusted `.app` bundle.
    OpenWith,
}

/// Request for [`ArtifactAccessService::read_artifact`] / [`ArtifactAccessService::preview_artifact`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactAccessRequest {
    /// Absolute path to the target artifact.
    pub path: String,
    /// Active project root.
    pub project_root: String,
    /// Active thread ID (rejects empty and `"__NEW__"`).
    pub thread_id: String,
    /// Operation to perform.
    pub operation: ArtifactOperation,
}

/// Structured response for artifact access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactAccessResponse {
    /// Always `true` on success.
    pub ok: bool,
    /// Result kind: `"markdown"`, `"safe-degraded"`, `"revealed"`, or `"opened"`.
    pub kind: String,
    /// Absolute path of the accessed artifact.
    pub path: String,
    /// Basename of the artifact.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// UTF-8 Markdown content when `kind == "markdown"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Optional degradation reason (`"executable_guard"` or `"directory"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional safe handler name (`"TextEdit"` or `"Finder"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened_with: Option<String>,
    /// Verified `.app` bundle path when `kind == "opened-with"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_path: Option<String>,
    /// Verified `.app` display name when `kind == "opened-with"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
}
