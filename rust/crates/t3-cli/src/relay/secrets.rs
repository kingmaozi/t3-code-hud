//! Secret scanning and sensitive path filtering for `t3-hub relay`.

use super::util::resolve_abs_path;
use super::{EXIT_ERROR, EXIT_JUMPBOX_UNSAFE, EXIT_OK, EXIT_SECRET_DETECTED, RelayError};
use regex::Regex;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

pub const MAX_SCAN_STEPS_PER_FILE: usize = 200_000;

const PACK_HARD_DENY_SEGMENTS: &[&str] = &[".git", ".github", "private", ".gitmodules"];
const PACK_LOCK_FILES: &[&str] = &[
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "npm-shrinkwrap.json",
    "cargo.lock",
    "poetry.lock",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFinding {
    pub rule: &'static str,
    pub line: usize,
    pub redacted: &'static str,
}

impl SecretFinding {
    pub fn to_json(&self) -> Value {
        json!({
            "rule": self.rule,
            "line": self.line,
            "redacted": self.redacted,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SecretScanResult {
    pub ok: bool,
    pub code: &'static str,
    pub findings: Vec<SecretFinding>,
}

impl SecretScanResult {
    pub fn findings_json(&self) -> Vec<Value> {
        self.findings.iter().map(SecretFinding::to_json).collect()
    }
}

struct CompiledRule {
    id: &'static str,
    re: Regex,
    check_placeholder_group1: bool,
}

fn secret_rules() -> &'static [CompiledRule] {
    static RULES: OnceLock<Vec<CompiledRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let defs: &[(&'static str, &str, bool)] = &[
            (
                "PRIVATE_KEY_HEADER",
                r"-----BEGIN\s+(?:[A-Z0-9 ]+\s+)?PRIVATE KEY-----",
                false,
            ),
            (
                "GITHUB_TOKEN",
                r"(?-u:\b)(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{12,}(?-u:\b)|(?-u:\b)github_pat_[A-Za-z0-9_]{12,}(?-u:\b)",
                false,
            ),
            (
                "SLACK_TOKEN",
                r"(?-u:\b)xox[baprsd]-[A-Za-z0-9%/+=_-]{10,}(?-u:\b)",
                false,
            ),
            (
                "AI_API_KEY",
                r"(?-u:\b)sk-(?:proj-|ant-api[0-9]+-|live-|test-)?[A-Za-z0-9_-]{16,}(?-u:\b)",
                false,
            ),
            (
                "AWS_ACCESS_KEY",
                r"(?-u:\b)(?:AKIA|ASIA)[0-9A-Z]{16}(?-u:\b)",
                false,
            ),
            (
                "COOKIE_HEADER",
                r"(?i)^\s*(?:Cookie|Set-Cookie)\s*:\s*[^\r\n]{8,}",
                false,
            ),
            (
                "JSON_SECRET_FIELD",
                r#"(?i)"(?:password|passwd|pwd|db_password|secret|secret_key|api_secret|api_key|apikey|access_token|refresh_token|auth_token|private_key|client_secret|token|cookie)"\s*:\s*"([^"\r\n]{4,})""#,
                true,
            ),
            (
                "PLAINTEXT_PASSWORD",
                r#"(?i)(?:^|[\s,;{])(?:password|passwd|db_password|secret_key|api_secret|api_key|access_token|client_secret)\s*[:=]\s*["'`]?([^\s"'`,;}{]{6,})["'`]?"#,
                true,
            ),
        ];
        defs.iter()
            .filter_map(|(id, pat, filter)| {
                Regex::new(pat).ok().map(|re| CompiledRule {
                    id,
                    re,
                    check_placeholder_group1: *filter,
                })
            })
            .collect()
    })
}

pub fn is_safe_placeholder_value(val: &str) -> bool {
    static RE_SAFE_PREFIX: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_FUNC_CALL: OnceLock<Option<Regex>> = OnceLock::new();

    let v = val.trim();
    if v.is_empty() {
        return true;
    }
    if RE_SAFE_PREFIX
        .get_or_init(|| {
            Regex::new(
                r"(?i)^(?:process\.env\.|os\.environ|env\.|\$\{|\$[A-Z_]|<[^>]+>|\*+|REDACTED|PLACEHOLDER|EXAMPLE|CHANGEME|null|undefined|true|false|string|number)",
            )
            .ok()
        })
        .as_ref()
        .is_some_and(|re| re.is_match(v))
    {
        return true;
    }
    RE_FUNC_CALL
        .get_or_init(|| Regex::new(r"^[a-zA-Z_][a-zA-Z0-9_]*\([^)]*\)$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(v))
}

pub fn is_pack_hard_denied(norm_path: &str) -> Option<&'static str> {
    static RE_ENV: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_SQLITE_SIDECAR: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_DB_SIDECAR: OnceLock<Option<Regex>> = OnceLock::new();

    for seg in norm_path.split('/') {
        let lower = seg.to_ascii_lowercase();
        if let Some(&pat) = PACK_HARD_DENY_SEGMENTS.iter().find(|&&p| p == lower) {
            return Some(pat);
        }
        if RE_ENV
            .get_or_init(|| Regex::new(r"^\.env(?:\..+)?$").ok())
            .as_ref()
            .is_some_and(|re| re.is_match(&lower))
        {
            return Some(".env*");
        }
        if lower.ends_with(".sqlite")
            || lower.ends_with(".sqlite3")
            || lower.ends_with(".db")
            || RE_SQLITE_SIDECAR
                .get_or_init(|| Regex::new(r"\.sqlite(?:3)?-(?:wal|shm|journal)$").ok())
                .as_ref()
                .is_some_and(|re| re.is_match(&lower))
            || RE_DB_SIDECAR
                .get_or_init(|| Regex::new(r"\.db-(?:wal|shm|journal)$").ok())
                .as_ref()
                .is_some_and(|re| re.is_match(&lower))
        {
            return Some("*.sqlite/*.db");
        }
        if let Some(&lock_file) = PACK_LOCK_FILES.iter().find(|&&f| f == lower) {
            return Some(lock_file);
        }
    }
    None
}

pub fn scan_secrets(text: &str) -> Result<SecretScanResult, RelayError> {
    scan_secrets_with_budget(text, MAX_SCAN_STEPS_PER_FILE)
}

pub fn scan_secrets_with_budget(
    text: &str,
    max_scan_steps: usize,
) -> Result<SecretScanResult, RelayError> {
    if text.is_empty() {
        return Ok(SecretScanResult {
            ok: true,
            code: "CLEAN",
            findings: Vec::new(),
        });
    }

    let budget = if max_scan_steps == 0 {
        MAX_SCAN_STEPS_PER_FILE
    } else {
        max_scan_steps.min(MAX_SCAN_STEPS_PER_FILE)
    };
    let rules = secret_rules();
    let mut findings = Vec::new();
    let mut scan_steps: usize = 0;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        for rule in rules {
            let mut offset = 0usize;
            while offset <= line.len() {
                let Some(caps) = rule.re.captures_at(line, offset) else {
                    break;
                };
                let Some(whole) = caps.get(0) else {
                    break;
                };
                scan_steps += 1;
                if scan_steps > budget {
                    return Err(RelayError::new(
                        "SCAN_BUDGET_EXCEEDED",
                        format!("Secret scan exceeded per-file match budget ({budget})"),
                        EXIT_JUMPBOX_UNSAFE,
                    ));
                }
                if rule.check_placeholder_group1 {
                    let val = caps.get(1).map_or("", |m| m.as_str());
                    if is_safe_placeholder_value(val) {
                        let next_byte = whole.start() + 1;
                        offset = advance_to_char_boundary(line, next_byte);
                        continue;
                    }
                }
                findings.push(SecretFinding {
                    rule: rule.id,
                    line: idx + 1,
                    redacted: "<REDACTED>",
                });
                break;
            }
        }
    }

    Ok(SecretScanResult {
        ok: findings.is_empty(),
        code: if findings.is_empty() {
            "CLEAN"
        } else {
            "SECRET_DETECTED"
        },
        findings,
    })
}

fn advance_to_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len() + 1;
    }
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

pub fn scan_strict_or_err(text: &str, label: &str) -> Result<(), RelayError> {
    let res = scan_secrets(text)?;
    if !res.ok {
        return Err(RelayError::new(
            "SECRET_DETECTED",
            format!("Secret detected in {label}"),
            EXIT_SECRET_DETECTED,
        )
        .with_findings(res.findings_json()));
    }
    Ok(())
}

pub fn scan_secrets_file(file_path: &Path) -> Result<Value, RelayError> {
    let abs = resolve_abs_path(&file_path.to_string_lossy());
    let bytes = fs::read(&abs)
        .map_err(|_| RelayError::new("FILE_NOT_FOUND", "Target file not found", EXIT_ERROR))?;
    let content = String::from_utf8_lossy(&bytes);
    let res = scan_secrets(&content)?;
    Ok(json!({
        "file": abs.to_string_lossy(),
        "ok": res.ok,
        "code": res.code,
        "findings": res.findings_json(),
    }))
}

pub fn cmd_scan_secrets(target: Option<&str>) -> Result<(Value, u8), RelayError> {
    let Some(file_arg) = target.filter(|s| !s.trim().is_empty()) else {
        return Err(RelayError::new(
            "FILE_NOT_FOUND",
            "Target file not found",
            EXIT_ERROR,
        ));
    };
    let path = Path::new(file_arg);
    if !path.exists() {
        return Err(RelayError::new(
            "FILE_NOT_FOUND",
            "Target file not found",
            EXIT_ERROR,
        ));
    }
    let payload = scan_secrets_file(path)?;
    let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let exit_code = if ok { EXIT_OK } else { EXIT_SECRET_DETECTED };
    Ok((payload, exit_code))
}
