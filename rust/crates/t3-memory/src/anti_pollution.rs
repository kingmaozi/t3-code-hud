//! Anti-pollution, polarity-flip detection, lexical similarity, cross-link
//! analysis, symlink-free code-anchor drift checks, and micro-index formatting.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;
use t3_core::{SafePathGuard, T3Error, contains_secret, normalize_space};
use t3_protocol::memory::{BrokenLink, MemoryModule, MemoryRecord};

/// Default character ceiling for the L0/L1 project micro-index.
pub const DEFAULT_MICRO_INDEX_MAX_CHARS: usize = 450;

/// Minimum allowed character ceiling for the project micro-index.
pub const MIN_MICRO_INDEX_MAX_CHARS: usize = 80;

/// Result of analyzing `[[...]]` cross-links across a project's visible memories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkAnalysis {
    /// Unresolved cross-reference targets.
    pub broken_links: Vec<BrokenLink>,
    /// Number of memories with neither incoming nor outgoing valid links.
    pub isolated_count: u64,
}

/// Formatted compact micro-index suitable for hook/context injection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormattedMicroIndex {
    /// Rendered micro-index text (`chars().count() <= max_chars`).
    pub text: String,
    /// IDs of L0 (pinned/core/constraint) records included.
    pub pinned_ids: Vec<String>,
    /// IDs of L1 (recent pitfalls/architecture/topic) records included.
    pub recent_ids: Vec<String>,
}

/// Returns `true` if `record` carries a `pinned` or `core` tag (case-insensitive).
#[must_use]
pub fn is_pinned_or_core(record: &MemoryRecord) -> bool {
    record.tags.iter().any(|tag| {
        let low = tag.trim().to_ascii_lowercase();
        low == "pinned" || low == "core"
    })
}

/// Returns `true` if `record` is protected from automatic evolution, merge, or consolidation.
#[must_use]
pub fn is_auto_evolve_protected(record: &MemoryRecord) -> bool {
    is_pinned_or_core(record)
        || contains_secret(&record.title)
        || contains_secret(&record.content)
        || record.tags.iter().any(|t| contains_secret(t))
}

#[inline]
fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
            | 0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0x31F0..=0x31FF
            | 0xAC00..=0xD7AF
            | 0x1100..=0x11FF
            | 0x3130..=0x318F
    )
}

#[inline]
fn is_token_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Tokenizes text into lexical units matching `lexicalTokens` in `src/memory-vault.cjs`.
///
/// Latin/digit words stay whole tokens; CJK/Kana/Hangul runs are split into
/// overlapping character bigrams (or single-character tokens for length 1).
#[must_use]
pub fn lexical_tokens(text: &str) -> HashSet<String> {
    let lower = text.to_lowercase();
    let mut tokens = HashSet::new();

    let mut chars = lower.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if !is_token_char(ch) {
            chars.next();
            continue;
        }
        // Collect a maximal token run, splitting into CJK vs non-CJK sub-runs.
        while let Some(&c) = chars.peek() {
            if !is_token_char(c) {
                break;
            }
            if is_cjk_char(c) {
                let mut cjk_run = Vec::new();
                while let Some(&hc) = chars.peek() {
                    if is_token_char(hc) && is_cjk_char(hc) {
                        cjk_run.push(hc);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if cjk_run.len() == 1 {
                    tokens.insert(cjk_run[0].to_string());
                } else {
                    for pair in cjk_run.windows(2) {
                        let mut bigram = String::with_capacity(8);
                        bigram.push(pair[0]);
                        bigram.push(pair[1]);
                        tokens.insert(bigram);
                    }
                }
            } else {
                let mut latin = String::new();
                while let Some(&lc) = chars.peek() {
                    if is_token_char(lc) && !is_cjk_char(lc) {
                        latin.push(lc);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if !latin.is_empty() {
                    tokens.insert(latin);
                }
            }
        }
    }

    tokens
}

/// Computes Jaccard similarity `|A ∩ B| / |A ∪ B|` in `[0.0, 1.0]`.
#[must_use]
pub fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut common = 0usize;
    for tok in small {
        if large.contains(tok) {
            common += 1;
        }
    }
    let union = a.len() + b.len() - common;
    if union == 0 {
        0.0
    } else {
        common as f64 / union as f64
    }
}

const ZH_NEG_PHRASES: &[&str] = &[
    "不允许",
    "不开启",
    "不启用",
    "替换成",
    "替换为",
    "严禁",
    "禁止",
    "不得",
    "关闭",
    "禁用",
    "不能",
    "不要",
    "取消",
    "不可",
    "不再",
    "停用",
    "停止",
    "切勿",
    "不许",
    "改用",
    "改为",
    "换成",
    "弃用",
    "废弃",
];

const ZH_POS_PHRASES: &[&str] = &["允许", "开启", "启用", "可以", "恢复", "放开", "打开"];

const ZH_NEG_PREFIXES: &[&str] = &[
    "严禁", "禁止", "不得", "不能", "不要", "不可", "不再", "切勿", "不许", "不", "勿",
];

const EN_NEG_SINGLE: &[&str] = &[
    "forbid",
    "forbidden",
    "disable",
    "disabled",
    "disallow",
    "disallowed",
    "prohibit",
    "prohibited",
    "ban",
    "banned",
    "never",
    "don't",
    "cannot",
    "can't",
    "instead",
    "deprecated",
];

const EN_NEG_MULTI: &[(&str, &str)] = &[
    ("must", "not"),
    ("do", "not"),
    ("turn", "off"),
    ("instead", "of"),
    ("no", "longer"),
];

const EN_POS_SINGLE: &[&str] = &[
    "allow",
    "allowed",
    "enable",
    "enabled",
    "permit",
    "permitted",
    "resume",
];

const EN_POS_MULTI: &[(&str, &str)] = &[("turn", "on")];

#[inline]
fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_en_single_spans(lower: &str, words: &[&str]) -> Vec<(usize, usize)> {
    let bytes = lower.as_bytes();
    let mut spans = Vec::new();
    for &word in words {
        let wlen = word.len();
        let mut pos = 0;
        while pos + wlen <= bytes.len() {
            let Some(rel) = lower[pos..].find(word) else {
                break;
            };
            let start = pos + rel;
            let end = start + wlen;
            let left_ok = start == 0 || !is_ascii_word_byte(bytes[start - 1]);
            let right_ok = end == bytes.len() || !is_ascii_word_byte(bytes[end]);
            if left_ok && right_ok {
                spans.push((start, end));
            }
            pos = start + 1;
        }
    }
    spans
}

fn find_en_multi_spans(lower: &str, pairs: &[(&str, &str)]) -> Vec<(usize, usize)> {
    let bytes = lower.as_bytes();
    let mut spans = Vec::new();
    for &(w1, w2) in pairs {
        let mut pos = 0;
        while pos + w1.len() < bytes.len() {
            let Some(rel) = lower[pos..].find(w1) else {
                break;
            };
            let start = pos + rel;
            let after_w1 = start + w1.len();
            let left_ok = start == 0 || !is_ascii_word_byte(bytes[start - 1]);
            if left_ok && after_w1 < bytes.len() && bytes[after_w1].is_ascii_whitespace() {
                let mut ws_end = after_w1;
                while ws_end < bytes.len() && bytes[ws_end].is_ascii_whitespace() {
                    ws_end += 1;
                }
                if lower[ws_end..].starts_with(w2) {
                    let end = ws_end + w2.len();
                    let right_ok = end == bytes.len() || !is_ascii_word_byte(bytes[end]);
                    if right_ok {
                        spans.push((start, end));
                    }
                }
            }
            pos = start + 1;
        }
    }
    spans
}

fn find_zh_spans(text: &str, phrases: &[&str]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    for &phrase in phrases {
        let mut pos = 0;
        while let Some(rel) = text[pos..].find(phrase) {
            let start = pos + rel;
            let end = start + phrase.len();
            spans.push((start, end));
            pos = end;
        }
    }
    spans
}

fn strip_spans(text: &str, mut spans: Vec<(usize, usize)>) -> String {
    if spans.is_empty() {
        return text.to_owned();
    }
    spans.sort_unstable_by_key(|&(s, e)| (s, std::cmp::Reverse(e)));
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            if e > last.1 {
                last.1 = e;
            }
            continue;
        }
        merged.push((s, e));
    }

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (s, e) in merged {
        if s > cursor {
            out.push_str(&text[cursor..s]);
        }
        out.push(' ');
        cursor = e;
    }
    if cursor < text.len() {
        out.push_str(&text[cursor..]);
    }
    out
}

fn strip_negated_positives(lower: &str) -> String {
    let mut spans = Vec::new();

    // Chinese: (neg prefix) + optional whitespace + (pos phrase)
    for &neg in ZH_NEG_PREFIXES {
        let mut pos = 0;
        while let Some(rel) = lower[pos..].find(neg) {
            let start = pos + rel;
            let mut cur = start + neg.len();
            while let Some(ch) = lower[cur..].chars().next() {
                if ch.is_whitespace() {
                    cur += ch.len_utf8();
                } else {
                    break;
                }
            }
            for &pos_word in ZH_POS_PHRASES {
                if lower[cur..].starts_with(pos_word) {
                    spans.push((start, cur + pos_word.len()));
                    break;
                }
            }
            pos = start + neg.len();
        }
    }

    // English: (never|must not|do not|don't|cannot|can't) + whitespace + (pos phrase)
    let mut neg_spans = find_en_single_spans(lower, &["never", "don't", "cannot", "can't"]);
    neg_spans.extend(find_en_multi_spans(
        lower,
        &[("must", "not"), ("do", "not")],
    ));
    let bytes = lower.as_bytes();
    for (start, end) in neg_spans {
        let mut cur = end;
        if cur >= bytes.len() || !bytes[cur].is_ascii_whitespace() {
            continue;
        }
        while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
            cur += 1;
        }
        let tail = &lower[cur..];
        let mut matched_end = None;
        for &pw in EN_POS_SINGLE {
            if tail.starts_with(pw) {
                let pe = cur + pw.len();
                if pe == bytes.len() || !is_ascii_word_byte(bytes[pe]) {
                    matched_end = Some(pe);
                    break;
                }
            }
        }
        if matched_end.is_none() {
            for &(p1, p2) in EN_POS_MULTI {
                if tail.starts_with(p1) {
                    let mut mid = cur + p1.len();
                    if mid < bytes.len() && bytes[mid].is_ascii_whitespace() {
                        while mid < bytes.len() && bytes[mid].is_ascii_whitespace() {
                            mid += 1;
                        }
                        if lower[mid..].starts_with(p2) {
                            let pe = mid + p2.len();
                            if pe == bytes.len() || !is_ascii_word_byte(bytes[pe]) {
                                matched_end = Some(pe);
                                break;
                            }
                        }
                    }
                }
            }
        }
        if let Some(pe) = matched_end {
            spans.push((start, pe));
        }
    }

    strip_spans(lower, spans)
}

fn has_neg_polarity(lower: &str) -> bool {
    !find_zh_spans(lower, ZH_NEG_PHRASES).is_empty()
        || !find_en_single_spans(lower, EN_NEG_SINGLE).is_empty()
        || !find_en_multi_spans(lower, EN_NEG_MULTI).is_empty()
}

fn has_pos_polarity(lower: &str) -> bool {
    let cleaned = strip_negated_positives(lower);
    !find_zh_spans(&cleaned, ZH_POS_PHRASES).is_empty()
        || !find_en_single_spans(&cleaned, EN_POS_SINGLE).is_empty()
        || !find_en_multi_spans(&cleaned, EN_POS_MULTI).is_empty()
}

fn strip_all_polarity(lower: &str) -> String {
    let mut spans = find_zh_spans(lower, ZH_NEG_PHRASES);
    spans.extend(find_zh_spans(lower, ZH_POS_PHRASES));
    spans.extend(find_en_single_spans(lower, EN_NEG_SINGLE));
    spans.extend(find_en_multi_spans(lower, EN_NEG_MULTI));
    spans.extend(find_en_single_spans(lower, EN_POS_SINGLE));
    spans.extend(find_en_multi_spans(lower, EN_POS_MULTI));
    strip_spans(lower, spans)
}

fn split_clauses(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut cut_spans: Vec<(usize, usize)> = Vec::new();

    // Split on Chinese/ASCII sentence & clause punctuation.
    for (idx, ch) in lower.char_indices() {
        if matches!(
            ch,
            '。' | '！' | '？' | '；' | ';' | '\n' | '\r' | ',' | '，' | '、'
        ) {
            cut_spans.push((idx, idx + ch.len_utf8()));
        }
    }

    // Split on Chinese contrast conjunctions.
    for &kw in &["但是", "而是", "不过", "除非", "但"] {
        let mut pos = 0;
        while let Some(rel) = lower[pos..].find(kw) {
            let start = pos + rel;
            let end = start + kw.len();
            cut_spans.push((start, end));
            pos = end;
        }
    }

    // Split on English contrast conjunctions (preserving `instead` as polarity trigger).
    cut_spans.extend(find_en_single_spans(&lower, &["but", "however", "except"]));

    if cut_spans.is_empty() {
        let trimmed = lower.trim();
        return if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![trimmed.to_owned()]
        };
    }

    cut_spans.sort_unstable_by_key(|&(s, e)| (s, std::cmp::Reverse(e)));
    let mut clauses = Vec::new();
    let mut cursor = 0;
    for (s, e) in cut_spans {
        if s < cursor {
            if e > cursor {
                cursor = e;
            }
            continue;
        }
        let part = lower[cursor..s].trim();
        if !part.is_empty() {
            clauses.push(part.to_owned());
        }
        cursor = e;
    }
    if cursor < lower.len() {
        let part = lower[cursor..].trim();
        if !part.is_empty() {
            clauses.push(part.to_owned());
        }
    }
    clauses
}

struct PolarClause {
    polarity: i8,
    action_tokens: HashSet<String>,
}

fn extract_clauses_with_polarity(text: &str) -> Vec<PolarClause> {
    split_clauses(text)
        .into_iter()
        .map(|clause| {
            let neg = has_neg_polarity(&clause);
            let pos = has_pos_polarity(&clause);
            let polarity = if neg && !pos {
                -1
            } else if pos && !neg {
                1
            } else {
                0
            };
            let action_tokens = lexical_tokens(&strip_all_polarity(&clause));
            PolarClause {
                polarity,
                action_tokens,
            }
        })
        .collect()
}

/// Detects whether two memory texts express opposite or corrective polarity
/// (e.g., `"允许..."` vs `"禁止..."`, `"use X"` vs `"改用 Y"`, `"enable"` vs `"never enable"`),
/// preventing near-duplicate deduplication from silently swallowing a rule reversal.
#[must_use]
pub fn has_polarity_flip(a: &str, b: &str) -> bool {
    let clauses_a = extract_clauses_with_polarity(a);
    let clauses_b = extract_clauses_with_polarity(b);

    let check_directional = |src: &[PolarClause], dst: &[PolarClause]| -> bool {
        for ca in src {
            if ca.action_tokens.is_empty() {
                continue;
            }
            let mut best: Option<&PolarClause> = None;
            let mut best_score = 0.0_f64;
            for cb in dst {
                if cb.action_tokens.is_empty() {
                    continue;
                }
                let score = jaccard(&ca.action_tokens, &cb.action_tokens);
                if score > best_score {
                    best_score = score;
                    best = Some(cb);
                }
            }
            let Some(best_cb) = best else {
                continue;
            };
            if best_score < 0.25 {
                continue;
            }
            if ca.polarity != 0 && best_cb.polarity != 0 && ca.polarity != best_cb.polarity {
                return true;
            }
            if (ca.polarity == -1 && best_cb.polarity == 0)
                || (ca.polarity == 0 && best_cb.polarity == -1)
            {
                return true;
            }
        }
        false
    };

    if check_directional(&clauses_a, &clauses_b) || check_directional(&clauses_b, &clauses_a) {
        return true;
    }

    let la = a.to_lowercase();
    let lb = b.to_lowercase();
    let neg_a = has_neg_polarity(&la);
    let neg_b = has_neg_polarity(&lb);
    if neg_a != neg_b {
        return true;
    }
    if neg_a && neg_b {
        let pos_a = has_pos_polarity(&la);
        let pos_b = has_pos_polarity(&lb);
        if pos_a != pos_b {
            return true;
        }
    }
    false
}

/// Extracts deduplicated `[[target]]` wiki-style cross-links from `text`.
///
/// Mirrors `extractMemoryLinks` in `src/memory-vault.cjs` (at most 200 chars per
/// target, at most 200 unique links, no nested brackets or newlines).
#[must_use]
pub fn extract_memory_links(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = 0;

    while cursor < text.len() && found.len() < 200 {
        let Some(open_rel) = text[cursor..].find("[[") else {
            break;
        };
        let content_start = cursor + open_rel + 2;
        let tail = &text[content_start..];
        let mut close_rel = None;
        let mut char_count = 0usize;

        for (byte_idx, ch) in tail.char_indices() {
            if ch == '\n' || ch == '[' {
                break;
            }
            if ch == ']' {
                if tail[byte_idx..].starts_with("]]") && char_count >= 1 {
                    close_rel = Some(byte_idx);
                }
                break;
            }
            char_count += 1;
            if char_count > 200 {
                break;
            }
        }

        if let Some(end_rel) = close_rel {
            let raw = tail[..end_rel].trim();
            if !raw.is_empty() {
                let target: String = raw.chars().take(200).collect();
                if seen.insert(target.clone()) {
                    found.push(target);
                }
            }
            cursor = content_start + end_rel + 2;
        } else {
            cursor = content_start;
        }
    }

    found
}

/// Analyzes `[[...]]` cross-links across `records` to find broken targets and
/// isolated memories (mirroring `getMemoryHealth` in `src/memory-vault.cjs`).
#[must_use]
pub fn analyze_memory_links(records: &[MemoryRecord]) -> LinkAnalysis {
    let mut title_set: HashSet<&str> = HashSet::with_capacity(records.len());
    let mut module_set: HashSet<&str> = HashSet::with_capacity(4);
    let mut id_set: HashSet<&str> = HashSet::with_capacity(records.len());

    for rec in records {
        title_set.insert(rec.title.trim());
        module_set.insert(rec.module.as_str());
        id_set.insert(rec.id.trim());
    }

    let mut referenced: HashSet<String> = HashSet::new();
    let mut has_out: HashSet<&str> = HashSet::new();
    let mut broken_links: Vec<BrokenLink> = Vec::new();

    for rec in records {
        let combined = format!("{}\n{}", rec.title, rec.content);
        let links = extract_memory_links(&combined);
        if !links.is_empty() {
            has_out.insert(rec.id.as_str());
        }
        for raw in links {
            let t_raw = raw.trim();
            let id_part = t_raw.strip_prefix('#').map_or(t_raw, str::trim);
            let valid = id_set.contains(t_raw)
                || id_set.contains(id_part)
                || title_set.contains(t_raw)
                || title_set.contains(id_part)
                || module_set.contains(t_raw)
                || module_set.contains(id_part);
            if !valid {
                broken_links.push(BrokenLink {
                    from_id: rec.id.clone(),
                    from_title: rec.title.clone(),
                    target: t_raw.to_owned(),
                });
            } else {
                referenced.insert(t_raw.to_owned());
                referenced.insert(id_part.to_owned());
                referenced.insert(format!("#{id_part}"));
            }
        }
    }

    let mut isolated_count = 0u64;
    for rec in records {
        let id = rec.id.as_str();
        let title = rec.title.trim();
        let hash_id = format!("#{id}");
        if !has_out.contains(id)
            && !referenced.contains(id)
            && !referenced.contains(title)
            && !referenced.contains(&hash_id)
        {
            isolated_count += 1;
        }
    }

    LinkAnalysis {
        broken_links,
        isolated_count,
    }
}

#[inline]
fn is_code_anchor_prev_disallowed(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '\\' | ':' | '-')
}

#[inline]
fn is_code_anchor_seg_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// Extracts relative repository code-anchor paths (`src/...`, `bin/...`, `docs/...`,
/// `tests/...`, `rust/...`) from memory text.
///
/// Mirrors `extractCodeAnchors` in `src/memory-vault.cjs`.
#[must_use]
pub fn extract_code_anchors(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    const PREFIXES: &[&str] = &["src/", "bin/", "docs/", "tests/", "rust/"];
    let mut found = Vec::new();
    let mut seen = HashSet::new();

    let mut idx = 0;
    while idx < text.len() {
        let rest = &text[idx..];
        let matched_prefix = PREFIXES.iter().copied().find(|p| rest.starts_with(p));
        if let Some(prefix) = matched_prefix {
            let prev_ok = if idx == 0 {
                true
            } else {
                text[..idx]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !is_code_anchor_prev_disallowed(c))
            };
            if prev_ok {
                let mut end = idx + prefix.len();
                let tail = &text[end..];
                let mut seg_len = 0usize;
                for (off, ch) in tail.char_indices() {
                    if is_code_anchor_seg_char(ch) {
                        seg_len += 1;
                        end = idx + prefix.len() + off + ch.len_utf8();
                    } else if ch == '/' && seg_len > 0 {
                        seg_len = 0;
                        end = idx + prefix.len() + off + 1;
                    } else {
                        break;
                    }
                }
                let raw = text[idx..end].trim_end_matches('.');
                if !raw.is_empty() && !raw.ends_with('/') {
                    let parts: Vec<&str> = raw.split('/').collect();
                    let valid = parts.len() >= 2
                        && parts
                            .iter()
                            .all(|p| !p.is_empty() && *p != "." && *p != "..");
                    if valid && seen.insert(raw.to_owned()) {
                        found.push(raw.to_owned());
                    }
                }
                idx = end.max(idx + prefix.len());
                continue;
            }
        }
        let step = rest.chars().next().map_or(1, char::len_utf8);
        idx += step;
    }

    found
}

/// Checks code-anchor paths referenced inside `records` against `project_root`
/// using [`t3_core::SafePathGuard::assert_no_symlink_segments`].
///
/// Symlinks and escaping paths are safely skipped (never followed or leaked).
/// Returns a map `memory_id -> drift_warning_message` for records referencing missing files.
#[must_use]
pub fn detect_code_anchor_drifts(
    records: &[MemoryRecord],
    project_root: &Path,
) -> HashMap<String, String> {
    let mut warnings = HashMap::new();
    if records.is_empty() {
        return warnings;
    }
    let Ok(guard) = SafePathGuard::new(project_root) else {
        return warnings;
    };

    for rec in records {
        let anchors = extract_code_anchors(&rec.content);
        if anchors.is_empty() {
            continue;
        }
        let mut missing = Vec::new();
        for rel in anchors {
            match guard.assert_no_symlink_segments(Path::new(&rel), false) {
                Ok(_) => {}
                Err(T3Error::Io(err))
                    if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
                {
                    missing.push(rel);
                }
                // Symlink escapes, outside-root paths, or permission errors are skipped safely.
                Err(_) => {}
            }
        }
        if !missing.is_empty() {
            warnings.insert(
                rec.id.clone(),
                format!(
                    "引用的源码路径不存在（可能已重命名或删除）: {}",
                    missing.join(", ")
                ),
            );
        }
    }

    warnings
}

fn truncate_compact(text: &str, max_chars: usize) -> String {
    let s = normalize_space(text);
    if s.is_empty() || max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s;
    }
    if max_chars == 1 {
        return s.chars().take(1).collect();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn pack_line(prefix: &str, raw_entries: &[String], budget_chars: usize) -> String {
    let prefix_len = prefix.chars().count();
    if raw_entries.is_empty() || budget_chars <= prefix_len + 2 {
        return String::new();
    }
    let mut line = prefix.to_owned();
    let mut line_chars = prefix_len;
    for (idx, entry) in raw_entries.iter().enumerate() {
        if entry.is_empty() {
            continue;
        }
        let sep = if idx == 0 { "" } else { "；" };
        let sep_chars = if idx == 0 { 0 } else { 1 };
        let entry_chars = entry.chars().count();
        if line_chars + sep_chars + entry_chars <= budget_chars {
            line.push_str(sep);
            line.push_str(entry);
            line_chars += sep_chars + entry_chars;
        } else if idx == 0 {
            let avail = budget_chars.saturating_sub(line_chars);
            if avail >= 2 {
                let truncated = truncate_compact(entry, avail);
                line.push_str(&truncated);
            }
            break;
        } else {
            break;
        }
    }
    if line == prefix { String::new() } else { line }
}

/// Formats a compact project micro-index strictly bounded to `max_chars` Unicode characters
/// (default 450, minimum 80), mirroring `formatProjectMicroIndex` in `src/memory-vault.cjs`.
#[must_use]
pub fn format_project_micro_index(items: &[MemoryRecord], max_chars: usize) -> FormattedMicroIndex {
    let limit_chars = max_chars.max(MIN_MICRO_INDEX_MAX_CHARS);
    let header = "[Project Memory Index]";
    let footer = "提示: 记忆仅作线索，以当前源码为准；需详情调 memory_read。";

    let mut l0_items: Vec<&MemoryRecord> = items
        .iter()
        .filter(|it| is_pinned_or_core(it) || it.module == MemoryModule::Constraints)
        .collect();
    l0_items.sort_by(|a, b| {
        let pa = u8::from(is_pinned_or_core(a));
        let pb = u8::from(is_pinned_or_core(b));
        pb.cmp(&pa)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    l0_items.truncate(5);

    let l0_ids: HashSet<&str> = l0_items.iter().map(|it| it.id.as_str()).collect();
    let mut l1_items: Vec<&MemoryRecord> = items
        .iter()
        .filter(|it| {
            !l0_ids.contains(it.id.as_str())
                && matches!(
                    it.module,
                    MemoryModule::Pitfalls | MemoryModule::Architecture
                )
        })
        .collect();
    l1_items.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    l1_items.truncate(6);

    if l0_items.is_empty() && l1_items.is_empty() {
        l1_items = items
            .iter()
            .filter(|it| !l0_ids.contains(it.id.as_str()))
            .collect();
        l1_items.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        l1_items.truncate(6);
    }

    if l0_items.is_empty() && l1_items.is_empty() {
        return FormattedMicroIndex::default();
    }

    let fixed_len = header.chars().count() + 1 + footer.chars().count() + 1;
    let body_budget = limit_chars.saturating_sub(fixed_len);

    let l0_entries: Vec<String> = l0_items
        .iter()
        .map(|it| {
            let tag = if is_pinned_or_core(it) { "[核]" } else { "" };
            let label = if it.title.is_empty() {
                it.id.as_str()
            } else {
                it.title.as_str()
            };
            format!("{tag}{}", truncate_compact(label, 38))
        })
        .collect();

    let l1_entries: Vec<String> = l1_items
        .iter()
        .map(|it| {
            let mod_tag = match it.module {
                MemoryModule::Pitfalls => "[坑]",
                MemoryModule::Architecture => "[架]",
                MemoryModule::Topics | MemoryModule::Constraints => "[题]",
            };
            let label = if it.title.is_empty() {
                it.id.as_str()
            } else {
                it.title.as_str()
            };
            format!("{mod_tag}{}", truncate_compact(label, 26))
        })
        .collect();

    let has_both = !l0_entries.is_empty() && !l1_entries.is_empty();
    let l0_budget = if has_both {
        (body_budget * 56) / 100
    } else {
        body_budget
    };
    let l0_line = pack_line("L0约束: ", &l0_entries, l0_budget);
    let used_by_l0 = if l0_line.is_empty() {
        0
    } else {
        l0_line.chars().count() + 1
    };
    let l1_budget = body_budget.saturating_sub(used_by_l0);
    let l1_line = pack_line("L1线索: ", &l1_entries, l1_budget);

    let mut parts = vec![header.to_owned()];
    if !l0_line.is_empty() {
        parts.push(l0_line);
    }
    if !l1_line.is_empty() {
        parts.push(l1_line);
    }
    parts.push(footer.to_owned());

    let joined = parts.join("\n");
    let text = if joined.chars().count() <= limit_chars {
        joined
    } else {
        joined.chars().take(limit_chars).collect()
    };

    FormattedMicroIndex {
        text,
        pinned_ids: l0_items.iter().map(|it| it.id.clone()).collect(),
        recent_ids: l1_items.iter().map(|it| it.id.clone()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_protocol::memory::MemoryScope;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("t3-mem-anti-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_record(
        id: &str,
        module: MemoryModule,
        title: &str,
        content: &str,
        tags: &[&str],
    ) -> MemoryRecord {
        MemoryRecord {
            id: id.to_owned(),
            project_slug: "proj".to_owned(),
            project_root: None,
            module,
            kind: "fact".to_owned(),
            title: title.to_owned(),
            content: content.to_owned(),
            agent: "user".to_owned(),
            tags: tags.iter().map(|s| (*s).to_owned()).collect(),
            content_hash: None,
            created_at: "2026-12-01T00:00:00.000Z".to_owned(),
            updated_at: "2026-12-09T00:00:00.000Z".to_owned(),
            scope: MemoryScope::Shared,
            worktree_id: String::new(),
            branch_name: String::new(),
            version: 1,
            hit_count: 0,
            last_recalled_at: None,
            supersedes_id: None,
            history: Vec::new(),
            score: None,
        }
    }

    #[test]
    fn polarity_flip_catches_zh_and_en_reversals_without_false_positives() {
        // Flips that MUST be caught:
        assert!(has_polarity_flip("允许重启 T3", "禁止重启 T3"));
        assert!(has_polarity_flip("允许开启自动梦境", "不允许开启自动梦境"));
        assert!(has_polarity_flip(
            "使用 SQLite DELETE 模式",
            "改用 SQLite WAL 模式"
        ));
        assert!(has_polarity_flip(
            "使用 curl 请求本地服务",
            "不要使用 curl 请求本地服务"
        ));
        assert!(has_polarity_flip(
            "Enable auto dream",
            "Never enable auto dream"
        ));
        assert!(has_polarity_flip(
            "Allow direct restart",
            "Must not allow direct restart"
        ));
        assert!(has_polarity_flip(
            "Use curl for local embeddings",
            "Use TcpStream instead of curl for local embeddings"
        ));

        // Same polarity MUST NOT false-positive:
        assert!(!has_polarity_flip(
            "严禁重启 T3，必须使用热更新",
            "禁止重启 T3，使用热更新"
        ));
        assert!(!has_polarity_flip(
            "Use SQLite WAL mode for concurrency",
            "SQLite WAL mode improves concurrency"
        ));
        assert!(!has_polarity_flip(
            "Do not restart T3 during live session",
            "Must not restart T3 during live session"
        ));
    }

    #[test]
    fn lexical_tokens_and_jaccard_handle_cjk_bigrams_and_latin() {
        let a = lexical_tokens("SQLite WAL 内存索引");
        let b = lexical_tokens("SQLite WAL 内存检索");
        assert!(a.contains("sqlite"));
        assert!(a.contains("内存"));
        assert!(a.contains("存索"));
        let sim = jaccard(&a, &b);
        assert!(sim > 0.3 && sim < 0.9);
    }

    #[test]
    fn extracts_and_analyzes_memory_links() {
        let r1 = make_record(
            "mem_1",
            MemoryModule::Architecture,
            "WAL Policy",
            "See [[#mem_2]] and [[Missing Note]] and [[WAL Policy]]",
            &[],
        );
        let r2 = make_record(
            "mem_2",
            MemoryModule::Pitfalls,
            "Lock Pitfall",
            "Details",
            &[],
        );
        let r3 = make_record("mem_3", MemoryModule::Topics, "Isolated", "No links", &[]);

        let links = extract_memory_links(&r1.content);
        assert_eq!(links, vec!["#mem_2", "Missing Note", "WAL Policy"]);

        let analysis = analyze_memory_links(&[r1, r2, r3]);
        assert_eq!(analysis.broken_links.len(), 1);
        assert_eq!(analysis.broken_links[0].from_id, "mem_1");
        assert_eq!(analysis.broken_links[0].target, "Missing Note");
        assert_eq!(analysis.isolated_count, 1);
    }

    #[test]
    fn code_anchor_drift_detects_missing_and_skips_symlinks() {
        let dir = TestDir::new("anchor");
        fs::create_dir_all(dir.0.join("src")).unwrap();
        fs::write(dir.0.join("src/live.rs"), b"fn ok() {}").unwrap();

        #[cfg(unix)]
        {
            let outside = TestDir::new("anchor-outside");
            let secret = outside.0.join("outside.rs");
            fs::write(&secret, b"secret").unwrap();
            std::os::unix::fs::symlink(&secret, dir.0.join("src/escape.rs")).unwrap();
        }

        let r1 = make_record(
            "mem_1",
            MemoryModule::Pitfalls,
            "Anchors",
            "Check src/live.rs, src/deleted.rs, and src/escape.rs.",
            &[],
        );
        let drifts = detect_code_anchor_drifts(&[r1], &dir.0);
        let msg = drifts.get("mem_1").unwrap();
        assert!(msg.contains("src/deleted.rs"));
        assert!(!msg.contains("src/live.rs"));
        assert!(!msg.contains("src/escape.rs"));
    }

    #[test]
    fn micro_index_respects_450_char_cap_and_l0_l1_ordering() {
        let items = vec![
            make_record(
                "mem_1",
                MemoryModule::Constraints,
                "禁止重启 T3 主进程",
                "body",
                &["pinned"],
            ),
            make_record(
                "mem_2",
                MemoryModule::Constraints,
                "严格项目级记忆隔离",
                "body",
                &[],
            ),
            make_record(
                "mem_3",
                MemoryModule::Pitfalls,
                "SQLite 写锁争用排查",
                "body",
                &[],
            ),
            make_record(
                "mem_4",
                MemoryModule::Architecture,
                "纯 Rust 内存向量索引设计",
                "body",
                &[],
            ),
        ];
        let idx = format_project_micro_index(&items, DEFAULT_MICRO_INDEX_MAX_CHARS);
        assert!(idx.text.chars().count() <= 450);
        assert!(idx.text.contains("[Project Memory Index]"));
        assert!(idx.text.contains("[核]禁止重启 T3 主进程"));
        assert!(idx.text.contains("[坑]SQLite 写锁争用排查"));
        assert_eq!(idx.pinned_ids, vec!["mem_1", "mem_2"]);
        assert_eq!(idx.recent_ids, vec!["mem_3", "mem_4"]);
    }
}
