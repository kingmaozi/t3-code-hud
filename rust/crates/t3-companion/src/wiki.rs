//! Private project snapshots. SQLite is authoritative; Markdown is a repairable export.
use crate::{
    store::v3::{Session, card, is_forgotten},
    *,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use t3_core::{SafePathGuard, sha256_hex};
use t3_memory::time::{format_epoch_ms_iso, now_epoch_ms};

const PAGES: [(&str, &str); 5] = [
    ("index", "总目录地图"),
    ("overview", "概览与目标"),
    ("boundaries", "红线与边界"),
    ("progress", "当前进度与待办"),
    ("log", "项目日志"),
];
fn clip(s: &str, n: usize) -> &str {
    &s[..s.floor_char_boundary(n.min(s.len()))]
}
fn clean(db: &mut Store, s: &ScopeKey, text: &str) -> Result<String> {
    // The shard is shared by threads. A different thread must not republish
    // a strategy item or Hub reference forgotten by the original thread.
    if is_forgotten(&db.db, s, text)? || db.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM forgotten_rules WHERE json_extract(scope_key,'$[1]')=? AND instr(?,term)>0)",
        params![s.project_id,text],|r|r.get::<_,bool>(0))? {
        return Ok(String::new());
    }
    match db.session(s)?.redact(text) {
        RedactionOutcome::Masked { text, kinds } if kinds.is_empty() => Ok(text),
        _ => Ok(String::new()),
    }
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
fn body(db: &Store, k: &str, slug: &str) -> Result<String> {
    Ok(db
        .db
        .query_row(
            "SELECT body_md FROM companion_wiki_docs WHERE project_key=? AND slug=?",
            [k, slug],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}
pub fn hot(db: &mut Store, s: &ScopeKey) -> Result<String> {
    let k = key(s)?;
    let mut out = String::new();
    for slug in ["index", "boundaries"] {
        let raw = body(db, &k, slug)?;
        let safe = clean(db, s, &raw)?;
        out.push_str(&safe);
    }
    Ok(out.chars().take(2400).collect())
}
pub(crate) fn alert(db: &mut Store, s: &ScopeKey) -> Result<Value> {
    let Some(mut value)=db.db.query_row("SELECT sequence,fingerprint,boundary_summary,question,options_json,created_at_ms FROM companion_risk_alerts WHERE scope_key=? AND dismissed=0",[s.canonical()?],|r|Ok(json!({"sequence":r.get::<_,i64>(0)?,"fingerprint":r.get::<_,String>(1)?,"boundarySummary":r.get::<_,String>(2)?,"question":r.get::<_,String>(3)?,"options":r.get::<_,String>(4)?,"createdAtMs":r.get::<_,i64>(5)?}))).optional()? else{return Ok(Value::Null)};
    value["options"] = serde_json::from_str(value["options"].as_str().ok_or(Error::Invalid)?)?;
    if clean(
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
    let n=tx.execute("UPDATE companion_risk_alerts SET dismissed=1 WHERE scope_key=?1 AND dismissed=0 AND (?2 IS NULL OR sequence=?2) AND (?3 IS NULL OR fingerprint=?3)",params![s.canonical()?,seq,fp])?;
    tx.commit()?;
    Ok(json!({"dismissed":n==1}))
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
    let text = clean(db, s, raw)?;
    if !text.trim().is_empty() && !list.contains(&text) {
        list.push(text)
    }
    Ok(())
}
fn log_entry(old: &str, now: i64, changed: &[&str]) -> String {
    let mut lines: Vec<_> = old
        .lines()
        .filter(|l| l.starts_with("- "))
        .map(String::from)
        .collect();
    lines.push(format!(
        "- {} 更新了{}",
        format_epoch_ms_iso(now),
        changed.join("、")
    ));
    let mut bytes = "# 项目日志\n".len();
    let count = lines
        .iter()
        .rev()
        .take_while(|v| {
            bytes += v.len() + 1;
            bytes <= 16384
        })
        .count();
    format!("# 项目日志\n{}\n", lines[lines.len() - count..].join("\n"))
}
pub(crate) fn refresh(
    db: &mut Store,
    s: &ScopeKey,
    hub: &Path,
    root: Option<&Path>,
    state: Option<&Path>,
) -> Result<Value> {
    let (k, dir) = export_location(hub, s)?;
    let scope = s.canonical()?;
    let ws =
        root.and_then(|r| workspace::Workspace::local(s, r, hub, state.unwrap_or(Path::new(""))));
    let (available, mut refs) = ws
        .as_ref()
        .map(|w| memory::hub_refs(w.root(), hub))
        .unwrap_or_default();
    let mut safe_refs = vec![];
    for item in refs.drain(..) {
        if !clean(db, s, &serde_json::to_string(&item)?)?.is_empty() {
            safe_refs.push(item)
        }
    }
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
    let mut work = vec![];
    for (field, title) in [
        ("goal", "目标"),
        ("decisions", "决策"),
        ("constraints", "限制"),
        ("openQuestion", "待确认"),
        ("nextStep", "下一步"),
    ] {
        if let Some(raw) = session.working[field].as_str() {
            let t = clean(db, s, raw)?;
            if !t.is_empty() {
                work.push(format!("{title} · {t}"))
            }
        }
    }
    let summary = ws.as_ref().map(|w| w.summary()).unwrap_or_default();
    let branch = clean(db, s, summary.branch.as_deref().unwrap_or("未知"))?;
    let files = ws
        .as_ref()
        .and_then(|w| workspace::list_project_dir(w.root(), "", 32).ok())
        .unwrap_or_default();
    let layout = clean(db, s, &files.join("、"))?;
    let overview = format!(
        "# 概览与目标\n### 项目结构\n1. 工作区\n   - 分支 {branch}\n   - 顶层 {layout}\n### 策略目标\n{}",
        bullets(&goals)
    );
    let summaries: Vec<_> = safe_refs.iter().map(|r| r.summary.clone()).collect();
    let boundaries = format!(
        "# 红线与边界\n### [小人锁定] 跨会话硬红线与约定\n{}\n### [T3 Memory 只读] 项目已核实边界\n{}",
        clip(&bullets(&rules), 3000),
        bullets(&summaries)
    );
    rules.extend(summaries);
    let seq: i64 = db
        .db
        .query_row(
            "SELECT sequence FROM sync_cursors WHERE scope_key=?",
            [&scope],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let latest:String=db.db.query_row(
        "SELECT CASE WHEN m.actor='MainAssistant' AND m.streaming_state=0 THEN m.redacted_text ELSE '' END
         FROM companion_messages m WHERE m.scope_key=? AND m.deleted=0 ORDER BY m.created_at_ms DESC,m.seq DESC LIMIT 1",
        [&scope],|r|r.get(0)).optional()?.unwrap_or_default();
    let mut message = clean(db, s, &latest)?;
    if !message.is_empty() {
        let summary:Option<String>=db.db.query_row(
            "SELECT summary_text FROM summary_nodes WHERE scope_key=?1 AND status='active'
             AND msg_seq_end=(SELECT MAX(seq) FROM companion_messages WHERE scope_key=?1 AND deleted=0)
             ORDER BY level LIMIT 1",[&scope],|r|r.get(0)).optional()?;
        if let Some(raw) = summary {
            let text = clean(db, s, &raw)?;
            if !text.is_empty() && text != message {
                message.push('\n');
                message.push_str(&text)
            }
        }
    }
    let progress = format!(
        "# 当前进度与待办\n### 工作状态\n{}\n### 最近会话\n- Git 脏文件 {} 个\n- {}",
        clip(&bullets(&work), 3900),
        summary.dirty_files,
        message.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    let pages = [overview, boundaries, progress].map(|v| clip(&v, 6144).to_owned());
    let hash = sha256_hex(&serde_json::to_vec(&pages)?);
    let now = now_epoch_ms();
    let mut changed = vec![];
    for ((slug, title), page) in PAGES[1..].iter().zip(&pages) {
        if body(db, &k, slug)? != *page {
            changed.push(*title)
        }
    }
    let mut log = body(db, &k, "log")?;
    let previous_hash: String = db
        .db
        .query_row(
            "SELECT content_hash FROM companion_wiki_cursor WHERE project_key=?",
            [&k],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    if previous_hash != hash && !changed.is_empty() {
        log = log_entry(&log, now, &changed)
    }
    let options = json!([
 {"id":"opt1","label":"守住现有红线","summary":"先私下探讨方案","recommended":true},
 {"id":"opt2","label":"限定范围临时放行","summary":"仅限本次并记录例外"},
 {"id":"opt3","label":"先停下来","summary":"复核现场证据"}])
    .to_string();
    let question = "刚才的操作可能碰到了边界，咱们先核实一下，再决定怎么处理？";
    let risk = conflict(&message, &rules).map(|r| r.chars().take(160).collect::<String>());
    let allowed = !clean(
        db,
        s,
        &format!("{question}{options}{}", risk.as_deref().unwrap_or_default()),
    )?
    .is_empty();
    let tx = db
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(rule) = risk.filter(|_| allowed && seq > 0) {
        let fp = sha256_hex(format!("{rule}\0{message}").as_bytes());
        tx.execute("INSERT INTO companion_risk_alerts VALUES(?1,?2,?3,?4,?5,?6,0,?7)
 ON CONFLICT(scope_key) DO UPDATE SET sequence=excluded.sequence,fingerprint=excluded.fingerprint,boundary_summary=excluded.boundary_summary,question=excluded.question,options_json=excluded.options_json,dismissed=0,created_at_ms=excluded.created_at_ms
 WHERE excluded.sequence>sequence OR (excluded.sequence=sequence AND excluded.fingerprint<>fingerprint AND dismissed=0)",params![scope,seq,fp,rule,question,options,now])?;
    }
    let upsert = "INSERT INTO companion_wiki_docs VALUES(?,?,?,?,1,?) ON CONFLICT(project_key,slug) DO UPDATE SET body_md=excluded.body_md,revision=revision+1,updated_at_ms=excluded.updated_at_ms WHERE body_md<>excluded.body_md";
    let mut index = String::from("# 总目录地图\n");
    for ((slug, title), page) in PAGES[1..].iter().zip(pages.iter().chain([&log])) {
        tx.execute(upsert, params![k, slug, title, page, now])?;
        let stamp = tx.query_row(
            "SELECT updated_at_ms FROM companion_wiki_docs WHERE project_key=? AND slug=?",
            params![k, slug],
            |r| r.get(0),
        )?;
        let detail = page
            .lines()
            .rev()
            .find(|v| v.starts_with("- "))
            .unwrap_or_default();
        index.push_str(&format!(
            "- [{title}]({slug}.md) · {} · {}\n",
            format_epoch_ms_iso(stamp),
            clip(detail, 240)
        ));
    }
    tx.execute(
        upsert,
        params![k, "index", PAGES[0].1, clip(&index, 2048), now],
    )?;
    tx.execute("INSERT INTO companion_wiki_cursor VALUES(?,?,?,?,?) ON CONFLICT(project_key) DO UPDATE SET last_thread_id=excluded.last_thread_id,last_sequence=excluded.last_sequence,content_hash=excluded.content_hash,updated_at_ms=excluded.updated_at_ms WHERE last_thread_id<>excluded.last_thread_id OR last_sequence<>excluded.last_sequence OR content_hash<>excluded.content_hash",params![k,s.thread_id,seq,hash,now])?;
    tx.commit()?;
    let guard = SafePathGuard::open_or_create_dir_no_follow(&dir)?;
    let mut docs = vec![];
    for (slug, title) in PAGES {
        let (body,rev,stamp):(String,i64,i64)=db.db.query_row("SELECT body_md,revision,updated_at_ms FROM companion_wiki_docs WHERE project_key=? AND slug=?",params![k,slug],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        let path = format!("{slug}.md");
        if !guard
            .read_regular_limited(&path, 16384)
            .is_ok_and(|b| b == body.as_bytes())
        {
            guard.atomic_write_0600(&path, body.as_bytes())?
        }
        docs.push(
            json!({"slug":slug,"title":title,"bodyMd":body,"revision":rev,"updatedAtMs":stamp}),
        );
    }
    Ok(
        json!({"projectKey":k,"isolated":true,"wikiDir":dir,"docs":docs,"hubMemory":{"available":available,"readonly":true,"boundaryCount":safe_refs.len(),"boundaries":safe_refs},"riskAlert":alert(db,s)?}),
    )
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
