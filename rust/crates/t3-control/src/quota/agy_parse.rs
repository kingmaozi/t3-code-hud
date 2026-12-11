use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;
use t3_core::{SafePathGuard, T3Error, T3Result};

use super::types::{
    MAX_VALID_RESET_MS, MIN_VALID_RESET_MS, POSIX_ENV_ALLOWLIST, QuotaWindow,
    parse_timestamp_ms_value,
};

/// Parsed semver triple with optional prerelease tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Semver {
    /// Major version.
    pub major: u64,
    /// Minor version.
    pub minor: u64,
    /// Patch version.
    pub patch: u64,
    /// Prerelease identifiers.
    pub prerelease: Vec<String>,
    /// Canonical string representation.
    pub raw: String,
}

/// Parses a semantic version string (`v?X.Y.Z[-pre][+build]`).
#[must_use]
pub fn parse_semver(input: &str) -> Option<Semver> {
    static SEMVER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = SEMVER_RE
        .get_or_init(|| {
            Regex::new(r"^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$").ok()
        })
        .as_ref()?;
    let caps = re.captures(input.trim())?;
    let major = caps.get(1)?.as_str().parse::<u64>().ok()?;
    let minor = caps.get(2)?.as_str().parse::<u64>().ok()?;
    let patch = caps.get(3)?.as_str().parse::<u64>().ok()?;
    let pre_str = caps.get(4).map(|m| m.as_str());
    let prerelease = pre_str
        .map(|s| s.split('.').map(ToOwned::to_owned).collect())
        .unwrap_or_default();
    let raw = match pre_str {
        Some(p) => format!("{major}.{minor}.{patch}-{p}"),
        None => format!("{major}.{minor}.{patch}"),
    };
    Some(Semver {
        major,
        minor,
        patch,
        prerelease,
        raw,
    })
}

/// Parses strict single-line `<bin> --version` output matching L1 gate rules.
#[must_use]
pub fn parse_strict_cli_version_output(text: &str) -> Option<Semver> {
    static CLI_VER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static BARE_VER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() != 1 {
        return None;
    }
    let line = lines[0];
    let cli_re = CLI_VER_RE
        .get_or_init(|| {
            Regex::new(
                r"(?i)^(?:antigravity|agy)(?:\s+cli)?\s+v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?:\+[0-9A-Za-z.-]+)?$",
            )
            .ok()
        })
        .as_ref()?;
    if let Some(caps) = cli_re.captures(line) {
        return parse_semver(caps.get(1)?.as_str());
    }
    let bare_re = BARE_VER_RE
        .get_or_init(|| {
            Regex::new(r"^v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?:\+[0-9A-Za-z.-]+)?$").ok()
        })
        .as_ref()?;
    let caps = bare_re.captures(line)?;
    parse_semver(caps.get(1)?.as_str())
}

/// Compares two semver strings (`Some(Ordering)` when both are valid).
#[must_use]
pub fn compare_semver(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    let pa = parse_semver(a)?;
    let pb = parse_semver(b)?;
    let core = (pa.major, pa.minor, pa.patch).cmp(&(pb.major, pb.minor, pb.patch));
    if core != Ordering::Equal {
        return Some(core);
    }
    match (pa.prerelease.is_empty(), pb.prerelease.is_empty()) {
        (true, true) => Some(Ordering::Equal),
        (true, false) => Some(Ordering::Greater),
        (false, true) => Some(Ordering::Less),
        (false, false) => {
            let max_len = pa.prerelease.len().max(pb.prerelease.len());
            for i in 0..max_len {
                match (pa.prerelease.get(i), pb.prerelease.get(i)) {
                    (None, Some(_)) => return Some(Ordering::Less),
                    (Some(_), None) => return Some(Ordering::Greater),
                    (Some(ai), Some(bi)) if ai != bi => {
                        match (ai.parse::<u64>(), bi.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => return Some(na.cmp(&nb)),
                            (Ok(_), Err(_)) => return Some(Ordering::Less),
                            (Err(_), Ok(_)) => return Some(Ordering::Greater),
                            (Err(_), Err(_)) => return Some(ai.cmp(bi)),
                        }
                    }
                    _ => {}
                }
            }
            Some(Ordering::Equal)
        }
    }
}

/// Parses JSON objects line-by-line or as a single document from CLI output.
fn parse_json_objects(text: &str) -> Vec<Value> {
    let mut objects = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if (line.starts_with('{') || line.starts_with('['))
            && let Ok(val) = serde_json::from_str::<Value>(line)
            && (val.is_object() || val.is_array())
        {
            objects.push(val);
        }
    }
    if objects.is_empty() {
        let trimmed = text.trim();
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && (val.is_object() || val.is_array())
        {
            objects.push(val);
        }
    }
    objects
}

fn node_indicates_model_turn(node: &Value) -> bool {
    let Some(obj) = node.as_object() else {
        return false;
    };
    if let Some(turns) = obj.get("num_turns").and_then(Value::as_f64)
        && turns > 0.0
    {
        return true;
    }
    if let Some(cid) = obj.get("conversation_id").and_then(Value::as_str)
        && !cid.trim().is_empty()
    {
        return true;
    }
    false
}

/// L2 guardrail: detects whether CLI output shows any model turn (`num_turns > 0`
/// or non-empty `conversation_id`) — including partial/unclosed JSON streams.
#[must_use]
pub fn output_shows_model_turn(text: &str) -> bool {
    static NUM_TURNS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CONV_ID_RE: OnceLock<Option<Regex>> = OnceLock::new();
    if text.trim().is_empty() {
        return false;
    }
    for obj in parse_json_objects(text) {
        if node_indicates_model_turn(&obj) {
            return true;
        }
        if let Some(stats) = obj.get("stats")
            && node_indicates_model_turn(stats)
        {
            return true;
        }
        if let Some(res) = obj.get("result")
            && node_indicates_model_turn(res)
        {
            return true;
        }
    }
    if let Some(re) = NUM_TURNS_RE
        .get_or_init(|| Regex::new(r#""num_turns"\s*:\s*(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)"#).ok())
        .as_ref()
    {
        for caps in re.captures_iter(text) {
            if let Some(raw) = caps.get(1)
                && let Ok(n) = raw.as_str().parse::<f64>()
                && n > 0.0
            {
                return true;
            }
        }
    }
    if let Some(re) = CONV_ID_RE
        .get_or_init(|| Regex::new(r#""conversation_id"\s*:\s*("(?:[^"\\]|\\.)*")"#).ok())
        .as_ref()
    {
        for caps in re.captures_iter(text) {
            if let Some(raw) = caps.get(1)
                && let Ok(s) = serde_json::from_str::<String>(raw.as_str())
                && !s.trim().is_empty()
            {
                return true;
            }
        }
    }
    false
}

/// L3 guardrail: detects interactive sign-in / unauthenticated output.
#[must_use]
pub fn output_looks_signed_out(text: &str) -> bool {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    if text.trim().is_empty() {
        return false;
    }
    let pats = PATTERNS.get_or_init(|| {
        [
            r"(?i)authentication\s+required\.\s*please\s+visit\s+the\s+url",
            r"(?i)\bauthentication\s+required\b",
            r"(?i)\bnot\s+logged\s+in\b",
            r"(?i)\bnot\s+signed\s+in\b",
            r"(?i)\bunauthenticated\b",
            r"(?i)\brun\s+(?:agy|antigravity)\s+login\b",
            r"(?i)\bno\s+credentials\b",
            r#"(?i)AGY_ERROR[^\r\n]*(?:status\s*[=:]\s*["']?UNAUTHENTICATED["']?|error_code\s*[=:]\s*["']?401["']?)"#,
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    });
    if pats.iter().any(|re| re.is_match(text)) {
        return true;
    }
    for obj in parse_json_objects(text) {
        let status = obj
            .get("status")
            .or_else(|| obj.get("error").and_then(|e| e.get("status")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        if status == "UNAUTHENTICATED" {
            return true;
        }
        let err_code = obj
            .get("error_code")
            .or_else(|| obj.get("errorCode"))
            .or_else(|| obj.get("error").and_then(|e| e.get("error_code")))
            .or_else(|| obj.get("error").and_then(|e| e.get("code")))
            .and_then(Value::as_i64);
        if err_code == Some(401) {
            let is_agy_err = obj.get("type").and_then(Value::as_str) == Some("AGY_ERROR")
                || obj.get("error").and_then(Value::as_str) == Some("AGY_ERROR")
                || status == "ERROR"
                || status == "FAILED"
                || text.contains("AGY_ERROR");
            if is_agy_err {
                return true;
            }
        }
    }
    false
}

/// L4 guardrail: builds a minimal allowlist non-interactive environment for AGY CLI.
pub fn build_usage_cli_env(
    base_env: &BTreeMap<String, String>,
    profile_dir: &Path,
    user_data_anchor: &Path,
) -> T3Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (k, v) in base_env {
        let upper = k.to_ascii_uppercase();
        if POSIX_ENV_ALLOWLIST.contains(&upper.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }

    let guard = SafePathGuard::new(user_data_anchor)?;
    let verified_profile = guard.assert_no_symlink_segments(profile_dir, false)?;
    let meta = fs::symlink_metadata(&verified_profile)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(T3Error::SymlinkEscape {
            path: verified_profile,
        });
    }

    out.insert(
        "GEMINI_HOME".to_owned(),
        verified_profile.to_string_lossy().into_owned(),
    );
    out.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "true".to_owned());
    out.insert("NO_BROWSER".to_owned(), "1".to_owned());
    out.insert("BROWSER".to_owned(), "/usr/bin/false".to_owned());
    Ok(out)
}

/// Parses AGY CLI `/usage --output-format json` stdout into sorted [`QuotaWindow`]s.
#[must_use]
pub fn parse_agy_cli_usage_windows(stdout: &str, requested_at_ms: u64) -> Vec<QuotaWindow> {
    let objects = parse_json_objects(stdout);
    let Some(usage_obj) = objects.iter().find(|obj| {
        obj.get("status").and_then(Value::as_str) == Some("SUCCESS")
            && obj
                .get("command")
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str)
                == Some("usage")
            && obj
                .get("command")
                .and_then(|c| c.get("data"))
                .and_then(|d| d.get("groups"))
                .is_some_and(Value::is_array)
    }) else {
        return Vec::new();
    };

    let Some(groups) = usage_obj
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut windows = Vec::new();
    for group in groups {
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let raw_group_id = group.get("id").and_then(Value::as_str).unwrap_or("").trim();
        let raw_group_name = group
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let group_id_low = raw_group_id.to_ascii_lowercase();

        for bucket in buckets {
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(raw_rem) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            if !raw_rem.is_finite() {
                continue;
            }
            let clamped = raw_rem.clamp(0.0, 1.0);
            let used_percent = ((1.0 - clamped) * 1000.0).round() / 10.0;

            let raw_bucket_id = bucket
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let win_type = bucket
                .get("window")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let id = if !raw_bucket_id.is_empty() {
                raw_bucket_id.to_owned()
            } else if !raw_group_id.is_empty() && !win_type.is_empty() {
                format!("{raw_group_id}-{win_type}")
            } else if !raw_group_id.is_empty() {
                raw_group_id.to_owned()
            } else if !win_type.is_empty() {
                win_type.clone()
            } else {
                bucket
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("quota")
                    .to_owned()
            };
            let id_low = id.to_ascii_lowercase();

            let (kind, window_duration_mins, window_label) = if win_type == "5h" {
                ("session".to_owned(), Some(300u64), "5-hour".to_owned())
            } else if win_type == "weekly" {
                ("weekly".to_owned(), Some(10080u64), "Weekly".to_owned())
            } else {
                let fallback = bucket
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Quota")
                    .to_owned();
                ("other".to_owned(), None, fallback)
            };

            let family = if id_low.starts_with("gemini-argon-") || group_id_low == "gemini-argon" {
                if raw_group_name.is_empty() {
                    "Gemini Argon"
                } else {
                    raw_group_name
                }
            } else if id_low.starts_with("gemini-carbon-") || group_id_low == "gemini-carbon" {
                if raw_group_name.is_empty() {
                    "Gemini Carbon"
                } else {
                    raw_group_name
                }
            } else if id_low.starts_with("gemini-") || group_id_low == "gemini" {
                "Gemini"
            } else if id_low.starts_with("3p-") || group_id_low == "3p" {
                "Claude & GPT (shared)"
            } else if !raw_group_name.is_empty() {
                raw_group_name
            } else {
                &id
            };

            let label = format!("{family} · {window_label}");
            let has_description = bucket.get("description").is_some_and(|v| !v.is_null());
            let resets_at = normalize_agy_reset_time(
                bucket.get("reset_time"),
                clamped,
                has_description,
                window_duration_mins,
                requested_at_ms,
            );

            windows.push(QuotaWindow {
                id,
                kind,
                label,
                used_percent,
                window_duration_mins,
                resets_at,
            });
        }
    }

    windows.sort_by_key(agy_window_sort_rank);
    windows
}

fn agy_window_sort_rank(win: &QuotaWindow) -> u32 {
    let id_low = win.id.to_ascii_lowercase();
    let is_5h = win.kind == "session" || win.window_duration_mins == Some(300);
    let is_weekly = win.kind == "weekly" || win.window_duration_mins == Some(10080);
    let sub_rank = if is_5h {
        0
    } else if is_weekly {
        1
    } else {
        2
    };
    if id_low.starts_with("gemini-argon-") || id_low.starts_with("gemini-carbon-") {
        20 + sub_rank
    } else if id_low.starts_with("gemini-") {
        10 + sub_rank
    } else if id_low.starts_with("3p-") {
        30 + sub_rank
    } else {
        40 + sub_rank
    }
}

fn normalize_agy_reset_time(
    raw: Option<&Value>,
    clamped_remaining: f64,
    has_description: bool,
    window_duration_mins: Option<u64>,
    requested_at_ms: u64,
) -> Option<String> {
    let val = raw?;
    let parsed_ms = parse_timestamp_ms_value(val)?;
    if !(MIN_VALID_RESET_MS..=MAX_VALID_RESET_MS).contains(&parsed_ms) {
        return None;
    }
    if (clamped_remaining - 1.0).abs() < f64::EPSILON
        && !has_description
        && let Some(mins) = window_duration_mins
    {
        let expected =
            (requested_at_ms as i64).saturating_add((mins as i64).saturating_mul(60_000));
        if (parsed_ms - expected).abs() <= 60_000 {
            return None;
        }
    }
    Some(crate::format_iso_utc(parsed_ms as u64))
}
