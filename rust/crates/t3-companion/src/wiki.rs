//! Private project snapshots. SQLite is authoritative; Markdown is a repairable export.
use crate::{
    store::v3::{Session, card, is_forgotten},
    wiki_compiler::CompiledWiki,
    *,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use t3_core::{SafePathGuard, sha256_hex};
use t3_memory::time::{format_epoch_ms_iso, now_epoch_ms};

pub(crate) const PAGES: [(&str, &str); 6] = [
    ("index", "项目 Wiki 总索引"),
    ("requirements", "需求规格"),
    ("overview", "概览与目标"),
    ("boundaries", "红线与边界"),
    ("progress", "当前进度与待办"),
    ("log", "项目日志"),
];
const MAX_INDEX_BYTES: usize = 2048;
const MAX_REQUIREMENTS_BYTES: usize = 8192;
const MAX_SECTION_BYTES: usize = 6144;
const MAX_LOG_BYTES: usize = 16384;
const MAX_HOT_CHARS: usize = 3200;

fn clip(s: &str, n: usize) -> &str {
    &s[..s.floor_char_boundary(n.min(s.len()))]
}

pub(crate) fn is_forgotten_for_wiki_conn(
    conn: &rusqlite::Connection,
    s: &ScopeKey,
    text: &str,
) -> Result<bool> {
    // The shard is shared by threads. A different thread must not republish
    // a strategy item or Hub reference forgotten by the original thread.
    if is_forgotten(conn, s, text)? {
        return Ok(true);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM forgotten_rules WHERE json_extract(scope_key,'$[1]')=? AND instr(?,term)>0)",
        params![s.project_id, text],
        |r| r.get::<_, bool>(0),
    )?)
}

pub(crate) fn is_forgotten_for_wiki(db: &Store, s: &ScopeKey, text: &str) -> Result<bool> {
    is_forgotten_for_wiki_conn(&db.db, s, text)
}

pub(crate) fn clean_text(db: &mut Store, s: &ScopeKey, text: &str) -> Result<String> {
    if is_forgotten_for_wiki(db, s, text)? {
        return Ok(String::new());
    }
    match db.session(s)?.redact(text) {
        RedactionOutcome::Masked { text, kinds } if kinds.is_empty() => Ok(text),
        _ => Ok(String::new()),
    }
}

fn clean_markdown_lines_conn(
    conn: &rusqlite::Connection,
    vault: &mut SessionVault,
    s: &ScopeKey,
    text: &str,
) -> Result<String> {
    let mut kept = Vec::new();
    for line in text.lines() {
        if is_forgotten_for_wiki_conn(conn, s, line)? {
            continue;
        }
        match vault.redact(line) {
            RedactionOutcome::Masked { text: safe, kinds } if kinds.is_empty() => kept.push(safe),
            _ => continue,
        }
    }
    Ok(kept.join("\n"))
}

pub(crate) fn clean_markdown_lines(db: &mut Store, s: &ScopeKey, text: &str) -> Result<String> {
    let key = s.canonical()?;
    db.session(s)?;
    let vault = db.sessions.get_mut(&key).ok_or(Error::Invalid)?;
    clean_markdown_lines_conn(&db.db, vault, s, text)
}

fn disk_sync_lock() -> Result<std::sync::MutexGuard<'static, ()>> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .map_err(|_| Error::Unavailable)
}

pub(crate) fn key(s: &ScopeKey) -> Result<String> {
    Ok(sha256_hex(&serde_json::to_vec(&(
        &s.environment_id,
        &s.project_id,
        &s.worktree_id,
    ))?))
}

pub(crate) fn export_location(hub: &Path, scope: &ScopeKey) -> Result<(String, PathBuf)> {
    let shard = brief::project_brief_key(&scope.project_id)?;
    let k = key(scope)?;
    let dir = hub.join("companion").join(shard).join("wiki").join(&k);
    Ok((k, dir))
}

fn read_doc_body_conn(conn: &rusqlite::Connection, k: &str, slug: &str) -> Result<String> {
    Ok(conn
        .query_row(
            "SELECT body_md FROM companion_wiki_docs WHERE project_key=? AND slug=?",
            [k, slug],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

pub(crate) fn read_doc_body(db: &Store, k: &str, slug: &str) -> Result<String> {
    read_doc_body_conn(&db.db, k, slug)
}

fn read_cursor_hash_conn(conn: &rusqlite::Connection, k: &str) -> Result<String> {
    Ok(conn
        .query_row(
            "SELECT content_hash FROM companion_wiki_cursor WHERE project_key=?",
            [k],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

pub(crate) fn read_cursor_hash(db: &Store, k: &str) -> Result<String> {
    read_cursor_hash_conn(&db.db, k)
}

fn has_docs_conn(conn: &rusqlite::Connection, k: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM companion_wiki_docs WHERE project_key=?)",
        [k],
        |r| r.get(0),
    )?)
}

pub(crate) fn has_docs(db: &Store, k: &str) -> Result<bool> {
    has_docs_conn(&db.db, k)
}

pub(crate) fn has_blocked_messages(conn: &rusqlite::Connection, s: &ScopeKey) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_cursors WHERE scope_key=? AND blocked_count>0)",
        [s.canonical()?],
        |r| r.get::<_, bool>(0),
    )?)
}

/// Parses `companion_wiki_cursor.content_hash` into `(last_mode, compiled_by_llm, source_hash)`.
pub(crate) fn parse_cursor_hash(raw: &str) -> (&'static str, bool, Option<&str>) {
    if let Some(rest) = raw.strip_prefix("llm:")
        && let Some((mode, hash)) = rest.split_once(':')
    {
        let mode_static = match mode {
            "ingest" => "ingest",
            "lint" => "lint",
            "compile" => "compile",
            _ => return ("baseline", false, None),
        };
        if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return (mode_static, true, Some(hash));
        }
        if hash == "scrubbed" {
            return (mode_static, true, None);
        }
        return ("baseline", false, None);
    }
    if let Some(hash) = raw.strip_prefix("base:")
        && ((hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())) || hash == "scrubbed")
    {
        return ("baseline", false, (hash != "scrubbed").then_some(hash));
    }
    ("baseline", false, None)
}

pub(crate) fn cursor_matches_llm(raw_cursor: &str, expected_source_hash: &str) -> bool {
    let (_, compiled, hash) = parse_cursor_hash(raw_cursor);
    compiled && hash == Some(expected_source_hash)
}

pub fn hot(db: &mut Store, s: &ScopeKey) -> Result<String> {
    let k = key(s)?;
    let mut out = String::new();
    for (slug, budget) in [
        ("index", 650usize),
        ("requirements", 1350),
        ("boundaries", 1200),
    ] {
        let raw = read_doc_body(db, &k, slug)?;
        if raw.is_empty() {
            continue;
        }
        let safe = clean_markdown_lines(db, s, &raw)?;
        if safe.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let part: String = safe.chars().take(budget).collect();
        out.push_str(&part);
    }
    Ok(out.chars().take(MAX_HOT_CHARS).collect())
}

pub(crate) fn alert(db: &mut Store, s: &ScopeKey) -> Result<Value> {
    let Some(mut value) = db
        .db
        .query_row(
            "SELECT sequence,fingerprint,boundary_summary,question,options_json,created_at_ms FROM companion_risk_alerts WHERE scope_key=? AND dismissed=0",
            [s.canonical()?],
            |r| {
                Ok(json!({
                    "sequence": r.get::<_, i64>(0)?,
                    "fingerprint": r.get::<_, String>(1)?,
                    "boundarySummary": r.get::<_, String>(2)?,
                    "question": r.get::<_, String>(3)?,
                    "options": r.get::<_, String>(4)?,
                    "createdAtMs": r.get::<_, i64>(5)?,
                }))
            },
        )
        .optional()?
    else {
        return Ok(Value::Null);
    };
    value["options"] = serde_json::from_str(value["options"].as_str().ok_or(Error::Invalid)?)?;
    if clean_text(
        db,
        s,
        &json!([
            value["boundarySummary"],
            value["question"],
            value["options"]
        ])
        .to_string(),
    )?
    .is_empty()
    {
        return Ok(Value::Null);
    }
    Ok(value)
}

pub(crate) fn dismiss(db: &mut Store, s: &ScopeKey, p: &Value) -> Result<Value> {
    let seq = p
        .get("sequence")
        .map(|v| v.as_i64().ok_or(Error::Invalid))
        .transpose()?;
    let fp = p
        .get("fingerprint")
        .map(|v| v.as_str().ok_or(Error::Invalid))
        .transpose()?;
    let tx = db
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n = tx.execute(
        "UPDATE companion_risk_alerts SET dismissed=1 WHERE scope_key=?1 AND dismissed=0 AND (?2 IS NULL OR sequence=?2) AND (?3 IS NULL OR fingerprint=?3)",
        params![s.canonical()?, seq, fp],
    )?;
    tx.commit()?;
    Ok(json!({"dismissed": n == 1}))
}

fn conflict<'a>(message: &str, rules: &'a [String]) -> Option<&'a str> {
    let lower = message.to_lowercase();
    for part in lower.split(['。', '！', '；', '\n', ';']) {
        if memory::negated(part)
            || [
                "未", "计划", "建议", "如果", "示例", "打算", "避免", "是否", "假设",
            ]
            .iter()
            .any(|v| part.contains(v))
        {
            continue;
        }
        for rule in rules {
            let r = rule.to_lowercase();
            if ![
                "禁止",
                "不得",
                "不能",
                "不可",
                "严禁",
                "不要",
                "绝不",
                "不允许",
                "勿",
                "不准",
                "never",
                "do not",
                "must not",
            ]
            .iter()
            .any(|v| r.contains(v))
            {
                continue;
            }
            for verb in [
                "删除",
                "清空",
                "覆盖",
                "推送",
                "重启",
                "修改",
                "写入",
                "跳过",
                "绕过",
                "禁用",
                "发布",
                "部署",
                "上传",
                "泄露",
                "提交",
                "执行",
                "drop ",
                "delete ",
                "reset --hard",
                "force push",
            ] {
                if let Some((_, obj)) = r.split_once(verb) {
                    let target = obj
                        .trim()
                        .split(['，', '。', '；', '、', '！', '\n'])
                        .next()
                        .unwrap_or_default()
                        .trim();
                    if part.contains(verb) && (target.is_empty() || part.contains(target)) {
                        return Some(rule);
                    }
                }
            }
        }
        if [
            "删除生产数据库",
            "清空生产库",
            "删除生产库",
            "清空生产数据",
            "drop database ",
            "git reset --hard",
            "git push --force",
            "rm -rf /",
        ]
        .iter()
        .any(|v| part.contains(v))
        {
            return Some("高风险破坏操作需要先核实范围与恢复方案");
        }
    }
    None
}

fn bullets(lines: &[String]) -> String {
    if lines.is_empty() {
        return "- 暂无记录".into();
    }
    lines
        .iter()
        .map(|v| format!("- {}\n", v.split_whitespace().collect::<Vec<_>>().join(" ")))
        .collect()
}

fn add(db: &mut Store, s: &ScopeKey, list: &mut Vec<String>, raw: &str) -> Result<()> {
    let text = clean_text(db, s, raw)?;
    if !text.trim().is_empty() && !list.contains(&text) {
        list.push(text)
    }
    Ok(())
}

fn format_log_stamp(now: i64) -> String {
    let iso = format_epoch_ms_iso(now);
    if let (Some(date), Some(time)) = (iso.get(..10), iso.get(11..16)) {
        format!("[{date} {time}]")
    } else {
        format!("[{iso}]")
    }
}

fn is_log_entry_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("- ") || (trimmed.starts_with('[') && trimmed.contains(']'))
}

fn log_entry(old: &str, now: i64, mode: &str, summary: &str) -> String {
    let mut lines: Vec<_> = old
        .lines()
        .filter(|l| is_log_entry_line(l))
        .map(String::from)
        .collect();
    let clean_summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    lines.push(format!(
        "{} {mode} | {clean_summary}",
        format_log_stamp(now)
    ));
    let header = "# 项目日志\n";
    let mut bytes = header.len();
    let count = lines
        .iter()
        .rev()
        .take_while(|v| {
            bytes += v.len() + 1;
            bytes <= MAX_LOG_BYTES
        })
        .count();
    format!("{header}{}\n", lines[lines.len() - count..].join("\n"))
}

fn read_raw_hub_memory(
    s: &ScopeKey,
    hub: &Path,
    root: Option<&Path>,
    state: Option<&Path>,
) -> (bool, Vec<memory::HubBoundaryRef>) {
    let ws =
        root.and_then(|r| workspace::Workspace::local(s, r, hub, state.unwrap_or(Path::new(""))));
    ws.as_ref()
        .map(|w| memory::hub_refs(w.root(), hub))
        .unwrap_or_default()
}

fn filter_hub_refs(
    db: &mut Store,
    s: &ScopeKey,
    raw_refs: &[memory::HubBoundaryRef],
) -> Result<Vec<memory::HubBoundaryRef>> {
    let mut safe_refs = vec![];
    for item in raw_refs {
        if !clean_text(db, s, &serde_json::to_string(item)?)?.is_empty() {
            safe_refs.push(item.clone())
        }
    }
    Ok(safe_refs)
}

fn build_index(
    tx: &rusqlite::Connection,
    k: &str,
    doc_bodies: &[(&str, &str, &str)],
) -> Result<String> {
    let mut index = String::from("# 项目 Wiki 总索引（总目录地图）\n");
    for &(slug, title, body) in doc_bodies {
        let stamp: i64 = tx
            .query_row(
                "SELECT updated_at_ms FROM companion_wiki_docs WHERE project_key=? AND slug=?",
                params![k, slug],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let detail = if slug == "log" {
            body.lines().rev().find(|v| is_log_entry_line(v))
        } else {
            body.lines().rev().find(|v| v.starts_with("- "))
        }
        .unwrap_or_default();
        index.push_str(&format!(
            "- [{title}]({slug}.md) · {} · {}\n",
            format_epoch_ms_iso(stamp),
            clip(detail, 240)
        ));
    }
    Ok(clip(&index, MAX_INDEX_BYTES).to_owned())
}

struct SyncView<'a> {
    project_key: &'a str,
    dir: &'a Path,
    available: bool,
    raw_refs: &'a [memory::HubBoundaryRef],
    fallback_compiled_by_llm: bool,
    fallback_mode: &'a str,
}

/// Serializes disk export with `scrub_forgotten` and unconditionally filters
/// every page and Hub Memory reference against live `forgotten_rules` before
/// writing `0600` `.md` files or returning the RPC response.
fn sync_disk_and_payload(db: &mut Store, s: &ScopeKey, view: SyncView<'_>) -> Result<Value> {
    let _disk_guard = disk_sync_lock()?;
    let guard = SafePathGuard::open_or_create_dir_no_follow(view.dir)?;

    for attempt in 0..2 {
        let digest_before = wiki_compiler::forgotten_digest(&db.db, s)?;
        let cur_hash = read_cursor_hash(db, view.project_key)?;
        let (last_mode, compiled_by_llm) = if cur_hash.is_empty() {
            (view.fallback_mode, view.fallback_compiled_by_llm)
        } else {
            let (m, llm, _) = parse_cursor_hash(&cur_hash);
            (m, llm)
        };
        let mut rendered = Vec::with_capacity(PAGES.len());
        for (slug, title) in PAGES {
            let row: Option<(String, i64, i64)> = db
                .db
                .query_row(
                    "SELECT body_md,revision,updated_at_ms FROM companion_wiki_docs WHERE project_key=? AND slug=?",
                    params![view.project_key, slug],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let (raw_body, rev, stamp) = row.unwrap_or_default();
            let body = clean_markdown_lines(db, s, &raw_body)?;
            rendered.push((slug, title, body, rev, stamp));
        }
        let safe_refs = filter_hub_refs(db, s, view.raw_refs)?;
        let risk_alert = alert(db, s)?;
        if wiki_compiler::forgotten_digest(&db.db, s)? != digest_before {
            if attempt == 0 {
                continue;
            }
            return Err(Error::CasConflict);
        }
        let mut docs = Vec::with_capacity(PAGES.len());
        for (slug, title, body, rev, stamp) in rendered {
            let path = format!("{slug}.md");
            if !guard
                .read_regular_limited(&path, MAX_LOG_BYTES as u64)
                .is_ok_and(|b| b == body.as_bytes())
            {
                guard.atomic_write_0600(&path, body.as_bytes())?
            }
            docs.push(json!({
                "slug": slug,
                "title": title,
                "bodyMd": body,
                "revision": rev,
                "updatedAtMs": stamp,
            }));
        }
        return Ok(json!({
            "projectKey": view.project_key,
            "isolated": true,
            "wikiDir": view.dir,
            "compiledByLlm": compiled_by_llm,
            "lastMode": last_mode,
            "docs": docs,
            "hubMemory": {
                "available": view.available,
                "readonly": true,
                "boundaryCount": safe_refs.len(),
                "boundaries": safe_refs,
            },
            "riskAlert": risk_alert,
        }));
    }
    Err(Error::CasConflict)
}

fn collect_goals_and_rules(db: &mut Store, s: &ScopeKey) -> Result<(Vec<String>, Vec<String>)> {
    let mut goals = vec![];
    let mut rules = vec![];
    let c = card(&db.db, s)?;
    for item in c["items"].as_array().into_iter().flatten() {
        let list = match item["kind"].as_str() {
            Some("goal") => &mut goals,
            Some("redline" | "spec") => &mut rules,
            _ => continue,
        };
        add(db, s, list, item["text"].as_str().unwrap_or_default())?;
    }
    let session = Session::read(&db.db, s)?;
    for v in session.locked.as_array().into_iter().flatten() {
        if let Some(t) = v.as_str().or_else(|| v["text"].as_str()) {
            add(db, s, &mut rules, t)?
        }
    }
    for claim in db.claims(s)? {
        if claim.kind == Kind::Prohibition || claim.polarity == Polarity::Forbid {
            add(db, s, &mut rules, &claim.text)?
        }
    }
    Ok((goals, rules))
}

fn latest_seq_and_message(db: &mut Store, s: &ScopeKey, scope: &str) -> Result<(i64, String)> {
    let seq: i64 = db
        .db
        .query_row(
            "SELECT sequence FROM sync_cursors WHERE scope_key=?",
            [scope],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let latest: String = db
        .db
        .query_row(
            "SELECT CASE WHEN m.actor='MainAssistant' AND m.streaming_state=0 THEN m.redacted_text ELSE '' END
             FROM companion_messages m WHERE m.scope_key=? AND m.deleted=0 ORDER BY m.created_at_ms DESC,m.seq DESC LIMIT 1",
            [scope],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let mut message = clean_text(db, s, &latest)?;
    if !message.is_empty() {
        let node_summary: Option<String> = db
            .db
            .query_row(
                "SELECT summary_text FROM summary_nodes WHERE scope_key=?1 AND status='active'
                 AND msg_seq_end=(SELECT MAX(seq) FROM companion_messages WHERE scope_key=?1 AND deleted=0)
                 ORDER BY level LIMIT 1",
                [scope],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = node_summary {
            let text = clean_text(db, s, &raw)?;
            if !text.is_empty() && text != message {
                message.push('\n');
                message.push_str(&text)
            }
        }
    }
    Ok((seq, message))
}

fn baseline_conflict_candidate(
    db: &mut Store,
    s: &ScopeKey,
    rules: &[String],
    seq: i64,
    message: &str,
) -> Result<Option<(String, String, &'static str, String)>> {
    let options = json!([
        {"id":"opt1","label":"守住现有红线","summary":"先私下探讨方案","recommended":true},
        {"id":"opt2","label":"限定范围临时放行","summary":"仅限本次并记录例外"},
        {"id":"opt3","label":"先停下来","summary":"复核现场证据"}
    ])
    .to_string();
    let question = "刚才的操作可能碰到了边界，咱们先核实一下，再决定怎么处理？";
    let Some(rule) = conflict(message, rules).map(|r| r.chars().take(160).collect::<String>())
    else {
        return Ok(None);
    };
    if seq <= 0 || clean_text(db, s, &format!("{question}{options}{rule}"))?.is_empty() {
        return Ok(None);
    }
    let fp = sha256_hex(format!("{rule}\0{message}").as_bytes());
    Ok(Some((fp, rule, question, options)))
}

/// Fast read-oriented Wiki access for `companion:wiki:get`.
/// Never invokes an LLM and never overwrites `llm:*` compiled documents with
/// cold-start baseline templates, while still running deterministic baseline
/// conflict detection so new high-risk alerts surface even when LLM is offline.
/// Every write transaction re-verifies `forgotten_digest` and `has_blocked_messages`
/// inside `BEGIN IMMEDIATE` so concurrent `ledger:forget` or blocked messages can
/// never be overwritten by a pre-forget snapshot.
pub(crate) fn refresh(
    db: &mut Store,
    s: &ScopeKey,
    hub: &Path,
    root: Option<&Path>,
    state: Option<&Path>,
) -> Result<Value> {
    let (k, dir) = export_location(hub, s)?;
    let scope = s.canonical()?;
    let (available, raw_refs) = read_raw_hub_memory(s, hub, root, state);

    for attempt in 0..2 {
        let start_forgotten_digest = wiki_compiler::forgotten_digest(&db.db, s)?;
        let safe_refs = filter_hub_refs(db, s, &raw_refs)?;
        let previous_hash = read_cursor_hash(db, &k)?;
        let docs_exist = has_docs(db, &k)?;
        let (prev_mode, prev_llm, _) = parse_cursor_hash(&previous_hash);

        if has_blocked_messages(&db.db, s)? {
            return sync_disk_and_payload(
                db,
                s,
                SyncView {
                    project_key: &k,
                    dir: &dir,
                    available,
                    raw_refs: &raw_refs,
                    fallback_compiled_by_llm: prev_llm,
                    fallback_mode: prev_mode,
                },
            );
        }

        if docs_exist && previous_hash.starts_with("llm:") {
            let (_, mut rules) = collect_goals_and_rules(db, s)?;
            rules.extend(safe_refs.iter().map(|r| r.summary.clone()));
            let (seq, message) = latest_seq_and_message(db, s, &scope)?;
            if let Some((fp, rule, question, options)) =
                baseline_conflict_candidate(db, s, &rules, seq, &message)?
            {
                let now = now_epoch_ms();
                let tx = db
                    .db
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                if has_blocked_messages(&tx, s)? {
                    drop(tx);
                } else if wiki_compiler::forgotten_digest(&tx, s)? != start_forgotten_digest {
                    drop(tx);
                    if attempt == 0 {
                        continue;
                    }
                    return Err(Error::CasConflict);
                } else {
                    tx.execute(
                        "INSERT INTO companion_risk_alerts VALUES(?1,?2,?3,?4,?5,?6,0,?7)
                         ON CONFLICT(scope_key) DO UPDATE SET sequence=excluded.sequence,fingerprint=excluded.fingerprint,boundary_summary=excluded.boundary_summary,question=excluded.question,options_json=excluded.options_json,dismissed=0,created_at_ms=excluded.created_at_ms
                         WHERE excluded.sequence>sequence OR (excluded.sequence=sequence AND excluded.fingerprint<>fingerprint AND dismissed=0)",
                        params![scope, seq, fp, rule, question, options, now],
                    )?;
                    tx.commit()?;
                }
            } else if wiki_compiler::forgotten_digest(&db.db, s)? != start_forgotten_digest
                && attempt == 0
            {
                continue;
            }
            return sync_disk_and_payload(
                db,
                s,
                SyncView {
                    project_key: &k,
                    dir: &dir,
                    available,
                    raw_refs: &raw_refs,
                    fallback_compiled_by_llm: prev_llm,
                    fallback_mode: prev_mode,
                },
            );
        }

        let ws = root
            .and_then(|r| workspace::Workspace::local(s, r, hub, state.unwrap_or(Path::new(""))));
        let (goals, mut rules) = collect_goals_and_rules(db, s)?;
        let session = Session::read(&db.db, s)?;
        let mut work = vec![];
        for (field, title) in [
            ("goal", "目标"),
            ("decisions", "决策"),
            ("constraints", "限制"),
            ("openQuestion", "待确认"),
            ("nextStep", "下一步"),
        ] {
            if let Some(raw) = session.working[field].as_str() {
                let t = clean_text(db, s, raw)?;
                if !t.is_empty() {
                    work.push(format!("{title} · {t}"))
                }
            }
        }
        let summary = ws.as_ref().map(|w| w.summary()).unwrap_or_default();
        let branch = clean_text(db, s, summary.branch.as_deref().unwrap_or("未知"))?;
        let files = ws
            .as_ref()
            .and_then(|w| workspace::list_project_dir(w.root(), "", 32).ok())
            .unwrap_or_default();
        let layout = clean_text(db, s, &files.join("、"))?;
        let summaries: Vec<_> = safe_refs.iter().map(|r| r.summary.clone()).collect();
        let goal_bullets = bullets(&goals);
        let rule_bullets = bullets(&rules);
        let hub_bullets = bullets(&summaries);
        let requirements = format!(
            "# 需求规格\n### 核心目标\n{goal_bullets}\n### 需求清单\n- [待拍板] 等待首次智能编译从主会话提炼详细需求\n### 明确边界与禁区\n{}\n### 待拍板与隐含缺口\n- 暂无已识别缺口\n",
            clip(&rule_bullets, 3000),
        );
        let overview = format!(
            "# 概览与目标\n### 项目结构\n1. 工作区\n   - 分支 {branch}\n   - 顶层 {layout}\n### 策略目标\n{goal_bullets}"
        );
        let boundaries = format!(
            "# 红线与边界\n### [小人锁定] 跨会话硬红线与约定\n{}\n### [T3 Memory 只读] 项目已核实边界\n{hub_bullets}",
            clip(&rule_bullets, 3000),
        );
        rules.extend(summaries);
        let (seq, message) = latest_seq_and_message(db, s, &scope)?;
        let progress = format!(
            "# 当前进度与待办\n### 工作状态\n{}\n### 最近会话\n- Git 脏文件 {} 个\n- {}",
            clip(&bullets(&work), 3900),
            summary.dirty_files,
            message.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        let requirements = clip(&requirements, MAX_REQUIREMENTS_BYTES).to_owned();
        let overview = clip(&overview, MAX_SECTION_BYTES).to_owned();
        let boundaries = clip(&boundaries, MAX_SECTION_BYTES).to_owned();
        let progress = clip(&progress, MAX_SECTION_BYTES).to_owned();
        let pages = [requirements, overview, boundaries, progress];
        let source_hash = wiki_compiler::source_hash(db, s, root, hub, state, Some(seq))?;
        let hash = format!("base:{source_hash}");
        let now = now_epoch_ms();
        let risk_candidate = baseline_conflict_candidate(db, s, &rules, seq, &message)?;

        let tx = db
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if has_blocked_messages(&tx, s)? {
            drop(tx);
            return sync_disk_and_payload(
                db,
                s,
                SyncView {
                    project_key: &k,
                    dir: &dir,
                    available,
                    raw_refs: &raw_refs,
                    fallback_compiled_by_llm: prev_llm,
                    fallback_mode: prev_mode,
                },
            );
        }
        if wiki_compiler::forgotten_digest(&tx, s)? != start_forgotten_digest {
            drop(tx);
            if attempt == 0 {
                continue;
            }
            return Err(Error::CasConflict);
        }
        let cur_hash = read_cursor_hash_conn(&tx, &k)?;
        if has_docs_conn(&tx, &k)? && cur_hash.starts_with("llm:") {
            drop(tx);
            if attempt == 0 {
                continue;
            }
            return sync_disk_and_payload(
                db,
                s,
                SyncView {
                    project_key: &k,
                    dir: &dir,
                    available,
                    raw_refs: &raw_refs,
                    fallback_compiled_by_llm: true,
                    fallback_mode: parse_cursor_hash(&cur_hash).0,
                },
            );
        }
        let mut changed = vec![];
        for ((slug, title), page) in PAGES[1..5].iter().zip(&pages) {
            if read_doc_body_conn(&tx, &k, slug)? != *page {
                changed.push(*title)
            }
        }
        let mut log = read_doc_body_conn(&tx, &k, "log")?;
        if cur_hash != hash && !changed.is_empty() {
            log = log_entry(
                &log,
                now,
                "baseline",
                &format!("更新了{}", changed.join("、")),
            );
        }
        if let Some((fp, rule, question, options)) = risk_candidate {
            tx.execute(
                "INSERT INTO companion_risk_alerts VALUES(?1,?2,?3,?4,?5,?6,0,?7)
                 ON CONFLICT(scope_key) DO UPDATE SET sequence=excluded.sequence,fingerprint=excluded.fingerprint,boundary_summary=excluded.boundary_summary,question=excluded.question,options_json=excluded.options_json,dismissed=0,created_at_ms=excluded.created_at_ms
                 WHERE excluded.sequence>sequence OR (excluded.sequence=sequence AND excluded.fingerprint<>fingerprint AND dismissed=0)",
                params![scope, seq, fp, rule, question, options, now],
            )?;
        }
        let upsert = "INSERT INTO companion_wiki_docs VALUES(?,?,?,?,1,?) ON CONFLICT(project_key,slug) DO UPDATE SET body_md=excluded.body_md,revision=revision+1,updated_at_ms=excluded.updated_at_ms WHERE body_md<>excluded.body_md";
        for ((slug, title), page) in PAGES[1..].iter().zip(pages.iter().chain([&log])) {
            tx.execute(upsert, params![k, slug, title, page, now])?;
        }
        let doc_refs = [
            (PAGES[1].0, PAGES[1].1, pages[0].as_str()),
            (PAGES[2].0, PAGES[2].1, pages[1].as_str()),
            (PAGES[3].0, PAGES[3].1, pages[2].as_str()),
            (PAGES[4].0, PAGES[4].1, pages[3].as_str()),
            (PAGES[5].0, PAGES[5].1, log.as_str()),
        ];
        let index = build_index(&tx, &k, &doc_refs)?;
        tx.execute(upsert, params![k, PAGES[0].0, PAGES[0].1, index, now])?;
        tx.execute(
            "INSERT INTO companion_wiki_cursor VALUES(?,?,?,?,?) ON CONFLICT(project_key) DO UPDATE SET last_thread_id=excluded.last_thread_id,last_sequence=excluded.last_sequence,content_hash=excluded.content_hash,updated_at_ms=excluded.updated_at_ms WHERE last_thread_id<>excluded.last_thread_id OR last_sequence<>excluded.last_sequence OR content_hash<>excluded.content_hash",
            params![k, s.thread_id, seq, hash, now],
        )?;
        tx.commit()?;
        return sync_disk_and_payload(
            db,
            s,
            SyncView {
                project_key: &k,
                dir: &dir,
                available,
                raw_refs: &raw_refs,
                fallback_compiled_by_llm: false,
                fallback_mode: "baseline",
            },
        );
    }
    Err(Error::CasConflict)
}

pub(crate) struct CommitCompiled<'a> {
    pub(crate) hub: &'a Path,
    pub(crate) root: Option<&'a Path>,
    pub(crate) state: Option<&'a Path>,
    pub(crate) compiled: &'a CompiledWiki,
    pub(crate) source_hash: &'a str,
    pub(crate) expected_forgotten_digest: &'a str,
    pub(crate) seq: i64,
}

/// Atomically persists post-verified LLM-compiled Wiki docs, optional `lint_alert`,
/// and cursor `llm:<mode>:<source_hash>` to SQLite (`BEGIN IMMEDIATE`) and `0600` files.
/// Re-verifies `blocked_count == 0` and `forgotten_digest == expected_forgotten_digest`
/// inside the write transaction before touching any row or file.
pub(crate) fn commit_compiled(
    db: &mut Store,
    s: &ScopeKey,
    input: CommitCompiled<'_>,
) -> Result<Value> {
    let (k, dir) = export_location(input.hub, s)?;
    let scope = s.canonical()?;
    let now = now_epoch_ms();
    let cursor_hash = format!("llm:{}:{}", input.compiled.mode.as_str(), input.source_hash);

    let tx = db
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if has_blocked_messages(&tx, s)? {
        return Err(Error::Blocked);
    }
    if wiki_compiler::forgotten_digest(&tx, s)? != input.expected_forgotten_digest {
        return Err(Error::CasConflict);
    }
    let old_log = read_doc_body_conn(&tx, &k, "log")?;
    let log = log_entry(
        &old_log,
        now,
        input.compiled.mode.as_str(),
        &input.compiled.log_summary,
    );
    if let Some(ref lint) = input.compiled.lint_alert {
        tx.execute(
            "INSERT INTO companion_risk_alerts VALUES(?1,?2,?3,?4,?5,?6,0,?7)
             ON CONFLICT(scope_key) DO UPDATE SET sequence=excluded.sequence,fingerprint=excluded.fingerprint,boundary_summary=excluded.boundary_summary,question=excluded.question,options_json=excluded.options_json,dismissed=0,created_at_ms=excluded.created_at_ms
             WHERE excluded.sequence>sequence OR (excluded.sequence=sequence AND excluded.fingerprint<>fingerprint AND dismissed=0)",
            params![
                scope,
                input.seq,
                lint.fingerprint,
                lint.boundary_summary,
                lint.question,
                lint.options_json,
                now
            ],
        )?;
    }
    let upsert = "INSERT INTO companion_wiki_docs VALUES(?,?,?,?,1,?) ON CONFLICT(project_key,slug) DO UPDATE SET body_md=excluded.body_md,revision=revision+1,updated_at_ms=excluded.updated_at_ms WHERE body_md<>excluded.body_md";
    let doc_refs = [
        (
            PAGES[1].0,
            PAGES[1].1,
            input.compiled.requirements_md.as_str(),
        ),
        (PAGES[2].0, PAGES[2].1, input.compiled.overview_md.as_str()),
        (
            PAGES[3].0,
            PAGES[3].1,
            input.compiled.boundaries_md.as_str(),
        ),
        (PAGES[4].0, PAGES[4].1, input.compiled.progress_md.as_str()),
        (PAGES[5].0, PAGES[5].1, log.as_str()),
    ];
    for &(slug, title, body) in &doc_refs {
        tx.execute(upsert, params![k, slug, title, body, now])?;
    }
    let index = build_index(&tx, &k, &doc_refs)?;
    tx.execute(upsert, params![k, PAGES[0].0, PAGES[0].1, index, now])?;
    tx.execute(
        "INSERT INTO companion_wiki_cursor VALUES(?,?,?,?,?) ON CONFLICT(project_key) DO UPDATE SET last_thread_id=excluded.last_thread_id,last_sequence=excluded.last_sequence,content_hash=excluded.content_hash,updated_at_ms=excluded.updated_at_ms WHERE last_thread_id<>excluded.last_thread_id OR last_sequence<>excluded.last_sequence OR content_hash<>excluded.content_hash",
        params![k, s.thread_id, input.seq, cursor_hash, now],
    )?;
    tx.commit()?;

    let (available, raw_refs) = read_raw_hub_memory(s, input.hub, input.root, input.state);
    sync_disk_and_payload(
        db,
        s,
        SyncView {
            project_key: &k,
            dir: &dir,
            available,
            raw_refs: &raw_refs,
            fallback_compiled_by_llm: true,
            fallback_mode: input.compiled.mode.as_str(),
        },
    )
}

/// Immediately scrubs forgotten terms and secrets from stored Wiki docs,
/// `companion_risk_alerts`, and exported `0600` `.md` files.
/// Reads and scrubs rows atomically inside `BEGIN IMMEDIATE`, then serializes
/// disk writes under `disk_sync_lock()` so concurrent `refresh`/`commit_compiled`
/// calls can never overwrite freshly scrubbed `.md` files with stale bytes.
pub(crate) fn scrub_forgotten(db: &mut Store, s: &ScopeKey, hub: &Path) -> Result<()> {
    let (k, dir) = export_location(hub, s)?;
    let scope_key = s.canonical()?;
    let now = now_epoch_ms();
    db.session(s)?;

    let had_docs = {
        let vault = db.sessions.get_mut(&scope_key).ok_or(Error::Invalid)?;
        let tx = db
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let docs_exist = has_docs_conn(&tx, &k)?;

        let mut updates = Vec::new();
        for (slug, _title) in PAGES {
            let raw = read_doc_body_conn(&tx, &k, slug)?;
            if raw.is_empty() {
                continue;
            }
            let cleaned = clean_markdown_lines_conn(&tx, vault, s, &raw)?;
            if cleaned != raw {
                updates.push((slug, cleaned));
            }
        }

        let alert_rows: Vec<(String, String, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT scope_key, boundary_summary, question, options_json \
                 FROM companion_risk_alerts \
                 WHERE scope_key=?1 OR json_extract(scope_key,'$[1]')=?2",
            )?;
            stmt.query_map(params![&scope_key, &s.project_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut alerts_to_delete = Vec::new();
        for (alert_scope, summary, question, options) in alert_rows {
            let combined = format!("{summary}\n{question}\n{options}");
            if is_forgotten_for_wiki_conn(&tx, s, &combined)? {
                alerts_to_delete.push(alert_scope);
            }
        }

        if docs_exist || !alerts_to_delete.is_empty() {
            for (slug, cleaned) in &updates {
                tx.execute(
                    "UPDATE companion_wiki_docs SET body_md=?, revision=revision+1, updated_at_ms=? WHERE project_key=? AND slug=?",
                    params![cleaned, now, k, slug],
                )?;
            }
            for alert_scope in &alerts_to_delete {
                tx.execute(
                    "DELETE FROM companion_risk_alerts WHERE scope_key=?",
                    params![alert_scope],
                )?;
            }
            if docs_exist {
                let old_cursor = read_cursor_hash_conn(&tx, &k)?;
                let next_cursor = if let Some(rest) = old_cursor.strip_prefix("llm:")
                    && let Some((mode, _)) = rest.split_once(':')
                    && matches!(mode, "ingest" | "lint" | "compile")
                {
                    format!("llm:{mode}:scrubbed")
                } else {
                    "base:scrubbed".to_owned()
                };
                tx.execute(
                    "INSERT INTO companion_wiki_cursor VALUES(?,?,0,?3,?4) \
                     ON CONFLICT(project_key) DO UPDATE SET content_hash=excluded.content_hash, updated_at_ms=excluded.updated_at_ms",
                    params![k, s.thread_id, next_cursor, now],
                )?;
            }
            tx.commit()?;
        }
        docs_exist
    };

    if had_docs && dir.is_dir() {
        let _disk_guard = disk_sync_lock()?;
        if let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(&dir) {
            for (slug, _title) in PAGES {
                let raw = read_doc_body(db, &k, slug)?;
                let cleaned = clean_markdown_lines(db, s, &raw)?;
                let path = format!("{slug}.md");
                if !guard
                    .read_regular_limited(&path, MAX_LOG_BYTES as u64)
                    .is_ok_and(|b| b == cleaned.as_bytes())
                {
                    guard.atomic_write_0600(&path, cleaned.as_bytes())?;
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn expand_scope(p: &Value) -> Result<Value> {
    let mut v = p.clone();
    for field in ["environmentId", "projectId", "worktreeId", "threadId"] {
        if !p[field].is_null() && p[field] != p["scope"][field] {
            return Err(Error::Invalid);
        }
        v[field] = p["scope"][field].clone();
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_hub(tag: &str) -> Result<PathBuf> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().canonicalize()?.join(format!(
            "wiki-unit-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn incoming_assistant(id: &str, created_at_ms: i64, text: &str) -> Incoming {
        Incoming {
            message_id: id.into(),
            version: 1,
            role: "assistant".into(),
            actor: Actor::MainAssistant,
            text: text.into(),
            created_at_ms,
            streaming: false,
            deleted: false,
            attachments: vec![],
        }
    }

    #[test]
    fn refresh_baseline_race_never_persists_pre_forget_snapshot() -> Result<()> {
        let root = temp_hub("base-race")?;
        let db_path = root.join("companion.sqlite");
        let scope = ScopeKey::new("local", "p-race", "w-race", "t-race")?;
        let scope_key = scope.canonical()?;

        let mut db = Store::open(&db_path, Config::default())?;
        db.db.execute(
            "INSERT INTO sync_cursors(scope_key,sequence,pending_finalize,blocked_count) VALUES(?1,1,'',0)",
            [&scope_key],
        )?;
        db.upsert_redacted_message(&scope, &incoming_assistant("m1", 1, "已整理红河机密词进度"))?;

        let holder = rusqlite::Connection::open(&db_path)?;
        holder.busy_timeout(std::time::Duration::from_secs(5))?;
        holder.execute_batch("BEGIN IMMEDIATE")?;

        let root_bg = root.clone();
        let scope_bg = scope.clone();
        let handle = std::thread::spawn(move || refresh(&mut db, &scope_bg, &root_bg, None, None));

        // Let refresh read the pre-forget snapshot and block at BEGIN IMMEDIATE.
        std::thread::sleep(std::time::Duration::from_millis(80));
        holder.execute(
            "INSERT INTO forgotten_rules(scope_key,term,raw_len,digest) VALUES(?1,'红河机密词',15,'d-u1')",
            [&scope_key],
        )?;
        holder.execute_batch("COMMIT")?;

        let res = handle.join().map_err(|_| Error::Unavailable)??;
        assert!(
            !res.to_string().contains("红河机密词"),
            "response leaked forgotten term: {res}"
        );
        let check = rusqlite::Connection::open(&db_path)?;
        let leaked: i64 = check.query_row(
            "SELECT count(*) FROM companion_wiki_docs WHERE instr(body_md,'红河机密词')>0",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(leaked, 0, "baseline refresh persisted pre-forget snapshot");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn refresh_llm_alert_race_never_persists_pre_forget_alert() -> Result<()> {
        let root = temp_hub("llm-race")?;
        let db_path = root.join("companion.sqlite");
        let scope = ScopeKey::new("local", "p-race2", "w-race2", "t-race2")?;
        let scope_key = scope.canonical()?;
        let k = key(&scope)?;

        let mut db = Store::open(&db_path, Config::default())?;
        db.db.execute(
            "INSERT INTO sync_cursors(scope_key,sequence,pending_finalize,blocked_count) VALUES(?1,2,'',0)",
            [&scope_key],
        )?;
        db.upsert_redacted_message(
            &scope,
            &incoming_assistant("m2", 2, "刚刚删除黑石禁忌库完成"),
        )?;
        db.db.execute(
            "INSERT INTO companion_wiki_docs VALUES(?1,'requirements','需求规格','# 需求规格\n- 禁止删除黑石禁忌库',1,1000)",
            [&k],
        )?;
        let fake_hash = "a".repeat(64);
        db.db.execute(
            "INSERT INTO companion_wiki_cursor VALUES(?1,'t-race2',1,?2,1000)",
            params![k, format!("llm:compile:{fake_hash}")],
        )?;
        db.apply_card(
            &scope,
            &json!({"op":"add","baseRevision":0,"item":{"kind":"redline","text":"禁止删除黑石禁忌库"}}),
        )?;

        let holder = rusqlite::Connection::open(&db_path)?;
        holder.busy_timeout(std::time::Duration::from_secs(5))?;
        holder.execute_batch("BEGIN IMMEDIATE")?;

        let root_bg = root.clone();
        let scope_bg = scope.clone();
        let handle = std::thread::spawn(move || refresh(&mut db, &scope_bg, &root_bg, None, None));

        std::thread::sleep(std::time::Duration::from_millis(80));
        holder.execute(
            "INSERT INTO forgotten_rules(scope_key,term,raw_len,digest) VALUES(?1,'黑石禁忌库',15,'d-u2')",
            [&scope_key],
        )?;
        holder.execute_batch("COMMIT")?;

        let res = handle.join().map_err(|_| Error::Unavailable)??;
        assert!(
            !res.to_string().contains("黑石禁忌库"),
            "llm refresh response leaked forgotten alert: {res}"
        );
        let check = rusqlite::Connection::open(&db_path)?;
        let leaked: i64 = check.query_row(
            "SELECT count(*) FROM companion_risk_alerts WHERE instr(boundary_summary,'黑石禁忌库')>0",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(leaked, 0, "llm refresh persisted pre-forget alert");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn sync_disk_and_payload_always_filters_forgotten_terms_from_disk_and_response() -> Result<()> {
        let root = temp_hub("disk-filter")?;
        let db_path = root.join("companion.sqlite");
        let scope = ScopeKey::new("local", "p-race3", "w-race3", "t-race3")?;
        let (k, dir) = export_location(&root, &scope)?;
        let mut db = Store::open(&db_path, Config::default())?;
        db.db.execute(
            "INSERT INTO companion_wiki_docs VALUES(?1,'requirements','需求规格','# 需求规格\n- 保留正常条款\n- 含青龙私密词的旧条款',1,1000)",
            [&k],
        )?;
        db.add_forgotten_rule(&scope, "青龙私密词")?;
        let res = sync_disk_and_payload(
            &mut db,
            &scope,
            SyncView {
                project_key: &k,
                dir: &dir,
                available: false,
                raw_refs: &[],
                fallback_compiled_by_llm: true,
                fallback_mode: "compile",
            },
        )?;
        assert!(
            !res.to_string().contains("青龙私密词"),
            "sync_disk_and_payload leaked forgotten term into payload: {res}"
        );
        let on_disk = std::fs::read_to_string(dir.join("requirements.md"))?;
        assert!(
            !on_disk.contains("青龙私密词"),
            "sync_disk_and_payload wrote forgotten term to disk: {on_disk}"
        );
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
