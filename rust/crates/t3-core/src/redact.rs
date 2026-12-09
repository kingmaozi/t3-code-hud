//! Secret detection and redaction aligned with `src/memory-vault.cjs` (`SECRET_PATTERN`).

use regex::Regex;
use std::sync::OnceLock;

/// User-facing error text mirrored from `src/memory-vault.cjs`.
pub const SECRET_ERROR: &str = "检测到疑似密钥或凭据，已拦截写入";

/// Replacement token used by [`redact_secrets`].
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

// Mirrors `src/memory-vault.cjs` line 78 (`SECRET_PATTERN`) with exact case-insensitive
// and ASCII word-boundary semantics, avoiding negative lookahead so Rust `regex`
// guarantees linear-time execution without backtracking.
const SECRET_PATTERN_SRC: &str = concat!(
    r"(?iu)(?:",
    r"(?P<lead>^|[^A-Za-z0-9])(?:[A-Za-z0-9]+[_-])*",
    r"(?:api[_-]?key|access[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|",
    r"token|authorization|(?:set-)?cookie|session[_-]?id|phpsessid|jsessionid|connect\.sid|",
    r"[A-Za-z0-9]*(?:password|passwd|pwd)|secret|private[_-]?key|client[_-]?secret)[",
    "\"'",
    r"]?\s*[:=]\s*\S+",
    r"|(?-u:\b)[a-z][a-z0-9+.-]*://[^\s/?#@]+:[^\s/?#@]+@",
    r"|(?-u:\b)(?:sk|rk)_live_[A-Za-z0-9]{8,}",
    r"|(?-u:\b)AIza[0-9A-Za-z_-]{35}(?P<trail>$|[^0-9A-Za-z_-])",
    r"|(?-u:\b)bearer\s+[A-Za-z0-9._~+/=-]{8,}",
    r"|(?-u:\b)sk-[A-Za-z0-9_-]{8,}",
    r"|(?-u:\b)gh[pousr]_[A-Za-z0-9]{20,}",
    r"|(?-u:\b)github_pat_[A-Za-z0-9_]{20,}",
    r"|(?-u:\b)xox[abprs]-[A-Za-z0-9-]{10,}",
    r"|(?-u:\b)AKIA[0-9A-Z]{16}(?-u:\b)",
    r"|-----BEGIN [^-]*PRIVATE KEY-----",
    r")"
);

static SECRET_REGEX: OnceLock<Option<Regex>> = OnceLock::new();

fn secret_regex() -> Option<&'static Regex> {
    SECRET_REGEX
        .get_or_init(|| Regex::new(SECRET_PATTERN_SRC).ok())
        .as_ref()
}

/// Returns `true` if `value` contains a suspected secret or credential.
///
/// Mirrors `containsSecret` in `src/memory-vault.cjs`.
///
/// # Examples
///
/// ```
/// use t3_core::redact::contains_secret;
///
/// assert!(contains_secret("api_key=super_secret_value"));
/// assert!(!contains_secret("let count = 42;"));
/// ```
#[must_use]
pub fn contains_secret(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    match secret_regex() {
        Some(re) => re.is_match(value),
        // Fail closed if the static regex somehow failed to compile.
        None => true,
    }
}

/// Replaces all detected secrets in `value` with `[REDACTED]`, preserving
/// surrounding non-secret delimiters.
///
/// Guarantees that `contains_secret(&redact_secrets(value))` is `false` for all
/// matched patterns.
///
/// # Examples
///
/// ```
/// use t3_core::redact::{contains_secret, redact_secrets};
///
/// let cleaned = redact_secrets("token=abc12345 ok");
/// assert_eq!(cleaned, "[REDACTED] ok");
/// assert!(!contains_secret(&cleaned));
/// ```
#[must_use]
pub fn redact_secrets(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let Some(re) = secret_regex() else {
        return REDACTED_PLACEHOLDER.to_owned();
    };

    let mut out = String::with_capacity(value.len());
    let mut cursor = 0;

    while cursor < value.len() {
        let Some(caps) = re.captures_at(value, cursor) else {
            out.push_str(&value[cursor..]);
            break;
        };
        let Some(whole) = caps.get(0) else {
            out.push_str(&value[cursor..]);
            break;
        };

        let lead_len = caps.name("lead").map_or(0, |m| m.as_str().len());
        let trail_len = caps.name("trail").map_or(0, |m| m.as_str().len());

        let secret_start = whole.start().saturating_add(lead_len);
        let secret_end = whole.end().saturating_sub(trail_len);

        // Defensive progress guard to make non-termination mathematically impossible.
        if secret_end <= secret_start || secret_end <= cursor {
            out.push_str(&value[cursor..]);
            break;
        }

        out.push_str(&value[cursor..secret_start]);
        out.push_str(REDACTED_PLACEHOLDER);
        cursor = secret_end;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_regex_compiles() {
        assert!(secret_regex().is_some());
    }

    #[test]
    fn detects_various_secret_formats() {
        let google_key = format!("AIza{}", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r");
        let gh_token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1");
        let gh_pat = format!("github_pat_{}", "a1B2c3D4e5F6g7H8i9J0_xyz");
        let slack_token = "xoxb-1234567890-abcdef";
        let aws_key = "AKIAIOSFODNN7EXAMPLE";
        let samples = [
            "api_key=my_secret_123",
            "OPENAI_API_KEY: sk_val_999",
            "\"client_secret\": \"topsecret\"",
            "db_password=hunter2",
            "Set-Cookie: session=abc",
            "https://alice:s3cr3t@example.com/repo.git",
            "sk_live_1234567890ab",
            "rk_live_abcdefgh1234",
            google_key.as_str(),
            "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload",
            "Bearer abcdef123456",
            "sk-proj-1234567890",
            "密钥sk-12345678abcd",
            gh_token.as_str(),
            gh_pat.as_str(),
            slack_token,
            aws_key,
            "-----BEGIN RSA PRIVATE KEY-----",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
        ];

        for sample in samples {
            assert!(
                contains_secret(sample),
                "expected secret detection for: {sample}"
            );
            let redacted = redact_secrets(sample);
            assert!(
                !contains_secret(&redacted),
                "redacted output still triggered detector: {sample} -> {redacted}"
            );
            assert!(
                redacted.contains(REDACTED_PLACEHOLDER),
                "missing redaction placeholder for: {sample} -> {redacted}"
            );
        }
    }

    #[test]
    fn rejects_false_positives_on_normal_code() {
        let clean_samples = [
            "",
            "fn main() { let token_count = 12; }",
            "const API_VERSION = '2.0';",
            "let key = map.get(&id);",
            "https://example.com/docs/path?page=1",
            "The password policy requires 12 characters.",
            "AIzaTooShort123",
            // 36 chars after AIza must NOT match (mirrors negative lookahead in JS)
            "AIza012345678901234567890123456789012345",
            "bearer short",
            "sk-short",
            "AKIA12345678901234567",
            "普通中文项目架构决策：使用 SQLite WAL 模式。",
        ];

        for sample in clean_samples {
            assert!(
                !contains_secret(sample),
                "unexpected false positive for: {sample}"
            );
            assert_eq!(redact_secrets(sample), sample);
        }
    }

    #[test]
    fn redacts_back_to_back_secrets_preserving_delimiters() {
        let aiza = format!("AIza{}", "0123456789abcdef0123456789abcdef012");
        let input = format!("{aiza} api_key=secret123, {aiza}");
        let redacted = redact_secrets(&input);
        assert_eq!(redacted, "[REDACTED] [REDACTED] [REDACTED]");
        assert!(!contains_secret(&redacted));
    }
}
