//! R5.4-A deterministic review gate (`t3-hub gate`).

mod args;
mod classify;
mod collect;
mod fusion;
mod git_io;
mod scan;

use serde::Serialize;
use serde_json::{Number, Value};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FusionOutput {
    mode: &'static str,
    repo: String,
    repo_class: String,
    advisor_first: bool,
    review_prioritized: bool,
    fallback_reviewer: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GateOutput {
    repo: String,
    head: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_sha: Option<String>,
    snapshot_hash: String,
    author: Option<String>,
    round: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    release: Option<bool>,
    lane: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_stance: Option<&'static str>,
    reviewer: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_reviewer: Option<&'static str>,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    regression_scope: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fail_fast_rule: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    re_review_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    consultant_trigger: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mandatory_p1_rules: Option<Vec<&'static str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_prompt_hints: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fusion: Option<FusionOutput>,
    file_count: usize,
    lines: usize,
    prod_file_count: usize,
    prod_lines: usize,
    files: Vec<String>,
    red_hits: Vec<String>,
    yellow_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    drift: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logged_to: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MetricsRow<'a> {
    ts: String,
    repo: &'a str,
    lane: &'static str,
    files: usize,
    lines: usize,
    prod_files: usize,
    prod_lines: usize,
    hash: &'a str,
    wall_sec: Value,
    rejects: Value,
    rereads: Value,
    task: Option<&'a str>,
}

fn js_number_value(opt: Option<f64>) -> Value {
    let Some(n) = opt else {
        return Value::Null;
    };
    if !n.is_finite() {
        return Value::Null;
    }
    if n == 0.0 {
        return Value::Number(Number::from(0));
    }
    if n.fract() == 0.0 && n >= (i64::MIN as f64) && n <= (i64::MAX as f64) {
        #[allow(
            clippy::cast_possible_truncation,
            reason = "validated finite integer within i64 range"
        )]
        let int_val = n as i64;
        return Value::Number(Number::from(int_val));
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// Formats a UTC `SystemTime` as ISO-8601 `YYYY-MM-DDTHH:MM:SS.mmmZ` matching JS `Date.toISOString()`.
fn format_iso8601_utc(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    #[allow(
        clippy::cast_possible_wrap,
        reason = "Unix epoch day count fits comfortably in i64"
    )]
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant civil-from-days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097).cast_unsigned();
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe.cast_signed() + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn home_dir() -> Result<PathBuf, String> {
    env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "cannot resolve HOME directory for --log".to_owned())
}

fn run_gate_inner(raw_args: &[String]) -> Result<ExitCode, String> {
    let parsed = args::parse_args(raw_args)?;
    let policy = fusion::load_validated_fusion_policy(parsed.no_fusion);
    let info = collect::collect_candidate(&parsed.cwd, parsed.base.as_deref(), policy.is_some())?;
    let fusion_ctx = fusion::build_fusion_context(policy.as_ref(), &info.origin_urls_raw);

    let verdict = if let Some(author) = parsed.author.as_deref() {
        classify::classify(
            &info,
            author,
            parsed.round,
            parsed.is_final,
            parsed.release,
            &fusion_ctx,
        )?
    } else {
        classify::verify_hash_only_verdict()
    };

    if let Some(diff_out) = parsed.diff_out.as_deref() {
        fs::write(diff_out, &info.unified_patch)
            .map_err(|err| format!("failed to write --diff-out {}: {err}", diff_out.display()))?;
    }

    let repo = info
        .root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let head: String = info.head_sha.chars().take(12).collect();
    let base_sha = info
        .base_sha
        .as_deref()
        .map(|s| s.chars().take(12).collect());

    let review_prompt_hints = verdict.review_prompt_hints.filter(|h| !h.is_empty());

    let fusion_out = if fusion_ctx.active {
        let is_gpt = parsed
            .author
            .as_deref()
            .is_some_and(classify::is_pure_gpt_author);
        Some(FusionOutput {
            mode: "fusion",
            repo: fusion_ctx.repo.unwrap_or_default(),
            repo_class: fusion_ctx.repo_class.unwrap_or_default(),
            advisor_first: fusion_ctx.can_dots_advisor && !is_gpt,
            review_prioritized: verdict.reviewer == Some(fusion::DOTS_ASTRA_REVIEWER),
            fallback_reviewer: verdict.fallback_reviewer,
        })
    } else {
        None
    };

    let (expected_hash, drift) = match parsed.verify_hash {
        Some(expected) => {
            let is_drift = expected != info.snapshot_hash;
            (Some(expected), Some(is_drift))
        }
        None => (None, None),
    };

    let mut out = GateOutput {
        repo,
        head,
        base: info.base_ref,
        base_sha,
        snapshot_hash: info.snapshot_hash,
        author: parsed.author,
        round: parsed.round,
        release: if parsed.release { Some(true) } else { None },
        lane: verdict.lane,
        review_stance: verdict.review_stance,
        reviewer: verdict.reviewer,
        fallback_reviewer: verdict.fallback_reviewer,
        reason: verdict.reason,
        regression_scope: verdict.regression_scope,
        fail_fast_rule: verdict.fail_fast_rule,
        re_review_note: verdict.re_review_note,
        consultant_trigger: verdict.consultant_trigger,
        mandatory_p1_rules: verdict.mandatory_p1_rules,
        review_prompt_hints,
        fusion: fusion_out,
        file_count: info.files.len(),
        lines: info.total_lines,
        prod_file_count: info.prod_file_count,
        prod_lines: info.prod_lines,
        files: info.files,
        red_hits: info.red_hits.into_iter().take(8).collect(),
        yellow_reasons: info.yellow_reasons.into_iter().take(8).collect(),
        expected_hash,
        drift,
        logged_to: None,
    };

    if parsed.log {
        let metrics_file = home_dir()?.join(".t3").join("hub").join("metrics.jsonl");
        if let Some(parent) = metrics_file.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create metrics directory {}: {err}",
                    parent.display()
                )
            })?;
        }
        let row = MetricsRow {
            ts: format_iso8601_utc(SystemTime::now()),
            repo: &out.repo,
            lane: out.lane,
            files: out.file_count,
            lines: out.lines,
            prod_files: out.prod_file_count,
            prod_lines: out.prod_lines,
            hash: &out.snapshot_hash,
            wall_sec: js_number_value(parsed.wall_sec),
            rejects: js_number_value(parsed.rejects),
            rereads: js_number_value(parsed.rereads),
            task: if parsed.task.is_empty() {
                None
            } else {
                Some(parsed.task.as_str())
            },
        };
        let line = serde_json::to_string(&row)
            .map_err(|err| format!("failed to serialize metrics row: {err}"))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&metrics_file)
            .map_err(|err| format!("failed to open {}: {err}", metrics_file.display()))?;
        writeln!(file, "{line}")
            .map_err(|err| format!("failed to write {}: {err}", metrics_file.display()))?;
        out.logged_to = Some(metrics_file.to_string_lossy().into_owned());
    }

    let json = serde_json::to_string_pretty(&out)
        .map_err(|err| format!("failed to serialize gate output: {err}"))?;
    println!("{json}");

    if let (Some(expected), Some(true)) = (out.expected_hash.as_deref(), out.drift) {
        eprintln!(
            "DRIFT_DETECTED: expected={expected} actual={}",
            out.snapshot_hash
        );
        return Ok(ExitCode::from(2));
    }

    Ok(ExitCode::SUCCESS)
}

pub fn run_gate_cmd(raw_args: &[String]) -> ExitCode {
    match run_gate_inner(raw_args) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn formats_iso8601_utc_correctly() {
        let epoch_plus = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        assert_eq!(format_iso8601_utc(epoch_plus), "2023-11-14T22:13:20.123Z");
        assert_eq!(format_iso8601_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn formats_js_numbers_without_trailing_dot_zero() {
        assert_eq!(js_number_value(Some(12.0)), Value::Number(Number::from(12)));
        assert_eq!(js_number_value(Some(-0.0)), Value::Number(Number::from(0)));
        assert_eq!(js_number_value(Some(12.5)).to_string(), "12.5");
        assert_eq!(js_number_value(None), Value::Null);
    }
}
