//! Linear diff/code pattern scanners and `OnceLock`-cached regex definitions for static diff insights.

use super::diff::normalize_git_diff_path;
use regex::Regex;
use std::sync::OnceLock;

pub(super) fn truncate_insight_snippet(content: &str) -> String {
    let trimmed = content.trim();
    if let Some((byte_idx, _)) = trimmed.char_indices().nth(120) {
        let cut = trimmed
            .char_indices()
            .nth(117)
            .map_or(byte_idx, |(idx, _)| idx);
        format!("{}...", &trimmed[..cut])
    } else {
        trimmed.to_owned()
    }
}

pub(super) fn extract_diff_git_target(line: &str) -> Option<String> {
    if let Some(re) = diff_git_quoted_regex()
        && let Some(caps) = re.captures(line)
        && let Some(m) = caps.get(1)
    {
        return Some(normalize_git_diff_path(m.as_str()));
    }
    if let Some(re) = diff_git_plain_regex()
        && let Some(caps) = re.captures(line)
        && let Some(m) = caps.get(1)
    {
        return Some(normalize_git_diff_path(m.as_str()));
    }
    None
}

pub(super) fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize)> {
    let caps = hunk_header_regex()?.captures(line)?;
    let old_count = caps
        .get(1)
        .and_then(|m| m.as_str().parse::<usize>().ok())
        .unwrap_or(1);
    let new_start = caps
        .get(2)
        .and_then(|m| m.as_str().parse::<usize>().ok())
        .unwrap_or(1);
    let new_count = caps
        .get(3)
        .and_then(|m| m.as_str().parse::<usize>().ok())
        .unwrap_or(1);
    Some((old_count, new_start, new_count))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CatchKind {
    Empty,
    Open,
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_space_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c)
}

// Pure O(n) linear scanner for single-line empty catch or multi-line open catch.
pub(super) fn inspect_catch_on_line(content: &str) -> Option<CatchKind> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut search_from = 0_usize;
    let mut saw_open = false;

    while search_from < len {
        let Some(rel_idx) = content[search_from..].find("catch") else {
            break;
        };
        let idx = search_from + rel_idx;
        let before_ok = idx == 0 || !is_ident_byte(bytes[idx - 1]);
        let after_pos = idx + 5;
        let after_ok = after_pos >= len || !is_ident_byte(bytes[after_pos]);
        if !before_ok || !after_ok {
            search_from = after_pos;
            continue;
        }

        let mut pos = after_pos;
        while pos < len && is_space_byte(bytes[pos]) {
            pos += 1;
        }

        // Optional catch parameter: (...)
        if pos < len && bytes[pos] == b'(' {
            pos += 1;
            let mut depth = 1_usize;
            while pos < len && depth > 0 {
                if bytes[pos] == b'(' {
                    depth += 1;
                } else if bytes[pos] == b')' {
                    depth -= 1;
                }
                pos += 1;
            }
            if depth != 0 {
                search_from = pos;
                continue;
            }
            while pos < len && is_space_byte(bytes[pos]) {
                pos += 1;
            }
        }

        if pos >= len || bytes[pos] != b'{' {
            search_from = pos.max(after_pos);
            continue;
        }
        pos += 1;

        let mut unclosed_block_comment = false;
        while pos < len {
            while pos < len && is_space_byte(bytes[pos]) {
                pos += 1;
            }
            if pos >= len {
                break;
            }
            if bytes[pos] == b'/' && pos + 1 < len {
                if bytes[pos + 1] == b'/' {
                    pos = len;
                    break;
                }
                if bytes[pos + 1] == b'*' {
                    if let Some(close_rel) = content[pos + 2..].find("*/") {
                        pos = pos + 2 + close_rel + 2;
                        continue;
                    }
                    unclosed_block_comment = true;
                    pos = len;
                    break;
                }
            }
            break;
        }

        if unclosed_block_comment {
            break;
        }
        if pos < len && bytes[pos] == b'}' {
            return Some(CatchKind::Empty);
        }
        if pos >= len {
            saw_open = true;
            break;
        }
        search_from = pos;
    }

    if saw_open {
        Some(CatchKind::Open)
    } else {
        None
    }
}

pub(super) fn is_closing_catch_brace(trimmed: &str) -> bool {
    if trimmed == "}" {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix('}') else {
        return false;
    };
    let rest_trim = rest.trim_start();
    rest_trim.is_empty()
        || rest_trim.starts_with(';')
        || rest_trim == "finally"
        || rest_trim
            .strip_prefix("finally")
            .is_some_and(|after| after.bytes().next().is_none_or(|b| !is_ident_byte(b)))
}

pub(super) fn is_comment_only_catch_body_line(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed.starts_with("//") {
        return true;
    }
    if trimmed.starts_with("/*") && trimmed.ends_with("*/") && trimmed.len() >= 4 {
        return trimmed[2..].find("*/") == Some(trimmed.len() - 4);
    }
    false
}

pub(super) fn is_redundant_guard_line(content: &str) -> bool {
    if !typeof_word_regex().is_some_and(|re| re.is_match(content)) {
        return false;
    }

    if let Some(re) = typeof_fn_regex()
        && let Some(caps) = re.captures(content)
        && let (Some(whole), Some(expr_m)) = (caps.get(0), caps.get(1))
    {
        let expr = expr_m.as_str();
        let tail = &content[whole.end()..];
        let last_seg = expr.rsplit('.').next().unwrap_or(expr);
        if tail.contains(&format!("{expr}?.(")) {
            return true;
        }
        let seg_pat = format!(r"\b{}\?\.\(", regex::escape(last_seg));
        if Regex::new(&seg_pat).is_ok_and(|seg_re| seg_re.is_match(tail)) {
            return true;
        }
    }

    if typeof_undef_regex().is_some_and(|re| re.is_match(content))
        && eq_undef_regex().is_some_and(|re| re.is_match(content))
    {
        return true;
    }

    if let Some(re) = typeof_prim_regex()
        && let Some(caps) = re.captures(content)
        && let Some(expr_m) = caps.get(1)
    {
        let expr = expr_m.as_str();
        let last_seg = expr.rsplit('.').next().unwrap_or(expr);
        let expr_esc = regex::escape(expr);
        let seg_esc = regex::escape(last_seg);
        let target_pat = format!(r"(?:{expr_esc}|\b{seg_esc})");
        let after_pat = format!(r"{target_pat}\s*(?:\?\?|[!=]==?\s*(?:null|undefined)\b)");
        let before_pat = format!(r"\b(?:null|undefined)\s*[!=]==?\s*{target_pat}");
        if Regex::new(&after_pat).is_ok_and(|r| r.is_match(content))
            || Regex::new(&before_pat).is_ok_and(|r| r.is_match(content))
            || ternary_nullish_regex().is_some_and(|r| r.is_match(content))
        {
            return true;
        }
    }

    if eq_null_regex().is_some_and(|re| re.is_match(content))
        && eq_undef_regex().is_some_and(|re| re.is_match(content))
    {
        return true;
    }

    let fallback_ops = fallback_op_regex()
        .map(|re| re.find_iter(content).count())
        .unwrap_or(0);
    fallback_ops >= 2
}

pub(super) fn has_debug_statement(content: &str) -> bool {
    if console_debug_regex().is_some_and(|re| re.is_match(content)) {
        return true;
    }
    // Linear check for standalone `debugger` statement without regex lookaround.
    let bytes = content.as_bytes();
    let mut search_from = 0_usize;
    while search_from < bytes.len() {
        let Some(rel) = content[search_from..].find("debugger") else {
            break;
        };
        let idx = search_from + rel;
        let end = idx + 8;
        let before_ok = idx == 0 || (!is_ident_byte(bytes[idx - 1]) && bytes[idx - 1] != b'.');
        let after_ident_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ident_ok {
            let tail = content[end..].trim_start();
            if tail.is_empty()
                || tail.starts_with(';')
                || tail.starts_with('}')
                || tail.starts_with("//")
                || tail.starts_with("/*")
            {
                return true;
            }
        }
        search_from = end;
    }
    false
}

pub(super) fn count_type_guards(content: &str) -> usize {
    type_guard_regex()
        .map(|re| re.find_iter(content).count())
        .unwrap_or(0)
}

pub(super) fn is_insight_source_ext(path: &str) -> bool {
    insight_source_ext_regex().is_some_and(|re| re.is_match(path))
}

pub(super) fn is_insight_skipped_path(path: &str) -> bool {
    insight_skip_path_regex().is_some_and(|re| re.is_match(path))
}

pub(super) fn is_long_line_excluded(content: &str) -> bool {
    insight_long_exclude_regex().is_some_and(|re| re.is_match(content))
}

pub(super) fn is_debug_skipped_directory(path: &str) -> bool {
    insight_debug_skip_dir_regex().is_some_and(|re| re.is_match(path))
}

pub(super) fn brace_rename_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{[^{}]*? => ([^{}]*)\}").ok())
        .as_ref()
}

pub(super) fn test_file_regexes() -> &'static [Option<Regex>; 5] {
    static RES: OnceLock<[Option<Regex>; 5]> = OnceLock::new();
    RES.get_or_init(|| {
        [
            Regex::new(r"(?i)(?:^|/)(?:__tests__|__mocks__|__fixtures__|tests?|specs?|e2e|cypress|playwright)/").ok(),
            Regex::new(r"(?i)(?:^|/)(?:test|spec)\.[a-z0-9]+$").ok(),
            Regex::new(r"(?i)(?:^|/)test_[^/]+\.[a-z0-9]+$").ok(),
            Regex::new(r"(?i)(?:\.|_|-)(?:test|spec|tests|specs|e2e)\.[a-z0-9]+$").ok(),
            Regex::new(r"(?i)(?:Test|Tests|Spec|Specs)\.(?:java|kt|swift|cs|go|rb|php)$").ok(),
        ]
    })
}

fn insight_source_ext_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\.(?:c|m)?[jt]sx?$|\.(?:py|go|rs|java|kt|swift|rb|php|cs|cpp|c|h|sh)$")
            .ok()
    })
    .as_ref()
}

fn insight_skip_path_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|/)(?:package-lock\.json|dist/|vendor/)|\.lock$|\.min\.js$").ok()
    })
    .as_ref()
}

fn insight_long_exclude_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)https?://|data:|<path|#t3-").ok())
        .as_ref()
}

fn insight_debug_skip_dir_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:^|/)(?:bin|scripts)/").ok())
        .as_ref()
}

fn console_debug_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bconsole\.(?:log|debug|trace)\s*\(").ok())
        .as_ref()
}

fn type_guard_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"\btypeof\s+[\w.$]+\s*[!=]==?\s*["']|Array\.isArray\(|Number\.isFinite\(|!=\s*null|!==\s*undefined"#,
        )
        .ok()
    })
    .as_ref()
}

fn diff_git_quoted_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"^diff --git "a/.+?" "b/(.+)"$"#).ok())
        .as_ref()
}

fn diff_git_plain_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^diff --git a/.+? b/(.+)$").ok())
        .as_ref()
}

fn hunk_header_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@").ok())
        .as_ref()
}

fn typeof_word_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\btypeof\b").ok()).as_ref()
}

fn typeof_fn_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\btypeof\s+([\w.$]+)\s*===?\s*["'`]function["'`]"#).ok())
        .as_ref()
}

fn typeof_undef_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\btypeof\s+[\w.$]+\s*[!=]==?\s*["'`]undefined["'`]"#).ok())
        .as_ref()
}

fn typeof_prim_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\btypeof\s+([\w.$]+)\s*===?\s*["'`](?:string|number|boolean|function)["'`]"#)
            .ok()
    })
    .as_ref()
}

fn eq_null_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[!=]==?\s*null\b").ok())
        .as_ref()
}

fn eq_undef_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[!=]==?\s*undefined\b").ok())
        .as_ref()
}

fn ternary_nullish_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\?\s*[^:?]+:\s*(?:""|''|0|false)\s*\)?\s*\?\?"#).ok())
        .as_ref()
}

fn fallback_op_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\?\?|\|\|\s*(?:""|''|``|null\b|undefined\b|\{\}|\[\])"#).ok())
        .as_ref()
}
