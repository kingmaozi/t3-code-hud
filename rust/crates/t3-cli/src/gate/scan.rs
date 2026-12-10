//! Path/content regex matchers, block-comment state tracker, test-bypass
//! detector, git C-quoted path decoder, and `package.json` safety checker.

use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;

macro_rules! cached_re {
    ($fn_name:ident, $pat:expr) => {
        pub(super) fn $fn_name() -> Option<&'static Regex> {
            static RE: OnceLock<Option<Regex>> = OnceLock::new();
            RE.get_or_init(|| Regex::new($pat).ok()).as_ref()
        }
    };
}

cached_re!(
    env_secret_path_re,
    r"(?i)(^|[/_.-])(\.env[^/]*|secrets?|credentials?)([/_.-]|$)"
);
cached_re!(
    red_hard_path_re,
    r"(?i)(^|[/_.-])(pay|payments?|billing|wallet|checkout|refunds?|settle|withdraw|payout|money-ledger|billing-ledger|price|pricing|rbac|acl|permissions?|access|auth|migrations?|schema\.sql)([/_.-]|$)"
);
cached_re!(
    red_hard_camel_re,
    r"(^|[/_.-])(?:[a-z0-9]*)(?:[Pp]ayment|[Pp]ayout|[Rr]efund|[Ww]allet|[Ss]ettle|[Cc]harge|[Aa]uth|[Aa]ccess|[Pp]ermission|[Pp]rice|[Pp]ricing|[Bb]illing|[Cc]heckout|[Ww]ithdraw|[Rr]bac|[Aa]cl)(Service|Controller|Api|Repo|Repository|Helper|Util|Utils|Module|Handler|Guard|Manager|Client|Middleware|Router|Store)([/_.-]|$)"
);
cached_re!(red_ops_path_re, r"(?i)(^|[/_.-])(listing)([/_.-]|$)");
cached_re!(
    red_ops_camel_re,
    r"(^|[/_.-])(?:[a-z0-9]*)(?:[Ll]isting)(Service|Controller|Api|Repo|Repository|Helper|Util|Utils|Module|Handler|Guard|Manager|Client|Middleware|Router|Store)([/_.-]|$)"
);
cached_re!(
    red_hard_content_re,
    r"(?i)(?:(?-u:\b)(?:payment|refundAmount|processRefund|issueRefund|createRefund|executeRefund|refundMoney|refundFen|billing|wallet|checkout|withdrawFunds|withdrawBalance|withdrawMoney|cashout|payout|moneyLedger|fundLedger|walletLedger|billingLedger|accountLedger|balanceLedger|settleAmount|updatePrice|writePrice|priceFen|totalAmount|deductBalance|chargeUser|shopScope|rbac|acl|grantPermission|revokePermission|bypassAuth|isAdmin|DROP\s+TABLE|DROP\s+DATABASE|TRUNCATE\s+TABLE|DELETE\s+FROM|ALTER\s+TABLE)(?-u:\b)|(?:\.\s*|(?-u:\b))(?:refund|withdraw)\s*\()"
);
cached_re!(
    red_ops_content_re,
    r"(?i)(?-u:\b)(publishListing|submitPublish|writeRemark|submitOrder|placeOrder)(?-u:\b)"
);
cached_re!(
    yellow_config_or_lock_re,
    r"(?i)(^|/)(pnpm-lock\.yaml|package-lock\.json|yarn\.lock|bun\.lockb?|tsconfig[^/]*\.json|.*\.config\.[^/]+|Dockerfile[^/]*|docker-compose[^/]*|\.github/.*|.*\.(toml|ya?ml|env[^/]*))$"
);
cached_re!(pkg_json_path_re, r"(?i)(^|/)package\.json$");
cached_re!(
    pkg_auto_hook_script_re,
    r"(?i)^(?:(?:pre|post).+|install|uninstall|prepare|pack|publish|restart|start|stop|version|test|dependencies)$"
);
cached_re!(
    yellow_sensitive_path_re,
    r"(?i)(^|[/_.-])(deploy|deployments?|cutover|rollback|prod|production|release|sync-live|live-write)([/_.-]|$)"
);
cached_re!(
    yellow_sensitive_camel_re,
    r"(^|[/_.-])(?:[a-z0-9]*)(?:[Dd]eploy(?:ment)?|[Cc]utover|[Rr]ollback|[Rr]elease)(Service|Script|Helper|Runner|Handler|Manager|Client)([/_.-]|$)"
);
cached_re!(
    test_or_fixture_re,
    r"(?i)(^|/)(tests?|__tests__|__mocks__|fixtures?)/|(\.|_)(test|spec)\.[^/]+$|(^|/)test_[^/]+$"
);
cached_re!(
    test_camel_re,
    r"(^|/)([^/]*Tests/|[^/]*(Tests?|Specs?)\.(java|kt|kts|scala|cs|swift|m)$)"
);
cached_re!(
    test_bypass_content_re,
    r"(?-u:\b)(xit|xdescribe|xtest)(?-u:\b)|\.skip(?-u:\b)|\.only(?-u:\b)|pytest\.mark\.skip|@Ignore(?-u:\b)|@Disabled(?-u:\b)|process\.exit\s*\(\s*0\s*\)"
);
cached_re!(test_return_stmt_re, r"(?-u:\b)return(?-u:\b)");
cached_re!(
    func_open_arrow_or_fn_re,
    r"=>\s*\{|(?-u:\b)function(?-u:\b)[^{]*\{|^\s*(?:async\s+)?def\s+[A-Za-z0-9_]+\s*\("
);
cached_re!(
    func_open_method_re,
    r"^\s*(?:async\s+)?(?:get\s+|set\s+)?([a-zA-Z_$][A-Za-z0-9_$]*)\s*\([^)]*\)\s*\{"
);
cached_re!(
    worker_safe_path_re,
    r"(?i)(^|/)(scripts?|tools?|bin|ops|automation|backtests?|benchmarks?|evals?|examples?|templates?)/"
);
cached_re!(style_only_re, r"(?i)\.(css|scss|sass|less|styl|svg)$");
cached_re!(docs_only_re, r"(?i)\.(md|mdx|txt)$");
cached_re!(hash_comment_re, r"^#(?:\s|$|!)");
cached_re!(closing_brace_only_re, r"^[}\])]+[,;]?$");
cached_re!(
    sibling_test_or_fn_re,
    r"^(?:export\s+)?(?:async\s+)?(?:test|it|describe|function|def)(?-u:\b)"
);

pub fn matches_re(re: Option<&Regex>, s: &str) -> bool {
    re.is_some_and(|r| r.is_match(s))
}

pub fn is_env_secret_path(p: &str) -> bool {
    matches_re(env_secret_path_re(), p)
}

pub fn is_test_path(p: &str) -> bool {
    matches_re(test_or_fixture_re(), p) || matches_re(test_camel_re(), p)
}

pub fn is_docs_only(p: &str) -> bool {
    matches_re(docs_only_re(), p)
}

pub fn is_prod_code_path(p: &str) -> bool {
    !is_test_path(p) && !is_docs_only(p)
}

pub fn is_red_hard_path(p: &str) -> bool {
    if is_env_secret_path(p) {
        return true;
    }
    if is_test_path(p) || is_docs_only(p) {
        return false;
    }
    matches_re(red_hard_path_re(), p) || matches_re(red_hard_camel_re(), p)
}

pub fn is_red_ops_path(p: &str) -> bool {
    if is_test_path(p) || is_docs_only(p) {
        return false;
    }
    matches_re(red_ops_path_re(), p) || matches_re(red_ops_camel_re(), p)
}

pub fn is_sensitive_path(p: &str) -> bool {
    if is_test_path(p) || is_docs_only(p) {
        return false;
    }
    matches_re(yellow_sensitive_path_re(), p) || matches_re(yellow_sensitive_camel_re(), p)
}

fn is_func_open_line(body: &str) -> bool {
    if matches_re(func_open_arrow_or_fn_re(), body) {
        return true;
    }
    if let Some(caps) = func_open_method_re().and_then(|re| re.captures(body))
        && let Some(m) = caps.get(1)
    {
        let ident = m.as_str();
        const KEYWORDS: [&str; 6] = ["if", "for", "while", "switch", "catch", "with"];
        let is_kw = KEYWORDS.iter().any(|kw| {
            ident == *kw || (ident.starts_with(kw) && ident.as_bytes().get(kw.len()) == Some(&b'$'))
        });
        return !is_kw;
    }
    false
}

/// Strips confirmed `/* ... */` and `// ...` comment sections while tracking block state.
/// Standalone `* priceFen` when `in_block == false` is never treated as a comment.
pub fn strip_block_comments_track_state(body: &str, in_block: bool) -> (String, bool) {
    let mut i = 0;
    let mut out = String::with_capacity(body.len());
    let mut state = in_block;

    while i < body.len() {
        let rest = &body[i..];
        if state {
            let Some(end) = rest.find("*/") else {
                return (out, true);
            };
            i += end + 2;
            state = false;
        } else {
            let start = rest.find("/*");
            let sl = rest.find("//");
            if let Some(sl_pos) = sl
                && start.is_none_or(|st| sl_pos < st)
            {
                out.push_str(&rest[..sl_pos]);
                return (out, false);
            }
            let Some(start_pos) = start else {
                out.push_str(rest);
                return (out, false);
            };
            out.push_str(&rest[..start_pos]);
            i += start_pos + 2;
            state = true;
        }
    }
    (out, state)
}

pub fn is_comment_only_line(body: &str, in_block: bool) -> bool {
    let (code_part, _) = strip_block_comments_track_state(body, in_block);
    let t = code_part.trim();
    if t.is_empty() || t.starts_with("//") {
        return true;
    }
    if t.starts_with("<!--") {
        return match t.find("-->") {
            None => true,
            Some(end) => t[end + 3..].trim().is_empty(),
        };
    }
    matches_re(hash_comment_re(), t)
}

fn count_braces_outside_strings(s: &str) -> isize {
    let mut delta: isize = 0;
    for ch in s.chars() {
        if ch == '{' {
            delta += 1;
        } else if ch == '}' {
            delta -= 1;
        }
    }
    delta
}

fn line_indent(s: &str) -> usize {
    let mut count = 0;
    for ch in s.chars() {
        if !ch.is_whitespace() {
            break;
        }
        count += if ch == '\t' { 2 } else { 1 };
    }
    count
}

fn slice_after_first_char(s: &str) -> &str {
    s.chars().next().map_or("", |c| &s[c.len_utf8()..])
}

pub fn is_return_bypassing_existing_test_code(patch_lines: &[&str], li: usize) -> bool {
    let ret_body = slice_after_first_char(patch_lines[li]);
    if is_comment_only_line(ret_body, false) {
        return false;
    }

    let mut needed_closes: isize = 0;
    let mut enclosing_indent: isize = -1;
    let mut j = li;
    while j > 0 {
        j -= 1;
        let pl = patch_lines[j];
        if pl.starts_with("@@")
            || pl.starts_with("diff --git ")
            || pl.starts_with("--- ")
            || pl.starts_with("+++ ")
        {
            break;
        }
        if pl.starts_with('-') {
            continue;
        }
        let is_add = pl.starts_with('+');
        let body = slice_after_first_char(pl);
        let trimmed = body.trim();
        if trimmed.is_empty() || is_comment_only_line(body, false) {
            continue;
        }
        let delta = count_braces_outside_strings(body);
        if delta < 0 {
            needed_closes += -delta;
        } else if delta > 0 {
            if needed_closes >= delta {
                needed_closes -= delta;
            } else {
                needed_closes = 0;
                if is_func_open_line(body) {
                    if is_add {
                        return false;
                    }
                    #[allow(
                        clippy::cast_possible_wrap,
                        reason = "indentation length is bounded by source line length"
                    )]
                    let ind = line_indent(body) as isize;
                    enclosing_indent = ind;
                    break;
                }
            }
        }
    }

    for nl in patch_lines.iter().skip(li + 1) {
        if nl.starts_with("@@")
            || nl.starts_with("diff --git ")
            || nl.starts_with("--- ")
            || nl.starts_with("+++ ")
        {
            break;
        }
        let Some(body) = nl.strip_prefix(' ') else {
            continue;
        };
        let ctx = body.trim();
        if ctx.is_empty() || is_comment_only_line(body, false) {
            continue;
        }
        #[allow(
            clippy::cast_possible_wrap,
            reason = "indentation length is bounded by source line length"
        )]
        let ind = line_indent(body) as isize;
        if matches_re(closing_brace_only_re(), ctx) {
            let at_enclosing = if enclosing_indent >= 0 {
                ind <= enclosing_indent
            } else {
                ind == 0
            };
            if at_enclosing {
                break;
            }
            continue;
        }
        if enclosing_indent >= 0
            && ind <= enclosing_indent
            && matches_re(sibling_test_or_fn_re(), ctx)
        {
            break;
        }
        return true;
    }

    false
}

pub(super) fn decode_git_quoted_path(quoted: &str) -> String {
    let inner = &quoted[1..quoted.len() - 1];
    let chars: Vec<char> = inner.chars().collect();
    let mut bytes = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if ('0'..='7').contains(&next)
                && i + 3 < chars.len()
                && ('0'..='7').contains(&chars[i + 2])
                && ('0'..='7').contains(&chars[i + 3])
            {
                let oct: String = chars[i + 1..=i + 3].iter().collect();
                if let Ok(val) = u32::from_str_radix(&oct, 8) {
                    #[allow(
                        clippy::cast_possible_truncation,
                        reason = "matches JS Buffer.from byte truncation for octal escapes"
                    )]
                    bytes.push((val & 0xff) as u8);
                    i += 4;
                    continue;
                }
            }
            let esc = match next {
                'n' => Some(10u8),
                'r' => Some(13u8),
                't' => Some(9u8),
                'b' => Some(8u8),
                'f' => Some(12u8),
                'v' => Some(11u8),
                'a' => Some(7u8),
                '\\' => Some(92u8),
                '"' => Some(34u8),
                _ => None,
            };
            if let Some(b) = esc {
                bytes.push(b);
                i += 2;
                continue;
            }
        }
        let mut buf = [0u8; 4];
        bytes.extend_from_slice(chars[i].encode_utf8(&mut buf).as_bytes());
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn parse_patch_header_path(line: &str, prefix: &str) -> Option<String> {
    let raw = line.strip_prefix(prefix)?.trim();
    if raw.is_empty() || raw == "/dev/null" {
        return None;
    }
    let decoded = if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        decode_git_quoted_path(raw)
    } else {
        raw.to_owned()
    };
    let stripped = decoded
        .strip_prefix("a/")
        .or_else(|| decoded.strip_prefix("b/"))
        .unwrap_or(&decoded);
    Some(stripped.to_owned())
}

pub fn split_crlf_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(&text[start..i]);
            i += 2;
            start = i;
        } else if bytes[i] == b'\n' {
            out.push(&text[start..i]);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    out.push(&text[start..]);
    out
}

pub fn split_text_lines_no_trailing(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let stripped = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    split_crlf_lines(stripped)
}

fn is_primitive_strict_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(va), Some(vb)) => {
            if va.is_object() || va.is_array() || vb.is_object() || vb.is_array() {
                false
            } else {
                va == vb
            }
        }
        _ => false,
    }
}

pub fn is_safe_package_json_pair(old_text: &str, new_text: &str) -> bool {
    if old_text.is_empty() || new_text.is_empty() {
        return false;
    }
    let Ok(Value::Object(old_obj)) = serde_json::from_str::<Value>(old_text) else {
        return false;
    };
    let Ok(Value::Object(new_obj)) = serde_json::from_str::<Value>(new_text) else {
        return false;
    };

    let mut all_keys: HashSet<&str> = HashSet::new();
    for k in old_obj.keys().chain(new_obj.keys()) {
        all_keys.insert(k.as_str());
    }

    for k in all_keys {
        if old_obj.get(k) == new_obj.get(k) {
            continue;
        }
        if k != "scripts" {
            return false;
        }
        let empty_map = serde_json::Map::new();
        let old_scripts = old_obj
            .get("scripts")
            .and_then(Value::as_object)
            .unwrap_or(&empty_map);
        let Some(new_scripts) = new_obj.get("scripts").and_then(Value::as_object) else {
            return false;
        };
        let mut s_keys: HashSet<&str> = HashSet::new();
        for sk in old_scripts.keys().chain(new_scripts.keys()) {
            s_keys.insert(sk.as_str());
        }
        for sk in s_keys {
            if is_primitive_strict_eq(old_scripts.get(sk), new_scripts.get(sk)) {
                continue;
            }
            if matches_re(pkg_auto_hook_script_re(), sk) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_regexes_compile() {
        assert!(env_secret_path_re().is_some());
        assert!(red_hard_path_re().is_some());
        assert!(red_hard_camel_re().is_some());
        assert!(red_ops_path_re().is_some());
        assert!(red_ops_camel_re().is_some());
        assert!(red_hard_content_re().is_some());
        assert!(red_ops_content_re().is_some());
        assert!(yellow_config_or_lock_re().is_some());
        assert!(pkg_json_path_re().is_some());
        assert!(pkg_auto_hook_script_re().is_some());
        assert!(yellow_sensitive_path_re().is_some());
        assert!(yellow_sensitive_camel_re().is_some());
        assert!(test_or_fixture_re().is_some());
        assert!(test_camel_re().is_some());
        assert!(test_bypass_content_re().is_some());
        assert!(test_return_stmt_re().is_some());
        assert!(func_open_arrow_or_fn_re().is_some());
        assert!(func_open_method_re().is_some());
        assert!(worker_safe_path_re().is_some());
        assert!(style_only_re().is_some());
        assert!(docs_only_re().is_some());
        assert!(hash_comment_re().is_some());
        assert!(closing_brace_only_re().is_some());
        assert!(sibling_test_or_fn_re().is_some());
    }

    #[test]
    fn block_comment_tracking_preserves_multiplication_lines() {
        assert_eq!(
            strip_block_comments_track_state("  * priceFen", false),
            ("  * priceFen".to_owned(), false)
        );
        let (code1, state1) = strip_block_comments_track_state("const x = 1; /* priceFen", false);
        assert_eq!(code1, "const x = 1; ");
        assert!(state1);
        let (code2, state2) = strip_block_comments_track_state(" * wallet */ const y = 2;", state1);
        assert_eq!(code2, " const y = 2;");
        assert!(!state2);
    }

    #[test]
    fn return_bypass_distinguishes_existing_test_vs_new_helper() {
        let bypass_patch = [
            "@@ -1,5 +1,6 @@",
            " test('existing', () => {",
            "+  if (cond) return;",
            "   expect(1).toBe(1);",
            " });",
        ];
        assert!(is_return_bypassing_existing_test_code(&bypass_patch, 2));

        let new_helper_patch = [
            "@@ -1,4 +1,7 @@",
            "+function makeMock() {",
            "+  return 42;",
            "+}",
            " test('existing', () => {",
            "   expect(1).toBe(1);",
            " });",
        ];
        assert!(!is_return_bypassing_existing_test_code(
            &new_helper_patch,
            2
        ));
    }

    #[test]
    fn package_json_safe_vs_unsafe_pair() {
        let base = r#"{"name":"demo","scripts":{"lint":"eslint .","test":"node --test"}}"#;
        let safe = r#"{"name":"demo","scripts":{"lint":"eslint .","test":"node --test","check:foo":"node foo.js"}}"#;
        let unsafe_hook = r#"{"name":"demo","scripts":{"lint":"eslint .","test":"node --test","postinstall":"evil"}}"#;
        let unsafe_dep = r#"{"name":"demo","scripts":{"lint":"eslint .","test":"node --test"},"dependencies":{"a":"1.0.0"}}"#;
        assert!(is_safe_package_json_pair(base, safe));
        assert!(!is_safe_package_json_pair(base, unsafe_hook));
        assert!(!is_safe_package_json_pair(base, unsafe_dep));
    }
}
