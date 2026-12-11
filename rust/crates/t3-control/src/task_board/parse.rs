use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Map, Value};
use t3_core::{T3Error, T3Result, canonical_project_path, sha256_hex, slugify};

use super::lock::PLAN_CONFLICT_CODE;
use super::types::{PlanCandidate, PlanProgress, PlanStep, StepStatus};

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

pub(super) fn plan_conflict_error() -> T3Error {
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

pub(super) fn same_project(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let ca = canonical_project_path(Path::new(a)).unwrap_or_else(|_| PathBuf::from(a));
    let cb = canonical_project_path(Path::new(b)).unwrap_or_else(|_| PathBuf::from(b));
    ca == cb
}

pub(super) fn assert_plan_version(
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

pub(super) fn is_valid_plan_filename(name: &str) -> bool {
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

pub(super) fn compute_elapsed_sec(started_at: &str, updated_at: &str, now_ms: u64) -> u64 {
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

pub(super) fn metadata_mtime_iso(meta: &fs::Metadata) -> String {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| crate::format_iso_utc(d.as_millis() as u64))
        .unwrap_or_default()
}

pub(super) fn symlink_mtime_iso(path: &Path) -> String {
    fs::symlink_metadata(path)
        .ok()
        .map(|m| metadata_mtime_iso(&m))
        .unwrap_or_default()
}

pub(super) fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
