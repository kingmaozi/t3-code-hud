//! Safe regular-file reader (1 MiB hard cap), credential path/text/JSON-key
//! guards, 16-hex SHA-256 R0 hashing, and hash format validation.

use super::CouncilError;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::env;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

pub(super) const R0_MAX_BYTES: usize = 4096;
pub(super) const MAX_REGULAR_FILE_BYTES: usize = 1024 * 1024;

macro_rules! cached_re {
    ($fn_name:ident, $pat:expr) => {
        pub(super) fn $fn_name() -> Option<&'static Regex> {
            static RE: OnceLock<Option<Regex>> = OnceLock::new();
            RE.get_or_init(|| Regex::new($pat).ok()).as_ref()
        }
    };
}

cached_re!(
    forbidden_basename_re,
    r"(?i)^(?:rpc\.json|config\.toml|\.env.*)$"
);

cached_re!(
    forbidden_json_key_re,
    r"(?i)^(?:admin_?token|access_?token|refresh_?token|api_?key|token|secret|secret_?key|private_?key|client_?secret|password|auth_?token|bearer_?token)$"
);

cached_re!(
    cred_pem_private_key_re,
    r"-----BEGIN\s+(?:[A-Z0-9 ]+\s+)?PRIVATE KEY-----"
);

cached_re!(
    cred_kv_assignment_re,
    r#"(?im)(?:["']?(?:admin_?token|access_?token|refresh_?token|api_?key|secret_?key|private_?key|client_?secret|password|auth_?token|bearer_?token)["']?\s*[:=]\s*["']?[^\s"',;{}\[\]]+)|(?:["'](?:token|secret)["']\s*:\s*["'][^"']+["'])|(?:^\s*(?:token|secret)\s*=\s*["']?[^\s"']+)"#
);

cached_re!(
    cred_secret_token_prefix_re,
    r"(?:^|[^a-z0-9_-])(?:sk-(?:proj-|live-|test-|ant-)?[A-Za-z0-9_-]{10,}|ghp_[A-Za-z0-9_]{10,}|gho_[A-Za-z0-9_]{10,}|github_pat_[A-Za-z0-9_]{16,}|AKIA[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9-]{10,})(?:$|[^a-z0-9_-])"
);

cached_re!(
    cred_bearer_header_re,
    r"(?-u:\b)Bearer\s+[A-Za-z0-9._~+/-]{16,}=*(?-u:\b)"
);

pub(super) fn home_dir() -> PathBuf {
    if let Ok(h) = env::var("HOME")
        && !h.is_empty()
    {
        return PathBuf::from(h);
    }
    if let Ok(h) = env::var("USERPROFILE")
        && !h.is_empty()
    {
        return PathBuf::from(h);
    }
    PathBuf::from(".")
}

pub(super) fn expand_home(file_path: &str) -> PathBuf {
    if file_path == "~" {
        return home_dir();
    }
    if let Some(rest) = file_path.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(file_path)
}

/// Lexically resolves a path against `current_dir()` without following symlinks,
/// matching Node.js `path.resolve(expandHome(raw))`.
pub(super) fn resolve_lexical(raw_path: &str) -> PathBuf {
    let expanded = expand_home(raw_path);
    let combined = if expanded.is_absolute() {
        expanded
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(expanded)
    };

    let mut out = PathBuf::new();
    for comp in combined.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

fn path_basename(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(super) fn assert_not_credential_path(
    raw_path: &str,
    label: &str,
) -> Result<String, CouncilError> {
    let resolved_path = resolve_lexical(raw_path);
    let resolved = resolved_path.to_string_lossy().into_owned();
    let base = path_basename(&resolved_path);

    if forbidden_basename_re().is_some_and(|re| re.is_match(&base)) {
        return Err(CouncilError::with_extra(
            "CREDENTIAL_FILE_FORBIDDEN",
            format!("Refused to read forbidden credential file ({label}): {base}"),
            vec![
                ("path", Value::String(resolved)),
                ("matchedBasename", Value::String(base)),
            ],
        ));
    }

    if let Ok(real_path) = fs::canonicalize(&resolved_path) {
        let real_base = path_basename(&real_path);
        if forbidden_basename_re().is_some_and(|re| re.is_match(&real_base)) {
            let real_str = real_path.to_string_lossy().into_owned();
            return Err(CouncilError::with_extra(
                "CREDENTIAL_FILE_FORBIDDEN",
                format!(
                    "Refused to read forbidden credential symlink target ({label}): {real_base}"
                ),
                vec![
                    ("path", Value::String(resolved)),
                    ("resolvedTarget", Value::String(real_str)),
                    ("matchedBasename", Value::String(real_base)),
                ],
            ));
        }
    }

    Ok(resolved)
}

pub(super) struct ReadFileResult {
    pub(super) resolved: String,
    pub(super) buffer: Option<Vec<u8>>,
}

pub(super) fn read_regular_file_limited(
    raw_path: &str,
    label: &str,
    max_bytes: usize,
    allow_missing: bool,
    missing_error_code: &'static str,
) -> Result<ReadFileResult, CouncilError> {
    let resolved = assert_not_credential_path(raw_path, label)?;

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NONBLOCK);

    let mut file = match opts.open(&resolved) {
        Ok(f) => f,
        Err(err) => {
            if err.kind() == io::ErrorKind::NotFound {
                if allow_missing {
                    return Ok(ReadFileResult {
                        resolved,
                        buffer: None,
                    });
                }
                return Err(CouncilError::with_extra(
                    missing_error_code,
                    format!("Failed to open {label}: file not found"),
                    vec![("path", Value::String(resolved))],
                ));
            }
            #[cfg(unix)]
            if matches!(err.raw_os_error(), Some(libc::EISDIR | libc::ENXIO)) {
                return Err(CouncilError::with_extra(
                    "UNSUPPORTED_FILE_TYPE",
                    format!("Refused non-regular file for {label}"),
                    vec![("path", Value::String(resolved))],
                ));
            }
            return Err(CouncilError::with_extra(
                missing_error_code,
                format!("Failed to open {label}"),
                vec![("path", Value::String(resolved))],
            ));
        }
    };

    let meta = file.metadata().map_err(|_| {
        CouncilError::with_extra(
            missing_error_code,
            format!("Failed to read {label}"),
            vec![("path", Value::String(resolved.clone()))],
        )
    })?;

    if !meta.file_type().is_file() {
        return Err(CouncilError::with_extra(
            "UNSUPPORTED_FILE_TYPE",
            format!(
                "Refused non-regular file for {label} (FIFO/device/directory/socket not allowed)"
            ),
            vec![("path", Value::String(resolved))],
        ));
    }

    if meta.len() > max_bytes as u64 {
        return Err(CouncilError::with_extra(
            "FILE_TOO_LARGE",
            format!("File for {label} exceeds max allowed size ({max_bytes} bytes)"),
            vec![
                ("path", Value::String(resolved)),
                ("maxBytes", Value::from(max_bytes)),
                ("actualBytes", Value::from(meta.len())),
            ],
        ));
    }

    let mut out = Vec::new();
    let mut chunk = [0_u8; 65_536];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len().saturating_add(n) > max_bytes {
                    return Err(CouncilError::with_extra(
                        "FILE_TOO_LARGE",
                        format!("File for {label} exceeds max allowed size ({max_bytes} bytes)"),
                        vec![
                            ("path", Value::String(resolved)),
                            ("maxBytes", Value::from(max_bytes)),
                        ],
                    ));
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                return Err(CouncilError::with_extra(
                    missing_error_code,
                    format!("Failed to read {label}"),
                    vec![("path", Value::String(resolved))],
                ));
            }
        }
    }

    Ok(ReadFileResult {
        resolved,
        buffer: Some(out),
    })
}

pub(super) fn scan_credential_text(
    text: &str,
    label: &str,
    resolved_path: &str,
) -> Result<(), CouncilError> {
    let rules: [(&str, Option<&Regex>); 4] = [
        ("pem_private_key", cred_pem_private_key_re()),
        ("credential_kv_assignment", cred_kv_assignment_re()),
        ("secret_token_prefix", cred_secret_token_prefix_re()),
        ("bearer_header", cred_bearer_header_re()),
    ];
    for (name, re_opt) in rules {
        if re_opt.is_some_and(|re| re.is_match(text)) {
            return Err(CouncilError::with_extra(
                "CREDENTIAL_FILE_FORBIDDEN",
                format!("Refused {label} containing credential material"),
                vec![
                    ("path", Value::String(resolved_path.to_owned())),
                    ("matchedRule", Value::String(name.to_owned())),
                ],
            ));
        }
    }
    Ok(())
}

pub(super) fn find_forbidden_credential_key(val: &Value) -> Option<(String, String)> {
    find_forbidden_credential_key_inner(val, "")
}

fn find_forbidden_credential_key_inner(val: &Value, trail: &str) -> Option<(String, String)> {
    match val {
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let next_trail = format!("{trail}[{i}]");
                if let Some(hit) = find_forbidden_credential_key_inner(item, &next_trail) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Object(map) => {
            for (key, child) in map {
                let key_path = if trail.is_empty() {
                    key.clone()
                } else {
                    format!("{trail}.{key}")
                };
                if forbidden_json_key_re().is_some_and(|re| re.is_match(key)) {
                    return Some((key.clone(), key_path));
                }
                if let Some(hit) = find_forbidden_credential_key_inner(child, &key_path) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

pub(super) fn is_hex_hash_16(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn assert_valid_hash_format(
    option_name: &str,
    val: &str,
) -> Result<String, CouncilError> {
    let trimmed = val.trim();
    if !is_hex_hash_16(trimmed) {
        return Err(CouncilError::with_extra(
            "INVALID_HASH_FORMAT",
            format!("--{option_name} must be a 16-character hexadecimal hash"),
            vec![("option", Value::String(option_name.to_owned()))],
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

pub(super) struct R0Info {
    pub(super) resolved: String,
    pub(super) r0_hash: String,
    pub(super) r0_bytes: usize,
}

struct SummaryRule {
    marker: &'static str,
    re: Regex,
}

fn summary_identity_rules() -> &'static [SummaryRule] {
    static RULES: OnceLock<Vec<SummaryRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        const SPEC: [(&str, &str); 23] = [
            ("agy-opus", r"(?i)(?:^|[^a-z0-9])agy-opus(?:$|[^a-z0-9])"),
            (
                "devin-opus",
                r"(?i)(?:^|[^a-z0-9])devin-opus(?:$|[^a-z0-9])",
            ),
            ("codex-sol", r"(?i)(?:^|[^a-z0-9])codex-sol(?:$|[^a-z0-9])"),
            (
                "agy-carbon",
                r"(?i)(?:^|[^a-z0-9])agy-carbon(?:$|[^a-z0-9])",
            ),
            (
                "claude-opus",
                r"(?i)(?:^|[^a-z0-9])claude-opus(?:$|[^a-z0-9])",
            ),
            ("claude", r"(?i)(?:^|[^a-z0-9])claude(?:$|[^a-z0-9])"),
            (
                "opus 5.5",
                r"(?i)(?:^|[^a-z0-9])opus[\s_-]*5\.5(?:$|[^a-z0-9])",
            ),
            ("opus", r"(?i)(?:^|[^a-z0-9])opus(?:$|[^a-z0-9])"),
            (
                "gpt-6.2-sol",
                r"(?i)(?:^|[^a-z0-9])gpt-6\.2-sol(?:$|[^a-z0-9])",
            ),
            ("gpt-6.2", r"(?i)(?:^|[^a-z0-9])gpt-6\.2(?:$|[^a-z0-9])"),
            (
                "sol max",
                r"(?i)(?:^|[^a-z0-9])sol[\s_-]*max(?:$|[^a-z0-9])",
            ),
            ("sol", r"(?i)(?:^|[^a-z0-9])sol(?:$|[^a-z0-9])"),
            (
                "gemini-4-carbon",
                r"(?i)(?:^|[^a-z0-9])gemini-4-carbon(?:$|[^a-z0-9])",
            ),
            ("gemini", r"(?i)(?:^|[^a-z0-9])gemini(?:$|[^a-z0-9])"),
            ("carbon", r"(?i)(?:^|[^a-z0-9])carbon(?:$|[^a-z0-9])"),
            (
                "antigravity",
                r"(?i)(?:^|[^a-z0-9])antigravity(?:$|[^a-z0-9])",
            ),
            (
                "acpRegistry_devin",
                r"(?i)(?:^|[^a-z0-9])acpregistry_devin(?:$|[^a-z0-9])",
            ),
            ("devin", r"(?i)(?:^|[^a-z0-9])devin(?:$|[^a-z0-9])"),
            ("codex", r"(?i)(?:^|[^a-z0-9])codex(?:$|[^a-z0-9])"),
            ("agy", r"(?i)(?:^|[^a-z0-9])agy(?:$|[^a-z0-9])"),
            ("红队", r"红队"),
            ("蓝队", r"蓝队"),
            ("架构席", r"架构席"),
        ];
        SPEC.iter()
            .filter_map(|(marker, pat)| Regex::new(pat).ok().map(|re| SummaryRule { marker, re }))
            .collect()
    })
}

pub(super) fn detect_summary_identity_leak(summary: &str) -> Option<&'static str> {
    for rule in summary_identity_rules() {
        if rule.re.is_match(summary) {
            return Some(rule.marker);
        }
    }
    None
}

fn sha256_hex_16(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(16);
    for b in digest.iter().take(8) {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

pub(super) fn read_and_hash_r0(file_path: &str) -> Result<R0Info, CouncilError> {
    let read_res = read_regular_file_limited(
        file_path,
        "r0-file",
        MAX_REGULAR_FILE_BYTES,
        false,
        "R0_FILE_UNREADABLE",
    )?;
    let buffer = read_res.buffer.unwrap_or_default();
    let text = String::from_utf8_lossy(&buffer);
    scan_credential_text(&text, "r0-file", &read_res.resolved)?;
    let r0_hash = sha256_hex_16(&buffer);
    let r0_bytes = buffer.len();
    Ok(R0Info {
        resolved: read_res.resolved,
        r0_hash,
        r0_bytes,
    })
}
