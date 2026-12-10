//! Task board engine (header plan ring) and zero-trust artifact safe access.
//!
//! Aligned with `src/hub-task-board.cjs` and `src/hub-artifact-access.cjs`:
//! - `board_get`, `board_update` (canonical SHA-256 `planRevision`, `PLAN_CONFLICT`
//!   CAS check, `FlockGuard` write serialization, `SafePathGuard::atomic_write_0600`),
//!   and `board_clear`.
//! - `read_artifact` / `preview_artifact` with strict root containment, non-symlink
//!   and `(dev, ino)` entity pinning, `<= 256 KiB` Markdown preview, and safe
//!   degradation (`safe-degraded`) for executable files.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use regex::Regex;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::OnceLock;
use t3_core::{
    FlockGuard, SafePathGuard, T3Error, T3Result, canonical_project_path, sha256_hex, slugify,
};

/// Maximum Markdown artifact preview size (256 KiB).
pub const MAX_ARTIFACT_PREVIEW_BYTES: u64 = 256 * 1024;
/// Maximum Antigravity brain plan file size (512 KiB).
pub const MAX_AGY_PLAN_BYTES: u64 = 512 * 1024;
/// Unified maximum size for Hub plan JSON files (1 MiB) enforced on both write and read.
pub const MAX_PLAN_BYTES: usize = 1024 * 1024;
/// Shared `flock` lock filename under `<taskPlansDir>` exported for `t3-cli` parity.
pub const TASK_BOARD_LOCK_FILE: &str = ".task-board.lock";
/// Error code prefix returned when CAS `expectedRevision` / `expectedUpdatedAt` fails.
pub const PLAN_CONFLICT_CODE: &str = "PLAN_CONFLICT";

const PLAN_LOCK_DEFAULT_TIMEOUT_MS: u64 = 5_000;

/// Returns the Node-compatible per-scope SQLite lock filename matching
/// `withPlansLock` in `src/hub-task-board.cjs:103`.
#[must_use]
pub fn plan_write_lock_sqlite_name(plan_key: &str) -> String {
    format!(
        ".plan-write-lock.{}.sqlite",
        sha256_hex(plan_key.as_bytes())
    )
}

/// RAII guard holding BOTH the shared Rust `FlockGuard` ([`TASK_BOARD_LOCK_FILE`])
/// and the Node-compatible SQLite `BEGIN IMMEDIATE` write lock
/// (`.plan-write-lock.<sha256(key)>.sqlite` from `src/hub-task-board.cjs:94`).
pub struct TaskBoardLockGuard {
    sqlite_conn: Option<Connection>,
    _flock: FlockGuard,
}

impl Drop for TaskBoardLockGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.sqlite_conn.take() {
            let _ = conn.execute_batch("ROLLBACK");
        }
    }
}

/// Acquires cross-process serialization for task board plan mutations under `plans_guard`:
/// 1. Exclusive `FlockGuard` on [`TASK_BOARD_LOCK_FILE`] (shared with `t3-cli`).
/// 2. SQLite `BEGIN IMMEDIATE` transaction on `.plan-write-lock.<sha256(plan_key)>.sqlite`
///    (shared with Node `src/hub-task-board.cjs:94`).
pub fn acquire_task_board_lock(
    plans_guard: &SafePathGuard,
    plan_key: &str,
) -> T3Result<TaskBoardLockGuard> {
    acquire_task_board_lock_with_timeout(
        plans_guard,
        plan_key,
        Duration::from_millis(PLAN_LOCK_DEFAULT_TIMEOUT_MS),
    )
}

fn acquire_task_board_lock_with_timeout(
    plans_guard: &SafePathGuard,
    plan_key: &str,
    timeout: Duration,
) -> T3Result<TaskBoardLockGuard> {
    let flock = FlockGuard::lock_exclusive_in_guard(plans_guard, Path::new(TASK_BOARD_LOCK_FILE))?;
    let sqlite_name = plan_write_lock_sqlite_name(plan_key);
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let rel_name = format!("{sqlite_name}{suffix}");
        let entry_path = plans_guard.assert_no_symlink_segments(Path::new(&rel_name), true)?;
        match fs::symlink_metadata(&entry_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(T3Error::SymlinkEscape { path: entry_path });
                }
                if !meta.is_file() {
                    return Err(T3Error::InvalidProjectScope(format!(
                        "unsafe plan lock path: {}",
                        entry_path.display()
                    )));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(T3Error::Io(e)),
        }
    }

    let sqlite_path = plans_guard.anchor().join(&sqlite_name);
    let conn = Connection::open_with_flags(
        &sqlite_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| T3Error::Sqlite(format!("failed to open plan lock db: {e}")))?;
    conn.busy_timeout(timeout)
        .map_err(|e| T3Error::Sqlite(format!("failed to configure plan lock busy_timeout: {e}")))?;
    if let Err(err) = conn.execute_batch("BEGIN IMMEDIATE") {
        let is_busy = matches!(
            err.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        ) || err.to_string().to_ascii_lowercase().contains("locked");
        if is_busy {
            return Err(T3Error::LockBusy { path: sqlite_path });
        }
        return Err(T3Error::Sqlite(format!(
            "failed to acquire plan lock transaction: {err}"
        )));
    }
    Ok(TaskBoardLockGuard {
        sqlite_conn: Some(conn),
        _flock: flock,
    })
}

const DANGEROUS_EXEC_EXTS: &[&str] = &[
    ".app",
    ".command",
    ".sh",
    ".bash",
    ".zsh",
    ".ksh",
    ".csh",
    ".pkg",
    ".dmg",
    ".mpkg",
    ".tool",
    ".workflow",
    ".scpt",
    ".applescript",
    ".action",
    ".jar",
    ".exe",
    ".bat",
    ".cmd",
    ".msi",
];

const SAFE_DOC_EXTS: &[&str] = &[
    ".md",
    ".markdown",
    ".txt",
    ".json",
    ".yaml",
    ".yml",
    ".toml",
    ".xml",
    ".csv",
    ".tsv",
    ".html",
    ".htm",
    ".css",
    ".js",
    ".ts",
    ".jsx",
    ".tsx",
    ".py",
    ".rb",
    ".go",
    ".rs",
    ".java",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".webp",
    ".svg",
    ".pdf",
    ".docx",
    ".xlsx",
    ".pptx",
    ".rtf",
];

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

/// Normalizes free-form step status aliases to a canonical [`StepStatus`].
#[must_use]
pub fn normalize_step_status(raw: &str) -> StepStatus {
    match raw.trim().to_lowercase().as_str() {
        "done" | "complete" | "completed" | "finish" | "finished" | "✓" | "✔" | "x" | "checked" => {
            StepStatus::Completed
        }
        "running" | "active" | "in_progress" | "in-progress" | "inprogress" | "current" | "◉"
        | "/" | "~" | "进行中" | "working" | "started" => StepStatus::InProgress,
        "cancelled" | "canceled" | "cancel" | "skipped" | "skip" | "failed" | "error" => {
            StepStatus::Cancelled
        }
        _ => StepStatus::Pending,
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

/// Computes [`PlanProgress`] matching `computeProgress` in `src/hub-task-board.cjs`.
#[must_use]
pub fn compute_progress(steps: &[PlanStep]) -> PlanProgress {
    let mut completed = 0usize;
    let mut in_progress = 0usize;
    let mut pending = 0usize;
    for step in steps {
        match step.status {
            StepStatus::Completed => completed += 1,
            StepStatus::InProgress => in_progress += 1,
            StepStatus::Pending | StepStatus::Cancelled => pending += 1,
        }
    }
    let total = steps.len();
    let percent = if total > 0 {
        let pct = ((completed as f64 / total as f64) * 100.0).round();
        pct.clamp(0.0, 100.0) as u8
    } else {
        0
    };
    PlanProgress {
        completed,
        in_progress,
        pending,
        total,
        label: format!("{completed}/{total}"),
        percent,
    }
}

/// Parses an Antigravity `task.md` checklist into normalized [`PlanStep`] entries.
#[must_use]
pub fn parse_task_md(text: &str) -> Vec<PlanStep> {
    static TASK_LINE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = TASK_LINE_RE
        .get_or_init(|| Regex::new(r"^\s*-\s*\[([ xX/~])\]\s*(.+?)\s*$").ok())
        .as_ref()
    else {
        return Vec::new();
    };

    let mut steps = Vec::new();
    for line in text.lines() {
        let Some(caps) = re.captures(line) else {
            continue;
        };
        let mark = caps.get(1).map(|m| m.as_str()).unwrap_or(" ");
        let label = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
        if label.is_empty() {
            continue;
        }
        let mut status = match mark {
            "x" | "X" => StepStatus::Completed,
            "/" | "~" => StepStatus::InProgress,
            _ => StepStatus::Pending,
        };
        if status == StepStatus::Pending && label.contains("进行中") {
            status = StepStatus::InProgress;
        }
        let idx = steps.len() + 1;
        steps.push(PlanStep {
            id: format!("step-{idx}"),
            text: label.to_owned(),
            status,
            note: None,
            duration_ms: None,
        });
    }
    steps
}

/// Canonicalizes a JSON value recursively by sorting all object keys.
fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Computes the canonical SHA-256 hex revision of a single plan record JSON value.
#[must_use]
pub fn plan_record_revision(record: &Value) -> String {
    let canonical = canonicalize_json(record);
    let encoded = serde_json::to_string(&canonical).unwrap_or_default();
    sha256_hex(encoded.as_bytes())
}

/// Computes the scope-wide canonical SHA-256 revision across matched plan files.
///
/// Matches `planRevision` in `src/hub-task-board.cjs` (returns `""` for empty slice).
#[must_use]
pub fn plan_revision(plans: &[(String, Value)]) -> String {
    if plans.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = plans
        .iter()
        .map(|(file_name, data)| (file_name.clone(), plan_record_revision(data)))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let arr: Vec<Value> = pairs
        .into_iter()
        .map(|(name, rev)| Value::Array(vec![Value::String(name), Value::String(rev)]))
        .collect();
    let encoded = serde_json::to_string(&Value::Array(arr)).unwrap_or_default();
    sha256_hex(encoded.as_bytes())
}

/// Returns `true` if `err` represents a `PLAN_CONFLICT` optimistic concurrency failure.
#[must_use]
pub fn is_plan_conflict(err: &T3Error) -> bool {
    matches!(err, T3Error::Protocol(msg) if msg.starts_with(PLAN_CONFLICT_CODE))
}

fn plan_conflict_error() -> T3Error {
    T3Error::Protocol(format!(
        "{PLAN_CONFLICT_CODE}: 计划已被其他窗口更新，请刷新后重试"
    ))
}

/// Validates `thread_id` and `project_root` inputs matching `validatePlanInput`.
pub fn validate_plan_input(thread_id: Option<&str>, project_root: Option<&str>) -> T3Result<()> {
    if let Some(tid) = thread_id {
        let mut chars = tid.chars();
        let first_ok = chars
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let mut rest_count = 0usize;
        let mut rest_ok = true;
        for c in chars {
            rest_count += 1;
            if rest_count > 240
                || !(c.is_alphanumeric() || matches!(c, '.' | '_' | ':' | '%' | '-'))
            {
                rest_ok = false;
                break;
            }
        }
        if !first_ok
            || !rest_ok
            || tid.contains("..")
            || tid.contains('/')
            || tid.contains('\\')
            || tid.bytes().any(|b| b <= 0x1F || b == 0x7F)
        {
            return Err(T3Error::InvalidProjectScope(format!(
                "invalid thread id: {tid}"
            )));
        }
    }
    if let Some(root) = project_root {
        let p = Path::new(root);
        if !p.is_absolute()
            || root.contains('\0')
            || root.contains('\\')
            || p.components()
                .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
        {
            return Err(T3Error::InvalidProjectScope(format!(
                "invalid projectRoot: {root}"
            )));
        }
    }
    Ok(())
}

/// Computes the deterministic filename stem for a `(thread_id, project_root)` plan scope.
///
/// Mirrors `planFileKey` in `src/hub-task-board.cjs`.
pub fn plan_file_key(thread_id: Option<&str>, project_root: Option<&str>) -> T3Result<String> {
    validate_plan_input(thread_id, project_root)?;
    let tid = thread_id.unwrap_or("");
    let canonical_root = match project_root {
        Some(r) if !r.is_empty() => canonical_project_path(Path::new(r))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| r.to_owned()),
        _ => String::new(),
    };

    if tid == "__NEW__" {
        let scope = if canonical_root.is_empty() {
            tid.to_owned()
        } else {
            format!("{tid}::{canonical_root}")
        };
        return Ok(format!("t-NEW.{}", sha256_hex(scope.as_bytes())));
    }
    if !tid.is_empty() && !canonical_root.is_empty() {
        let combined = format!("{tid}::{canonical_root}");
        return Ok(format!("t-p.{}", sha256_hex(combined.as_bytes())));
    }
    if !tid.is_empty() {
        let slug = slugify(tid);
        if slug == tid {
            return Ok(format!("t-{slug}"));
        }
        return Ok(format!("t-.{}", sha256_hex(tid.as_bytes())));
    }
    if !canonical_root.is_empty() {
        return Ok(format!("p-{}", sha256_hex(canonical_root.as_bytes())));
    }
    Ok("default".to_owned())
}

fn same_project(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let ca = canonical_project_path(Path::new(a)).unwrap_or_else(|_| PathBuf::from(a));
    let cb = canonical_project_path(Path::new(b)).unwrap_or_else(|_| PathBuf::from(b));
    ca == cb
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

fn verify_dir_in_guard(guard: &SafePathGuard, rel: &Path) -> bool {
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
struct LoadedHubPlan {
    file_name: String,
    data: Value,
    thread_id: String,
    project_root: String,
    updated_at: String,
}

#[derive(Debug, Clone)]
struct PlanCandidate {
    steps: Vec<PlanStep>,
    title: String,
    background: String,
    plan_markdown: String,
    plan_status: String,
    plan_read_error: String,
    updated_at: String,
    source: String,
    plan_revision: String,
    cleared: bool,
    artifacts: Vec<BoardArtifact>,
}

impl PlanCandidate {
    fn freshness_score(&self) -> Option<i64> {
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

/// Control-plane Task Board service (`board:get`, `board:update`, `board:clear`).
#[derive(Debug, Clone)]
pub struct TaskBoard {
    config: TaskBoardConfig,
}

impl TaskBoard {
    /// Creates a new [`TaskBoard`] from the given configuration.
    #[must_use]
    pub fn new(config: TaskBoardConfig) -> Self {
        Self { config }
    }

    /// Returns a reference to the board configuration.
    #[must_use]
    pub fn config(&self) -> &TaskBoardConfig {
        &self.config
    }

    fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    fn ensure_plans_guard(&self, create: bool) -> T3Result<SafePathGuard> {
        let dir = &self.config.hub_plans_dir;
        if create && !dir.exists() {
            fs::create_dir_all(dir)?;
        }
        if dir.exists() {
            let meta = fs::symlink_metadata(dir)?;
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape { path: dir.clone() });
            }
            SafePathGuard::new(dir)
        } else {
            // Ensure parent exists or return empty guard error handled by caller.
            Err(T3Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "plans store does not exist",
            )))
        }
    }

    fn list_hub_plans(&self, guard: &SafePathGuard) -> T3Result<Vec<LoadedHubPlan>> {
        let mut out = Vec::new();
        let entries = fs::read_dir(guard.anchor())?;
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !is_valid_plan_filename(&file_name) {
                continue;
            }
            let Ok(bytes) =
                guard.read_regular_limited(Path::new(&file_name), MAX_PLAN_BYTES as u64)
            else {
                continue;
            };
            let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if !data.get("steps").is_some_and(Value::is_array) {
                continue;
            }
            let thread_id = data
                .get("threadId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let project_root = data
                .get("projectRoot")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let updated_at = data
                .get("updatedAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            out.push(LoadedHubPlan {
                file_name,
                data,
                thread_id,
                project_root,
                updated_at,
            });
        }
        Ok(out)
    }

    fn match_hub_plans<'a>(
        plans: &'a [LoadedHubPlan],
        thread_id: Option<&str>,
        project_root: Option<&str>,
    ) -> Vec<&'a LoadedHubPlan> {
        let tid = thread_id.unwrap_or("");
        let root = project_root.unwrap_or("");
        if !tid.is_empty() {
            if tid == "__NEW__" {
                plans
                    .iter()
                    .filter(|p| {
                        p.thread_id == tid
                            && if !root.is_empty() {
                                same_project(&p.project_root, root)
                            } else {
                                p.project_root.is_empty()
                            }
                    })
                    .collect()
            } else {
                plans
                    .iter()
                    .filter(|p| {
                        p.thread_id == tid
                            && if !root.is_empty() {
                                !p.project_root.is_empty() && same_project(&p.project_root, root)
                            } else {
                                p.project_root.is_empty()
                            }
                    })
                    .collect()
            }
        } else if !root.is_empty() {
            plans
                .iter()
                .filter(|p| same_project(&p.project_root, root) && p.thread_id.is_empty())
                .collect()
        } else {
            plans.iter().collect()
        }
    }

    fn build_hub_candidate(
        matched: &[&LoadedHubPlan],
        thread_id: Option<&str>,
        project_root: Option<&str>,
    ) -> Option<PlanCandidate> {
        if matched.is_empty() {
            return None;
        }
        let mut sorted: Vec<&LoadedHubPlan> = matched.to_vec();
        sorted.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.file_name.cmp(&b.file_name))
        });
        let best = sorted[0];
        let scoped: Vec<&LoadedHubPlan> = if thread_id.is_some_and(|t| !t.is_empty())
            || project_root.is_some_and(|r| !r.is_empty())
        {
            sorted
        } else {
            let best_tid = (!best.thread_id.is_empty()).then_some(best.thread_id.as_str());
            let best_root = (!best.project_root.is_empty()).then_some(best.project_root.as_str());
            sorted
                .into_iter()
                .filter(|p| {
                    let t_ok = match best_tid {
                        Some(t) => p.thread_id == t,
                        None => p.thread_id.is_empty(),
                    };
                    let r_ok = match best_root {
                        Some(r) => same_project(&p.project_root, r),
                        None => p.project_root.is_empty(),
                    };
                    t_ok && r_ok
                })
                .collect()
        };

        let rev_pairs: Vec<(String, Value)> = scoped
            .iter()
            .map(|p| (p.file_name.clone(), p.data.clone()))
            .collect();
        let rev = plan_revision(&rev_pairs);

        let steps = best
            .data
            .get("steps")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .map(|(i, s)| PlanStep {
                        id: s
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|v| !v.is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| format!("step-{}", i + 1)),
                        text: s
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        status: normalize_step_status(
                            s.get("status").and_then(Value::as_str).unwrap_or("pending"),
                        ),
                        note: s
                            .get("note")
                            .and_then(Value::as_str)
                            .filter(|v| !v.trim().is_empty())
                            .map(ToOwned::to_owned),
                        duration_ms: s.get("durationMs").and_then(Value::as_u64),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let title = best
            .data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let background = best
            .data
            .get("background")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .or_else(|| best.data.get("title").and_then(Value::as_str))
            .unwrap_or("")
            .to_owned();

        Some(PlanCandidate {
            steps,
            title,
            background,
            plan_markdown: String::new(),
            plan_status: String::new(),
            plan_read_error: String::new(),
            updated_at: best.updated_at.clone(),
            source: "hub-mcp".to_owned(),
            plan_revision: rev,
            cleared: false,
            artifacts: Vec::new(),
        })
    }

    fn read_hub_candidate(
        &self,
        thread_id: Option<&str>,
        project_root: Option<&str>,
    ) -> T3Result<Option<PlanCandidate>> {
        let guard = match self.ensure_plans_guard(false) {
            Ok(g) => g,
            Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let plans = self.list_hub_plans(&guard)?;
        let matched = Self::match_hub_plans(&plans, thread_id, project_root);
        Ok(Self::build_hub_candidate(&matched, thread_id, project_root))
    }

    fn open_t3_db_readonly(&self) -> Option<Connection> {
        if !self.config.t3_db_path.is_file() {
            return None;
        }
        Connection::open_with_flags(
            &self.config.t3_db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()
    }

    /// Verifies that `thread_id` belongs to `project_root` in T3 `statev2.sqlite`.
    #[must_use]
    pub fn verify_artifact_scope(
        &self,
        project_root: &str,
        thread_id: &str,
    ) -> ArtifactScopeResult {
        if thread_id.is_empty()
            || thread_id == "__NEW__"
            || project_root.is_empty()
            || !Path::new(project_root).is_absolute()
        {
            return ArtifactScopeResult {
                ok: false,
                reason: Some("unknown"),
            };
        }
        let Some(conn) = self.open_t3_db_readonly() else {
            return ArtifactScopeResult {
                ok: false,
                reason: Some("unknown"),
            };
        };
        let Some(bound) = lookup_thread_workspace_root(&conn, thread_id) else {
            return ArtifactScopeResult {
                ok: false,
                reason: Some("unknown"),
            };
        };
        if same_project(&bound, project_root) {
            ArtifactScopeResult {
                ok: true,
                reason: None,
            }
        } else {
            ArtifactScopeResult {
                ok: false,
                reason: Some("mismatch"),
            }
        }
    }

    /// Reads the unified task board snapshot (`board:get`).
    pub fn board_get(&self, query: &BoardQuery) -> T3Result<BoardSnapshot> {
        validate_plan_input(query.thread_id.as_deref(), query.project_root.as_deref())?;
        let requested_tid = query.thread_id.as_deref().unwrap_or("");
        let requested_root = query.project_root.as_deref().unwrap_or("");
        let is_new_draft = requested_tid == "__NEW__";
        let treat_as_new = is_new_draft || (query.strict_thread_match && requested_tid.is_empty());
        let project_only = !requested_root.is_empty() && requested_tid.is_empty();
        let now_iso = crate::format_iso_utc(self.now_ms());

        if treat_as_new {
            let hub = self.read_hub_candidate(
                Some("__NEW__"),
                (!requested_root.is_empty()).then_some(requested_root),
            )?;
            let steps = hub.as_ref().map(|h| h.steps.clone()).unwrap_or_default();
            let progress = compute_progress(&steps);
            let progress_known = !steps.is_empty();
            return Ok(BoardSnapshot {
                thread_id: "__NEW__".to_owned(),
                project_root: requested_root.to_owned(),
                title: String::new(),
                background: hub
                    .as_ref()
                    .map(|h| h.background.clone())
                    .unwrap_or_default(),
                steps,
                plan_markdown: String::new(),
                plan_status: String::new(),
                plan_read_error: String::new(),
                progress_known,
                empty_plan_reason: (!progress_known).then(|| "no_explicit_plan".to_owned()),
                subagents: Vec::new(),
                artifacts: Vec::new(),
                artifact_scope_error: None,
                source: hub
                    .as_ref()
                    .map(|h| h.source.clone())
                    .unwrap_or_else(|| "t3-native".to_owned()),
                plan_revision: hub
                    .as_ref()
                    .map(|h| h.plan_revision.clone())
                    .unwrap_or_default(),
                progress,
                updated_at: hub
                    .as_ref()
                    .filter(|h| !h.updated_at.is_empty())
                    .map(|h| h.updated_at.clone())
                    .unwrap_or(now_iso),
            });
        }

        let db = if project_only {
            None
        } else {
            self.open_t3_db_readonly()
        };

        // Scoped native reads require proven ownership in statev2.sqlite.
        if !requested_tid.is_empty() && !requested_root.is_empty() {
            let bound = db
                .as_ref()
                .and_then(|conn| lookup_thread_workspace_root(conn, requested_tid));
            let matches_project = bound
                .as_deref()
                .is_some_and(|b| !b.trim().is_empty() && same_project(b, requested_root));
            if !matches_project {
                let scoped_hub =
                    self.read_hub_candidate(Some(requested_tid), Some(requested_root))?;
                let steps = scoped_hub
                    .as_ref()
                    .map(|h| h.steps.clone())
                    .unwrap_or_default();
                let progress = compute_progress(&steps);
                let progress_known = !steps.is_empty();
                return Ok(BoardSnapshot {
                    thread_id: String::new(),
                    project_root: requested_root.to_owned(),
                    title: String::new(),
                    background: scoped_hub
                        .as_ref()
                        .map(|h| h.background.clone())
                        .unwrap_or_default(),
                    steps,
                    plan_markdown: String::new(),
                    plan_status: String::new(),
                    plan_read_error: String::new(),
                    progress_known,
                    empty_plan_reason: (!progress_known).then(|| "scope_unverified".to_owned()),
                    subagents: Vec::new(),
                    artifacts: Vec::new(),
                    artifact_scope_error: Some(if bound.is_some() {
                        "mismatch".to_owned()
                    } else {
                        "unknown".to_owned()
                    }),
                    source: scoped_hub
                        .as_ref()
                        .map(|h| h.source.clone())
                        .unwrap_or_else(|| "t3-native".to_owned()),
                    plan_revision: scoped_hub
                        .as_ref()
                        .map(|h| h.plan_revision.clone())
                        .unwrap_or_default(),
                    progress,
                    updated_at: scoped_hub
                        .as_ref()
                        .filter(|h| !h.updated_at.is_empty())
                        .map(|h| h.updated_at.clone())
                        .unwrap_or(now_iso),
                });
            }
        }

        let (resolved_tid, resolved_title) = if let Some(conn) = db.as_ref() {
            resolve_current_thread(conn, requested_tid, requested_root)
        } else {
            (requested_tid.to_owned(), String::new())
        };
        let tid = if !resolved_tid.is_empty() {
            resolved_tid
        } else {
            requested_tid.to_owned()
        };

        let mut t3_plan: Option<PlanCandidate> = None;
        let mut subagents: Vec<SubagentSummary> = Vec::new();
        let mut candidate_ids: Vec<String> = Vec::new();
        if let Some(conn) = db.as_ref()
            && !tid.is_empty()
        {
            t3_plan = read_t3_native_plan(
                conn,
                &tid,
                (!requested_root.is_empty()).then_some(requested_root),
            );
            subagents = read_t3_subagents(conn, &tid, self.now_ms());
            candidate_ids = read_thread_native_ids(conn, &tid);
        } else if !tid.is_empty() {
            candidate_ids.push(tid.clone());
        }
        if !tid.is_empty() && !candidate_ids.iter().any(|id| id == &tid) {
            candidate_ids.push(tid.clone());
        }

        let scope_tid = if !requested_tid.is_empty() {
            requested_tid
        } else {
            tid.as_str()
        };
        let artifact_scope = self.verify_artifact_scope(requested_root, scope_tid);
        let agy = if artifact_scope.ok {
            read_agy_brain(
                &self.config.agy_brain_dirs,
                &candidate_ids,
                &self.config.home_dir,
            )
        } else {
            None
        };

        let hub_tid = if !tid.is_empty() {
            Some(tid.as_str())
        } else if !requested_tid.is_empty() {
            Some(requested_tid)
        } else {
            None
        };
        let hub_root = (!requested_root.is_empty()).then_some(requested_root);
        let hub = self.read_hub_candidate(hub_tid, hub_root)?;
        let hub_rev = hub
            .as_ref()
            .map(|h| h.plan_revision.clone())
            .unwrap_or_default();

        let artifacts = agy
            .as_ref()
            .map(|a| a.artifacts.clone())
            .unwrap_or_default();

        let mut candidates: Vec<PlanCandidate> = [hub, t3_plan, agy]
            .into_iter()
            .flatten()
            .filter(|c| c.freshness_score().is_some())
            .collect();
        candidates.sort_by(|a, b| {
            b.freshness_score()
                .unwrap_or(i64::MIN)
                .cmp(&a.freshness_score().unwrap_or(i64::MIN))
                .then_with(|| b.cleared.cmp(&a.cleared))
        });

        let has_explicit_candidate = !candidates.is_empty();
        let winner = if let Some(first) = candidates.into_iter().next() {
            first
        } else if !subagents.is_empty() && !query.exclude_subagent_inference {
            infer_steps_from_subagents(&subagents)
        } else {
            PlanCandidate {
                steps: Vec::new(),
                title: String::new(),
                background: String::new(),
                plan_markdown: String::new(),
                plan_status: String::new(),
                plan_read_error: String::new(),
                updated_at: String::new(),
                source: "t3-native".to_owned(),
                plan_revision: String::new(),
                cleared: false,
                artifacts: Vec::new(),
            }
        };

        let progress = compute_progress(&winner.steps);
        let progress_known = !winner.steps.is_empty();
        let empty_plan_reason = if !has_explicit_candidate || winner.cleared {
            Some("no_explicit_plan".to_owned())
        } else {
            None
        };
        let artifact_scope_error = if !artifact_scope.ok && !candidate_ids.is_empty() {
            artifact_scope.reason.map(ToOwned::to_owned)
        } else {
            None
        };

        Ok(BoardSnapshot {
            thread_id: tid,
            project_root: requested_root.to_owned(),
            title: if winner.cleared || winner.title.is_empty() {
                resolved_title
            } else {
                winner.title
            },
            background: if winner.cleared {
                String::new()
            } else {
                winner.background
            },
            steps: winner.steps,
            plan_markdown: winner.plan_markdown,
            plan_status: winner.plan_status,
            plan_read_error: winner.plan_read_error,
            progress_known,
            empty_plan_reason,
            subagents,
            artifacts,
            artifact_scope_error,
            source: winner.source,
            plan_revision: hub_rev,
            progress,
            updated_at: if winner.updated_at.is_empty() {
                now_iso
            } else {
                winner.updated_at
            },
        })
    }

    /// Atomically updates a Hub plan with `FlockGuard` serialization and CAS `PLAN_CONFLICT` checks.
    pub fn board_update(&self, req: &BoardUpdateRequest) -> T3Result<BoardUpdateResult> {
        let tid = req.thread_id.as_deref().unwrap_or("");
        let root = req.project_root.as_deref().unwrap_or("");
        validate_plan_input(
            (!tid.is_empty()).then_some(tid),
            (!root.is_empty()).then_some(root),
        )?;
        if tid.is_empty() && root.is_empty() {
            return Err(T3Error::InvalidProjectScope(
                "board_update requires threadId or projectRoot".to_owned(),
            ));
        }

        let guard = self.ensure_plans_guard(true)?;
        let lock_key = plan_file_key(
            (!tid.is_empty()).then_some(tid),
            (!root.is_empty()).then_some(root),
        )?;
        let _lock = acquire_task_board_lock(&guard, &lock_key)?;

        let all_plans = self.list_hub_plans(&guard)?;
        let matched = Self::match_hub_plans(
            &all_plans,
            (!tid.is_empty()).then_some(tid),
            (!root.is_empty()).then_some(root),
        );
        let current = Self::build_hub_candidate(
            &matched,
            (!tid.is_empty()).then_some(tid),
            (!root.is_empty()).then_some(root),
        );
        assert_plan_version(
            req.expected_revision.as_deref(),
            req.expected_updated_at.as_deref(),
            current.as_ref(),
        )?;

        let steps: Vec<PlanStep> = req
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| PlanStep {
                id: s
                    .id
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("step-{}", i + 1)),
                text: s.text.clone(),
                status: normalize_step_status(&s.status),
                note: s
                    .note
                    .as_deref()
                    .filter(|v| !v.trim().is_empty())
                    .map(ToOwned::to_owned),
                duration_ms: s.duration_ms,
            })
            .collect();

        let updated_at = crate::format_iso_utc(self.now_ms());
        let title = req.title.clone().unwrap_or_default();
        let background = req.background.clone().unwrap_or_default();
        let record_value = serde_json::json!({
            "threadId": tid,
            "projectRoot": root,
            "title": title,
            "background": background,
            "steps": steps,
            "updatedAt": updated_at,
        });

        let target_file_name = format!("{lock_key}.json");
        if !is_valid_plan_filename(&target_file_name) {
            return Err(T3Error::InvalidProjectScope(format!(
                "invalid plan filename: {target_file_name}"
            )));
        }

        let mut payload = serde_json::to_vec_pretty(&record_value)
            .map_err(|e| T3Error::Protocol(format!("failed to serialize plan record: {e}")))?;
        payload.push(b'\n');
        if payload.len() > MAX_PLAN_BYTES {
            return Err(T3Error::FileTooLarge {
                path: guard.anchor().join(&target_file_name),
                actual: payload.len() as u64,
                limit: MAX_PLAN_BYTES as u64,
            });
        }
        guard.atomic_write_0600(Path::new(&target_file_name), &payload)?;

        for plan in matched {
            if plan.file_name != target_file_name {
                let _ = guard.remove_file_safe(Path::new(&plan.file_name));
            }
        }

        let rev = plan_revision(&[(target_file_name, record_value)]);
        Ok(BoardUpdateResult {
            thread_id: tid.to_owned(),
            project_root: root.to_owned(),
            title,
            background,
            steps,
            updated_at,
            plan_revision: rev,
        })
    }

    /// Clears all matching Hub plans for a scope under `FlockGuard` with CAS check.
    pub fn board_clear(&self, req: &BoardClearRequest) -> T3Result<BoardClearResult> {
        let tid = req.thread_id.as_deref().unwrap_or("");
        let root = req.project_root.as_deref().unwrap_or("");
        validate_plan_input(
            (!tid.is_empty()).then_some(tid),
            (!root.is_empty()).then_some(root),
        )?;
        if tid.is_empty() && root.is_empty() {
            return Err(T3Error::InvalidProjectScope(
                "board_clear requires threadId or projectRoot".to_owned(),
            ));
        }

        let guard = self.ensure_plans_guard(true)?;
        let lock_key = plan_file_key(
            (!tid.is_empty()).then_some(tid),
            (!root.is_empty()).then_some(root),
        )?;
        let _lock = acquire_task_board_lock(&guard, &lock_key)?;

        let all_plans = self.list_hub_plans(&guard)?;
        let matched = Self::match_hub_plans(
            &all_plans,
            (!tid.is_empty()).then_some(tid),
            (!root.is_empty()).then_some(root),
        );
        let current = Self::build_hub_candidate(
            &matched,
            (!tid.is_empty()).then_some(tid),
            (!root.is_empty()).then_some(root),
        );
        assert_plan_version(
            req.expected_revision.as_deref(),
            req.expected_updated_at.as_deref(),
            current.as_ref(),
        )?;

        let mut deleted = 0usize;
        for plan in matched {
            guard.remove_file_safe(Path::new(&plan.file_name))?;
            deleted += 1;
        }
        Ok(BoardClearResult { deleted })
    }
}

fn assert_plan_version(
    expected_revision: Option<&str>,
    expected_updated_at: Option<&str>,
    current: Option<&PlanCandidate>,
) -> T3Result<()> {
    if let Some(exp_rev) = expected_revision {
        let cur_rev = current.map(|c| c.plan_revision.as_str()).unwrap_or("");
        if exp_rev != cur_rev {
            return Err(plan_conflict_error());
        }
    }
    if let Some(exp_upd) = expected_updated_at {
        let cur_upd = current.map(|c| c.updated_at.as_str()).unwrap_or("");
        if exp_upd != cur_upd {
            return Err(plan_conflict_error());
        }
    }
    Ok(())
}

fn is_valid_plan_filename(name: &str) -> bool {
    if name.contains("..") {
        return false;
    }
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    let mut chars = stem.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphanumeric() || matches!(first, '_' | '-')) {
        return false;
    }
    chars.all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

// ---------------------------------------------------------------------------
// Artifact safe access (`hub-artifact-access.cjs` parity)
// ---------------------------------------------------------------------------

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

/// Returns `true` if the path extension or Unix executable mode classifies the
/// file as a dangerous executable requiring safe degradation.
#[must_use]
pub fn is_dangerous_executable(path: &Path, unix_mode: Option<u32>, is_dir: bool) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    if DANGEROUS_EXEC_EXTS.contains(&ext.as_str()) {
        return true;
    }
    if !is_dir
        && let Some(mode) = unix_mode
        && (mode & 0o111) != 0
        && !SAFE_DOC_EXTS.contains(&ext.as_str())
    {
        return true;
    }
    false
}

fn is_strictly_inside(root: &Path, target: &Path) -> bool {
    match target.strip_prefix(root) {
        Ok(rel) => {
            !rel.as_os_str().is_empty()
                && !rel.components().any(|c| {
                    matches!(
                        c,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
        }
        Err(_) => false,
    }
}

/// Captures a symlink-free `(dev, ino)` entity chain from `anchor_dir` through `file`.
pub fn capture_artifact_identity(
    root: &Path,
    file: &Path,
    anchor_dir: Option<&Path>,
) -> T3Result<ArtifactIdentity> {
    if !root.is_absolute() || !file.is_absolute() {
        return Err(T3Error::InvalidProjectScope(
            "artifact root and file must be absolute".to_owned(),
        ));
    }
    if !is_strictly_inside(root, file) {
        return Err(T3Error::PathOutsideRoot {
            path: file.to_path_buf(),
            root: root.to_path_buf(),
        });
    }
    let anchor = anchor_dir.unwrap_or(root);
    if anchor != root && !is_strictly_inside(anchor, root) {
        return Err(T3Error::PathOutsideRoot {
            path: root.to_path_buf(),
            root: anchor.to_path_buf(),
        });
    }

    let rel = file
        .strip_prefix(anchor)
        .map_err(|_| T3Error::PathOutsideRoot {
            path: file.to_path_buf(),
            root: anchor.to_path_buf(),
        })?;

    let real_anchor = fs::canonicalize(anchor)?;
    let real_root = if anchor == root {
        real_anchor.clone()
    } else {
        let rel_root = root
            .strip_prefix(anchor)
            .map_err(|_| T3Error::PathOutsideRoot {
                path: root.to_path_buf(),
                root: anchor.to_path_buf(),
            })?;
        real_anchor.join(rel_root)
    };

    let mut chain_paths = vec![anchor.to_path_buf()];
    let mut cur = anchor.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                chain_paths.push(cur.clone());
            }
            Component::CurDir => {}
            _ => {
                return Err(T3Error::PathOutsideRoot {
                    path: file.to_path_buf(),
                    root: anchor.to_path_buf(),
                });
            }
        }
    }

    let total = chain_paths.len();
    let mut entries = Vec::with_capacity(total);
    for (idx, seg_path) in chain_paths.iter().enumerate() {
        let meta = fs::symlink_metadata(seg_path)?;
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape {
                path: seg_path.clone(),
            });
        }
        let is_last = idx + 1 == total;
        if !is_last && !meta.is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "artifact ancestor is not a directory: {}",
                seg_path.display()
            )));
        }
        if is_last && !meta.is_file() && !meta.is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "unsupported artifact entry type: {}",
                seg_path.display()
            )));
        }
        let seg_rel = seg_path
            .strip_prefix(anchor)
            .map_err(|_| T3Error::PathOutsideRoot {
                path: seg_path.clone(),
                root: anchor.to_path_buf(),
            })?;
        let expected_real = real_anchor.join(seg_rel);
        if fs::canonicalize(seg_path)? != expected_real {
            return Err(T3Error::SymlinkEscape {
                path: seg_path.clone(),
            });
        }
        let (dev, ino) = meta_dev_ino(&meta);
        entries.push(ArtifactEntityEntry {
            path: seg_path.clone(),
            dev,
            ino,
            directory: meta.is_dir(),
        });
    }

    // Re-verify stability across all entries.
    for entry in &entries {
        let meta = fs::symlink_metadata(&entry.path)?;
        let (dev, ino) = meta_dev_ino(&meta);
        if meta.file_type().is_symlink()
            || dev != entry.dev
            || ino != entry.ino
            || meta.is_dir() != entry.directory
        {
            return Err(T3Error::Other(
                "artifact entity changed during verification".to_owned(),
            ));
        }
    }

    Ok(ArtifactIdentity {
        anchor: anchor.to_path_buf(),
        root: root.to_path_buf(),
        real_root,
        entries,
    })
}

#[cfg(unix)]
fn meta_dev_ino(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn meta_dev_ino(_meta: &fs::Metadata) -> (u64, u64) {
    (0, 0)
}

#[cfg(unix)]
fn meta_unix_mode(meta: &fs::Metadata) -> Option<u32> {
    Some(meta.mode() & 0o777)
}

#[cfg(not(unix))]
fn meta_unix_mode(_meta: &fs::Metadata) -> Option<u32> {
    None
}

struct VerifiedArtifactTarget {
    target: PathBuf,
    trusted_root: PathBuf,
    anchor: Option<PathBuf>,
    identity: ArtifactIdentity,
    leaf_dev: u64,
    leaf_ino: u64,
    ext_lower: String,
    is_dir: bool,
    is_exec: bool,
}

/// Safe artifact reader/previewer enforcing root containment, symlink/inode pinning,
/// Markdown size bounds, and executable safe-degradation.
#[derive(Debug, Clone)]
pub struct ArtifactAccessService {
    home_dir: PathBuf,
    allowed_roots: Vec<PathBuf>,
    verify_board: Option<TaskBoard>,
    opener: Arc<dyn crate::artifact_open::ArtifactOpener>,
}

impl ArtifactAccessService {
    /// Creates an artifact access service anchored at `home_dir` with default
    /// Antigravity brain roots (`~/.t3/userdata/providers/antigravity` and
    /// `~/.gemini/antigravity/brain`).
    #[must_use]
    pub fn new(home_dir: impl AsRef<Path>, extra_allowed_roots: Vec<PathBuf>) -> Self {
        let home = home_dir.as_ref().to_path_buf();
        let mut allowed_roots = vec![
            home.join(".t3")
                .join("userdata")
                .join("providers")
                .join("antigravity"),
            home.join(".gemini").join("antigravity").join("brain"),
        ];
        allowed_roots.extend(extra_allowed_roots);
        Self {
            home_dir: home,
            allowed_roots,
            verify_board: None,
            opener: Arc::new(crate::artifact_open::SystemArtifactOpener),
        }
    }

    /// Attaches a [`TaskBoard`] to additionally enforce SQLite ownership and
    /// board snapshot listing membership (matching `createArtifactAccess` in Node).
    #[must_use]
    pub fn with_board(mut self, board: TaskBoard) -> Self {
        self.verify_board = Some(board);
        self
    }

    /// Overrides the desktop [`crate::artifact_open::ArtifactOpener`] (used in unit tests).
    #[must_use]
    pub fn with_opener(mut self, opener: Arc<dyn crate::artifact_open::ArtifactOpener>) -> Self {
        self.opener = opener;
        self
    }

    /// Convenience wrapper that performs a strict Markdown preview (`operation = Preview`).
    pub fn preview_artifact(
        &self,
        path: impl Into<String>,
        project_root: impl Into<String>,
        thread_id: impl Into<String>,
    ) -> T3Result<ArtifactAccessResponse> {
        self.read_artifact(&ArtifactAccessRequest {
            path: path.into(),
            project_root: project_root.into(),
            thread_id: thread_id.into(),
            operation: ArtifactOperation::Preview,
        })
    }

    fn verify_artifact_target(
        &self,
        req: &ArtifactAccessRequest,
    ) -> T3Result<VerifiedArtifactTarget> {
        validate_artifact_request(req)?;

        if let Some(board) = &self.verify_board {
            let ownership = board.verify_artifact_scope(&req.project_root, &req.thread_id);
            if !ownership.ok {
                return Err(T3Error::InvalidProjectScope(
                    if ownership.reason == Some("mismatch") {
                        "产物不属于当前会话或项目，请刷新后重试".to_owned()
                    } else {
                        "暂无法核实当前会话与项目的归属，请稍后刷新重试".to_owned()
                    },
                ));
            }
        }

        let target = PathBuf::from(&req.path);
        let Some(trusted_root) = self
            .allowed_roots
            .iter()
            .find(|root| is_strictly_inside(root, &target))
            .cloned()
        else {
            return Err(T3Error::PathOutsideRoot {
                path: target,
                root: self.home_dir.clone(),
            });
        };

        let anchor =
            if is_strictly_inside(&self.home_dir, &trusted_root) || trusted_root == self.home_dir {
                Some(self.home_dir.clone())
            } else {
                None
            };
        let identity = capture_artifact_identity(&trusted_root, &target, anchor.as_deref())?;

        if let Some(board) = &self.verify_board {
            let snap = board.board_get(&BoardQuery {
                thread_id: Some(req.thread_id.clone()),
                project_root: Some(req.project_root.clone()),
                strict_thread_match: true,
                exclude_subagent_inference: true,
            })?;
            let listed = snap
                .artifacts
                .iter()
                .find(|item| Path::new(&item.path) == target.as_path());
            let Some(listed_item) = listed else {
                return Err(T3Error::InvalidProjectScope(
                    "产物不属于当前会话或项目，请刷新后重试".to_owned(),
                ));
            };
            if let Some(listed_id) = &listed_item.access_identity {
                let refreshed =
                    capture_artifact_identity(&listed_id.root, &target, Some(&listed_id.anchor))?;
                if &refreshed != listed_id {
                    return Err(T3Error::Other(
                        "产物会话或文件实体已变化，请刷新产物列表后重试".to_owned(),
                    ));
                }
            }
        }

        let Some(leaf) = identity.entries.last() else {
            return Err(T3Error::Other("empty artifact identity chain".to_owned()));
        };

        let lstat_meta = fs::symlink_metadata(&target)?;
        let (dev, ino) = meta_dev_ino(&lstat_meta);
        if lstat_meta.file_type().is_symlink() || dev != leaf.dev || ino != leaf.ino {
            return Err(T3Error::Other(
                "产物文件实体已变化，请刷新后重试".to_owned(),
            ));
        }

        let ext_lower = target
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        let is_dir = lstat_meta.is_dir();
        let unix_mode = meta_unix_mode(&lstat_meta);
        let is_exec = is_dangerous_executable(&target, unix_mode, is_dir);

        Ok(VerifiedArtifactTarget {
            target,
            trusted_root,
            anchor,
            leaf_dev: leaf.dev,
            leaf_ino: leaf.ino,
            identity,
            ext_lower,
            is_dir,
            is_exec,
        })
    }

    fn revalidate_before_open(&self, verified: &VerifiedArtifactTarget) -> T3Result<()> {
        let refreshed = capture_artifact_identity(
            &verified.trusted_root,
            &verified.target,
            verified.anchor.as_deref(),
        )?;
        if refreshed != verified.identity {
            return Err(T3Error::Other(
                "产物会话或文件实体已变化，请刷新产物列表后重试".to_owned(),
            ));
        }
        Ok(())
    }

    /// Lists trusted applications able to open the verified artifact (`artifact:listApps`).
    pub fn list_apps(
        &self,
        req: &ArtifactAccessRequest,
    ) -> T3Result<crate::artifact_open::ArtifactAppsResponse> {
        let verified = self.verify_artifact_target(req)?;
        self.revalidate_before_open(&verified)?;
        let apps = self
            .opener
            .list_apps(&verified.target, verified.is_dir, &self.home_dir)?;
        Ok(crate::artifact_open::ArtifactAppsResponse {
            ok: true,
            kind: "apps".to_owned(),
            path: req.path.clone(),
            is_executable: verified.is_exec,
            apps,
        })
    }

    /// Opens a verified artifact with its system default handler (`artifact:openDefault`),
    /// safely degrading directories and dangerous executables to Finder / TextEdit.
    pub fn open_default(&self, req: &ArtifactAccessRequest) -> T3Result<ArtifactAccessResponse> {
        let verified = self.verify_artifact_target(req)?;
        self.revalidate_before_open(&verified)?;
        let name = verified
            .target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());

        if verified.is_dir {
            self.opener.reveal(&verified.target)?;
            return Ok(ArtifactAccessResponse {
                ok: true,
                kind: "revealed".to_owned(),
                path: req.path.clone(),
                name,
                content: None,
                reason: Some("directory".to_owned()),
                opened_with: Some("Finder".to_owned()),
                app_path: None,
                app_name: None,
            });
        }

        if verified.is_exec {
            let text_edit = crate::artifact_open::validate_allowed_app_path(
                "/System/Applications/TextEdit.app",
                &self.home_dir,
            );
            let degrade_to_editor =
                !matches!(verified.ext_lower.as_str(), ".app" | ".dmg" | ".pkg");
            if degrade_to_editor && let Some(editor_path) = text_edit {
                self.opener.open_with(&verified.target, &editor_path)?;
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "safe-degraded".to_owned(),
                    path: req.path.clone(),
                    name,
                    content: None,
                    reason: Some("executable_guard".to_owned()),
                    opened_with: Some("TextEdit".to_owned()),
                    app_path: None,
                    app_name: None,
                });
            }
            self.opener.reveal(&verified.target)?;
            return Ok(ArtifactAccessResponse {
                ok: true,
                kind: "safe-degraded".to_owned(),
                path: req.path.clone(),
                name,
                content: None,
                reason: Some("executable_guard".to_owned()),
                opened_with: Some("Finder".to_owned()),
                app_path: None,
                app_name: None,
            });
        }

        self.opener.open_default(&verified.target)?;
        Ok(ArtifactAccessResponse {
            ok: true,
            kind: "opened".to_owned(),
            path: req.path.clone(),
            name,
            content: None,
            reason: None,
            opened_with: None,
            app_path: None,
            app_name: None,
        })
    }

    /// Opens a verified artifact with an explicitly validated `.app` bundle (`artifact:openWith`).
    pub fn open_with(
        &self,
        req: &ArtifactAccessRequest,
        app_path: Option<&str>,
        choose_app: bool,
    ) -> T3Result<ArtifactAccessResponse> {
        let verified = self.verify_artifact_target(req)?;
        let name = verified
            .target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());

        let resolved_app = if choose_app {
            let Some(chosen) = self.opener.choose_app(&self.home_dir)? else {
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "cancelled".to_owned(),
                    path: req.path.clone(),
                    name,
                    content: None,
                    reason: None,
                    opened_with: None,
                    app_path: None,
                    app_name: None,
                });
            };
            let chosen_str = chosen.to_string_lossy();
            crate::artifact_open::validate_allowed_app_path(&chosen_str, &self.home_dir)
                .ok_or_else(|| {
                    T3Error::InvalidProjectScope("所选应用路径无效或不在可信应用目录".to_owned())
                })?
        } else {
            let raw = app_path.unwrap_or("").trim();
            crate::artifact_open::validate_allowed_app_path(raw, &self.home_dir).ok_or_else(
                || T3Error::InvalidProjectScope("所选应用路径无效或不在可信应用目录".to_owned()),
            )?
        };

        self.revalidate_before_open(&verified)?;
        self.opener.open_with(&verified.target, &resolved_app)?;
        let app_name = resolved_app
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(ArtifactAccessResponse {
            ok: true,
            kind: "opened-with".to_owned(),
            path: req.path.clone(),
            name,
            content: None,
            reason: None,
            opened_with: None,
            app_path: Some(resolved_app.to_string_lossy().into_owned()),
            app_name: Some(app_name),
        })
    }

    /// Executes a full `board:openArtifact` action, dispatching Markdown preview,
    /// Finder reveal, default open, app listing, or open-with through [`Self::opener`].
    pub fn open_artifact(
        &self,
        req: &ArtifactAccessRequest,
        app_path: Option<&str>,
        choose_app: bool,
    ) -> T3Result<Value> {
        match req.operation {
            ArtifactOperation::ListApps => {
                let res = self.list_apps(req)?;
                serde_json::to_value(res)
                    .map_err(|e| T3Error::Protocol(format!("serialize apps response failed: {e}")))
            }
            ArtifactOperation::OpenDefault => {
                let res = self.open_default(req)?;
                serde_json::to_value(res).map_err(|e| {
                    T3Error::Protocol(format!("serialize openDefault response failed: {e}"))
                })
            }
            ArtifactOperation::OpenWith => {
                let res = self.open_with(req, app_path, choose_app)?;
                serde_json::to_value(res).map_err(|e| {
                    T3Error::Protocol(format!("serialize openWith response failed: {e}"))
                })
            }
            ArtifactOperation::Preview => {
                let res = self.read_artifact(req)?;
                serde_json::to_value(res).map_err(|e| {
                    T3Error::Protocol(format!("serialize preview response failed: {e}"))
                })
            }
            ArtifactOperation::Reveal | ArtifactOperation::Folder | ArtifactOperation::Open => {
                let verified = self.verify_artifact_target(req)?;
                if req.operation == ArtifactOperation::Open
                    && !verified.is_dir
                    && !verified.is_exec
                    && verified.ext_lower == ".md"
                {
                    let res = self.read_artifact(&ArtifactAccessRequest {
                        path: req.path.clone(),
                        project_root: req.project_root.clone(),
                        thread_id: req.thread_id.clone(),
                        operation: ArtifactOperation::Preview,
                    })?;
                    return serde_json::to_value(res).map_err(|e| {
                        T3Error::Protocol(format!("serialize markdown response failed: {e}"))
                    });
                }
                self.revalidate_before_open(&verified)?;
                self.opener.reveal(&verified.target)?;
                let res = ArtifactAccessResponse {
                    ok: true,
                    kind: "revealed".to_owned(),
                    path: req.path.clone(),
                    name: verified
                        .target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned()),
                    content: None,
                    reason: None,
                    opened_with: None,
                    app_path: None,
                    app_name: None,
                };
                serde_json::to_value(res).map_err(|e| {
                    T3Error::Protocol(format!("serialize reveal response failed: {e}"))
                })
            }
        }
    }

    /// Safely reads, previews, or evaluates desktop-opening disposition for an artifact
    /// (side-effect-free; use [`Self::open_artifact`]/[`Self::open_default`]/[`Self::open_with`]
    /// to invoke the desktop opener).
    pub fn read_artifact(&self, req: &ArtifactAccessRequest) -> T3Result<ArtifactAccessResponse> {
        let verified = self.verify_artifact_target(req)?;
        let target = verified.target;
        let trusted_root = verified.trusted_root;
        let anchor = verified.anchor;
        let identity = verified.identity;
        let leaf_dev = verified.leaf_dev;
        let leaf_ino = verified.leaf_ino;
        let ext_lower = verified.ext_lower;
        let is_dir = verified.is_dir;
        let is_exec = verified.is_exec;

        if req.operation == ArtifactOperation::Preview && (is_dir || ext_lower != ".md") {
            return Err(T3Error::Protocol("只可预览 Markdown 文件".to_owned()));
        }

        if req.operation == ArtifactOperation::OpenDefault || is_exec {
            if is_dir {
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "revealed".to_owned(),
                    path: req.path.clone(),
                    name: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                    content: None,
                    reason: Some("directory".to_owned()),
                    opened_with: Some("Finder".to_owned()),
                    app_path: None,
                    app_name: None,
                });
            }
            if is_exec {
                let degrade_to_editor =
                    ext_lower != ".app" && ext_lower != ".dmg" && ext_lower != ".pkg";
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "safe-degraded".to_owned(),
                    path: req.path.clone(),
                    name: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                    content: None,
                    reason: Some("executable_guard".to_owned()),
                    opened_with: Some(if degrade_to_editor {
                        "TextEdit".to_owned()
                    } else {
                        "Finder".to_owned()
                    }),
                    app_path: None,
                    app_name: None,
                });
            }
            if req.operation == ArtifactOperation::OpenDefault {
                return Ok(ArtifactAccessResponse {
                    ok: true,
                    kind: "opened".to_owned(),
                    path: req.path.clone(),
                    name: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                    content: None,
                    reason: None,
                    opened_with: None,
                    app_path: None,
                    app_name: None,
                });
            }
        }

        if is_dir
            || matches!(
                req.operation,
                ArtifactOperation::Folder | ArtifactOperation::Reveal
            )
            || ext_lower != ".md"
        {
            return Ok(ArtifactAccessResponse {
                ok: true,
                kind: "revealed".to_owned(),
                path: req.path.clone(),
                name: target.file_name().map(|n| n.to_string_lossy().into_owned()),
                content: None,
                reason: None,
                opened_with: None,
                app_path: None,
                app_name: None,
            });
        }

        // Open via SafePathGuard anchored at trusted_root (`O_NOFOLLOW`) and verify `(dev, ino)` on fstat.
        let guard = SafePathGuard::new(&trusted_root)?;
        let file = guard.open_regular_nofollow(&target)?;
        let fstat_meta = file.metadata()?;
        let (fdev, fino) = meta_dev_ino(&fstat_meta);
        if !fstat_meta.is_file() || fdev != leaf_dev || fino != leaf_ino {
            return Err(T3Error::Other(
                "产物文件实体已变化，请刷新后重试".to_owned(),
            ));
        }
        if fstat_meta.len() > MAX_ARTIFACT_PREVIEW_BYTES {
            return Err(T3Error::FileTooLarge {
                path: target,
                actual: fstat_meta.len(),
                limit: MAX_ARTIFACT_PREVIEW_BYTES,
            });
        }

        let mut buf = Vec::new();
        file.take(MAX_ARTIFACT_PREVIEW_BYTES + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_ARTIFACT_PREVIEW_BYTES {
            return Err(T3Error::FileTooLarge {
                path: target,
                actual: buf.len() as u64,
                limit: MAX_ARTIFACT_PREVIEW_BYTES,
            });
        }

        // Re-verify full identity chain after read to close TOCTOU window.
        let post_identity = capture_artifact_identity(&trusted_root, &target, anchor.as_deref())?;
        if post_identity != identity {
            return Err(T3Error::Other(
                "产物会话或文件实体已变化，请刷新产物列表后重试".to_owned(),
            ));
        }

        let content = String::from_utf8(buf)
            .map_err(|_| T3Error::Protocol("Markdown artifact is not valid UTF-8".to_owned()))?;
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        Ok(ArtifactAccessResponse {
            ok: true,
            kind: "markdown".to_owned(),
            path: req.path.clone(),
            name: Some(name),
            content: Some(content),
            reason: None,
            opened_with: None,
            app_path: None,
            app_name: None,
        })
    }
}

fn validate_artifact_request(req: &ArtifactAccessRequest) -> T3Result<()> {
    if req.path.is_empty()
        || req.path.contains('\0')
        || !Path::new(&req.path).is_absolute()
        || req.path.split(['/', '\\']).any(|seg| seg == "..")
    {
        return Err(T3Error::InvalidProjectScope("无效的产物路径".to_owned()));
    }
    if req.project_root.is_empty()
        || req.project_root.contains('\0')
        || !Path::new(&req.project_root).is_absolute()
        || req.thread_id.is_empty()
        || req.thread_id == "__NEW__"
    {
        return Err(T3Error::InvalidProjectScope(
            "请先打开产物所属的会话".to_owned(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Read-only T3 SQLite helpers & Antigravity brain helpers
// ---------------------------------------------------------------------------

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name = ?1 LIMIT 1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

fn table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let mut cols = HashSet::new();
    let sql = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
    if let Ok(mut stmt) = conn.prepare(&sql)
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1))
    {
        for col in rows.flatten() {
            cols.insert(col);
        }
    }
    cols
}

fn pick_threads_table(conn: &Connection) -> Option<(&'static str, bool)> {
    if table_exists(conn, "orchestration_v2_projection_threads") {
        Some(("orchestration_v2_projection_threads", true))
    } else if table_exists(conn, "projection_threads") {
        Some(("projection_threads", false))
    } else {
        None
    }
}

fn lookup_thread_workspace_root(conn: &Connection, thread_id: &str) -> Option<String> {
    let (table, _) = pick_threads_table(conn)?;
    let cols = table_columns(conn, table);
    if !cols.contains("project_id") {
        return None;
    }
    let project_id: String = conn
        .query_row(
            &format!("SELECT project_id FROM {table} WHERE thread_id = ?1 LIMIT 1"),
            [thread_id],
            |row| row.get(0),
        )
        .ok()?;
    if project_id.is_empty() {
        return None;
    }
    for proj_table in ["projection_projects", "projects"] {
        if !table_exists(conn, proj_table) {
            continue;
        }
        let pcols = table_columns(conn, proj_table);
        if !pcols.contains("workspace_root") {
            continue;
        }
        let sql = if pcols.contains("deleted_at") {
            format!(
                "SELECT workspace_root FROM {proj_table} WHERE project_id = ?1 AND deleted_at IS NULL LIMIT 1"
            )
        } else {
            format!("SELECT workspace_root FROM {proj_table} WHERE project_id = ?1 LIMIT 1")
        };
        if let Ok(root) = conn.query_row(&sql, [&project_id], |row| row.get::<_, String>(0))
            && !root.trim().is_empty()
        {
            return Some(root);
        }
    }
    None
}

fn resolve_current_thread(
    conn: &Connection,
    thread_id: &str,
    project_root: &str,
) -> (String, String) {
    let Some((table, modern)) = pick_threads_table(conn) else {
        return (thread_id.to_owned(), String::new());
    };
    if !thread_id.is_empty() {
        if let Ok((tid, title)) = conn.query_row(
            &format!(
                "SELECT thread_id, COALESCE(title, '') FROM {table} WHERE thread_id = ?1 LIMIT 1"
            ),
            [thread_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ) {
            return (tid, title);
        }
        return (thread_id.to_owned(), String::new());
    }
    if !project_root.is_empty() {
        if modern && table_exists(conn, "projection_projects") {
            let sql = format!(
                "SELECT t.thread_id, COALESCE(t.title, '') \
                 FROM {table} t \
                 JOIN projection_projects p ON t.project_id = p.project_id \
                 WHERE t.deleted_at IS NULL AND p.workspace_root = ?1 AND p.deleted_at IS NULL \
                 ORDER BY t.updated_at DESC LIMIT 1"
            );
            if let Ok(pair) = conn.query_row(&sql, [project_root], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }) {
                return pair;
            }
        }
        return (String::new(), String::new());
    }
    let cols = table_columns(conn, table);
    let parent_filter = if cols.contains("parent_thread_id") {
        " AND parent_thread_id IS NULL"
    } else {
        ""
    };
    let sql = format!(
        "SELECT thread_id, COALESCE(title, '') FROM {table} WHERE deleted_at IS NULL{parent_filter} ORDER BY updated_at DESC LIMIT 1"
    );
    conn.query_row(&sql, [], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })
    .unwrap_or_default()
}

fn is_known_plan_tool_namespace(ns: &str) -> bool {
    let low = ns.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "t3_hub" | "t3-hub" | "t3_code" | "t3-code" | "briking_t3_hub" | "briking-t3-hub"
    )
}

fn first_nonempty_str<'a>(values: &[Option<&'a str>]) -> &'a str {
    values
        .iter()
        .copied()
        .flatten()
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

fn read_thread_plan_update_items(
    conn: &Connection,
    thread_id: &str,
    project_root: Option<&str>,
) -> Option<PlanCandidate> {
    static QUALIFIED_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static MCP_SOURCE_RE: OnceLock<Option<Regex>> = OnceLock::new();

    const TABLE: &str = "orchestration_v2_projection_turn_items";
    if thread_id.is_empty() || !table_exists(conn, TABLE) {
        return None;
    }
    let cols = table_columns(conn, TABLE);
    if !cols.contains("thread_id") || !cols.contains("payload_json") {
        return None;
    }

    let type_expr = if cols.contains("type") {
        "COALESCE(type, '')"
    } else {
        "''"
    };
    let status_expr = if cols.contains("status") {
        "COALESCE(status, '')"
    } else {
        "''"
    };
    let updated_expr = if cols.contains("updated_at") {
        "COALESCE(updated_at, '')"
    } else {
        "''"
    };
    let ordinal_expr = if cols.contains("ordinal") {
        "ordinal"
    } else {
        "NULL"
    };
    let parent_expr = if cols.contains("parent_item_id") {
        "COALESCE(parent_item_id, '')"
    } else {
        "''"
    };
    let by_type = if cols.contains("type") {
        " AND type IN ('mcp_tool_call', 'dynamic_tool', 'dynamic_tool_call', 'tool_call')"
    } else {
        ""
    };
    let sql = format!(
        "SELECT payload_json, {type_expr}, {status_expr}, {updated_expr}, {ordinal_expr}, {parent_expr} \
         FROM {TABLE} \
         WHERE thread_id = ?1{by_type} AND instr(payload_json, 'plan_update') > 0"
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let rows = stmt
        .query_map([thread_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .ok()?;

    let tool_types = [
        "mcp_tool_call",
        "dynamic_tool",
        "dynamic_tool_call",
        "tool_call",
    ];
    let completed_statuses = ["completed", "succeeded", "success", "done"];
    let qualified_re = QUALIFIED_RE
        .get_or_init(|| Regex::new(r"^(?:mcp__(.+)__plan_update|([\w.-]+)\.plan_update)$").ok())
        .as_ref();
    let mcp_source_re = MCP_SOURCE_RE
        .get_or_init(|| Regex::new(r"^mcp:([\w.-]+)$").ok())
        .as_ref();

    let mut newest: Option<(PlanCandidate, i64, i64)> = None;
    for (payload_json, row_type, row_status, row_updated, row_ordinal, row_parent) in rows.flatten()
    {
        let Ok(item) = serde_json::from_str::<Value>(&payload_json) else {
            continue;
        };
        let Some(item_obj) = item.as_object() else {
            continue;
        };
        let item_type = item_obj
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(row_type.as_str());
        if !tool_types.contains(&item_type) {
            continue;
        }
        if !row_type.is_empty() && row_type != item_type {
            continue;
        }
        if !row_parent.is_empty()
            || item_obj
                .get("parentItemId")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        if let Some(itid) = item_obj.get("threadId").and_then(Value::as_str)
            && !itid.is_empty()
            && itid != thread_id
        {
            continue;
        }

        let name = first_nonempty_str(&[
            item_obj.get("toolName").and_then(Value::as_str),
            item_obj.get("tool").and_then(Value::as_str),
            item_obj.get("name").and_then(Value::as_str),
        ]);
        let server = first_nonempty_str(&[
            item_obj.get("serverName").and_then(Value::as_str),
            item_obj.get("server").and_then(Value::as_str),
        ]);
        let qualified_ns = qualified_re
            .and_then(|re| re.captures(name))
            .and_then(|caps| caps.get(1).or_else(|| caps.get(2)))
            .map(|m| m.as_str())
            .unwrap_or("");
        let mcp_source_key = item_obj
            .get("toolSource")
            .and_then(Value::as_object)
            .filter(|ts| ts.get("kind").and_then(Value::as_str) == Some("integration"))
            .and_then(|ts| ts.get("key").and_then(Value::as_str))
            .unwrap_or("");
        let source_ns = mcp_source_re
            .and_then(|re| re.captures(mcp_source_key))
            .and_then(|caps| caps.get(1))
            .map(|m| m.as_str())
            .unwrap_or("");

        let mut ns_set: HashSet<String> = HashSet::new();
        for ns in [qualified_ns, server, source_ns] {
            if !ns.is_empty() {
                ns_set.insert(ns.to_ascii_lowercase());
            }
        }
        if ns_set.len() > 1 {
            continue;
        }
        let namespace = first_nonempty_str(&[
            (!qualified_ns.is_empty()).then_some(qualified_ns),
            (!server.is_empty()).then_some(server),
            (!source_ns.is_empty()).then_some(source_ns),
        ]);
        let is_plan_tool = (!qualified_ns.is_empty() || name == "plan_update")
            && is_known_plan_tool_namespace(namespace);
        let status = first_nonempty_str(&[
            item_obj.get("status").and_then(Value::as_str),
            (!row_status.is_empty()).then_some(row_status.as_str()),
        ])
        .trim()
        .to_ascii_lowercase();
        let row_status_low = row_status.trim().to_ascii_lowercase();
        let is_error = item_obj
            .get("output")
            .and_then(|o| o.get("isError"))
            .and_then(Value::as_bool)
            == Some(true);
        if !is_plan_tool
            || !completed_statuses.contains(&status.as_str())
            || (!row_status_low.is_empty()
                && !completed_statuses.contains(&row_status_low.as_str()))
            || is_error
        {
            continue;
        }

        let Some(args) = item_obj
            .get("input")
            .or_else(|| item_obj.get("arguments"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        if let Some(atid) = args.get("threadId").and_then(Value::as_str)
            && !atid.is_empty()
            && atid != thread_id
        {
            continue;
        }
        if let Some(aroot) = args.get("projectRoot").and_then(Value::as_str)
            && !aroot.is_empty()
        {
            let matches_root = project_root.is_some_and(|r| same_project(r, aroot));
            if !matches_root {
                continue;
            }
        }

        let cleared = args.get("clear").and_then(Value::as_bool) == Some(true);
        let steps = if cleared {
            Vec::new()
        } else {
            let Some(raw_steps) = args.get("steps").and_then(Value::as_array) else {
                continue;
            };
            let mut parsed = Vec::new();
            for (i, step) in raw_steps.iter().enumerate() {
                let Some(text) = step.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if text.trim().is_empty() {
                    continue;
                }
                let Some(st_raw) = step.get("status").and_then(Value::as_str) else {
                    continue;
                };
                let step_id = step
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("step-{}", i + 1));
                parsed.push(PlanStep {
                    id: step_id,
                    text: text.to_owned(),
                    status: normalize_step_status(st_raw),
                    note: None,
                    duration_ms: None,
                });
            }
            if parsed.is_empty() {
                continue;
            }
            parsed
        };

        let updated_at = first_nonempty_str(&[
            (!row_updated.is_empty()).then_some(row_updated.as_str()),
            item_obj.get("updatedAt").and_then(Value::as_str),
            item_obj.get("completedAt").and_then(Value::as_str),
            item_obj.get("startedAt").and_then(Value::as_str),
        ])
        .to_owned();
        let call_time_raw = first_nonempty_str(&[
            item_obj.get("startedAt").and_then(Value::as_str),
            (!updated_at.is_empty()).then_some(updated_at.as_str()),
        ]);
        let call_time = crate::parse_iso_utc_ms(call_time_raw).unwrap_or(0);
        let ordinal = row_ordinal
            .or_else(|| item_obj.get("ordinal").and_then(Value::as_i64))
            .unwrap_or(0);

        let candidate = PlanCandidate {
            steps,
            title: args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            background: args
                .get("background")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            plan_markdown: String::new(),
            plan_status: String::new(),
            plan_read_error: String::new(),
            updated_at,
            source: "t3-mcp-plan-update".to_owned(),
            plan_revision: String::new(),
            cleared,
            artifacts: Vec::new(),
        };

        let replace = match &newest {
            None => true,
            Some((prev, prev_time, prev_ord)) => {
                call_time > *prev_time
                    || (call_time == *prev_time
                        && (ordinal > *prev_ord
                            || (ordinal == *prev_ord && candidate.cleared && !prev.cleared)))
            }
        };
        if replace {
            newest = Some((candidate, call_time, ordinal));
        }
    }

    newest.map(|(c, _, _)| c)
}

fn read_t3_native_plan(
    conn: &Connection,
    thread_id: &str,
    project_root: Option<&str>,
) -> Option<PlanCandidate> {
    let tool_plan = read_thread_plan_update_items(conn, thread_id, project_root);
    if !table_exists(conn, "orchestration_v2_projection_plans") {
        return tool_plan;
    }

    let plan_cols = table_columns(conn, "orchestration_v2_projection_plans");
    let item_cols = if table_exists(conn, "orchestration_v2_projection_turn_items") {
        table_columns(conn, "orchestration_v2_projection_turn_items")
    } else {
        HashSet::new()
    };
    let has_turn_items = plan_cols.contains("plan_id")
        && item_cols.contains("thread_id")
        && item_cols.contains("type")
        && item_cols.contains("updated_at")
        && item_cols.contains("payload_json");

    let sql = if has_turn_items {
        "SELECT p.kind, COALESCE(p.status, ''), p.payload_json, \
                COALESCE(MAX(i.updated_at), '') AS item_updated_at \
         FROM orchestration_v2_projection_plans p \
         LEFT JOIN orchestration_v2_projection_turn_items i \
           ON i.thread_id = p.thread_id AND i.type = p.kind \
          AND CASE WHEN json_valid(i.payload_json) \
                   THEN json_extract(i.payload_json, '$.planId') END = p.plan_id \
         WHERE p.thread_id = ?1 GROUP BY p.rowid ORDER BY p.rowid DESC"
    } else {
        "SELECT kind, COALESCE(status, ''), payload_json, '' \
         FROM orchestration_v2_projection_plans \
         WHERE thread_id = ?1 ORDER BY rowid DESC"
    };

    let Ok(mut stmt) = conn.prepare(sql) else {
        return tool_plan;
    };
    let Ok(rows) = stmt.query_map([thread_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    }) else {
        return tool_plan;
    };

    let mut best: Option<PlanCandidate> = tool_plan;
    for row in rows.flatten() {
        let (kind, status, payload_json, item_updated_at) = row;
        let Ok(payload) = serde_json::from_str::<Value>(&payload_json) else {
            continue;
        };
        if status == "superseded"
            || payload.get("status").and_then(Value::as_str) == Some("superseded")
        {
            continue;
        }
        let raw_steps = payload
            .get("steps")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let plan_markdown = if kind == "proposed_plan" {
            payload
                .get("markdown")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        } else {
            String::new()
        };
        if raw_steps.is_empty() && plan_markdown.trim().is_empty() {
            continue;
        }
        let steps: Vec<PlanStep> = raw_steps
            .iter()
            .enumerate()
            .map(|(i, s)| PlanStep {
                id: s
                    .get("id")
                    .or_else(|| s.get("stepId"))
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("step-{}", i + 1)),
                text: s
                    .get("text")
                    .or_else(|| s.get("title"))
                    .or_else(|| s.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                status: normalize_step_status(
                    s.get("status").and_then(Value::as_str).unwrap_or("pending"),
                ),
                note: s
                    .get("note")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                    .map(ToOwned::to_owned),
                duration_ms: s.get("durationMs").and_then(Value::as_u64),
            })
            .collect();

        let updated_at = if !item_updated_at.is_empty() {
            item_updated_at
        } else {
            payload
                .get("updatedAt")
                .or_else(|| payload.get("updated_at"))
                .or_else(|| payload.get("createdAt"))
                .or_else(|| payload.get("created_at"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let candidate = PlanCandidate {
            steps,
            title: String::new(),
            background: payload
                .get("explanation")
                .or_else(|| payload.get("background"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            plan_markdown,
            plan_status: if !status.is_empty() {
                status
            } else {
                payload
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            },
            plan_read_error: String::new(),
            updated_at,
            source: "t3-native".to_owned(),
            plan_revision: String::new(),
            cleared: false,
            artifacts: Vec::new(),
        };
        let replace = match &best {
            None => true,
            Some(prev) => {
                candidate.freshness_score().unwrap_or(i64::MIN)
                    > prev.freshness_score().unwrap_or(i64::MIN)
            }
        };
        if replace {
            best = Some(candidate);
        }
    }
    best
}

fn read_t3_subagents(conn: &Connection, thread_id: &str, now_ms: u64) -> Vec<SubagentSummary> {
    if !table_exists(conn, "orchestration_v2_projection_subagents") {
        return Vec::new();
    }
    let cols = table_columns(conn, "orchestration_v2_projection_subagents");
    if !cols.contains("subagent_id") || !cols.contains("thread_id") || !cols.contains("status") {
        return Vec::new();
    }
    let child_expr = if cols.contains("child_thread_id") {
        "COALESCE(child_thread_id, subagent_id)"
    } else {
        "subagent_id"
    };
    let payload_expr = if cols.contains("payload_json") {
        "COALESCE(payload_json, '{}')"
    } else {
        "'{}'"
    };
    let started_expr = if cols.contains("started_at") {
        "COALESCE(started_at, '')"
    } else {
        "''"
    };
    let updated_expr = if cols.contains("updated_at") {
        "COALESCE(updated_at, '')"
    } else {
        "''"
    };
    let sql = format!(
        "SELECT {child_expr}, COALESCE(status, 'unknown'), {started_expr}, {updated_expr}, {payload_expr} \
         FROM orchestration_v2_projection_subagents WHERE thread_id = ?1"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([thread_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (child, raw_status, started_at, updated_at, payload_str) in rows.flatten() {
        let payload = serde_json::from_str::<Value>(&payload_str).unwrap_or(Value::Null);
        let title = payload
            .get("title")
            .or_else(|| payload.get("model"))
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| child.clone());
        let elapsed_sec = compute_elapsed_sec(&started_at, &updated_at, now_ms);
        out.push(SubagentSummary {
            thread_id: child,
            title,
            status: normalize_step_status(&raw_status),
            raw_status,
            provider_instance_id: payload
                .get("providerInstanceId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            model: payload
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            created_at: started_at,
            updated_at,
            elapsed_sec,
        });
    }
    out
}

fn read_thread_native_ids(conn: &Connection, thread_id: &str) -> Vec<String> {
    let mut ids = vec![thread_id.to_owned()];
    if !table_exists(conn, "orchestration_v2_projection_provider_threads") {
        return ids;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT COALESCE(payload_json, '{}') FROM orchestration_v2_projection_provider_threads WHERE thread_id = ?1",
    ) else {
        return ids;
    };
    if let Ok(rows) = stmt.query_map([thread_id], |row| row.get::<_, String>(0)) {
        for payload_str in rows.flatten() {
            if let Ok(val) = serde_json::from_str::<Value>(&payload_str)
                && let Some(nid) = val
                    .get("nativeThreadRef")
                    .and_then(|v| v.get("nativeId"))
                    .and_then(Value::as_str)
                && !nid.is_empty()
                && !ids.iter().any(|x| x == nid)
            {
                ids.push(nid.to_owned());
            }
        }
    }
    ids
}

fn make_agy_error_candidate(error_code: &str, updated_at: String) -> PlanCandidate {
    PlanCandidate {
        steps: Vec::new(),
        title: String::new(),
        background: String::new(),
        plan_markdown: String::new(),
        plan_status: String::new(),
        plan_read_error: error_code.to_owned(),
        updated_at,
        source: "agy-brain".to_owned(),
        plan_revision: String::new(),
        cleared: false,
        artifacts: Vec::new(),
    }
}

fn update_best_candidate(best: &mut Option<PlanCandidate>, candidate: PlanCandidate) {
    let replace = match best {
        None => true,
        Some(prev) => {
            candidate.freshness_score().unwrap_or(i64::MIN)
                > prev.freshness_score().unwrap_or(i64::MIN)
        }
    };
    if replace {
        *best = Some(candidate);
    }
}

fn read_agy_brain(
    brain_roots: &[PathBuf],
    candidate_ids: &[String],
    home_dir: &Path,
) -> Option<PlanCandidate> {
    if brain_roots.is_empty() || candidate_ids.is_empty() {
        return None;
    }

    let mut best_plan: Option<PlanCandidate> = None;
    let mut artifacts: Vec<BoardArtifact> = Vec::new();

    for root in brain_roots {
        // Anchor strictly from verified `home_dir` (when `root` is under `home_dir`)
        // or directly from a verified non-symlink `root`, walking every segment with
        // `O_DIRECTORY | O_NOFOLLOW` so symlinked brain or session dirs are never followed.
        let (anchor_guard, rel_root, anchor_opt): (SafePathGuard, PathBuf, Option<&Path>) =
            if let Ok(rel) = root.strip_prefix(home_dir) {
                let Ok(home_guard) = SafePathGuard::new(home_dir) else {
                    continue;
                };
                if !verify_dir_in_guard(&home_guard, rel) {
                    continue;
                }
                (home_guard, rel.to_path_buf(), Some(home_dir))
            } else {
                let Ok(meta) = fs::symlink_metadata(root) else {
                    continue;
                };
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    continue;
                }
                let Ok(root_guard) = SafePathGuard::new(root) else {
                    continue;
                };
                (root_guard, PathBuf::new(), None)
            };

        for id in candidate_ids {
            if id.is_empty()
                || id == "."
                || id == ".."
                || id.contains('/')
                || id.contains('\\')
                || id.contains('\0')
            {
                continue;
            }
            let session_rel = rel_root.join(id);
            if !verify_dir_in_guard(&anchor_guard, &session_rel) {
                continue;
            }
            let session_full = root.join(id);

            for doc in ["task.md", "implementation_plan.md"] {
                let doc_rel = session_rel.join(doc);
                let doc_full = session_full.join(doc);
                let file = match anchor_guard.open_regular_nofollow(&doc_rel) {
                    Ok(f) => f,
                    Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(T3Error::SymlinkEscape { .. }) => {
                        let mtime = symlink_mtime_iso(&doc_full);
                        update_best_candidate(
                            &mut best_plan,
                            make_agy_error_candidate("unsafe_path", mtime),
                        );
                        continue;
                    }
                    Err(_) => {
                        let mtime = symlink_mtime_iso(&doc_full);
                        update_best_candidate(
                            &mut best_plan,
                            make_agy_error_candidate("unreadable", mtime),
                        );
                        continue;
                    }
                };

                let Ok(fstat_meta) = file.metadata() else {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("unreadable", String::new()),
                    );
                    continue;
                };
                let updated_at = metadata_mtime_iso(&fstat_meta);
                let size_bytes = fstat_meta.len();
                let identity = capture_artifact_identity(&session_full, &doc_full, anchor_opt);

                if size_bytes > MAX_AGY_PLAN_BYTES {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("too_large", updated_at.clone()),
                    );
                    if let Ok(id_chain) = identity {
                        artifacts.push(BoardArtifact {
                            name: doc.to_owned(),
                            path: doc_full.to_string_lossy().into_owned(),
                            summary: String::new(),
                            updated_at,
                            size_bytes: Some(size_bytes),
                            is_directory: false,
                            ext: ".md".to_owned(),
                            access_identity: Some(id_chain),
                        });
                    }
                    continue;
                }

                let mut bytes = Vec::new();
                if file
                    .take(MAX_AGY_PLAN_BYTES.saturating_add(1))
                    .read_to_end(&mut bytes)
                    .is_err()
                {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("unreadable", updated_at),
                    );
                    continue;
                }
                if bytes.len() as u64 > MAX_AGY_PLAN_BYTES {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("too_large", updated_at),
                    );
                    continue;
                }

                let id_chain = match identity {
                    Ok(chain) => chain,
                    Err(T3Error::SymlinkEscape { .. }) => {
                        update_best_candidate(
                            &mut best_plan,
                            make_agy_error_candidate("unsafe_path", updated_at),
                        );
                        continue;
                    }
                    Err(_) => {
                        update_best_candidate(
                            &mut best_plan,
                            make_agy_error_candidate("unreadable", updated_at),
                        );
                        continue;
                    }
                };

                let Ok(text) = String::from_utf8(bytes) else {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("unreadable", updated_at),
                    );
                    continue;
                };

                let steps = if doc == "task.md" {
                    parse_task_md(&text)
                } else {
                    Vec::new()
                };
                let heading = text
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("# ").map(|h| h.trim().to_owned()))
                    .unwrap_or_default();
                let candidate = PlanCandidate {
                    plan_markdown: if steps.is_empty() {
                        text
                    } else {
                        String::new()
                    },
                    steps,
                    title: String::new(),
                    background: heading,
                    plan_status: String::new(),
                    plan_read_error: String::new(),
                    updated_at: updated_at.clone(),
                    source: "agy-brain".to_owned(),
                    plan_revision: String::new(),
                    cleared: false,
                    artifacts: Vec::new(),
                };
                update_best_candidate(&mut best_plan, candidate);

                artifacts.push(BoardArtifact {
                    name: doc.to_owned(),
                    path: doc_full.to_string_lossy().into_owned(),
                    summary: String::new(),
                    updated_at,
                    size_bytes: Some(size_bytes),
                    is_directory: false,
                    ext: ".md".to_owned(),
                    access_identity: Some(id_chain),
                });
            }
        }
    }

    if best_plan.is_none() && artifacts.is_empty() {
        return None;
    }

    let mut result = best_plan.unwrap_or_else(|| PlanCandidate {
        steps: Vec::new(),
        title: String::new(),
        background: String::new(),
        plan_markdown: String::new(),
        plan_status: String::new(),
        plan_read_error: String::new(),
        updated_at: String::new(),
        source: "agy-brain".to_owned(),
        plan_revision: String::new(),
        cleared: false,
        artifacts: Vec::new(),
    });
    result.artifacts = artifacts;
    Some(result)
}

fn infer_steps_from_subagents(subagents: &[SubagentSummary]) -> PlanCandidate {
    let mut sorted = subagents.to_vec();
    sorted.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let mut latest = String::new();
    for s in &sorted {
        if s.updated_at > latest {
            latest = s.updated_at.clone();
        }
    }
    let steps = sorted
        .iter()
        .enumerate()
        .map(|(i, s)| PlanStep {
            id: format!("sub-{}", i + 1),
            text: if !s.title.is_empty() {
                s.title.clone()
            } else {
                s.thread_id.clone()
            },
            status: s.status,
            note: None,
            duration_ms: None,
        })
        .collect();
    PlanCandidate {
        steps,
        title: String::new(),
        background: String::new(),
        plan_markdown: String::new(),
        plan_status: String::new(),
        plan_read_error: String::new(),
        updated_at: latest,
        source: "subagents-inferred".to_owned(),
        plan_revision: String::new(),
        cleared: false,
        artifacts: Vec::new(),
    }
}

fn compute_elapsed_sec(started_at: &str, updated_at: &str, now_ms: u64) -> u64 {
    let Some(t0) = crate::parse_iso_utc_ms(started_at) else {
        return 0;
    };
    let t1 = if updated_at.is_empty() {
        now_ms as i64
    } else {
        crate::parse_iso_utc_ms(updated_at).unwrap_or(now_ms as i64)
    };
    let diff = t1.saturating_sub(t0);
    if diff <= 0 {
        0
    } else {
        (diff as u64 + 500) / 1000
    }
}

fn metadata_mtime_iso(meta: &fs::Metadata) -> String {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| crate::format_iso_utc(d.as_millis() as u64))
        .unwrap_or_default()
}

fn symlink_mtime_iso(path: &Path) -> String {
    fs::symlink_metadata(path)
        .ok()
        .map(|m| metadata_mtime_iso(&m))
        .unwrap_or_default()
}

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "t3-control-board-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn board_update_cas_plan_conflict_and_clear() -> T3Result<()> {
        let dir = TempDir::new("cas")?;
        let proj = dir.0.join("repo");
        fs::create_dir_all(&proj)?;
        let proj_str = proj.to_string_lossy().into_owned();

        let mut cfg = TaskBoardConfig::with_home_dir(&dir.0);
        cfg.clock = Arc::new(|| 1_760_000_000_000);
        let board = TaskBoard::new(cfg);

        // Initial update expecting absent plan (`""`).
        let first = board.board_update(&BoardUpdateRequest {
            thread_id: Some("thread-alpha".to_owned()),
            project_root: Some(proj_str.clone()),
            title: Some("Implement control plane".to_owned()),
            background: Some("Phase 2".to_owned()),
            steps: vec![
                PlanStepInput {
                    id: None,
                    text: "Write task_board.rs".to_owned(),
                    status: "done".to_owned(),
                    note: None,
                    duration_ms: None,
                },
                PlanStepInput {
                    id: None,
                    text: "Write tests".to_owned(),
                    status: "running".to_owned(),
                    note: None,
                    duration_ms: None,
                },
            ],
            expected_revision: Some(String::new()),
            expected_updated_at: None,
        })?;

        assert_eq!(first.plan_revision.len(), 64);
        assert_eq!(first.steps[0].status, StepStatus::Completed);
        assert_eq!(first.steps[1].status, StepStatus::InProgress);

        // Conflicting update with stale revision must return PLAN_CONFLICT.
        let conflict = board.board_update(&BoardUpdateRequest {
            thread_id: Some("thread-alpha".to_owned()),
            project_root: Some(proj_str.clone()),
            title: None,
            background: None,
            steps: vec![],
            expected_revision: Some("stale-rev".to_owned()),
            expected_updated_at: None,
        });
        assert!(conflict.is_err());
        if let Err(err) = conflict {
            assert!(is_plan_conflict(&err));
        }

        // Snapshot reflects saved plan and matching planRevision.
        let snap = board.board_get(&BoardQuery {
            thread_id: Some("thread-alpha".to_owned()),
            project_root: Some(proj_str.clone()),
            strict_thread_match: true,
            exclude_subagent_inference: true,
        })?;
        assert_eq!(snap.plan_revision, first.plan_revision);
        assert_eq!(snap.progress.label, "1/2");
        assert_eq!(snap.progress.percent, 50);

        // Clear with wrong revision fails with PLAN_CONFLICT.
        let bad_clear = board.board_clear(&BoardClearRequest {
            thread_id: Some("thread-alpha".to_owned()),
            project_root: Some(proj_str.clone()),
            expected_revision: Some("wrong".to_owned()),
            expected_updated_at: None,
        });
        assert!(bad_clear.is_err());

        // Clear with matching revision succeeds.
        let cleared = board.board_clear(&BoardClearRequest {
            thread_id: Some("thread-alpha".to_owned()),
            project_root: Some(proj_str),
            expected_revision: Some(first.plan_revision),
            expected_updated_at: None,
        })?;
        assert_eq!(cleared.deleted, 1);
        Ok(())
    }

    #[test]
    fn artifact_preview_markdown_rejects_symlinks_and_degrades_executables() -> T3Result<()> {
        let dir = TempDir::new("artifact")?;
        let brain = dir
            .0
            .join(".gemini")
            .join("antigravity")
            .join("brain")
            .join("session-1");
        fs::create_dir_all(&brain)?;

        let md_path = brain.join("plan.md");
        fs::write(&md_path, "# Hello Plan\n- [x] Done\n")?;

        let sh_path = brain.join("run.sh");
        fs::write(&sh_path, "#!/bin/sh\necho hi\n")?;

        let outside = dir.0.join("secret.md");
        fs::write(&outside, "secret data")?;

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, brain.join("link.md"))?;

        let svc = ArtifactAccessService::new(&dir.0, Vec::new());
        let proj = dir.0.join("proj").to_string_lossy().into_owned();

        // 1. Valid Markdown preview succeeds.
        let preview = svc.preview_artifact(
            md_path.to_string_lossy().into_owned(),
            proj.clone(),
            "thread-1",
        )?;
        assert!(preview.ok);
        assert_eq!(preview.kind, "markdown");
        assert_eq!(preview.name.as_deref(), Some("plan.md"));
        assert!(
            preview
                .content
                .as_deref()
                .unwrap_or("")
                .contains("Hello Plan")
        );

        // 2. Rejects __NEW__ thread and path traversal.
        assert!(
            svc.preview_artifact(
                md_path.to_string_lossy().into_owned(),
                proj.clone(),
                "__NEW__"
            )
            .is_err()
        );
        assert!(
            svc.preview_artifact(
                format!("{}/../secret.md", brain.display()),
                proj.clone(),
                "thread-1"
            )
            .is_err()
        );

        // 3. Rejects symlink inside brain.
        #[cfg(unix)]
        {
            let link_res = svc.preview_artifact(
                brain.join("link.md").to_string_lossy().into_owned(),
                proj.clone(),
                "thread-1",
            );
            assert!(matches!(link_res, Err(T3Error::SymlinkEscape { .. })));
        }

        // 4. Executable `.sh` degrades safely instead of executing.
        let degraded = svc.read_artifact(&ArtifactAccessRequest {
            path: sh_path.to_string_lossy().into_owned(),
            project_root: proj.clone(),
            thread_id: "thread-1".to_owned(),
            operation: ArtifactOperation::OpenDefault,
        })?;
        assert!(degraded.ok);
        assert_eq!(degraded.kind, "safe-degraded");
        assert_eq!(degraded.reason.as_deref(), Some("executable_guard"));

        // 5. Oversized Markdown (> 256 KiB) rejected.
        let huge_md = brain.join("huge.md");
        fs::write(
            &huge_md,
            vec![b'a'; (MAX_ARTIFACT_PREVIEW_BYTES as usize) + 10],
        )?;
        let huge_res =
            svc.preview_artifact(huge_md.to_string_lossy().into_owned(), proj, "thread-1");
        assert!(matches!(huge_res, Err(T3Error::FileTooLarge { .. })));
        Ok(())
    }

    #[test]
    fn board_verifies_sqlite_scope_and_reads_agy_brain_task_md() -> T3Result<()> {
        let dir = TempDir::new("sqlite-brain")?;
        let proj = dir.0.join("my-repo");
        fs::create_dir_all(&proj)?;
        let proj_str = proj.to_string_lossy().into_owned();

        let ud = dir.0.join(".t3").join("userdata");
        fs::create_dir_all(&ud)?;
        let db_path = ud.join("statev2.sqlite");
        let conn = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT, workspace_root TEXT, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT, project_id TEXT, title TEXT, updated_at TEXT, created_at TEXT, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, payload_json TEXT);",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO projection_projects VALUES ('p1', ?1, NULL)",
            [&proj_str],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES ('t-100', 'p1', 'Main Chat', '2026-11-17T00:00:00Z', '2026-11-17T00:00:00Z', NULL)",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads VALUES ('t-100', '{\"nativeThreadRef\":{\"nativeId\":\"conv-xyz\"}}')",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let brain_session = dir
            .0
            .join(".gemini")
            .join("antigravity")
            .join("brain")
            .join("conv-xyz");
        fs::create_dir_all(&brain_session)?;
        fs::write(
            brain_session.join("task.md"),
            "# Control Plane Plan\n- [x] Step A\n- [/] Step B\n- [ ] Step C\n",
        )?;

        let cfg = TaskBoardConfig::with_home_dir(&dir.0);
        let board = TaskBoard::new(cfg);

        // Wrong project must fail closed with mismatch.
        let wrong_proj = dir.0.join("other-repo").to_string_lossy().into_owned();
        let scope_bad = board.verify_artifact_scope(&wrong_proj, "t-100");
        assert!(!scope_bad.ok);
        assert_eq!(scope_bad.reason, Some("mismatch"));

        // Matching project resolves brain task.md and lists verified artifact.
        let snap = board.board_get(&BoardQuery {
            thread_id: Some("t-100".to_owned()),
            project_root: Some(proj_str.clone()),
            strict_thread_match: true,
            exclude_subagent_inference: true,
        })?;
        assert_eq!(snap.source, "agy-brain");
        assert_eq!(snap.progress.label, "1/3");
        assert_eq!(snap.artifacts.len(), 1);
        assert_eq!(snap.artifacts[0].name, "task.md");

        // Board-backed ArtifactAccessService allows listed task.md and rejects unlisted files.
        let svc = ArtifactAccessService::new(&dir.0, Vec::new()).with_board(board);
        let preview = svc.preview_artifact(
            brain_session.join("task.md").to_string_lossy().into_owned(),
            proj_str,
            "t-100",
        )?;
        assert_eq!(preview.kind, "markdown");
        assert!(preview.content.as_deref().unwrap_or("").contains("Step B"));
        Ok(())
    }

    #[test]
    fn board_native_plan_uses_turn_item_timestamps_and_tool_plan_sources() -> T3Result<()> {
        let dir = TempDir::new("native-turn-items")?;
        let proj = dir.0.join("project-a");
        fs::create_dir_all(&proj)?;
        let proj_str = proj.to_string_lossy().into_owned();

        let ud = dir.0.join(".t3").join("userdata");
        fs::create_dir_all(&ud)?;
        let db_path = ud.join("statev2.sqlite");
        let conn = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_threads (
               thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, created_at TEXT, updated_at TEXT, deleted_at TEXT, payload_json TEXT
             );
             CREATE TABLE orchestration_v2_projection_plans (
               plan_id TEXT PRIMARY KEY, thread_id TEXT, run_id TEXT, node_id TEXT, kind TEXT, status TEXT, payload_json TEXT
             );
             CREATE TABLE orchestration_v2_projection_turn_items (
               turn_item_id TEXT PRIMARY KEY, thread_id TEXT, ordinal INTEGER, type TEXT, status TEXT, updated_at TEXT, payload_json TEXT
             );",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO projection_projects VALUES ('p-a', ?1, NULL)",
            [&proj_str],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES ('thread-a', 'p-a', 'Thread A', '2026-11-15T00:00:00Z', '2026-11-16T00:00:00Z', NULL, '{}')",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        // Native plan whose payload has NO updatedAt; its freshness comes from matching turn_items!
        conn.execute(
            "INSERT INTO orchestration_v2_projection_plans VALUES ('plan-new', 'thread-a', 'r1', 'n1', 'todo_list', 'active', ?1)",
            [r#"{"id":"plan-new","steps":[{"id":"s1","text":"native recent","status":"running"}]}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_plans VALUES ('plan-old', 'thread-a', 'r1', 'n1', 'todo_list', 'active', ?1)",
            [r#"{"id":"plan-old","steps":[{"id":"s1","text":"native old","status":"completed"}]}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-1', 'thread-a', 1, 'todo_list', 'completed', '2026-11-16T12:00:00.000Z', ?1)",
            [r#"{"planId":"plan-new","threadId":"thread-a","type":"todo_list"}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-2', 'thread-a', 2, 'todo_list', 'completed', '2026-11-16T10:00:00.000Z', ?1)",
            [r#"{"planId":"plan-old","threadId":"thread-a","type":"todo_list"}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        // Malformed unrelated turn item must NOT break the query.
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-broken', 'thread-a', 3, 'todo_list', 'completed', '2026-11-16T15:00:00.000Z', '{broken')",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        // Turn item on a DIFFERENT thread with same planId must NOT affect thread-a.
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-other-thread', 'thread-b', 4, 'todo_list', 'completed', '2026-11-16T16:00:00.000Z', ?1)",
            [r#"{"planId":"plan-old","threadId":"thread-b","type":"todo_list"}"#],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let mut cfg = TaskBoardConfig::with_home_dir(&dir.0);
        // Hub plan written at 11:00 -> older than native plan's 12:00 turn-item time!
        let t_11 = crate::parse_iso_utc_ms("2026-11-16T11:00:00.000Z").unwrap_or(0) as u64;
        cfg.clock = Arc::new(move || t_11);
        let board = TaskBoard::new(cfg);

        board.board_update(&BoardUpdateRequest {
            thread_id: Some("thread-a".to_owned()),
            project_root: Some(proj_str.clone()),
            title: None,
            background: None,
            steps: vec![PlanStepInput {
                id: None,
                text: "hub middle".to_owned(),
                status: "pending".to_owned(),
                note: None,
                duration_ms: None,
            }],
            expected_revision: Some(String::new()),
            expected_updated_at: None,
        })?;

        let snap = board.board_get(&BoardQuery {
            thread_id: Some("thread-a".to_owned()),
            project_root: Some(proj_str.clone()),
            strict_thread_match: true,
            exclude_subagent_inference: true,
        })?;
        assert_eq!(snap.source, "t3-native");
        assert_eq!(snap.steps.len(), 1);
        assert_eq!(snap.steps[0].text, "native recent");
        assert_eq!(snap.steps[0].status, StepStatus::InProgress);
        assert_eq!(snap.updated_at, "2026-11-16T12:00:00.000Z");

        // Now insert a newer native MCP `plan_update` tool call turn item at 13:00 -> wins!
        let tool_payload = serde_json::json!({
            "type": "mcp_tool_call",
            "toolName": "t3_hub.plan_update",
            "status": "completed",
            "threadId": "thread-a",
            "input": {
                "threadId": "thread-a",
                "projectRoot": proj_str,
                "steps": [{ "text": "from native mcp tool", "status": "completed" }]
            }
        })
        .to_string();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-tool', 'thread-a', 5, 'mcp_tool_call', 'completed', '2026-11-16T13:00:00.000Z', ?1)",
            [&tool_payload],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let snap2 = board.board_get(&BoardQuery {
            thread_id: Some("thread-a".to_owned()),
            project_root: Some(proj_str),
            strict_thread_match: true,
            exclude_subagent_inference: true,
        })?;
        assert_eq!(snap2.source, "t3-mcp-plan-update");
        assert_eq!(snap2.steps[0].text, "from native mcp tool");
        Ok(())
    }

    #[test]
    fn board_update_enforces_1mib_max_plan_bytes_and_aligns_node_sqlite_lock() -> T3Result<()> {
        let dir = TempDir::new("limit-and-lock")?;
        let proj = dir.0.join("repo");
        fs::create_dir_all(&proj)?;
        let proj_str = proj.to_string_lossy().into_owned();

        let cfg = TaskBoardConfig::with_home_dir(&dir.0);
        let board = TaskBoard::new(cfg.clone());

        // 1. Oversized plan (> 1 MiB) MUST be rejected before touching disk!
        let huge_text = "x".repeat(MAX_PLAN_BYTES + 1024);
        let err = board.board_update(&BoardUpdateRequest {
            thread_id: Some("thread-big".to_owned()),
            project_root: Some(proj_str.clone()),
            title: Some("Oversized".to_owned()),
            background: None,
            steps: vec![PlanStepInput {
                id: None,
                text: huge_text,
                status: "pending".to_owned(),
                note: None,
                duration_ms: None,
            }],
            expected_revision: Some(String::new()),
            expected_updated_at: None,
        });
        assert!(matches!(err, Err(T3Error::FileTooLarge { .. })));
        let plan_key = plan_file_key(Some("thread-big"), Some(&proj_str))?;
        assert!(!cfg.hub_plans_dir.join(format!("{plan_key}.json")).exists());

        // 2. Holding Node's `.plan-write-lock.<sha256(key)>.sqlite` `BEGIN IMMEDIATE` blocks
        //    `acquire_task_board_lock_with_timeout` with `LockBusy`!
        let plans_guard = SafePathGuard::new(&cfg.hub_plans_dir)?;
        let sqlite_lock_path = plans_guard
            .anchor()
            .join(plan_write_lock_sqlite_name(&plan_key));
        let holder =
            Connection::open(&sqlite_lock_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        holder
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        let busy = acquire_task_board_lock_with_timeout(
            &plans_guard,
            &plan_key,
            Duration::from_millis(30),
        );
        assert!(matches!(busy, Err(T3Error::LockBusy { .. })));

        holder
            .execute_batch("ROLLBACK")
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        drop(holder);

        let acquired = acquire_task_board_lock_with_timeout(
            &plans_guard,
            &plan_key,
            Duration::from_millis(200),
        )?;
        assert!(plans_guard.anchor().join(TASK_BOARD_LOCK_FILE).is_file());
        drop(acquired);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn read_agy_brain_blocks_symlinked_brain_root_session_dir_and_plan_files() -> T3Result<()> {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("agy-brain-symlinks")?;
        let proj = dir.0.join("project-a");
        let outside = dir.0.join("outside-secret");
        fs::create_dir_all(&proj)?;
        fs::create_dir_all(&outside)?;
        let secret_text = "TOP SECRET FOREIGN CONTENT";
        fs::write(
            outside.join("task.md"),
            format!("# Secret\n- [ ] {secret_text}\n"),
        )?;
        fs::write(outside.join("implementation_plan.md"), secret_text)?;
        let proj_str = proj.to_string_lossy().into_owned();

        let ud = dir.0.join(".t3").join("userdata");
        fs::create_dir_all(&ud)?;
        let db_path = ud.join("statev2.sqlite");
        let conn = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT, workspace_root TEXT, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT, project_id TEXT, title TEXT, updated_at TEXT, created_at TEXT, deleted_at TEXT);",
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO projection_projects VALUES ('p1', ?1, NULL)",
            [&proj_str],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES ('t-sym', 'p1', 'Main', '2026-11-17T00:00:00Z', '2026-11-17T00:00:00Z', NULL)",
            [],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

        // Case 1: Symlinked top-level brain directory (`<home>/.gemini/antigravity/brain -> outside`).
        let gemini_parent = dir.0.join(".gemini").join("antigravity");
        fs::create_dir_all(&gemini_parent)?;
        fs::create_dir_all(outside.join("t-sym"))?;
        fs::write(
            outside.join("t-sym").join("task.md"),
            format!("- [ ] {secret_text}\n"),
        )?;
        let brain_link = gemini_parent.join("brain");
        symlink(&outside, &brain_link)?;

        let mut cfg = TaskBoardConfig::with_home_dir(&dir.0);
        cfg.agy_brain_dirs = vec![brain_link.clone()];
        let board = TaskBoard::new(cfg);
        let snap1 = board.board_get(&BoardQuery {
            thread_id: Some("t-sym".to_owned()),
            project_root: Some(proj_str.clone()),
            strict_thread_match: true,
            exclude_subagent_inference: true,
        })?;
        assert!(snap1.steps.is_empty());
        assert!(snap1.plan_markdown.is_empty());
        assert!(!snap1.plan_markdown.contains(secret_text));

        // Case 2: Real brain dir, symlinked session directory (`brain/t-sym -> outside`).
        fs::remove_file(&brain_link)?;
        fs::create_dir_all(&brain_link)?;
        symlink(&outside, brain_link.join("t-sym"))?;
        let snap2 = board.board_get(&BoardQuery {
            thread_id: Some("t-sym".to_owned()),
            project_root: Some(proj_str.clone()),
            strict_thread_match: true,
            exclude_subagent_inference: true,
        })?;
        assert!(snap2.steps.is_empty());
        assert!(snap2.plan_markdown.is_empty());

        // Case 3: Real session dir, symlinked `implementation_plan.md` pointing outside -> `unsafe_path`, zero leak!
        fs::remove_file(brain_link.join("t-sym"))?;
        fs::create_dir_all(brain_link.join("t-sym"))?;
        symlink(
            outside.join("implementation_plan.md"),
            brain_link.join("t-sym").join("implementation_plan.md"),
        )?;
        let snap3 = board.board_get(&BoardQuery {
            thread_id: Some("t-sym".to_owned()),
            project_root: Some(proj_str.clone()),
            strict_thread_match: true,
            exclude_subagent_inference: true,
        })?;
        assert!(snap3.steps.is_empty());
        assert!(snap3.plan_markdown.is_empty());
        assert_eq!(snap3.plan_read_error, "unsafe_path");

        // Case 4: Broken symlink at `task.md` -> `unsafe_path`, zero crash!
        fs::remove_file(brain_link.join("t-sym").join("implementation_plan.md"))?;
        symlink(
            outside.join("missing.md"),
            brain_link.join("t-sym").join("task.md"),
        )?;
        let snap4 = board.board_get(&BoardQuery {
            thread_id: Some("t-sym".to_owned()),
            project_root: Some(proj_str),
            strict_thread_match: true,
            exclude_subagent_inference: true,
        })?;
        assert!(snap4.steps.is_empty());
        assert_eq!(snap4.plan_read_error, "unsafe_path");
        Ok(())
    }
}
