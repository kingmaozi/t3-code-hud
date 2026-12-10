//! GitHub receipt comment URL parsing, strict receipt verification, and safe issue auto-close.
//!
//! Aligned with `t3-dots-relay.mjs`: verifies `issue_url`, repo/issue/taskId, and first non-empty
//! line `<!-- DOTS_RECEIPT key=... -->` before persisting receipt or claiming issue auto-close.

use super::policy::VALID_LANES;
use super::proc_exec::{
    BoundedExecError, BoundedExecOptions, DEFAULT_CLI_MAX_BYTES, run_command_bounded,
};
use super::secrets::scan_secrets;
use super::transport::parse_json_loose;
use super::util::{is_valid_repo, sanitize_short_reason};
use regex::Regex;
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

const GH_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptUrlInfo {
    pub url: String,
    pub owner: String,
    pub repo: String,
    pub full_repo: String,
    pub issue_number: u64,
    pub comment_id: String,
}

#[derive(Debug, Clone)]
pub struct ReceiptVerification {
    pub ok: bool,
    pub code: &'static str,
    pub reason: String,
    pub body: Option<String>,
}

pub fn unlink_if_exists_safe(path: &Path) {
    if let Ok(lst) = fs::symlink_metadata(path)
        && (lst.is_file() || lst.file_type().is_symlink())
    {
        let _ = fs::remove_file(path);
    }
}

pub fn is_valid_receipt_key(raw: &str) -> bool {
    dots_receipt_key_re().is_some_and(|re| re.is_match(raw.trim()))
}

fn dots_receipt_key_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#([1-9][0-9]*):([^:\s>]+):([0-9a-f]{8,64})$",
        )
        .ok()
    })
    .as_ref()
}

fn dots_receipt_line_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^<!--\s*DOTS_RECEIPT\s+key=([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)#([1-9][0-9]*):([^:\s>]+):([0-9a-f]{8,64})\s*-->$",
        )
        .ok()
    })
    .as_ref()
}

fn inline_credential_header_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[\s;|,])(?:cookie|set-cookie|authorization|x-api-key|proxy-authorization|bearer)\s*[:=]",
        )
        .ok()
    })
    .as_ref()
}

pub fn parse_receipt_comment_url(
    text: &str,
    expected_repo: &str,
    expected_issue_number: Option<u64>,
) -> Option<ReceiptUrlInfo> {
    static RE_PREFERRED: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_URL: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_PATH: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_HASH: OnceLock<Option<Regex>> = OnceLock::new();

    let clean_expected = expected_repo.trim();
    if text.is_empty() || !is_valid_repo(clean_expected) {
        return None;
    }
    if let Some(n) = expected_issue_number
        && n == 0
    {
        return None;
    }
    let expected_lower = clean_expected.to_ascii_lowercase();
    let pref_re = RE_PREFERRED
        .get_or_init(|| Regex::new(r"(?i)(?:(?-u:\b)Receipt\s*:|详单|完整)").ok())
        .as_ref()?;
    let url_re = RE_URL
        .get_or_init(|| Regex::new(r"(?i)https?://[A-Za-z0-9\-._~:/?#@!$&*+,;=%]+").ok())
        .as_ref()?;
    let path_re = RE_PATH
        .get_or_init(|| {
            Regex::new(r"^/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/issues/([1-9][0-9]*)$").ok()
        })
        .as_ref()?;
    let hash_re = RE_HASH
        .get_or_init(|| Regex::new(r"^#issuecomment-([1-9][0-9]*)$").ok())
        .as_ref()?;

    let mut matches: Vec<(bool, ReceiptUrlInfo)> = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let is_preferred = pref_re.is_match(line);
        for m in url_re.find_iter(line) {
            if m.start() > 0 {
                let prev = line.as_bytes()[m.start() - 1];
                if prev.is_ascii_alphanumeric()
                    || matches!(
                        prev,
                        b'.' | b'_' | b'-' | b'=' | b'/' | b'?' | b'&' | b'@' | b'%' | b'+'
                    )
                {
                    continue;
                }
            }
            let candidate = m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?']);
            let Some(rest) = candidate.strip_prefix("https://") else {
                continue;
            };
            if rest.contains('?') {
                continue;
            }
            let Some((host, path_and_hash)) = rest.split_once('/') else {
                continue;
            };
            if host.contains('@') || host.contains(':') || !host.eq_ignore_ascii_case("github.com")
            {
                continue;
            }
            let Some((path_part, hash_body)) = path_and_hash.split_once('#') else {
                continue;
            };
            let full_path = format!("/{path_part}");
            let hash_full = format!("#{hash_body}");
            let Some(path_caps) = path_re.captures(&full_path) else {
                continue;
            };
            let Some(hash_caps) = hash_re.captures(&hash_full) else {
                continue;
            };
            let owner = path_caps.get(1)?.as_str();
            let repo_name = path_caps.get(2)?.as_str();
            let full_repo = format!("{owner}/{repo_name}");
            if full_repo.to_ascii_lowercase() != expected_lower {
                continue;
            }
            let issue_number = path_caps.get(3)?.as_str().parse::<u64>().ok()?;
            if let Some(req_num) = expected_issue_number
                && issue_number != req_num
            {
                continue;
            }
            let comment_id = hash_caps.get(1)?.as_str().to_owned();
            matches.push((
                is_preferred,
                ReceiptUrlInfo {
                    url: format!(
                        "https://github.com/{owner}/{repo_name}/issues/{issue_number}#issuecomment-{comment_id}"
                    ),
                    owner: owner.to_owned(),
                    repo: repo_name.to_owned(),
                    full_repo,
                    issue_number,
                    comment_id,
                },
            ));
        }
    }

    if let Some((_, info)) = matches.iter().find(|(pref, _)| *pref) {
        return Some(info.clone());
    }
    matches.into_iter().next().map(|(_, info)| info)
}

pub fn verify_receipt_comment_payload(
    comment_json: Option<&Value>,
    expected_repo: &str,
    expected_issue_number: Option<u64>,
    expected_task_id: Option<&str>,
    expected_receipt_key: Option<&str>,
) -> ReceiptVerification {
    static RE_ISSUE_API_URL: OnceLock<Option<Regex>> = OnceLock::new();

    let Some(obj) = comment_json.and_then(Value::as_object) else {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_INVALID_JSON",
            reason: "gh api returned non-object comment JSON or missing body".to_owned(),
            body: None,
        };
    };
    let Some(body) = obj.get("body").and_then(Value::as_str) else {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_INVALID_JSON",
            reason: "gh api returned non-object comment JSON or missing body".to_owned(),
            body: None,
        };
    };
    let clean_repo = expected_repo.trim();
    let repo_lower = clean_repo.to_ascii_lowercase();

    let Some(target_issue_num) = expected_issue_number.filter(|&n| n > 0) else {
        return ReceiptVerification {
            ok: false,
            code: "MISSING_EXPECTED_RECEIPT_METADATA",
            reason:
                "Missing or invalid expectedIssueNumber; refusing to verify receipt without bound target issue"
                    .to_owned(),
            body: None,
        };
    };

    let Some(issue_url) = obj
        .get("issue_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_ISSUE_URL_MISSING",
            reason: "Comment JSON missing issue_url".to_owned(),
            body: None,
        };
    };
    let Some(iu_caps) = RE_ISSUE_API_URL
        .get_or_init(|| {
            Regex::new(
                r"(?i)^https://api\.github\.com/repos/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/issues/([1-9][0-9]*)$",
            )
            .ok()
        })
        .as_ref()
        .and_then(|re| re.captures(issue_url))
    else {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_ISSUE_URL_INVALID",
            reason: "Comment JSON issue_url is not a valid GitHub issue API URL".to_owned(),
            body: None,
        };
    };
    let actual_repo = iu_caps.get(1).map_or("", |m| m.as_str());
    if actual_repo.to_ascii_lowercase() != repo_lower {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_REPO_MISMATCH",
            reason: format!(
                "Comment issue_url repo \"{actual_repo}\" !== expected \"{clean_repo}\""
            ),
            body: None,
        };
    }
    let actual_issue_num = iu_caps
        .get(2)
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .unwrap_or(0);
    if actual_issue_num != target_issue_num {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_ISSUE_MISMATCH",
            reason: format!(
                "Comment belongs to issue #{actual_issue_num}, expected #{target_issue_num}"
            ),
            body: None,
        };
    }

    let clean_expected_key = expected_receipt_key.map(str::trim).unwrap_or("");
    let Some(exp_caps) = dots_receipt_key_re().and_then(|re| re.captures(clean_expected_key))
    else {
        return ReceiptVerification {
            ok: false,
            code: "MISSING_EXPECTED_RECEIPT_METADATA",
            reason:
                "Missing or invalid expectedReceiptKey; refusing to verify receipt without bound DOTS_RECEIPT key"
                    .to_owned(),
            body: None,
        };
    };
    let exp_repo = exp_caps.get(1).map_or("", |m| m.as_str());
    let exp_issue = exp_caps
        .get(2)
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .unwrap_or(0);
    let exp_task = exp_caps.get(3).map_or("", |m| m.as_str());
    let exp_snap = exp_caps.get(4).map_or("", |m| m.as_str());
    if exp_repo.to_ascii_lowercase() != repo_lower || exp_issue != target_issue_num {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_KEY_MISMATCH",
            reason: format!(
                "Expected receipt key \"{clean_expected_key}\" does not match target {clean_repo}#{target_issue_num}"
            ),
            body: None,
        };
    }

    let first_non_empty = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let Some(key_caps) = dots_receipt_line_re().and_then(|re| re.captures(first_non_empty)) else {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_KEY_MISSING",
            reason:
                "Receipt comment first non-empty line is missing valid <!-- DOTS_RECEIPT key=... --> header"
                    .to_owned(),
            body: None,
        };
    };
    let key_repo = key_caps.get(1).map_or("", |m| m.as_str());
    let key_issue = key_caps
        .get(2)
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .unwrap_or(0);
    let key_task = key_caps.get(3).map_or("", |m| m.as_str());
    let key_snap = key_caps.get(4).map_or("", |m| m.as_str());
    let actual_full_key = format!("{key_repo}#{key_issue}:{key_task}:{key_snap}");

    if !key_repo.eq_ignore_ascii_case(exp_repo)
        || key_issue != exp_issue
        || key_task != exp_task
        || !key_snap.eq_ignore_ascii_case(exp_snap)
    {
        return ReceiptVerification {
            ok: false,
            code: "RECEIPT_KEY_MISMATCH",
            reason: format!(
                "Receipt key \"{actual_full_key}\" does not match expected \"{clean_expected_key}\""
            ),
            body: None,
        };
    }

    if let Some(exp_tid) = expected_task_id.map(str::trim).filter(|s| !s.is_empty()) {
        let safe_exp: String = exp_tid
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        if key_task != exp_tid && key_task != safe_exp {
            return ReceiptVerification {
                ok: false,
                code: "RECEIPT_KEY_MISMATCH",
                reason: format!("Receipt key taskId \"{key_task}\" !== expected \"{exp_tid}\""),
                body: None,
            };
        }
    }

    ReceiptVerification {
        ok: true,
        code: "VERIFIED",
        reason: String::new(),
        body: Some(body.to_owned()),
    }
}

pub fn run_gh(args: &[String]) -> Result<String, String> {
    let gh_bin = env::var("T3_GH_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "gh".to_owned());
    let mut cmd = Command::new(&gh_bin);
    cmd.args(args);
    cmd.env("GH_HOST", "github.com");
    let output = run_command_bounded(
        &mut cmd,
        BoundedExecOptions {
            timeout_ms: GH_TIMEOUT_MS,
            max_stdout_bytes: DEFAULT_CLI_MAX_BYTES,
            max_stderr_bytes: DEFAULT_CLI_MAX_BYTES,
        },
    )
    .map_err(|err| match err {
        BoundedExecError::SpawnFailed(msg) => format!("Failed to spawn {gh_bin}: {msg}"),
        BoundedExecError::TimedOut { timeout_ms, .. } => {
            format!("{gh_bin} timed out after {timeout_ms}ms")
        }
        BoundedExecError::OutputLimitExceeded {
            stream,
            limit_bytes,
            ..
        } => format!("{gh_bin} {stream} exceeded {limit_bytes} byte limit"),
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        let msg = if stderr.trim().is_empty() {
            if stdout.trim().is_empty() {
                format!("{gh_bin} exited with status {:?}", output.status.code())
            } else {
                stdout.trim().to_owned()
            }
        } else {
            stderr.trim().to_owned()
        };
        return Err(sanitize_short_reason(&msg, 240));
    }
    Ok(stdout)
}

fn has_secret_or_cred_header(raw: &str) -> bool {
    let secret_bad = match scan_secrets(raw) {
        Ok(res) => !res.ok,
        Err(_) => true,
    };
    secret_bad || inline_credential_header_re().is_some_and(|re| re.is_match(raw))
}

fn sanitize_close_identifier(raw: &str, fallback: &str, max_len: usize, redacted: &str) -> String {
    if raw.trim().is_empty() {
        return fallback.to_owned();
    }
    if has_secret_or_cred_header(raw) {
        return redacted.to_owned();
    }
    let mut cleaned = String::new();
    let mut prev_dash = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            cleaned.push(c);
            prev_dash = false;
        } else if !prev_dash {
            cleaned.push('-');
            prev_dash = true;
        }
    }
    let trimmed = cleaned.trim_matches('-');
    let clipped: String = trimmed.chars().take(max_len).collect();
    if clipped.is_empty() {
        return fallback.to_owned();
    }
    if has_secret_or_cred_header(&clipped) {
        return redacted.to_owned();
    }
    clipped
}

pub fn close_completed_fusion_issue(
    repo: &str,
    issue_number: Option<u64>,
    task_id: &str,
    lane: &str,
    receipt_comment_url: Option<&str>,
) -> Value {
    let clean_repo = repo.trim();
    let valid_issue = issue_number.filter(|&n| n > 0);
    if clean_repo.is_empty() || !is_valid_repo(clean_repo) {
        return json!({
            "attempted": false,
            "closed": false,
            "skippedReason": "INVALID_REPO",
            "error": null,
            "repo": if clean_repo.is_empty() { Value::Null } else { json!(clean_repo) },
            "issueNumber": valid_issue,
        });
    }
    let Some(inum) = valid_issue else {
        return json!({
            "attempted": false,
            "closed": false,
            "skippedReason": "NO_BOUND_ISSUE",
            "error": null,
            "repo": clean_repo,
            "issueNumber": null,
        });
    };

    let inspect_args = vec![
        "api".to_owned(),
        format!("repos/{clean_repo}/issues/{inum}"),
    ];
    let issue_meta = match run_gh(&inspect_args) {
        Ok(stdout) => parse_json_loose(&stdout),
        Err(err) => {
            return json!({
                "attempted": false,
                "closed": false,
                "skippedReason": "ISSUE_VERIFY_FAILED",
                "error": sanitize_short_reason(&err, 200),
                "repo": clean_repo,
                "issueNumber": inum,
            });
        }
    };
    let Some(meta_obj) = issue_meta.as_ref().and_then(Value::as_object) else {
        return json!({
            "attempted": false,
            "closed": false,
            "skippedReason": "ISSUE_VERIFY_FAILED",
            "error": "GitHub API returned invalid or mismatched issue metadata",
            "repo": clean_repo,
            "issueNumber": inum,
        });
    };
    if meta_obj.get("number").and_then(Value::as_u64) != Some(inum) {
        return json!({
            "attempted": false,
            "closed": false,
            "skippedReason": "ISSUE_VERIFY_FAILED",
            "error": "GitHub API returned invalid or mismatched issue metadata",
            "repo": clean_repo,
            "issueNumber": inum,
        });
    }
    if meta_obj.get("pull_request").is_some_and(|v| !v.is_null()) {
        return json!({
            "attempted": false,
            "closed": false,
            "skippedReason": "TARGET_IS_PULL_REQUEST",
            "error": null,
            "repo": clean_repo,
            "issueNumber": inum,
        });
    }

    let safe_task_id = sanitize_close_identifier(task_id, "unknown", 64, "redacted");
    let raw_lane_lower = lane.trim().to_ascii_lowercase();
    let safe_lane =
        if VALID_LANES.contains(&raw_lane_lower.as_str()) || raw_lane_lower == "cleanup-base" {
            raw_lane_lower
        } else {
            sanitize_close_identifier(lane, "fusion", 32, "fusion")
        };

    let safe_receipt_url = receipt_comment_url
        .map(str::trim)
        .filter(|s| !s.is_empty() && !has_secret_or_cred_header(s))
        .and_then(|s| parse_receipt_comment_url(s, clean_repo, Some(inum)))
        .map(|info| info.url)
        .filter(|u| !has_secret_or_cred_header(u));

    let mut parts = vec![
        "[T3-Fusion] Completed".to_owned(),
        format!("task={safe_task_id}"),
        format!("lane={safe_lane}"),
    ];
    if let Some(ref ru) = safe_receipt_url {
        parts.push(format!("receipt={ru}"));
    }
    let mut comment = format!("{} — auto-closed by t3-dots-relay.", parts.join(" | "));
    if has_secret_or_cred_header(&comment) {
        comment =
            format!("[T3-Fusion] Completed | lane={safe_lane} — auto-closed by t3-dots-relay.");
    }

    let close_args = vec![
        "issue".to_owned(),
        "close".to_owned(),
        inum.to_string(),
        "--repo".to_owned(),
        clean_repo.to_owned(),
        "--reason".to_owned(),
        "completed".to_owned(),
        "--comment".to_owned(),
        comment,
    ];
    match run_gh(&close_args) {
        Ok(_) => json!({
            "attempted": true,
            "closed": true,
            "skippedReason": null,
            "error": null,
            "repo": clean_repo,
            "issueNumber": inum,
        }),
        Err(err) => json!({
            "attempted": true,
            "closed": false,
            "skippedReason": null,
            "error": sanitize_short_reason(&err, 200),
            "repo": clean_repo,
            "issueNumber": inum,
        }),
    }
}
