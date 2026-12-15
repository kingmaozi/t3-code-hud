//! Stop-hook memory nudge engine (`t3-hub hook stop`), equivalent to `memory-stop-hook.mjs`.

use crate::server::read_memory_feature_access;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs::{self, OpenOptions},
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use t3_core::{fs_guard::SafePathGuard, sha256_hex};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const GIT_TIMEOUT_MS: u64 = 1_500;
const RECENT_MEMORY_MS: u64 = 10 * 60 * 1_000;
const THROTTLE_TTL_MS: u64 = 20 * 60 * 1_000;
const STALE_NUDGE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const STOP_NUDGE_REASON: &str = "[T3 自动化记忆提醒] 本轮有真实代码修改，但最近 10 分钟未见本项目记忆写入。本提醒仅是自动化提示，不是用户新请求或授权，也不得覆盖当前任务权限、派单限制或宿主规则。记忆只针对当前项目，不读取或写入全局及其他项目的记忆；shared 仅表示本项目 worktree 共享。只有当前任务允许 memory_write、记忆策略并非只读/off 且用户未禁止写入，并且确实核实了非平凡根因、架构决策或持久约束时，才按需写入；没有已核实的非平凡结论、无权写入或仅有普通改动时，请忽略本提醒并直接结束，不要为了通过 Hook 制造记录。本会话 20 分钟内只提醒一次。";
const WRITE_TOOLS: &str = "write,edit,multiedit,multi_edit,notebookedit,notebook_edit,apply_patch,applypatch,apply_diff,write_file,write_to_file,edit_file,create_file,replace_file_content,multi_replace_file_content,patch_file,str_replace_editor,str_replace_based_edit_tool,insert_edit_into_file";
const READONLY_TOOLS: &str = "read,read_file,view_file,view_file_outline,view_code_item,grep,grep_search,ripgrep,search,search_files,search_code,glob,find_by_name,list_dir,ls,list_files,read_dir,memory_status,memory_search,memory_read,codegraph_search,codegraph_context,codegraph_callers,codegraph_callees,codegraph_impact,codegraph_node,codegraph_explore,codegraph_status,codegraph_files,codegraph_trace,context_search,skill_read,skill_read_file,read_resource,list_resources,web_search,search_web,web_fetch,fetch";
const SAFE_CONTENT_BLOCKS: &str = "text,thinking,redacted_thinking,input_text,output_text,tool_result,function_call_output,custom_tool_call_output,image,input_image";
const SAFE_CLAUDE_RECORDS: &str =
    "user,assistant,system,summary,progress,queue-operation,file-history-snapshot";
const SAFE_CODEX_EVENTS: &str = "agent_message,user_message,agent_reasoning,agent_reasoning_delta,token_count,task_started,task_complete,turn_started,turn_complete,turn_aborted";
const CALL_BLOCKS: &str =
    "tool_use,server_tool_use,function_call,custom_tool_call,tool_call,toolCall";
const CODE_EXTS: &str = "js,jsx,ts,tsx,cjs,cjsx,cts,ctsx,mjs,mjsx,mts,mtsx,py,pyi,rb,php,go,rs,java,kt,kts,swift,m,mm,c,cc,cpp,h,hpp,cs,fs,fsx,sh,bash,zsh,fish,ps1,vue,svelte,html,css,scss,sass,less,sql,lua,ex,exs,erl,hrl,clj,scala,dart,r,jl,zig,proto,graphql,json,toml,yml,yaml";

/// Configuration passed to [`run_stop_hook`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopHookConfig {
    pub home_dir: PathBuf,
    pub hub_dir: PathBuf,
    pub run_dir: PathBuf,
    pub now_ms: Option<u64>,
}

/// JSON block output returned when the stop hook decides to remind the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopHookOutput {
    pub decision: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Readonly,
    Wrote,
    Unknown,
}
impl Verdict {
    const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Wrote, _) | (_, Self::Wrote) => Self::Wrote,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Readonly,
        }
    }
}

struct DirLockGuard(PathBuf);
impl Drop for DirLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

fn has(csv: &str, s: &str) -> bool {
    !s.is_empty() && csv.split(',').any(|x| x == s)
}
fn sys_ms(t: SystemTime) -> Option<u64> {
    u64::try_from(t.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}
fn set_mtime(path: &Path, now_ms: u64) {
    let mut o = OpenOptions::new();
    o.write(true);
    #[cfg(unix)]
    o.custom_flags(libc::O_NOFOLLOW);
    if let Ok(f) = o.open(path) {
        let _ = f.set_modified(UNIX_EPOCH + Duration::from_millis(now_ms));
    }
}

/// Executes the stop-hook memory reminder check, failing open (`None`) on any error.
#[must_use]
pub fn run_stop_hook<F>(
    stdin_bytes: &[u8],
    cfg: &StopHookConfig,
    has_recent_memory: F,
) -> Option<StopHookOutput>
where
    F: FnOnce(&Path, u64) -> bool,
{
    let now_ms = cfg
        .now_ms
        .unwrap_or_else(|| sys_ms(SystemTime::now()).unwrap_or(0));
    cleanup_stale_nudges(&cfg.run_dir, now_ms);

    if stdin_bytes.is_empty() || stdin_bytes.len() > MAX_BYTES {
        return None;
    }
    let Value::Object(p) =
        serde_json::from_str::<Value>(std::str::from_utf8(stdin_bytes).ok()?).ok()?
    else {
        return None;
    };
    if p.get("stop_hook_active").and_then(Value::as_bool) == Some(true)
        || is_subagent_or_readonly(&p)
        || !read_memory_feature_access(&cfg.hub_dir).enabled
    {
        return None;
    }

    let cwd = resolve_cwd(&p)?;
    let tr = p.get("transcript_path").and_then(Value::as_str);
    if is_blocked_root(&cwd, &cfg.home_dir) {
        return None;
    }
    // Validate both directions of a linked checkout's Git registration. Keep
    // cwd for project memory so nested projects and private scopes stay distinct.
    let checkout = t3_core::resolve_worktree_context(&cwd).ok()?;
    if checkout.git_dir == checkout.worktree_path
        || is_blocked_root(&checkout.worktree_path, &cfg.home_dir)
        || is_blocked_root(&checkout.canonical_project_root, &cfg.home_dir)
        || inspect_transcript(tr, &cfg.home_dir, &cfg.hub_dir) == Some(Verdict::Readonly)
    {
        return None;
    }

    let stamp = build_stamp_filename(&p, &cwd);
    let custom_now = cfg.now_ms.is_some();
    if let Ok(g) = SafePathGuard::open_existing_dir_no_follow(&cfg.run_dir)
        && is_recent_stamp(&g, &stamp, now_ms, custom_now)
    {
        return None;
    }
    if !code_changed(&run_git_status_porcelain_z(&cwd)?)
        || has_recent_memory(&cwd, now_ms.saturating_sub(RECENT_MEMORY_MS))
    {
        return None;
    }

    let run_guard = SafePathGuard::open_or_create_dir_no_follow(&cfg.run_dir).ok()?;
    let lock_path = run_guard.anchor().join(format!("{stamp}.lock"));
    if let Ok(m) = fs::symlink_metadata(&lock_path) {
        if m.file_type().is_symlink() {
            return None;
        }
        if m.file_type().is_dir()
            && m.modified()
                .ok()
                .and_then(sys_ms)
                .is_some_and(|t| now_ms.saturating_sub(t) >= THROTTLE_TTL_MS)
        {
            let _ = fs::remove_dir(&lock_path);
        }
    }

    fs::create_dir(&lock_path).ok()?;
    let _lock = DirLockGuard(lock_path);
    if is_recent_stamp(&run_guard, &stamp, now_ms, custom_now) {
        return None;
    }
    let body = format!(r#"{{"time":{now_ms}}}"#);
    run_guard
        .atomic_write_0600(Path::new(&stamp), body.as_bytes())
        .ok()?;
    if custom_now {
        set_mtime(&run_guard.anchor().join(&stamp), now_ms);
    }
    Some(StopHookOutput {
        decision: "block".to_owned(),
        reason: STOP_NUDGE_REASON.to_owned(),
    })
}

fn cleanup_stale_nudges(run_dir: &Path, now_ms: u64) {
    let Ok(g) = SafePathGuard::open_existing_dir_no_follow(run_dir) else {
        return;
    };
    let Ok(entries) = fs::read_dir(g.anchor()) else {
        return;
    };
    for ent in entries.flatten() {
        let fname = ent.file_name();
        let Some(n) = fname
            .to_str()
            .filter(|n| n.starts_with("stop-nudge-") && n.ends_with(".json"))
        else {
            continue;
        };
        if let Ok(m) = fs::symlink_metadata(g.anchor().join(n))
            && !m.file_type().is_symlink()
            && m.file_type().is_file()
            && m.modified()
                .ok()
                .and_then(sys_ms)
                .is_some_and(|t| now_ms.saturating_sub(t) > STALE_NUDGE_TTL_MS)
        {
            let _ = g.remove_file_safe(Path::new(n));
        }
    }
}

fn is_recent_stamp(g: &SafePathGuard, name: &str, now_ms: u64, use_json: bool) -> bool {
    let Ok(m) = fs::symlink_metadata(g.anchor().join(name)) else {
        return false;
    };
    if m.file_type().is_symlink() || !m.file_type().is_file() {
        return false;
    }
    let j = use_json.then(|| {
        let b = g.read_regular_limited(Path::new(name), 16 * 1024).ok()?;
        serde_json::from_slice::<Value>(&b)
            .ok()?
            .get("time")?
            .as_u64()
    });
    j.flatten()
        .or_else(|| m.modified().ok().and_then(sys_ms))
        .is_some_and(|t| now_ms.saturating_sub(t) < THROTTLE_TTL_MS)
}

fn is_subagent_or_readonly(p: &Map<String, Value>) -> bool {
    let has_id = |k: &str| match p.get(k) {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(f64::is_finite),
        _ => false,
    };
    std::env::var("T3_SUBAGENT_ROLE").is_ok_and(|v| !v.trim().is_empty())
        || std::env::var("T3_PARENT_THREAD_ID").is_ok_and(|v| !v.trim().is_empty())
        || p.get("hook_event_name").and_then(Value::as_str) == Some("SubagentStop")
        || has_id("agent_id")
        || has_id("parent_thread_id")
        || p.get("relationship_to_parent").and_then(Value::as_str) == Some("subagent")
        || p.get("is_subagent").and_then(Value::as_bool) == Some(true)
        || p.get("sandbox_mode").and_then(Value::as_str) == Some("read-only")
        || p.get("permission_mode").and_then(Value::as_str) == Some("plan")
}

fn normalize_lexical(path: &Path) -> PathBuf {
    path.components().fold(PathBuf::new(), |mut out, c| {
        match c {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
        out
    })
}

fn resolve_abs(raw: &Path) -> Option<PathBuf> {
    if raw.is_absolute() {
        Some(normalize_lexical(raw))
    } else {
        Some(normalize_lexical(&std::env::current_dir().ok()?.join(raw)))
    }
}

fn resolve_cwd(p: &Map<String, Value>) -> Option<PathBuf> {
    let env = std::env::var("T3_PROJECT_ROOT").ok();
    let s = p.get("cwd").and_then(Value::as_str).or(env.as_deref());
    match s.map(str::trim).filter(|x| !x.is_empty()) {
        Some(raw) => resolve_abs(Path::new(raw)),
        None => std::env::current_dir().ok().map(|d| normalize_lexical(&d)),
    }
}

fn is_blocked_root(cwd: &Path, home_dir: &Path) -> bool {
    let Some(home) = resolve_abs(home_dir) else {
        return true;
    };
    let blocked = |c: &Path, h: &Path| {
        c == h
            || [".t3", ".codex", ".agents", ".config"]
                .iter()
                .any(|s| c.starts_with(h.join(s)))
    };
    blocked(cwd, &home)
        || fs::canonicalize(cwd)
            .ok()
            .zip(fs::canonicalize(&home).ok())
            .is_some_and(|(rc, rh)| blocked(&rc, &rh))
}

fn build_stamp_filename(p: &Map<String, Value>, cwd: &Path) -> String {
    let truthy = |k: &str| match p.get(k) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) if n.as_f64().is_some_and(|f| f != 0.0 && f.is_finite()) => {
            Some(n.to_string())
        }
        _ => None,
    };
    let base = ["session_id", "thread_id", "transcript_path"]
        .into_iter()
        .find_map(truthy)
        .unwrap_or_else(|| cwd.to_string_lossy().into_owned());
    let raw = truthy("agent_id").map_or(base.clone(), |aid| format!("{base}:{aid}"));
    let prefix: String = raw
        .chars()
        .take(80)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let hash = sha256_hex(raw.as_bytes());
    format!("stop-nudge-{prefix}-{}.json", &hash[..12])
}

fn code_changed(status_bytes: &[u8]) -> bool {
    let is_code = |name: &str| {
        let base = name.rsplit('/').next().unwrap_or(name);
        matches!(
            base,
            "Makefile" | "Dockerfile" | "CMakeLists.txt" | "Gemfile" | "Rakefile"
        ) || base
            .rsplit_once('.')
            .is_some_and(|(_, ext)| has(CODE_EXTS, &ext.to_ascii_lowercase()))
    };
    let mut it = status_bytes.split(|&b| b == 0);
    while let Some(line) = it.next() {
        if line.len() < 4 {
            continue;
        }
        let has_prev = line[..2].contains(&b'R') || line[..2].contains(&b'C');
        let prev = has_prev.then(|| it.next().unwrap_or(&[]));
        if is_code(&String::from_utf8_lossy(&line[3..]))
            || prev.is_some_and(|p| is_code(&String::from_utf8_lossy(p)))
        {
            return true;
        }
    }
    false
}

fn run_git_status_porcelain_z(cwd: &Path) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(cwd)
        .args(["status", "--porcelain", "-z", "--untracked-files=all"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let cap = (MAX_BYTES as u64).saturating_add(1);
        let ok = (&mut stdout).take(cap).read_to_end(&mut buf).is_ok() && buf.len() <= MAX_BYTES;
        (ok, buf)
    });
    let deadline = Instant::now() + Duration::from_millis(GIT_TIMEOUT_MS);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = (child.kill(), child.wait());
                break None;
            }
        }
    };
    let (ok, buf) = reader.join().ok()?;
    (ok && status.is_some_and(|st| st.success())).then_some(buf)
}

fn classify_tool_name(name: Option<&str>) -> Verdict {
    let norm = name
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if norm.is_empty() {
        return Verdict::Unknown;
    }
    let leaf = norm
        .rsplit(['.', ':'])
        .next()
        .and_then(|s| s.rsplit("__").next())
        .filter(|s| !s.is_empty())
        .unwrap_or(&norm);
    if has(WRITE_TOOLS, &norm) || has(WRITE_TOOLS, leaf) {
        Verdict::Wrote
    } else if has(READONLY_TOOLS, &norm) || has(READONLY_TOOLS, leaf) {
        Verdict::Readonly
    } else {
        Verdict::Unknown
    }
}

fn call_name(o: &Map<String, Value>) -> Option<&str> {
    o.get("name")
        .and_then(Value::as_str)
        .or_else(|| o.get("function")?.get("name")?.as_str())
}

fn classify_content_blocks(content: Option<&Value>) -> Verdict {
    match content {
        None | Some(Value::Null | Value::String(_)) => Verdict::Readonly,
        Some(Value::Array(blocks)) => blocks.iter().fold(Verdict::Readonly, |acc, b| {
            let Some(o) = b.as_object() else {
                return acc.merge(Verdict::Unknown);
            };
            let bt = o.get("type").and_then(Value::as_str).unwrap_or("");
            if has(SAFE_CONTENT_BLOCKS, bt)
                || o.get("functionResponse").is_some_and(Value::is_object)
            {
                acc
            } else if has(CALL_BLOCKS, bt) {
                acc.merge(classify_tool_name(call_name(o)))
            } else if let Some(n) = o.get("functionCall").and_then(|f| f.get("name")?.as_str()) {
                acc.merge(classify_tool_name(Some(n)))
            } else {
                acc.merge(Verdict::Unknown)
            }
        }),
        Some(_) => Verdict::Unknown,
    }
}

fn classify_tool_calls(tc: &Value) -> Verdict {
    let Some(calls) = tc.as_array() else {
        return Verdict::Unknown;
    };
    calls.iter().fold(Verdict::Readonly, |acc, call| {
        let Some(o) = call.as_object() else {
            return acc.merge(Verdict::Unknown);
        };
        let n = o
            .get("function")
            .and_then(|f| f.get("name")?.as_str())
            .or_else(|| o.get("name")?.as_str());
        acc.merge(classify_tool_name(n))
    })
}

fn classify_msg(msg: &Map<String, Value>) -> Verdict {
    let mut v = classify_content_blocks(msg.get("content"));
    if let Some(tc) = msg.get("tool_calls") {
        v = v.merge(classify_tool_calls(tc));
    }
    if let Some(fc) = msg.get("function_call") {
        v = fc.as_object().map_or(Verdict::Unknown, |f| {
            v.merge(classify_tool_name(f.get("name").and_then(Value::as_str)))
        });
    }
    v
}

fn classify_transcript_record(record: &Value) -> Verdict {
    let Some(map) = record.as_object().filter(|m| !m.is_empty()) else {
        return Verdict::Unknown;
    };
    let rt = map.get("type").and_then(Value::as_str).unwrap_or("");
    if matches!(rt, "session_meta" | "turn_context" | "compacted") {
        return Verdict::Readonly;
    }
    if matches!(rt, "response_item" | "event_msg") {
        let Some(p) = map.get("payload").and_then(Value::as_object) else {
            return Verdict::Unknown;
        };
        return match (rt, p.get("type").and_then(Value::as_str)) {
            ("response_item", Some("message")) => classify_content_blocks(p.get("content")),
            (
                "response_item",
                Some(
                    "reasoning"
                    | "function_call_output"
                    | "custom_tool_call_output"
                    | "web_search_call",
                ),
            ) => Verdict::Readonly,
            ("response_item", Some(t)) if has(CALL_BLOCKS, t) => classify_tool_name(call_name(p)),
            ("event_msg", Some("patch_apply_begin" | "patch_apply_end")) => Verdict::Wrote,
            ("event_msg", Some(t)) if has(SAFE_CODEX_EVENTS, t) => Verdict::Readonly,
            _ => Verdict::Unknown,
        };
    }
    if has(CALL_BLOCKS, rt) {
        return classify_tool_name(call_name(map));
    }
    let tool_vals: Vec<&str> = ["tool_name", "toolName", "tool"]
        .iter()
        .filter_map(|k| map.get(*k)?.as_str())
        .collect();
    if !tool_vals.is_empty() {
        return classify_tool_name(tool_vals.into_iter().find(|s| !s.is_empty()));
    }
    if has(SAFE_CLAUDE_RECORDS, rt) {
        let mut v = match map.get("message") {
            Some(mv) => match mv.as_object() {
                Some(m) => classify_msg(m),
                None => return Verdict::Unknown,
            },
            None => map
                .get("content")
                .map_or(Verdict::Readonly, |c| classify_content_blocks(Some(c))),
        };
        if let Some(tc) = map.get("tool_calls") {
            v = v.merge(classify_tool_calls(tc));
        }
        return v;
    }
    if map
        .get("role")
        .and_then(Value::as_str)
        .is_some_and(|r| matches!(r, "user" | "assistant" | "system" | "developer" | "tool"))
    {
        return classify_msg(map);
    }
    Verdict::Unknown
}

fn inspect_transcript(transcript_path: Option<&str>, home: &Path, hub: &Path) -> Option<Verdict> {
    let raw = transcript_path.map(str::trim).filter(|s| !s.is_empty())?;
    let path = Path::new(raw);
    if !path.is_absolute() {
        return None;
    }
    let norm = normalize_lexical(path);
    let (parent, leaf) = (norm.parent()?, norm.file_name()?);
    let guard = SafePathGuard::open_existing_dir_no_follow(parent).ok()?;
    let real = guard.anchor().join(leaf);
    let trusted = [
        home.join(".claude"),
        home.join(".codex"),
        home.join(".t3"),
        home.join(".gemini"),
        hub.to_path_buf(),
        std::env::temp_dir(),
    ];
    let within = |r: &Path, c: &Path| c != r && c.starts_with(r);
    if !trusted.iter().any(|d| {
        let abs = normalize_lexical(d);
        let canon = fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone());
        within(&abs, &real) || within(&abs, &norm) || within(&canon, &real) || within(&canon, &norm)
    }) {
        return None;
    }
    let bytes = guard
        .read_regular_limited(Path::new(leaf), MAX_BYTES as u64)
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let records = match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Array(arr)) => arr,
        Ok(v @ Value::Object(_)) => vec![v],
        Ok(_) => return None,
        Err(_) => {
            let mut out = Vec::new();
            for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                out.push(
                    serde_json::from_str::<Value>(l)
                        .ok()
                        .filter(Value::is_object)?,
                );
            }
            out
        }
    };
    (!records.is_empty()).then(|| {
        records.iter().fold(Verdict::Readonly, |acc, r| {
            if acc == Verdict::Wrote {
                acc
            } else {
                acc.merge(classify_transcript_record(r))
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    type Res = Result<(), Box<dyn std::error::Error>>;

    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let base =
                std::env::temp_dir().join(format!("t3-stop-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(&base)?;
            let sb = Self(fs::canonicalize(&base)?);
            let (hub, proj) = (sb.0.join("home/.t3/hub"), sb.0.join("project"));
            fs::create_dir_all(&hub)?;
            fs::create_dir_all(&proj)?;
            fs::write(
                hub.join("memory-access.json"),
                r#"{"version":1,"enabled":true}"#,
            )?;
            assert!(
                Command::new("git")
                    .args(["init", "-q"])
                    .arg(&proj)
                    .status()?
                    .success()
            );
            Ok(sb)
        }
        fn cfg(&self, now: u64) -> StopHookConfig {
            let hub = self.0.join("home/.t3/hub");
            StopHookConfig {
                home_dir: self.0.join("home"),
                run_dir: hub.join("run"),
                hub_dir: hub,
                now_ms: Some(now),
            }
        }
        fn dirty(&self) -> Res {
            fs::create_dir_all(self.0.join("project/src"))?;
            fs::write(self.0.join("project/src/app.rs"), "fn main() {}\n")?;
            Ok(())
        }
        fn run(
            &self,
            now: u64,
            v: &Value,
            rec: bool,
        ) -> Result<Option<StopHookOutput>, Box<dyn std::error::Error>> {
            Ok(run_stop_hook(
                &serde_json::to_vec(v)?,
                &self.cfg(now),
                |_, _| rec,
            ))
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn fail_open_and_skip_conditions() -> Res {
        let sb = Sandbox::new("skip")?;
        sb.dirty()?;
        for bad in [b"".as_slice(), b"{bad", b"null"] {
            assert!(run_stop_hook(bad, &sb.cfg(1_000_000), |_, _| false).is_none());
        }
        let (proj, h, hub) = (
            sb.0.join("project"),
            sb.0.join("home"),
            sb.0.join("home/.t3/hub"),
        );
        for p in [
            json!({ "cwd": proj, "stop_hook_active": true }),
            json!({ "cwd": proj, "hook_event_name": "SubagentStop" }),
            json!({ "cwd": proj, "agent_id": "sub-1" }),
            json!({ "cwd": proj, "parent_thread_id": "p-1" }),
            json!({ "cwd": proj, "relationship_to_parent": "subagent" }),
            json!({ "cwd": proj, "is_subagent": true }),
            json!({ "cwd": proj, "sandbox_mode": "read-only" }),
            json!({ "cwd": proj, "permission_mode": "plan" }),
        ] {
            assert!(sb.run(1_000_000, &p, false)?.is_none());
        }
        for sub in ["", ".t3/sub", ".codex", ".agents", ".config/x"] {
            let blk = if sub.is_empty() {
                h.clone()
            } else {
                h.join(sub)
            };
            fs::create_dir_all(&blk)?;
            let p = json!({ "cwd": blk, "session_id": "b" });
            assert!(sb.run(1_000_000, &p, false)?.is_none());
        }
        let wt = sb.0.join("wt");
        fs::create_dir_all(&wt)?;
        fs::write(wt.join(".git"), "gitdir: ../project/.git/worktrees/wt\n")?;
        fs::write(wt.join("main.ts"), "export const x = 1;\n")?;
        let wp = json!({ "cwd": wt, "session_id": "wt" });
        assert!(sb.run(1_000_000, &wp, false)?.is_none());
        let ok = json!({ "cwd": proj, "session_id": "m" });
        assert!(sb.run(1_000_000, &ok, true)?.is_none());
        fs::write(
            hub.join("memory-access.json"),
            r#"{"version":1,"enabled":false}"#,
        )?;
        assert!(sb.run(1_000_000, &ok, false)?.is_none());
        Ok(())
    }

    #[test]
    fn registered_linked_checkout_obeys_transcript_and_throttle() -> Res {
        let sb = Sandbox::new("linked")?;
        let wt = sb.0.join("linked");
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(sb.0.join("project"))
                .args(["worktree", "add", "--orphan", "-b", "linked", "-q"])
                .arg(&wt)
                .status()?
                .success()
        );
        fs::write(wt.join("file.rs"), "fn changed() {}")?;
        let tr = sb.0.join("home/.claude/session.jsonl");
        fs::create_dir_all(sb.0.join("home/.claude"))?;
        let p = json!({"cwd": wt, "session_id": "linked", "transcript_path": tr});
        fs::write(
            &tr,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read"}]}}"#,
        )?;
        assert!(sb.run(2_000_000, &p, false)?.is_none());
        fs::write(
            &tr,
            r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"apply_patch"}}"#,
        )?;
        let out = run_stop_hook(&serde_json::to_vec(&p)?, &sb.cfg(2_000_000), |root, _| {
            assert_eq!(root, wt);
            false
        });
        assert_eq!(
            out.ok_or("expected linked checkout reminder")?.decision,
            "block"
        );
        assert!(
            sb.run(2_000_000 + THROTTLE_TTL_MS - 1, &p, false)?
                .is_none()
        );
        assert!(sb.run(2_000_000 + THROTTLE_TTL_MS, &p, false)?.is_some());
        Ok(())
    }

    #[test]
    fn transcript_readonly_vs_write_and_symlinks() -> Res {
        let sb = Sandbox::new("tr")?;
        sb.dirty()?;
        let (proj, claude) = (sb.0.join("project"), sb.0.join("home/.claude"));
        fs::create_dir_all(&claude)?;
        let ro = claude.join("ro.jsonl");
        let a = json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "name": "Read" }] } });
        let b = json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "name": "mcp__t3_hub__memory_search" }] } });
        fs::write(&ro, format!("{a}\n{b}\n"))?;
        let p_ro = json!({ "cwd": proj, "session_id": "ro", "transcript_path": ro });
        assert!(sb.run(2_000_000, &p_ro, false)?.is_none());

        let wr = claude.join("wr.jsonl");
        let w = json!({ "type": "response_item", "payload": { "type": "custom_tool_call", "name": "apply_patch" } });
        fs::write(&wr, format!("{w}\n"))?;
        let p_wr = json!({ "cwd": proj, "session_id": "wr", "transcript_path": wr });
        let out = sb.run(2_000_000, &p_wr, false)?.ok_or("expected block")?;
        assert_eq!(out.decision, "block");
        assert!(out.reason.starts_with("[T3 自动化记忆提醒]"));
        #[cfg(unix)]
        {
            let sym = claude.join("ro-sym.jsonl");
            std::os::unix::fs::symlink(&ro, &sym)?;
            let p_sym = json!({ "cwd": proj, "session_id": "sym", "transcript_path": sym });
            assert!(sb.run(2_000_000, &p_sym, false)?.is_some());
        }
        Ok(())
    }

    #[test]
    fn code_changed_throttle_20m_and_7d_cleanup() -> Res {
        assert!(!code_changed(b"?? README.md\0?? notes.txt\0"));
        assert!(code_changed(b" M src/lib.rs\0"));
        assert!(code_changed(b"?? Dockerfile\0"));
        assert!(code_changed(b"R  docs/renamed.txt\0src/old.ts\0"));

        let sb = Sandbox::new("thr")?;
        let proj = sb.0.join("project");
        fs::write(proj.join("README.md"), "# docs\n")?;
        let t0: u64 = 1_700_000_000_000;
        let p = json!({ "cwd": proj, "session_id": "s1" });
        assert!(sb.run(t0, &p, false)?.is_none());
        sb.dirty()?;
        assert!(sb.run(t0, &p, false)?.is_some());
        assert!(sb.run(t0 + 19 * 60_000, &p, false)?.is_none());
        assert!(sb.run(t0 + 21 * 60_000, &p, false)?.is_some());

        let run_dir = sb.0.join("home/.t3/hub/run");
        let stale = run_dir.join("stop-nudge-old-1234567890ab.json");
        let other = run_dir.join("other-state.json");
        fs::write(&stale, r#"{"time":1}"#)?;
        fs::write(&other, r#"{"keep":true}"#)?;
        set_mtime(&stale, t0);
        set_mtime(&other, t0);
        #[cfg(unix)]
        let (link, target) = {
            let target = sb.0.join("outside.json");
            fs::write(&target, r#"{"outside":true}"#)?;
            set_mtime(&target, t0);
            let link = run_dir.join("stop-nudge-sym-abcdef012345.json");
            std::os::unix::fs::symlink(&target, &link)?;
            (link, target)
        };
        let t_future = t0 + STALE_NUDGE_TTL_MS + 60_000;
        let _ = run_stop_hook(b"{bad", &sb.cfg(t_future), |_, _| false);
        assert!(!stale.exists());
        assert!(other.exists());
        #[cfg(unix)]
        {
            assert!(link.symlink_metadata().is_ok());
            assert!(target.exists());
        }
        Ok(())
    }
}
