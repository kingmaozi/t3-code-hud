//! Zero-LLM deterministic stall detection over live turn items.
//!
//! Pure functions only: no IO, no model calls. Conservatively mirrors
//! `whip_engine` stall thresholds so the fleet worker can project a read-only
//! stall report onto `companion_fleet_threads` without minting dispatches.

use crate::workspace::LiveTurnItem;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub struct StallInput<'a> {
    pub scope_key: &'a str,
    pub seq: i64,
    pub diff_changed: bool,
    pub test_changed: bool,
    pub idle_stall_count: i64,
    pub recent_items: &'a [LiveTurnItem],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallSeverity {
    Ok,
    Warn,
    Stuck,
}

impl StallSeverity {
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Stuck => "stuck",
        }
    }

    #[must_use]
    pub fn from_stored(raw: &str) -> Self {
        match raw {
            "warn" => Self::Warn,
            "stuck" => Self::Stuck,
            _ => Self::Ok,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StallReport {
    pub repeat_tool_count: i64,
    pub repeat_error_count: i64,
    pub zero_diff_turns: i64,
    pub spinning_on: String,
    pub severity: StallSeverity,
    pub suggested_action: String,
}

const WINDOW_ITEMS: usize = 20;
const MAX_SPINNING_CHARS: usize = 64;

fn normalize_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn is_error_item(item: &LiveTurnItem) -> bool {
    let status = item.status.to_lowercase();
    if status.contains("error") || status.contains("failed") {
        return true;
    }
    let label = item.label.to_lowercase();
    label.contains("error")
        || label.contains("fail")
        || label.contains("失败")
        || label.contains("错误")
}

fn clean_spinning_label(label: &str) -> String {
    label
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_SPINNING_CHARS)
        .collect()
}

#[must_use]
pub const fn classify_stall(
    repeat_tool_count: i64,
    repeat_error_count: i64,
    zero_diff_turns: i64,
) -> (StallSeverity, &'static str) {
    let severity = if zero_diff_turns >= 3 || repeat_error_count >= 3 || repeat_tool_count >= 5 {
        StallSeverity::Stuck
    } else if zero_diff_turns == 2 || repeat_tool_count >= 3 || repeat_error_count >= 2 {
        StallSeverity::Warn
    } else {
        StallSeverity::Ok
    };
    let suggested_action = match severity {
        StallSeverity::Ok => "continue",
        StallSeverity::Stuck => "switch_approach",
        StallSeverity::Warn => {
            if zero_diff_turns < 2 && repeat_error_count < 2 {
                "watch"
            } else {
                "surface_needs_you"
            }
        }
    };
    (severity, suggested_action)
}

#[must_use]
pub fn detect_stall(input: &StallInput<'_>) -> StallReport {
    detect_stall_with_raw_spinning(input).0
}

/// Same deterministic detection as [`detect_stall`], also returning the full
/// untruncated winning label so persistence paths can run `SessionVault`
/// redaction BEFORE truncating to 64 characters.
#[must_use]
pub fn detect_stall_with_raw_spinning(input: &StallInput<'_>) -> (StallReport, String) {
    // Zero-diff turns only mirror the whip-owned idle counter; never increment
    // here, or the fleet projection would double-count against whip_engine.
    let zero_diff_turns = input.idle_stall_count.max(0);
    let (repeat_tool_count, repeat_error_count, raw_spinning) = window_counts(input);
    let (severity, suggested_action) =
        classify_stall(repeat_tool_count, repeat_error_count, zero_diff_turns);
    let report = StallReport {
        repeat_tool_count,
        repeat_error_count,
        zero_diff_turns,
        spinning_on: clean_spinning_label(&raw_spinning),
        severity,
        suggested_action: suggested_action.to_owned(),
    };
    (report, raw_spinning)
}

fn window_counts(input: &StallInput<'_>) -> (i64, i64, String) {
    let start = input.recent_items.len().saturating_sub(WINDOW_ITEMS);
    let window = &input.recent_items[start..];
    let mut counts: HashMap<(String, String), i64> = HashMap::new();
    let mut error_counts: HashMap<(String, String), i64> = HashMap::new();
    let mut first_label: HashMap<(String, String), String> = HashMap::new();
    let mut first_seen: HashMap<(String, String), usize> = HashMap::new();
    for (idx, item) in window.iter().enumerate() {
        let key = (item.item_type.clone(), normalize_label(&item.label));
        *counts.entry(key.clone()).or_insert(0) += 1;
        first_label
            .entry(key.clone())
            .or_insert_with(|| item.label.clone());
        first_seen.entry(key).or_insert(idx);
        if is_error_item(item) {
            let ekey = (item.item_type.clone(), normalize_label(&item.label));
            *error_counts.entry(ekey).or_insert(0) += 1;
        }
    }
    let repeat_tool_count = counts.values().copied().max().unwrap_or(0);
    let repeat_error_count = error_counts.values().copied().max().unwrap_or(0);
    let mut best_key: Option<&(String, String)> = None;
    for key in counts.keys() {
        let better = match best_key {
            None => true,
            Some(current) => {
                let count = counts.get(key).copied().unwrap_or(0);
                let best_count = counts.get(current).copied().unwrap_or(0);
                count > best_count
                    || (count == best_count
                        && first_seen.get(key).copied().unwrap_or(usize::MAX)
                            < first_seen.get(current).copied().unwrap_or(usize::MAX))
            }
        };
        if better {
            best_key = Some(key);
        }
    }
    let raw_spinning = best_key
        .and_then(|key| first_label.get(key))
        .cloned()
        .unwrap_or_default();
    (repeat_tool_count, repeat_error_count, raw_spinning)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(item_type: &str, status: &str, label: &str) -> LiveTurnItem {
        LiveTurnItem {
            item_type: item_type.to_owned(),
            status: status.to_owned(),
            label: label.to_owned(),
        }
    }

    fn detect(idle: i64, items: &[LiveTurnItem]) -> StallReport {
        detect_stall(&StallInput {
            scope_key: "local:p1::wt:t1",
            seq: 7,
            diff_changed: false,
            test_changed: false,
            idle_stall_count: idle,
            recent_items: items,
        })
    }

    #[test]
    fn empty_and_idle_mirror_never_increments() {
        let ok = detect(0, &[]);
        assert_eq!(ok.severity, StallSeverity::Ok);
        assert_eq!(ok.suggested_action, "continue");
        assert_eq!(ok.zero_diff_turns, 0);
        assert_eq!(detect(1, &[]).zero_diff_turns, 1);
        assert_eq!(detect(1, &[]).severity, StallSeverity::Ok);
        assert_eq!(detect(-4, &[]).zero_diff_turns, 0);
        // Mirroring only: repeated detection must not self-increment.
        assert_eq!(detect(2, &[]).zero_diff_turns, 2);
        assert_eq!(detect(2, &[]).zero_diff_turns, 2);
        let warn = detect(2, &[]);
        assert_eq!(warn.severity, StallSeverity::Warn);
        assert_eq!(warn.suggested_action, "surface_needs_you");
        let stuck = detect(3, &[]);
        assert_eq!(stuck.severity, StallSeverity::Stuck);
        assert_eq!(stuck.suggested_action, "switch_approach");
    }

    #[test]
    fn repeat_tool_thresholds_and_normalization() {
        let items: Vec<LiveTurnItem> = ["cargo test", " Cargo   Test ", "cargo test"]
            .iter()
            .map(|label| item("tool", "done", label))
            .collect();
        let report = detect(0, &items);
        assert_eq!(report.repeat_tool_count, 3);
        assert_eq!(report.repeat_error_count, 0);
        assert_eq!(report.severity, StallSeverity::Warn);
        assert_eq!(report.suggested_action, "watch");
        assert_eq!(report.spinning_on, "cargo test");

        let five: Vec<LiveTurnItem> = (0..5).map(|_| item("tool", "done", "cargo test")).collect();
        let stuck = detect(0, &five);
        assert_eq!(stuck.repeat_tool_count, 5);
        assert_eq!(stuck.severity, StallSeverity::Stuck);
        assert_eq!(stuck.suggested_action, "switch_approach");
    }

    #[test]
    fn repeat_error_status_and_label_case_insensitive() {
        let items = vec![
            item("tool", "FAILED", "run checks"),
            item("tool", "failed", "run checks"),
            item("tool", "done", "Error: boom"),
            item("tool", "done", "error: boom"),
        ];
        let report = detect(0, &items);
        assert_eq!(report.repeat_error_count, 2);
        assert_eq!(report.severity, StallSeverity::Warn);
        assert_eq!(report.suggested_action, "surface_needs_you");

        let three: Vec<LiveTurnItem> = (0..3).map(|_| item("tool", "error", "失败重试")).collect();
        let stuck = detect(0, &three);
        assert_eq!(stuck.repeat_error_count, 3);
        assert_eq!(stuck.severity, StallSeverity::Stuck);
    }

    #[test]
    fn only_last_twenty_items_count() {
        let mut items: Vec<LiveTurnItem> = (0..5).map(|_| item("tool", "done", "stale")).collect();
        items.extend((0..20).map(|i| item("tool", "done", &format!("unique-{i}"))));
        let report = detect(0, &items);
        assert_eq!(report.repeat_tool_count, 1);
        assert_eq!(report.spinning_on, "unique-0");
    }

    #[test]
    fn spinning_on_strips_control_chars_and_caps_at_64_chars() {
        let long_label = format!("{}\u{0007}{}", "界".repeat(80), "tail");
        let items: Vec<LiveTurnItem> = (0..5).map(|_| item("tool", "done", &long_label)).collect();
        let report = detect(0, &items);
        assert_eq!(report.spinning_on.chars().count(), 64);
        assert!(!report.spinning_on.chars().any(char::is_control));
        assert!(report.spinning_on.starts_with('界'));
    }

    #[test]
    fn report_json_uses_camel_case_and_snake_severity() {
        let report = detect(3, &[]);
        let value = serde_json::to_value(&report).unwrap_or_default();
        assert_eq!(value["zeroDiffTurns"], 3);
        assert_eq!(value["repeatToolCount"], 0);
        assert_eq!(value["repeatErrorCount"], 0);
        assert_eq!(value["spinningOn"], "");
        assert_eq!(value["severity"], "stuck");
        assert_eq!(value["suggestedAction"], "switch_approach");
        let warn = serde_json::to_value(detect(2, &[])).unwrap_or_default();
        assert_eq!(warn["severity"], "warn");
        assert_eq!(
            serde_json::to_value(detect(0, &[])).unwrap_or_default()["severity"],
            "ok"
        );
    }
}
