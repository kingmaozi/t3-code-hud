//! Task board engine (header plan ring) and zero-trust artifact safe access.
//!
//! Aligned with `src/hub-task-board.cjs` and `src/hub-artifact-access.cjs`:
//! - `board_get`, `board_update` (canonical SHA-256 `planRevision`, `PLAN_CONFLICT`
//!   CAS check, `FlockGuard` write serialization, `SafePathGuard::atomic_write_0600`),
//!   and `board_clear`.
//! - `read_artifact` / `preview_artifact` with strict root containment, non-symlink
//!   and `(dev, ino)` entity pinning, `<= 256 KiB` Markdown preview, and safe
//!   degradation (`safe-degraded`) for executable files.

mod agy_brain;
mod artifact;
mod artifact_identity;
mod board;
mod board_write;
mod lock;
mod parse;
mod sqlite;
mod types;

#[cfg(test)]
mod tests;

pub use artifact::ArtifactAccessService;
pub use artifact_identity::{capture_artifact_identity, is_dangerous_executable};
pub use board::TaskBoard;
pub use lock::{
    MAX_AGY_PLAN_BYTES, MAX_ARTIFACT_PREVIEW_BYTES, MAX_PLAN_BYTES, PLAN_CONFLICT_CODE,
    TASK_BOARD_LOCK_FILE, TaskBoardLockGuard, acquire_task_board_lock, plan_write_lock_sqlite_name,
};
pub use parse::{
    compute_progress, is_plan_conflict, normalize_step_status, parse_task_md, plan_file_key,
    plan_record_revision, plan_revision, validate_plan_input,
};
pub use types::{
    ArtifactAccessRequest, ArtifactAccessResponse, ArtifactEntityEntry, ArtifactIdentity,
    ArtifactOperation, ArtifactScopeResult, BoardArtifact, BoardClearRequest, BoardClearResult,
    BoardQuery, BoardSnapshot, BoardUpdateRequest, BoardUpdateResult, PlanProgress, PlanStep,
    PlanStepInput, StepStatus, SubagentSummary, TaskBoardConfig,
};
