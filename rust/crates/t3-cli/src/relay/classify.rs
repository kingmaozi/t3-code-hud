//! Message classification, Slack timestamp comparison, and fragment reassembly.

use super::util::{is_slack_ts, is_valid_repo};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::sync::OnceLock;

pub fn strip_code_blocks(text: &str) -> String {
    static RE_TICK3: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_TILDE3: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_INLINE: OnceLock<Option<Regex>> = OnceLock::new();

    let mut out = text.to_owned();
    if let Some(re) = RE_TICK3
        .get_or_init(|| Regex::new(r"(?s)```.*?```").ok())
        .as_ref()
    {
        out = re.replace_all(&out, " ").into_owned();
    }
    if let Some(re) = RE_TILDE3
        .get_or_init(|| Regex::new(r"(?s)~~~.*?~~~").ok())
        .as_ref()
    {
        out = re.replace_all(&out, " ").into_owned();
    }
    if let Some(re) = RE_INLINE
        .get_or_init(|| Regex::new(r"`[^`\n]+`").ok())
        .as_ref()
    {
        out = re.replace_all(&out, " ").into_owned();
    }
    out
}

pub fn strip_code_and_urls(text: &str) -> String {
    static RE_URL: OnceLock<Option<Regex>> = OnceLock::new();
    let no_code = strip_code_blocks(text);
    RE_URL
        .get_or_init(|| Regex::new(r#"(?i)https?://[^\s)<>\[\]"']+"#).ok())
        .as_ref()
        .map_or(no_code.clone(), |re| {
            re.replace_all(&no_code, " ").into_owned()
        })
}

pub fn has_protocol_final_trailer(text: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:<!--|&lt;!--)\s*DOTS_FINAL\s*(?:-->|--&gt;)|\[DOTS_FINAL\]").ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(text))
}

fn is_structural_final(text: &str, mode: &str) -> bool {
    static RE_MODEL: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_VERDICT: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_FINDINGS: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_BRANCH: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_TEST_DIRECT: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_TEST_RESULTS: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_PENDING_TAIL: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_ADVISOR: OnceLock<Option<Regex>> = OnceLock::new();

    let has_model = RE_MODEL
        .get_or_init(|| Regex::new(r"(?i)Model\s+Used\s*:").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text));

    let review_match = || {
        let has_verdict = RE_VERDICT
            .get_or_init(|| Regex::new(r"(?i)Verdict\s*:\s*(BLOCK|WARN|PASS)").ok())
            .as_ref()
            .is_some_and(|re| re.is_match(text));
        let has_findings = RE_FINDINGS
            .get_or_init(|| Regex::new(r"(?i)Findings\s*\(?P0/P1").ok())
            .as_ref()
            .is_some_and(|re| re.is_match(text));
        has_verdict && (has_findings || has_model || text.chars().count() > 800)
    };

    let coding_match = || {
        if !has_model {
            return false;
        }
        let has_branch = RE_BRANCH
            .get_or_init(|| {
                Regex::new(
                    r"(?i)(?:branch|分支)\s*[:：]\s*\S+|dots/[A-Za-z0-9._/-]+|\b[0-9a-f]{7,40}\b",
                )
                .ok()
            })
            .as_ref()
            .is_some_and(|re| re.is_match(text));
        if has_branch {
            return true;
        }
        let has_direct_test = RE_TEST_DIRECT
            .get_or_init(|| {
                Regex::new(
                    r"(?i)(?:tests?\s*(?:passed|pass|green|summary)|单测|测试报告|测试通过|验证结果|all\s+\d+\s+tests?)",
                )
                .ok()
            })
            .as_ref()
            .is_some_and(|re| re.is_match(text));
        if has_direct_test {
            return true;
        }
        if let (Some(res_re), Some(pend_re)) = (
            RE_TEST_RESULTS
                .get_or_init(|| Regex::new(r"(?i)tests?\s*results?").ok())
                .as_ref(),
            RE_PENDING_TAIL
                .get_or_init(|| {
                    Regex::new(
                        r"(?i)^\s*[:：]\s*(?:pending|running|in[\s_-]*progress|queued|tbd|not[\s_-]*run|waiting)",
                    )
                    .ok()
                })
                .as_ref(),
        ) {
            for m in res_re.find_iter(text) {
                if !pend_re.is_match(&text[m.end()..]) {
                    return true;
                }
            }
        }
        false
    };

    let advisor_match = || {
        has_model
            && RE_ADVISOR
                .get_or_init(|| {
                    Regex::new(
                        r"(?i)(?:一刀破局单|破局方案|根因|盲区|反例|精确改点|root\s*cause|counterexample|recommendation)",
                    )
                    .ok()
                })
                .as_ref()
                .is_some_and(|re| re.is_match(text))
    };

    match mode.to_ascii_lowercase().as_str() {
        "review" => review_match(),
        "coding" | "pure-test" => coding_match(),
        "advisor" => advisor_match(),
        _ => review_match() || coding_match() || advisor_match(),
    }
}

pub fn classify_message(text: &str, mode: &str) -> &'static str {
    static RE_HUMAN: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_NEED: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_ACK: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_PENDING: OnceLock<Option<Regex>> = OnceLock::new();

    if text.is_empty() {
        return "ACK";
    }
    let without_code = strip_code_blocks(text);
    if has_protocol_final_trailer(&without_code) {
        return "FINAL";
    }
    let natural = strip_code_and_urls(text);
    let natural = natural.trim();
    if natural.is_empty() {
        return "ACK";
    }
    if RE_HUMAN
        .get_or_init(|| {
            Regex::new(
                r"(?i)(?:审批按钮|人工审批|手动确认|请在网页[^\n。]*确认|请点击[^\n。]*按钮|Auto-review[^\n。]*取消|human\s*gate|take\s*over|login[\s_-]*required|cloud\s+approv(?:al|e)\s+required|需要人工(?:审批|确认|介入))",
            )
            .ok()
        })
        .as_ref()
        .is_some_and(|re| re.is_match(natural))
    {
        return "HUMAN_GATE_REQUIRED";
    }
    let need_re = RE_NEED
        .get_or_init(|| {
            Regex::new(
                r"(?i)(?:请确认|需要确认|请求确认|需要澄清|请澄清|请问|无法(?:读取|访问|获取)|缺少必要|请补充|can\s+you\s+clarif|please\s+confirm|could\s+you\s+clarif|是否继续|确认权限|确认范围|请告知|请选择)",
            )
            .ok()
        })
        .as_ref();

    if RE_PENDING
        .get_or_init(|| {
            Regex::new(
                r"(?i)(?:tests?\s*(?:results?|status|summary)?\s*[:：]\s*(?:pending|running|in[\s_-]*progress|queued|tbd|not[\s_-]*run|waiting)|(?:status|状态|进度)\s*[:：]\s*(?:pending|running|in[\s_-]*progress|waiting|awaiting[\s_-]*(?:approval|review|confirmation|input))|awaiting\s+(?:human\s+)?(?:approval|confirmation|input)|pending\s+(?:human\s+)?(?:approval|confirmation|tests?)|(?:测试|单测|验证)\s*(?:pending|进行中|待运行|待执行|未完成|尚未完成)|待人工(?:审批|确认|介入))",
            )
            .ok()
        })
        .as_ref()
        .is_some_and(|re| re.is_match(natural))
    {
        if need_re.is_some_and(|re| re.is_match(natural)) {
            return "NEEDS_INTERACTION";
        }
        return "ACK";
    }

    if is_structural_final(&without_code, mode) {
        return "FINAL";
    }

    if need_re.is_some_and(|re| re.is_match(natural)) {
        return "NEEDS_INTERACTION";
    }

    let last_sentence = natural
        .split(['\r', '\n', '。', '！', '!'])
        .map(str::trim)
        .rfind(|s| !s.is_empty())
        .unwrap_or("");
    let ack_match = RE_ACK
        .get_or_init(|| {
            Regex::new(
                r"(?i)(?:收到|已收到|开始(?:审计|分析|核查|核对|排查|编写|执行)|正在(?:审计|分析|核查|核对|排查|处理|运行)|稍后(?:回复|汇报)|我先(?:查|看|核对)|working\s+on\s+it|starting\s+(?:review|analysis|task))",
            )
            .ok()
        })
        .as_ref()
        .is_some_and(|re| re.is_match(last_sentence));
    if !last_sentence.is_empty()
        && (last_sentence.ends_with('?') || last_sentence.ends_with('？'))
        && !ack_match
    {
        return "NEEDS_INTERACTION";
    }

    "ACK"
}

pub fn compare_slack_ts(a: &str, b: &str) -> Ordering {
    let sa = a.trim();
    let sb = b.trim();
    if sa.is_empty() && sb.is_empty() {
        return Ordering::Equal;
    }
    if sa.is_empty() {
        return Ordering::Less;
    }
    if sb.is_empty() {
        return Ordering::Greater;
    }
    if is_slack_ts(sa) && is_slack_ts(sb) {
        let (sec_a, frac_a) = sa.split_once('.').unwrap_or((sa, ""));
        let (sec_b, frac_b) = sb.split_once('.').unwrap_or((sb, ""));
        let sec_a_trim = sec_a.trim_start_matches('0');
        let sec_b_trim = sec_b.trim_start_matches('0');
        let sec_cmp = sec_a_trim
            .len()
            .cmp(&sec_b_trim.len())
            .then_with(|| sec_a_trim.cmp(sec_b_trim));
        if sec_cmp != Ordering::Equal {
            return sec_cmp;
        }
        let max_len = frac_a.len().max(frac_b.len());
        let fa_bytes = frac_a.as_bytes();
        let fb_bytes = frac_b.as_bytes();
        for i in 0..max_len {
            let ca = fa_bytes.get(i).copied().unwrap_or(b'0');
            let cb = fb_bytes.get(i).copied().unwrap_or(b'0');
            if ca != cb {
                return ca.cmp(&cb);
            }
        }
        return Ordering::Equal;
    }
    sa.cmp(sb)
}

pub fn normalize_slack_ts(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i.to_string())
            } else if let Some(u) = n.as_u64() {
                Some(u.to_string())
            } else if n.as_f64().is_some_and(f64::is_finite) {
                Some(n.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn ingest_message_fragment(buffers: &mut Map<String, Value>, msg: &Value) -> (String, bool) {
    let ts = msg
        .get("ts")
        .and_then(normalize_slack_ts)
        .unwrap_or_else(|| format!("no-ts-{}", buffers.len()));
    let chunk = msg.get("text").and_then(Value::as_str).unwrap_or("");
    let is_incomplete = msg.get("incomplete").and_then(Value::as_bool) == Some(true)
        || msg.get("hasMore").and_then(Value::as_bool) == Some(true)
        || msg.get("truncated").and_then(Value::as_bool) == Some(true);

    let entry = buffers.entry(ts.clone()).or_insert_with(|| {
        json!({
            "ts": ts,
            "author": msg.get("author").cloned().unwrap_or(Value::Null),
            "text": "",
            "partsByIndex": {},
            "lastOffset": 0,
            "complete": false,
            "lastClassifiedText": null,
        })
    });

    if let Some(obj) = entry.as_object_mut() {
        if obj.get("author").is_none_or(Value::is_null)
            && let Some(a) = msg.get("author").filter(|v| !v.is_null())
        {
            obj.insert("author".to_owned(), a.clone());
        }

        let part_index = msg
            .get("fragmentIndex")
            .and_then(Value::as_i64)
            .or_else(|| msg.get("part").and_then(Value::as_i64));
        let offset_opt = msg
            .get("offset")
            .and_then(Value::as_i64)
            .filter(|&o| o >= 0);

        let cur_text = obj
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let cur_complete = obj
            .get("complete")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if let Some(pidx) = part_index {
            let parts = obj
                .entry("partsByIndex")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(pmap) = parts.as_object_mut() {
                pmap.insert(pidx.to_string(), json!(chunk));
                let mut keys: Vec<(i64, String)> = pmap
                    .keys()
                    .filter_map(|k| k.parse::<i64>().ok().map(|n| (n, k.clone())))
                    .collect();
                keys.sort_by_key(|(n, _)| *n);
                let mut combined = String::new();
                for (_, k) in keys {
                    if let Some(s) = pmap.get(&k).and_then(Value::as_str) {
                        combined.push_str(s);
                    }
                }
                obj.insert("text".to_owned(), json!(combined));
            }
        } else if let Some(offset) = offset_opt {
            let off = offset as usize;
            let cur_units: Vec<u16> = cur_text.encode_utf16().collect();
            let chunk_units: Vec<u16> = chunk.encode_utf16().collect();
            let cur_len = cur_units.len();
            let chunk_len = chunk_units.len();
            let (next_text, next_len) = if off == 0 && chunk_len >= cur_len {
                (chunk.to_owned(), chunk_len)
            } else if off >= cur_len {
                (format!("{cur_text}{chunk}"), cur_len + chunk_len)
            } else if off.saturating_add(chunk_len) > cur_len {
                let mut combined = Vec::with_capacity(off + chunk_len);
                combined.extend_from_slice(&cur_units[..off]);
                combined.extend_from_slice(&chunk_units);
                let spliced = String::from_utf16_lossy(&combined);
                let len_u16 = spliced.encode_utf16().count();
                (spliced, len_u16)
            } else {
                (cur_text, cur_len)
            };
            obj.insert("text".to_owned(), json!(next_text));
            obj.insert("lastOffset".to_owned(), json!(next_len));
        } else if cur_text.is_empty() {
            obj.insert("text".to_owned(), json!(chunk));
        } else if chunk == cur_text {
            // identical re-delivery
        } else if chunk.starts_with(&cur_text) {
            obj.insert("text".to_owned(), json!(chunk));
        } else if msg.get("fragment").and_then(Value::as_bool) == Some(true)
            || msg.get("isFragment").and_then(Value::as_bool) == Some(true)
            || !cur_complete
        {
            obj.insert("text".to_owned(), json!(format!("{cur_text}{chunk}")));
        }

        let expected_count = msg.get("fragmentCount").and_then(Value::as_u64);
        let parts_len = obj
            .get("partsByIndex")
            .and_then(Value::as_object)
            .map_or(0, Map::len) as u64;
        let have_enough = expected_count.is_none_or(|ec| parts_len >= ec);
        let complete = !is_incomplete && have_enough;
        obj.insert("complete".to_owned(), json!(complete));

        let final_text = obj.get("text").and_then(Value::as_str).unwrap_or("");
        let last_classified = obj.get("lastClassifiedText").and_then(Value::as_str);
        let has_trailer = has_protocol_final_trailer(&strip_code_blocks(final_text));
        let ready =
            (complete || (has_trailer && have_enough)) && last_classified != Some(final_text);
        return (ts, ready);
    }

    (ts, false)
}

pub fn extract_target_issue_number(text: &str, expected_repo: &str) -> Option<u64> {
    static RE_URL: OnceLock<Option<Regex>> = OnceLock::new();
    static RE_PATH: OnceLock<Option<Regex>> = OnceLock::new();
    let clean_expected = expected_repo.trim();
    if text.is_empty() || !is_valid_repo(clean_expected) {
        return None;
    }
    let expected_lower = clean_expected.to_ascii_lowercase();
    let url_re = RE_URL
        .get_or_init(|| Regex::new(r"(?i)https?://[A-Za-z0-9\-._~:/?#@!$&*+,;=%]+").ok())
        .as_ref()?;
    let path_re = RE_PATH
        .get_or_init(|| {
            Regex::new(r"^/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/issues/([1-9]\d*)$").ok()
        })
        .as_ref()?;

    for m in url_re.find_iter(text) {
        if m.start() > 0 {
            let prev = text.as_bytes()[m.start() - 1];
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
        if rest.contains('?') || rest.contains('#') {
            continue;
        }
        let Some((host, path)) = rest.split_once('/') else {
            continue;
        };
        if host.contains('@') || host.contains(':') || !host.eq_ignore_ascii_case("github.com") {
            continue;
        }
        let full_path = format!("/{path}");
        if let Some(caps) = path_re.captures(&full_path) {
            let owner = caps.get(1)?.as_str();
            let repo = caps.get(2)?.as_str();
            if format!("{owner}/{repo}").to_ascii_lowercase() == expected_lower {
                return caps.get(3)?.as_str().parse::<u64>().ok();
            }
        }
    }
    None
}
