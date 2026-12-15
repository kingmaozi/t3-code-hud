use std::path::Path;

use t3_core::{T3Error, T3Result};

use super::board::TaskBoard;
use super::lock::{MAX_PLAN_BYTES, acquire_task_board_lock};
use super::parse::{
    assert_plan_version, is_valid_plan_filename, normalize_step_status, plan_file_key,
    plan_revision, validate_plan_input,
};
use super::types::{
    BoardClearRequest, BoardClearResult, BoardUpdateRequest, BoardUpdateResult, PlanStep,
};

impl TaskBoard {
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

        self.queue_mirror(tid, root, None);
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
        self.queue_mirror(tid, root, Some(crate::format_iso_utc(self.now_ms())));
        Ok(BoardClearResult { deleted })
    }
}
