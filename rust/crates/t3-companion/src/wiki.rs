//! Private project snapshots. SQLite is authoritative; Markdown is a repairable export.
use crate::{
    store::v3::{
        Session, card, is_forgotten_in_project, is_forgotten_in_project_with_store,
        is_forgotten_in_project_with_vaults,
    },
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
pub(crate) const CUSTOM_BOUNDARIES_HEADER: &str = "### [老板自定] 自定义业务边界";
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
    is_forgotten_in_project(conn, s, text)
}

pub(crate) fn is_forgotten_for_wiki(db: &Store, s: &ScopeKey, text: &str) -> Result<bool> {
    is_forgotten_in_project_with_store(db, s, text)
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

pub(crate) fn clean_markdown_lines_conn(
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
    hub: &'a Path,
    root: Option<&'a Path>,
    state: Option<&'a Path>,
    available: bool,
    raw_refs: &'a [memory::HubBoundaryRef],
    fallback_compiled_by_llm: bool,
    fallback_mode: &'a str,
}

struct ProjectScanCtx<'a> {
    project_key: &'a str,
    hub: &'a Path,
    root: Option<&'a Path>,
    state: Option<&'a Path>,
    overview_body: &'a str,
}

fn strip_heading_prefix(raw: &str) -> &str {
    let mut s = raw.trim();
    if let Some(inner) = s.strip_prefix('(')
        && let Some((digits, rest)) = inner.split_once(')')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        s = rest.trim();
    } else if let Some(inner) = s.strip_prefix('（')
        && let Some((digits, rest)) = inner.split_once('）')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        s = rest.trim();
    } else {
        let after_digits = s.trim_start_matches(|c: char| c.is_ascii_digit());
        if after_digits.len() < s.len() {
            s = after_digits.trim_start_matches(|c: char| {
                c.is_whitespace()
                    || matches!(c, '.' | '、' | ')' | '）' | ':' | '：' | '-' | '—' | '·')
            });
        }
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        raw.trim()
    } else {
        trimmed
    }
}

fn parse_overview_sections(
    db: &mut Store,
    s: &ScopeKey,
    overview_body: &str,
) -> Result<Vec<(String, String, String)>> {
    let mut raw_sections: Vec<(String, Vec<String>)> = Vec::new();
    for line in overview_body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("## ")
            && !rest.starts_with('#')
        {
            if raw_sections.len() >= 6 {
                break;
            }
            raw_sections.push((strip_heading_prefix(rest).to_owned(), Vec::new()));
            continue;
        }
        if trimmed.starts_with("# ") {
            continue;
        }
        if let Some((_, body_lines)) = raw_sections.last_mut()
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
        {
            let clean_line = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
                .unwrap_or(trimmed)
                .trim();
            if !clean_line.is_empty() {
                body_lines.push(clean_line.to_owned());
            }
        }
    }

    let mut out = Vec::with_capacity(raw_sections.len());
    for (raw_title, lines) in raw_sections {
        let title = clip(&clean_text(db, s, &raw_title)?, 160).trim().to_owned();
        if title.is_empty() {
            continue;
        }
        let first_raw = lines.first().map_or("", String::as_str);
        let joined_raw = lines.join(" ");
        let summary = clip(&clean_text(db, s, first_raw)?, 160).trim().to_owned();
        let role = clip(&clean_text(db, s, &joined_raw)?, 160)
            .trim()
            .to_owned();
        out.push((title, summary, role));
    }
    Ok(out)
}

fn build_project_scan(db: &mut Store, s: &ScopeKey, ctx: ProjectScanCtx<'_>) -> Result<Value> {
    let ws = ctx.root.and_then(|r| {
        workspace::Workspace::local(s, r, ctx.hub, ctx.state.unwrap_or(Path::new("")))
    });
    let scan = ws
        .as_ref()
        .map(|w| {
            let summary = w.summary();
            w.project_scan_snapshot(summary.plan_completed, summary.plan_total)
        })
        .unwrap_or_default();
    let overall = scan.overall_completion_pct();
    let raw_status = if scan.plan_total > 0 {
        format!("计划已完成 {}/{} 步", scan.plan_completed, scan.plan_total)
    } else if scan.scanned_files_count > 0 {
        "已扫描本地项目骨架，尚未记录计划步数".to_owned()
    } else {
        "暂无可扫描的本地项目文件".to_owned()
    };
    let status_summary = clip(&clean_text(db, s, &raw_status)?, 160).to_owned();

    let llm_sections = parse_overview_sections(db, s, ctx.overview_body)?;
    let mut scan_modules = Vec::new();
    for m in &scan.modules {
        let path_clean = clip(&clean_text(db, s, &m.path)?, 160).trim().to_owned();
        if path_clean.is_empty() {
            continue;
        }
        let mut exts = Vec::new();
        for ext in &m.extensions {
            let safe_ext = clip(&clean_text(db, s, ext)?, 24).trim().to_owned();
            if !safe_ext.is_empty() {
                exts.push(safe_ext);
            }
        }
        let ext_label = if exts.is_empty() {
            "无".to_owned()
        } else {
            exts.join("、")
        };
        let summary_raw = format!("该模块约 {} 个文件（扩展名 {}）", m.file_count, ext_label);
        let role_raw = format!("扫描到的本地模块：{path_clean}");
        let summary_clean = clip(&clean_text(db, s, &summary_raw)?, 160).to_owned();
        let role_clean = clip(&clean_text(db, s, &role_raw)?, 160).to_owned();
        scan_modules.push((path_clean, summary_clean, role_clean));
    }

    let count = llm_sections.len().max(scan_modules.len()).min(6);
    let mut modules_out = Vec::with_capacity(count);
    for idx in 0..count {
        let (name, summary, role) = match (llm_sections.get(idx), scan_modules.get(idx)) {
            (Some((l_name, l_sum, l_role)), Some((_, s_sum, s_role))) => (
                l_name.clone(),
                if l_sum.is_empty() {
                    s_sum.clone()
                } else {
                    l_sum.clone()
                },
                if l_role.is_empty() {
                    s_role.clone()
                } else {
                    l_role.clone()
                },
            ),
            (Some((l_name, l_sum, l_role)), None) => {
                (l_name.clone(), l_sum.clone(), l_role.clone())
            }
            (None, Some((s_name, s_sum, s_role))) => {
                (s_name.clone(), s_sum.clone(), s_role.clone())
            }
            (None, None) => continue,
        };
        modules_out.push(json!({
            "step": format!("{:02}", modules_out.len() + 1),
            "name": name,
            "summary": summary,
            "completionPct": overall,
            "role": role,
            "cooperation": "",
            "nextStep": status_summary,
        }));
    }

    let scanned_at_ms = db
        .db
        .query_row(
            "SELECT updated_at_ms FROM companion_wiki_cursor WHERE project_key=?1",
            [ctx.project_key],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .filter(|&ts| ts > 0)
        .unwrap_or_else(now_epoch_ms);

    Ok(json!({
        "overallCompletionPct": overall,
        "scannedModulesCount": modules_out.len(),
        "scannedFilesCount": scan.scanned_files_count,
        "scannedAtMs": scanned_at_ms,
        "statusSummary": status_summary,
        "modules": modules_out,
    }))
}

pub(crate) fn boundary_id(source_kind: &str, canonical: &str) -> String {
    let hex = sha256_hex(format!("{source_kind}\0{canonical}").as_bytes());
    hex.get(..16).unwrap_or(&hex).to_owned()
}

struct BoundarySeed {
    source_kind: &'static str,
    level: &'static str,
    canonical: String,
    plain: String,
    trigger: String,
    tech: String,
}

struct BaseRule {
    source_kind: &'static str,
    level: &'static str,
    canonical: String,
    tech: String,
}

pub(crate) fn sync_boundaries(
    db: &mut Store,
    s: &ScopeKey,
    k: &str,
    safe_refs: &[memory::HubBoundaryRef],
    boundaries_body: &str,
) -> Result<()> {
    let (_, locked_rules) = collect_goals_and_rules(db, s)?;
    let mut base_rules = Vec::with_capacity(locked_rules.len() + safe_refs.len());
    for rule in locked_rules {
        base_rules.push(BaseRule {
            source_kind: "locked",
            level: "red",
            canonical: rule.clone(),
            tech: rule,
        });
    }
    for r in safe_refs {
        base_rules.push(BaseRule {
            source_kind: "hub",
            level: "amber",
            canonical: format!("{}:{}", r.id, r.summary),
            tech: r.summary.clone(),
        });
    }

    let mut plain_lines: Vec<(String, String)> = Vec::new();
    for line in boundaries_body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let item = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed)
            .trim();
        if item.is_empty() || item.starts_with("老板自定：") {
            continue;
        }
        let Some((before_arrow, _)) = item.split_once('→') else {
            continue;
        };
        let trigger = clip(before_arrow.trim(), 240).to_owned();
        let plain = clip(item, 320).to_owned();
        if !plain.is_empty() {
            plain_lines.push((plain, trigger));
        }
    }

    let mut used_plain = vec![false; plain_lines.len()];
    let mut matched_for_base: Vec<Option<usize>> = vec![None; base_rules.len()];

    for (b_idx, base) in base_rules.iter().enumerate() {
        let tech_trimmed = base.tech.trim();
        if tech_trimmed.is_empty() {
            continue;
        }
        let prefix12: String = tech_trimmed.chars().take(12).collect();
        for (p_idx, (plain, _)) in plain_lines.iter().enumerate() {
            if used_plain[p_idx] {
                continue;
            }
            if plain.contains(tech_trimmed) || (!prefix12.is_empty() && plain.contains(&prefix12)) {
                used_plain[p_idx] = true;
                matched_for_base[b_idx] = Some(p_idx);
                break;
            }
        }
    }

    let unmatched_bases: Vec<usize> = matched_for_base
        .iter()
        .enumerate()
        .filter_map(|(idx, m)| m.is_none().then_some(idx))
        .collect();
    let unused_plains: Vec<usize> = used_plain
        .iter()
        .enumerate()
        .filter_map(|(idx, &u)| (!u).then_some(idx))
        .collect();

    if !unmatched_bases.is_empty() && unmatched_bases.len() == unused_plains.len() {
        for (b_idx, p_idx) in unmatched_bases.into_iter().zip(unused_plains) {
            used_plain[p_idx] = true;
            matched_for_base[b_idx] = Some(p_idx);
        }
    }

    let mut seeds = Vec::new();
    for (b_idx, base) in base_rules.into_iter().enumerate() {
        let (plain, trigger) = if let Some(p_idx) = matched_for_base[b_idx] {
            plain_lines[p_idx].clone()
        } else {
            (clip(&base.tech, 320).to_owned(), String::new())
        };
        seeds.push(BoundarySeed {
            source_kind: base.source_kind,
            level: base.level,
            canonical: base.canonical,
            plain,
            trigger,
            tech: base.tech,
        });
    }

    for (p_idx, (plain, trigger)) in plain_lines.into_iter().enumerate() {
        if !used_plain[p_idx] {
            seeds.push(BoundarySeed {
                source_kind: "hub",
                level: "amber",
                canonical: plain.clone(),
                tech: plain.clone(),
                plain,
                trigger,
            });
        }
    }

    let mut prepared = Vec::with_capacity(seeds.len());
    for seed in seeds {
        if seed.plain.trim().is_empty() || seed.tech.trim().is_empty() {
            continue;
        }
        if is_forgotten_for_wiki(db, s, &seed.plain)?
            || is_forgotten_for_wiki(db, s, &seed.trigger)?
            || is_forgotten_for_wiki(db, s, &seed.tech)?
            || is_forgotten_for_wiki(db, s, &seed.canonical)?
        {
            continue;
        }
        let plain_clean = clip(&clean_text(db, s, seed.plain.trim())?, 320)
            .trim()
            .to_owned();
        let tech_clean = clean_text(db, s, seed.tech.trim())?.trim().to_owned();
        if plain_clean.is_empty() || tech_clean.is_empty() {
            continue;
        }
        let trigger_clean = if seed.trigger.trim().is_empty() {
            String::new()
        } else {
            clip(&clean_text(db, s, seed.trigger.trim())?, 240)
                .trim()
                .to_owned()
        };
        let bid = boundary_id(seed.source_kind, &seed.canonical);
        prepared.push((
            bid,
            seed.level,
            plain_clean,
            trigger_clean,
            tech_clean,
            seed.source_kind,
        ));
    }

    let now = db
        .db
        .query_row(
            "SELECT updated_at_ms FROM companion_wiki_cursor WHERE project_key=?1",
            [k],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .filter(|&ts| ts > 0)
        .unwrap_or_else(now_epoch_ms);
    let tx = db
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let upsert_sql = "INSERT INTO companion_wiki_boundaries VALUES(?1,?2,?3,?4,?5,?6,?7,'pending',1,?8,?9) \
        ON CONFLICT(project_key,boundary_id) DO UPDATE SET \
        level=excluded.level,plain_text=excluded.plain_text,trigger_text=excluded.trigger_text,\
        tech_text=excluded.tech_text,source_kind=excluded.source_kind,revision=revision+1,\
        updated_at_ms=excluded.updated_at_ms \
        WHERE companion_wiki_boundaries.status='pending' \
        AND (companion_wiki_boundaries.plain_text<>excluded.plain_text \
          OR companion_wiki_boundaries.trigger_text<>excluded.trigger_text \
          OR companion_wiki_boundaries.tech_text<>excluded.tech_text)";
    for (bid, level, plain, trigger, tech, source_kind) in prepared {
        if is_forgotten_for_wiki_conn(&tx, s, &plain)?
            || is_forgotten_for_wiki_conn(&tx, s, &trigger)?
            || is_forgotten_for_wiki_conn(&tx, s, &tech)?
        {
            continue;
        }
        tx.execute(
            upsert_sql,
            params![k, bid, level, plain, trigger, tech, source_kind, now, now],
        )?;
    }
    tx.commit()?;
    Ok(())
}

struct RawBoundaryRow {
    boundary_id: String,
    level: String,
    plain_text: String,
    trigger_text: String,
    tech_text: String,
    source_kind: String,
    status: String,
    updated_at_ms: i64,
}

pub(crate) fn list_boundaries(db: &mut Store, s: &ScopeKey, k: &str) -> Result<Vec<Value>> {
    let rows: Vec<RawBoundaryRow> = {
        let mut stmt = db.db.prepare(
            "SELECT boundary_id, level, plain_text, trigger_text, tech_text, source_kind, status, updated_at_ms \
             FROM companion_wiki_boundaries WHERE project_key=?1 \
             ORDER BY updated_at_ms DESC, boundary_id ASC",
        )?;
        stmt.query_map([k], |r| {
            Ok(RawBoundaryRow {
                boundary_id: r.get(0)?,
                level: r.get(1)?,
                plain_text: r.get(2)?,
                trigger_text: r.get(3)?,
                tech_text: r.get(4)?,
                source_kind: r.get(5)?,
                status: r.get(6)?,
                updated_at_ms: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if is_forgotten_for_wiki(db, s, &row.plain_text)?
            || is_forgotten_for_wiki(db, s, &row.trigger_text)?
            || is_forgotten_for_wiki(db, s, &row.tech_text)?
        {
            continue;
        }
        let plain_clean = clean_text(db, s, &row.plain_text)?;
        if plain_clean.trim().is_empty() {
            continue;
        }
        let trigger_clean = if row.trigger_text.is_empty() {
            String::new()
        } else {
            clean_text(db, s, &row.trigger_text)?
        };
        let tech_clean = clean_text(db, s, &row.tech_text)?;
        out.push(json!({
            "boundaryId": row.boundary_id,
            "level": row.level,
            "plainText": plain_clean,
            "triggerText": trigger_clean,
            "techText": tech_clean,
            "sourceKind": row.source_kind,
            "status": row.status,
            "updatedAtMs": row.updated_at_ms,
        }));
    }
    Ok(out)
}

pub(crate) fn active_custom_boundary_items(
    db: &mut Store,
    s: &ScopeKey,
    k: &str,
) -> Result<Vec<String>> {
    let raw_rows: Vec<(String, String)> = {
        let mut stmt = db.db.prepare(
            "SELECT plain_text, trigger_text FROM companion_wiki_boundaries \
             WHERE project_key=?1 AND source_kind='custom' AND status<>'obsolete' \
             ORDER BY created_at_ms ASC, boundary_id ASC",
        )?;
        stmt.query_map([k], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut items = Vec::new();
    for (plain_raw, trigger_raw) in raw_rows {
        if is_forgotten_for_wiki(db, s, &plain_raw)? || is_forgotten_for_wiki(db, s, &trigger_raw)?
        {
            continue;
        }
        let plain = clean_text(db, s, &plain_raw)?;
        if plain.trim().is_empty() {
            continue;
        }
        let trigger = if trigger_raw.trim().is_empty() {
            String::new()
        } else {
            clean_text(db, s, &trigger_raw)?
        };
        let item = if trigger.trim().is_empty() {
            format!("老板自定：{}", plain.trim())
        } else {
            format!("老板自定：{}（{}）", plain.trim(), trigger.trim())
        };
        if !items.contains(&item) {
            items.push(item);
        }
    }
    Ok(items)
}

pub(crate) fn active_custom_boundary_lines(
    db: &mut Store,
    s: &ScopeKey,
    k: &str,
) -> Result<Vec<String>> {
    Ok(active_custom_boundary_items(db, s, k)?
        .into_iter()
        .map(|item| format!("- {item}"))
        .collect())
}

pub(crate) fn obsolete_custom_boundary_texts(db: &Store, k: &str) -> Result<Vec<String>> {
    let mut stmt = db.db.prepare(
        "SELECT plain_text FROM companion_wiki_boundaries \
         WHERE project_key=?1 AND source_kind='custom' AND status='obsolete'",
    )?;
    let rows = stmt
        .query_map([k], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(crate) fn rewrite_custom_boundaries_section(
    existing_body: &str,
    active_lines: &[String],
) -> String {
    let mut kept_lines: Vec<&str> = Vec::new();
    let mut in_custom_section = false;
    for line in existing_body.lines() {
        let trimmed = line.trim();
        if trimmed == CUSTOM_BOUNDARIES_HEADER {
            in_custom_section = true;
            continue;
        }
        if in_custom_section {
            if trimmed.starts_with('#') {
                in_custom_section = false;
            } else {
                continue;
            }
        }
        let bullet_body = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .map(str::trim);
        if bullet_body.is_some_and(|b| b.starts_with("老板自定：")) {
            continue;
        }
        kept_lines.push(line);
    }
    while kept_lines.last().is_some_and(|l| l.trim().is_empty()) {
        kept_lines.pop();
    }
    let base = if kept_lines.is_empty() {
        if active_lines.is_empty() {
            String::new()
        } else {
            format!("# {}", PAGES[3].1)
        }
    } else {
        kept_lines.join("\n")
    };
    if active_lines.is_empty() {
        return if base.is_empty() {
            String::new()
        } else {
            format!("{base}\n")
        };
    }
    let suffix = format!(
        "\n{CUSTOM_BOUNDARIES_HEADER}\n{}\n",
        active_lines.join("\n")
    );
    let combined = format!("{base}{suffix}");
    if combined.len() <= MAX_SECTION_BYTES {
        return combined;
    }
    let bounded_suffix = clip(&suffix, MAX_SECTION_BYTES);
    let prefix_budget = MAX_SECTION_BYTES.saturating_sub(bounded_suffix.len());
    format!("{}{}", clip(&base, prefix_budget), bounded_suffix)
}

pub(crate) fn sync_custom_boundaries_section(
    db: &mut Store,
    s: &ScopeKey,
    hub: &Path,
) -> Result<()> {
    let (k, dir) = export_location(hub, s)?;
    let now = now_epoch_ms();
    let active_lines = active_custom_boundary_lines(db, s, &k)?;
    let boundaries_title = PAGES[3].1;

    let wrote_docs = {
        let tx = db
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = read_doc_body_conn(&tx, &k, "boundaries")?;
        if existing.trim().is_empty() && active_lines.is_empty() {
            false
        } else {
            let rebuilt = clip(
                &rewrite_custom_boundaries_section(&existing, &active_lines),
                MAX_SECTION_BYTES,
            )
            .to_owned();
            let upsert = "INSERT INTO companion_wiki_docs VALUES(?1,?2,?3,?4,1,?5) \
                ON CONFLICT(project_key,slug) DO UPDATE SET body_md=excluded.body_md, \
                revision=revision+1, updated_at_ms=excluded.updated_at_ms \
                WHERE body_md<>excluded.body_md";
            tx.execute(
                upsert,
                params![k, "boundaries", boundaries_title, rebuilt, now],
            )?;

            if !read_doc_body_conn(&tx, &k, "index")?.is_empty() {
                let req_body = read_doc_body_conn(&tx, &k, "requirements")?;
                let ov_body = read_doc_body_conn(&tx, &k, "overview")?;
                let prog_body = read_doc_body_conn(&tx, &k, "progress")?;
                let log_body = read_doc_body_conn(&tx, &k, "log")?;
                let doc_refs = [
                    (PAGES[1].0, PAGES[1].1, req_body.as_str()),
                    (PAGES[2].0, PAGES[2].1, ov_body.as_str()),
                    (PAGES[3].0, PAGES[3].1, rebuilt.as_str()),
                    (PAGES[4].0, PAGES[4].1, prog_body.as_str()),
                    (PAGES[5].0, PAGES[5].1, log_body.as_str()),
                ];
                let index = build_index(&tx, &k, &doc_refs)?;
                tx.execute(upsert, params![k, PAGES[0].0, PAGES[0].1, index, now])?;
            }
            tx.commit()?;
            true
        }
    };

    if wrote_docs && dir.is_dir() {
        let _disk_guard = disk_sync_lock()?;
        if let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(&dir) {
            for slug in ["boundaries", "index"] {
                let raw = read_doc_body(db, &k, slug)?;
                if slug == "index" && raw.is_empty() {
                    continue;
                }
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

pub(crate) fn boundary_set(db: &mut Store, s: &ScopeKey, hub: &Path, p: &Value) -> Result<Value> {
    let op = p["op"].as_str().ok_or(Error::Invalid)?;
    let (k, _) = export_location(hub, s)?;
    let now = now_epoch_ms();

    let target_bid = match op {
        "confirm" => {
            let bid = p["boundaryId"]
                .as_str()
                .filter(|id| (1..=128).contains(&id.chars().count()))
                .ok_or(Error::Invalid)?;
            let tx = db
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE companion_wiki_boundaries \
                 SET status='confirmed', revision=revision+1, updated_at_ms=?1 \
                 WHERE project_key=?2 AND boundary_id=?3",
                params![now, k, bid],
            )?;
            if changed == 0 {
                return Err(Error::Invalid);
            }
            tx.commit()?;
            bid.to_owned()
        }
        "obsolete" => {
            let bid = p["boundaryId"]
                .as_str()
                .filter(|id| (1..=128).contains(&id.chars().count()))
                .ok_or(Error::Invalid)?;
            let tx = db
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: Option<String> = tx
                .query_row(
                    "SELECT status FROM companion_wiki_boundaries WHERE project_key=?1 AND boundary_id=?2",
                    params![k, bid],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(cur_status) = current else {
                return Err(Error::Invalid);
            };
            let next_status = if cur_status == "obsolete" {
                "pending"
            } else {
                "obsolete"
            };
            tx.execute(
                "UPDATE companion_wiki_boundaries \
                 SET status=?1, revision=revision+1, updated_at_ms=?2 \
                 WHERE project_key=?3 AND boundary_id=?4",
                params![next_status, now, k, bid],
            )?;
            tx.commit()?;
            bid.to_owned()
        }
        "customAdd" => {
            let plain_raw = p["plainText"].as_str().ok_or(Error::Invalid)?.trim();
            let plain_len = plain_raw.chars().count();
            if !(1..=240).contains(&plain_len) {
                return Err(Error::Invalid);
            }
            let trigger_raw = match p.get("triggerText") {
                None | Some(Value::Null) => "",
                Some(v) => v.as_str().ok_or(Error::Invalid)?.trim(),
            };
            if trigger_raw.chars().count() > 240 {
                return Err(Error::Invalid);
            }
            let level = match p.get("level") {
                None | Some(Value::Null) => "red",
                Some(v) => match v.as_str() {
                    Some("red") => "red",
                    Some("amber") => "amber",
                    _ => return Err(Error::Invalid),
                },
            };

            let plain_masked = db.session(s)?.clean(plain_raw)?;
            let plain_clean = clean_text(db, s, &plain_masked)?
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if plain_clean.is_empty() {
                return Err(Error::Invalid);
            }

            let trigger_clean = if trigger_raw.is_empty() {
                String::new()
            } else {
                let trig_masked = db.session(s)?.clean(trigger_raw)?;
                let trig_cleaned = clean_text(db, s, &trig_masked)?
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if trig_cleaned.is_empty() {
                    return Err(Error::Invalid);
                }
                trig_cleaned
            };

            let canonical = format!("custom\0{plain_clean}\0{trigger_clean}");
            let bid = boundary_id("custom", &canonical);

            let tx = db
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            if is_forgotten_for_wiki_conn(&tx, s, &plain_clean)?
                || (!trigger_clean.is_empty()
                    && is_forgotten_for_wiki_conn(&tx, s, &trigger_clean)?)
            {
                return Err(Error::Invalid);
            }
            tx.execute(
                "INSERT INTO companion_wiki_boundaries \
                 VALUES(?1,?2,?3,?4,?5,?6,'custom','confirmed',1,?7,?7) \
                 ON CONFLICT(project_key,boundary_id) DO UPDATE SET \
                 level=excluded.level, \
                 plain_text=excluded.plain_text, \
                 trigger_text=excluded.trigger_text, \
                 tech_text=excluded.tech_text, \
                 status='confirmed', \
                 revision=revision+1, \
                 updated_at_ms=excluded.updated_at_ms",
                params![k, bid, level, plain_clean, trigger_clean, plain_clean, now],
            )?;
            tx.commit()?;
            bid
        }
        _ => return Err(Error::Invalid),
    };

    sync_custom_boundaries_section(db, s, hub)?;

    let boundaries = list_boundaries(db, s, &k)?;
    let boundary = boundaries
        .iter()
        .find(|item| item["boundaryId"].as_str() == Some(&target_bid))
        .cloned()
        .ok_or(Error::Invalid)?;
    Ok(json!({
        "ok": true,
        "boundary": boundary,
        "boundaries": boundaries,
    }))
}

fn clean_text_in_tx(
    tx: &rusqlite::Connection,
    sessions: &mut std::collections::HashMap<String, SessionVault>,
    canon: &str,
    s: &ScopeKey,
    text: &str,
) -> Result<String> {
    {
        let vaults: Vec<&SessionVault> = sessions.values().collect();
        if is_forgotten_in_project_with_vaults(tx, s, text, &vaults)? {
            return Ok(String::new());
        }
    }
    let vault = sessions.get_mut(canon).ok_or(Error::Invalid)?;
    match vault.redact(text) {
        RedactionOutcome::Masked { text, kinds } if kinds.is_empty() => Ok(text),
        _ => Ok(String::new()),
    }
}

#[allow(clippy::too_many_arguments, reason = "single-tx atomic boundary write")]
pub(crate) fn boundary_custom_add_in_tx(
    tx: &rusqlite::Connection,
    config: &Config,
    sessions: &mut std::collections::HashMap<String, SessionVault>,
    s: &ScopeKey,
    plain_raw: &str,
    trigger_raw: Option<&str>,
    level_raw: Option<&str>,
    now: i64,
) -> Result<Value> {
    let k = key(s)?;
    let canon = s.canonical()?;
    let plain_trimmed = plain_raw.trim();
    let plain_len = plain_trimmed.chars().count();
    if !(1..=240).contains(&plain_len) {
        return Err(Error::Invalid);
    }
    let trig_trimmed = trigger_raw.unwrap_or("").trim();
    if trig_trimmed.chars().count() > 240 {
        return Err(Error::Invalid);
    }
    let level = match level_raw {
        None => "red",
        Some("red") => "red",
        Some("amber") => "amber",
        Some(_) => return Err(Error::Invalid),
    };

    if !sessions.contains_key(&canon) {
        sessions.insert(canon.clone(), SessionVault::new(config.clone())?);
    }
    if sessions.get(&canon).is_some_and(|v| {
        v.sensitive_id(plain_trimmed) || (!trig_trimmed.is_empty() && v.sensitive_id(trig_trimmed))
    }) {
        return Err(Error::Blocked);
    }
    {
        let vaults: Vec<&SessionVault> = sessions.values().collect();
        if is_forgotten_in_project_with_vaults(tx, s, plain_trimmed, &vaults)?
            || (!trig_trimmed.is_empty()
                && is_forgotten_in_project_with_vaults(tx, s, trig_trimmed, &vaults)?)
        {
            return Err(Error::Invalid);
        }
    }

    let plain_masked = sessions
        .get_mut(&canon)
        .ok_or(Error::Invalid)?
        .clean(plain_trimmed)?;
    let plain_clean = clean_text_in_tx(tx, sessions, &canon, s, &plain_masked)?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if plain_clean.is_empty() {
        return Err(Error::Invalid);
    }

    let trigger_clean = if trig_trimmed.is_empty() {
        String::new()
    } else {
        let trig_masked = sessions
            .get_mut(&canon)
            .ok_or(Error::Invalid)?
            .clean(trig_trimmed)?;
        let trig_cleaned = clean_text_in_tx(tx, sessions, &canon, s, &trig_masked)?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if trig_cleaned.is_empty() {
            return Err(Error::Invalid);
        }
        trig_cleaned
    };

    {
        let vaults: Vec<&SessionVault> = sessions.values().collect();
        if is_forgotten_in_project_with_vaults(tx, s, &plain_clean, &vaults)?
            || (!trigger_clean.is_empty()
                && is_forgotten_in_project_with_vaults(tx, s, &trigger_clean, &vaults)?)
        {
            return Err(Error::Invalid);
        }
    }

    let canonical = format!("custom\0{plain_clean}\0{trigger_clean}");
    let bid = boundary_id("custom", &canonical);

    tx.execute(
        "INSERT INTO companion_wiki_boundaries \
         VALUES(?1,?2,?3,?4,?5,?6,'custom','confirmed',1,?7,?7) \
         ON CONFLICT(project_key,boundary_id) DO UPDATE SET \
         level=excluded.level, \
         plain_text=excluded.plain_text, \
         trigger_text=excluded.trigger_text, \
         tech_text=excluded.tech_text, \
         status='confirmed', \
         revision=revision+1, \
         updated_at_ms=excluded.updated_at_ms",
        params![k, bid, level, plain_clean, trigger_clean, plain_clean, now],
    )?;

    Ok(json!({
        "boundaryId": bid,
        "level": level,
        "plainText": plain_clean,
        "triggerText": trigger_clean,
        "techText": plain_clean,
        "sourceKind": "custom",
        "status": "confirmed",
        "updatedAtMs": now,
    }))
}

pub(crate) fn insert_custom_boundary(
    db: &mut Store,
    s: &ScopeKey,
    hub: Option<&Path>,
    plain_raw: &str,
    trigger_raw: Option<&str>,
    level_raw: Option<&str>,
) -> Result<Value> {
    let k = key(s)?;
    let now = now_epoch_ms();
    let inserted = {
        let tx = db
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let val = boundary_custom_add_in_tx(
            &tx,
            &db.config,
            &mut db.sessions,
            s,
            plain_raw,
            trigger_raw,
            level_raw,
            now,
        )?;
        tx.commit()?;
        val
    };
    let bid = inserted["boundaryId"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    if let Some(hub_path) = hub {
        sync_custom_boundaries_section(db, s, hub_path)?;
    }

    let boundaries = list_boundaries(db, s, &k)?;
    boundaries
        .into_iter()
        .find(|item| item["boundaryId"].as_str() == Some(&bid))
        .ok_or(Error::Invalid)
}

impl Store {
    pub fn boundary_custom_add(
        &mut self,
        scope: &ScopeKey,
        hub: Option<&Path>,
        plain_text: &str,
        trigger_text: Option<&str>,
        level: Option<&str>,
    ) -> Result<Value> {
        insert_custom_boundary(self, scope, hub, plain_text, trigger_text, level)
    }

    pub fn list_wiki_boundaries(&mut self, scope: &ScopeKey) -> Result<Vec<Value>> {
        let k = key(scope)?;
        list_boundaries(self, scope, &k)
    }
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
        let requirements_body = rendered
            .iter()
            .find(|(slug, ..)| *slug == "requirements")
            .map_or("", |(_, _, body, ..)| body.as_str());
        let overview_body = rendered
            .iter()
            .find(|(slug, ..)| *slug == "overview")
            .map_or("", |(_, _, body, ..)| body.as_str());
        let boundaries_body = rendered
            .iter()
            .find(|(slug, ..)| *slug == "boundaries")
            .map_or("", |(_, _, body, ..)| body.as_str());
        let progress_body = rendered
            .iter()
            .find(|(slug, ..)| *slug == "progress")
            .map_or("", |(_, _, body, ..)| body.as_str());
        sync_boundaries(db, s, view.project_key, &safe_refs, boundaries_body)?;
        let boundaries = list_boundaries(db, s, view.project_key)?;
        let project_scan = build_project_scan(
            db,
            s,
            ProjectScanCtx {
                project_key: view.project_key,
                hub: view.hub,
                root: view.root,
                state: view.state,
                overview_body,
            },
        )?;
        let raw_branch = view
            .root
            .and_then(|r| {
                workspace::Workspace::local(s, r, view.hub, view.state.unwrap_or(Path::new("")))
            })
            .and_then(|w| w.summary().branch)
            .unwrap_or_else(|| "未知".to_owned());
        let branch = clean_text(db, s, &raw_branch)?;
        let stored_graph = read_doc_body(db, view.project_key, wiki_graph::GRAPH_SLUG)?;
        let architecture_graph = match wiki_graph::sanitize_stored_graph(db, s, &stored_graph)? {
            Some(graph) => graph,
            None => wiki_graph::derive_architecture_graph(
                db,
                s,
                &project_scan,
                &boundaries,
                overview_body,
                requirements_body,
            )?,
        };
        let stored_handoff = read_doc_body(db, view.project_key, wiki_graph::HANDOFF_SLUG)?;
        let handoff_brief = match wiki_graph::sanitize_stored_handoff(db, s, &stored_handoff)? {
            Some(brief) => brief,
            None => wiki_graph::derive_handoff_brief(
                db,
                s,
                &project_scan,
                &boundaries,
                &architecture_graph,
                requirements_body,
                progress_body,
                &branch,
            )?,
        };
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
            "projectScan": project_scan,
            "boundaries": boundaries,
            "architectureGraph": architecture_graph,
            "handoffBrief": handoff_brief,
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
                    hub,
                    root,
                    state,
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
                    hub,
                    root,
                    state,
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
        let custom_lines = active_custom_boundary_lines(db, s, &k)?;
        let base_boundaries = format!(
            "# 红线与边界\n### [小人锁定] 跨会话硬红线与约定\n{}\n### [T3 Memory 只读] 项目已核实边界\n{hub_bullets}",
            clip(&rule_bullets, 3000),
        );
        let boundaries = if custom_lines.is_empty() {
            base_boundaries
        } else {
            rewrite_custom_boundaries_section(&base_boundaries, &custom_lines)
        };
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
                    hub,
                    root,
                    state,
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
                    hub,
                    root,
                    state,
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
                hub,
                root,
                state,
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
    if let Some(ref graph_json) = input.compiled.architecture_graph_json {
        tx.execute(
            upsert,
            params![
                k,
                wiki_graph::GRAPH_SLUG,
                wiki_graph::GRAPH_TITLE,
                graph_json,
                now
            ],
        )?;
    } else {
        tx.execute(
            "DELETE FROM companion_wiki_docs WHERE project_key=?1 AND slug=?2",
            params![k, wiki_graph::GRAPH_SLUG],
        )?;
    }
    if let Some(ref handoff_json) = input.compiled.handoff_brief_json {
        tx.execute(
            upsert,
            params![
                k,
                wiki_graph::HANDOFF_SLUG,
                wiki_graph::HANDOFF_TITLE,
                handoff_json,
                now
            ],
        )?;
    } else {
        tx.execute(
            "DELETE FROM companion_wiki_docs WHERE project_key=?1 AND slug=?2",
            params![k, wiki_graph::HANDOFF_SLUG],
        )?;
    }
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
            hub: input.hub,
            root: input.root,
            state: input.state,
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
pub(crate) fn scrub_forgotten(db: &mut Store, s: &ScopeKey, hub: &Path) -> Result<Vec<String>> {
    let (k, dir) = export_location(hub, s)?;
    let scope_key = s.canonical()?;
    let now = now_epoch_ms();
    db.session(s)?;

    let (had_docs, scrubbed_boundary_ids) = {
        let vault = db.sessions.get_mut(&scope_key).ok_or(Error::Invalid)?;
        let tx = db
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let docs_exist = has_docs_conn(&tx, &k)?;

        let mut updates = Vec::new();
        let mut private_deletes = Vec::new();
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
        let raw_graph = read_doc_body_conn(&tx, &k, wiki_graph::GRAPH_SLUG)?;
        if !raw_graph.is_empty() {
            match wiki_graph::scrub_stored_graph_conn(&tx, vault, s, &raw_graph)? {
                Some(cleaned) if cleaned != raw_graph => {
                    updates.push((wiki_graph::GRAPH_SLUG, cleaned));
                }
                Some(_) => {}
                None => private_deletes.push(wiki_graph::GRAPH_SLUG),
            }
        }
        let raw_handoff = read_doc_body_conn(&tx, &k, wiki_graph::HANDOFF_SLUG)?;
        if !raw_handoff.is_empty() {
            match wiki_graph::scrub_stored_handoff_conn(&tx, vault, s, &raw_handoff)? {
                Some(cleaned) if cleaned != raw_handoff => {
                    updates.push((wiki_graph::HANDOFF_SLUG, cleaned));
                }
                Some(_) => {}
                None => private_deletes.push(wiki_graph::HANDOFF_SLUG),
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

        // Scan ALL worktrees in this project's companion.sqlite so forgetting a
        // project-level term removes matching boundaries across every worktree
        // and reports their IDs for Vault A mirror retirement.
        let boundary_rows: Vec<(String, String, String, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT project_key, boundary_id, plain_text, trigger_text, tech_text \
                 FROM companion_wiki_boundaries",
            )?;
            stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut boundaries_to_delete: Vec<(String, String)> = Vec::new();
        let mut scrubbed_ids: Vec<String> = Vec::new();
        for (pk, bid, plain, trigger, tech) in boundary_rows {
            if is_forgotten_for_wiki_conn(&tx, s, &plain)?
                || is_forgotten_for_wiki_conn(&tx, s, &trigger)?
                || is_forgotten_for_wiki_conn(&tx, s, &tech)?
            {
                if !scrubbed_ids.contains(&bid) {
                    scrubbed_ids.push(bid.clone());
                }
                boundaries_to_delete.push((pk, bid));
            }
        }

        if docs_exist
            || !alerts_to_delete.is_empty()
            || !boundaries_to_delete.is_empty()
            || !private_deletes.is_empty()
        {
            for (slug, cleaned) in &updates {
                tx.execute(
                    "UPDATE companion_wiki_docs SET body_md=?, revision=revision+1, updated_at_ms=? WHERE project_key=? AND slug=?",
                    params![cleaned, now, k, slug],
                )?;
            }
            for slug in &private_deletes {
                tx.execute(
                    "DELETE FROM companion_wiki_docs WHERE project_key=?1 AND slug=?2",
                    params![&k, slug],
                )?;
            }
            for alert_scope in &alerts_to_delete {
                tx.execute(
                    "DELETE FROM companion_risk_alerts WHERE scope_key=?",
                    params![alert_scope],
                )?;
            }
            for (pk, bid) in &boundaries_to_delete {
                tx.execute(
                    "DELETE FROM companion_wiki_boundaries WHERE project_key=?1 AND boundary_id=?2",
                    params![pk, bid],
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
        (docs_exist, scrubbed_ids)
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
    Ok(scrubbed_boundary_ids)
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
                hub: &root,
                root: None,
                state: None,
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
