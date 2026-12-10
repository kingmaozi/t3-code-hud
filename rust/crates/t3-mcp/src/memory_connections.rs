//! Read-only inspection of local T3 Memory MCP, Skill, and Hook entry points
//! across supported Agents (`memory:connections`).
//!
//! Aligned with `src/hub-memory-connections.cjs`. File presence is configuration
//! evidence only and never claims live session verification.

use crate::memory_access::now_iso_utc;
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use t3_core::{SafePathGuard, T3Error};

const MAX_INSPECT_BYTES: u64 = 2 * 1024 * 1024;
const AGENTS: [(&str, &str); 6] = [
    ("t3", "T3"),
    ("codex", "Codex"),
    ("muse", "Muse"),
    ("agy", "AGY"),
    ("claude", "Claude"),
    ("pi", "Pi"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckState {
    Configured,
    Missing,
    Unknown,
}

#[derive(Debug, Clone)]
struct FileCheck {
    state: CheckState,
    evidence: Vec<String>,
}

/// Inspects local host MCP, Skill, and Hook configurations for project memory
/// without modifying any files (`memory:connections`).
#[must_use]
pub fn get_memory_connections(home_dir: &Path, project_root: Option<&Path>) -> Value {
    let home_root = safe_dir_root(home_dir);
    let mut project_invalid = false;
    let project = match project_root {
        None => None,
        Some(p) if !p.is_absolute() => {
            project_invalid = true;
            None
        }
        Some(p) => match safe_dir_root(p) {
            Some(canon) => Some(canon),
            None => {
                project_invalid = true;
                None
            }
        },
    };

    let mut agents = Vec::with_capacity(AGENTS.len());
    let mut registered = Vec::new();
    let mut pending = Vec::new();

    for (id, label) in AGENTS {
        let mcp = inspect_agent_mcp(id, home_root.as_deref(), project.as_deref());
        let skill = inspect_agent_skill(id, home_root.as_deref(), project.as_deref());
        let hook = inspect_agent_hook(id, home_root.as_deref(), project.as_deref());

        let mcp_status = mcp
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if mcp_status == "configured" {
            registered.push(id.to_owned());
        } else if id != "t3" {
            pending.push(id.to_owned());
        }

        agents.push(json!({
            "id": id,
            "label": label,
            "mcp": mcp,
            "skill": skill,
            "hook": hook,
            "runtime": {
                "status": "unverified",
                "summary": "本地配置不能证明当前会话已加载或运行时可调用",
                "evidence": [],
            },
        }));
    }

    let mut notes = vec![
        "configured 仅表示找到与 T3 Memory Vault 对应的配置入口，不代表当前会话已加载；运行时状态需要在新会话中核验。",
        "技能只匹配 powercontext-memory；路由技能不算记忆技能。Hook 只匹配 memory-stop-guard；它不是记忆读写的前置条件。",
    ];
    if project_invalid {
        notes.push("projectRoot 无效或不可读取；本次仅检查全局配置。");
    }

    json!({
        "ok": true,
        "checkedAt": now_iso_utc(),
        "agents": agents,
        "hosts": agents,
        "connections": agents,
        "registered": registered,
        "pending": pending,
        "notes": notes,
    })
}

fn safe_dir_root(dir: &Path) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(dir).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    fs::canonicalize(dir).ok()
}

fn status_obj(state: &str, summary: &str, evidence: Vec<String>) -> Value {
    let safe_status = match state {
        "configured" | "missing" | "unsupported" | "unknown" => state,
        _ => "unknown",
    };
    let clipped_evidence: Vec<String> = evidence
        .into_iter()
        .take(4)
        .map(|e| e.chars().take(96).collect())
        .collect();
    json!({
        "status": safe_status,
        "summary": summary.chars().take(160).collect::<String>(),
        "evidence": clipped_evidence,
    })
}

fn read_at_checked(
    root: Option<&Path>,
    relative: &str,
    prefix: &str,
    parser: fn(&str) -> Result<bool, ()>,
) -> FileCheck {
    let Some(root_path) = root else {
        return FileCheck {
            state: CheckState::Unknown,
            evidence: Vec::new(),
        };
    };
    let rel = Path::new(relative);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return FileCheck {
            state: CheckState::Unknown,
            evidence: Vec::new(),
        };
    }
    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(root_path) else {
        return FileCheck {
            state: CheckState::Unknown,
            evidence: Vec::new(),
        };
    };
    let bytes = match guard.read_regular_limited(rel, MAX_INSPECT_BYTES) {
        Ok(b) => b,
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return FileCheck {
                state: CheckState::Missing,
                evidence: Vec::new(),
            };
        }
        Err(_) => {
            return FileCheck {
                state: CheckState::Unknown,
                evidence: Vec::new(),
            };
        }
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return FileCheck {
            state: CheckState::Unknown,
            evidence: Vec::new(),
        };
    };
    match parser(text) {
        Ok(true) => FileCheck {
            state: CheckState::Configured,
            evidence: vec![format!("{prefix}{relative}")],
        },
        Ok(false) => FileCheck {
            state: CheckState::Missing,
            evidence: Vec::new(),
        },
        Err(()) => FileCheck {
            state: CheckState::Unknown,
            evidence: Vec::new(),
        },
    }
}

fn combine_checks(
    checks: Vec<FileCheck>,
    msg_configured: &str,
    msg_missing: &str,
    msg_unknown: &str,
) -> Value {
    let mut evidence = Vec::new();
    let mut any_configured = false;
    let mut any_unknown = false;
    for c in checks {
        if c.state == CheckState::Configured {
            any_configured = true;
            evidence.extend(c.evidence);
        } else if c.state == CheckState::Unknown {
            any_unknown = true;
        }
    }
    if any_configured {
        status_obj("configured", msg_configured, evidence)
    } else if any_unknown {
        status_obj("unknown", msg_unknown, Vec::new())
    } else {
        status_obj("missing", msg_missing, Vec::new())
    }
}

fn inspect_agent_mcp(id: &str, home_root: Option<&Path>, project: Option<&Path>) -> Value {
    if id == "t3" {
        return status_obj(
            "unknown",
            "没有可读证据确认当前 T3 会话已加载记忆 MCP",
            Vec::new(),
        );
    }
    if id == "agy" {
        return inspect_agy_mcp(home_root);
    }
    let parser: fn(&str) -> Result<bool, ()> = if id == "codex" {
        parse_codex_memory_mcp
    } else {
        parse_json_memory_mcp
    };
    let globals: &[&str] = match id {
        "codex" => &[".codex/config.toml"],
        "muse" => &[".config/muse/settings.json"],
        "claude" => &[".claude/mcp.json", ".claude.json"],
        "pi" => &[".pi/agent/mcp.json"],
        _ => &[],
    };
    let projects: &[&str] = match id {
        "codex" => &[".codex/config.toml"],
        "claude" => &[".mcp.json"],
        "pi" => &[".pi/agent/mcp.json"],
        _ => &[],
    };
    let mut checks = Vec::new();
    for rel in globals {
        checks.push(read_at_checked(home_root, rel, "", parser));
    }
    if project.is_some() {
        for rel in projects {
            checks.push(read_at_checked(project, rel, "project:", parser));
        }
    }
    combine_checks(
        checks,
        "找到指向 T3 Hub 的记忆 MCP 配置",
        "未找到 T3 Hub 记忆 MCP 配置",
        "MCP 配置无法安全确认",
    )
}

fn inspect_agy_mcp(home_root: Option<&Path>) -> Value {
    let Some(root) = home_root else {
        return status_obj("unknown", "AGY MCP 配置无法安全确认", Vec::new());
    };
    let base_rel = ".t3/userdata/providers/antigravity";
    let base_dir = root.join(base_rel);
    match fs::symlink_metadata(&base_dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return status_obj("unknown", "AGY MCP 配置无法安全确认", Vec::new());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return status_obj("missing", "未找到 T3 Hub 记忆 MCP 配置", Vec::new());
        }
        Err(_) => return status_obj("unknown", "AGY MCP 配置无法安全确认", Vec::new()),
        Ok(_) => {}
    }

    let Ok(rd) = fs::read_dir(&base_dir) else {
        return status_obj("unknown", "AGY MCP 配置无法安全确认", Vec::new());
    };
    let mut total = 0usize;
    let mut configured = 0usize;
    let mut missing = 0usize;
    let mut unknown = 0usize;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.starts_with("skills-archived") {
            continue;
        }
        let Ok(st) = fs::symlink_metadata(entry.path()) else {
            unknown += 1;
            total += 1;
            continue;
        };
        if st.file_type().is_symlink() || !st.is_dir() {
            continue;
        }
        total += 1;
        let rel = format!("{base_rel}/{name}/config/mcp_config.json");
        let check = read_at_checked(Some(root), &rel, "", parse_json_memory_mcp);
        match check.state {
            CheckState::Configured => configured += 1,
            CheckState::Missing => missing += 1,
            CheckState::Unknown => unknown += 1,
        }
    }
    if total == 0 {
        return status_obj("missing", "未找到 T3 Hub 记忆 MCP 配置", Vec::new());
    }
    let state = if configured == total {
        "configured"
    } else if configured > 0 || unknown > 0 {
        "unknown"
    } else {
        "missing"
    };
    let summary = format!(
        "本机实例 {configured} / {total} 已配置记忆 MCP{}",
        if state == "unknown" {
            "；部分缺失或无法确认"
        } else {
            ""
        }
    );
    let evidence = if configured > 0 {
        vec![".t3/userdata/providers/antigravity/*/config/mcp_config.json".to_owned()]
    } else {
        Vec::new()
    };
    let mut obj = status_obj(state, &summary, evidence);
    if let Some(map) = obj.as_object_mut() {
        map.insert(
            "instances".to_owned(),
            json!({
                "total": total,
                "configured": configured,
                "missing": missing,
                "unknown": unknown,
            }),
        );
    }
    obj
}

fn inspect_agent_skill(id: &str, home_root: Option<&Path>, project: Option<&Path>) -> Value {
    let mut checks = Vec::new();
    let shared = ".agents/skills/powercontext-memory/SKILL.md";
    if id == "claude" {
        checks.push(read_at_checked(
            home_root,
            ".claude/skills/powercontext-memory/SKILL.md",
            "",
            parse_memory_skill,
        ));
    }
    checks.push(read_at_checked(home_root, shared, "", parse_memory_skill));
    if let Some(proj) = project {
        if id == "claude" {
            checks.push(read_at_checked(
                Some(proj),
                ".claude/skills/powercontext-memory/SKILL.md",
                "project:",
                parse_memory_skill,
            ));
        }
        checks.push(read_at_checked(
            Some(proj),
            shared,
            "project:",
            parse_memory_skill,
        ));
    }
    combine_checks(
        checks,
        "找到 powercontext-memory 技能入口",
        "未找到 powercontext-memory 技能入口",
        "记忆技能文件无法安全读取或解析",
    )
}

fn inspect_agent_hook(id: &str, home_root: Option<&Path>, project: Option<&Path>) -> Value {
    if !matches!(id, "codex" | "claude") {
        return status_obj(
            "unsupported",
            "当前 Hub 记忆 Hook 不支持此宿主；记忆读写不依赖 Hook",
            Vec::new(),
        );
    }
    let (global_rel, proj_rel) = if id == "codex" {
        (".codex/hooks.json", ".codex/hooks.json")
    } else {
        (".claude/settings.json", ".claude/settings.local.json")
    };
    let mut checks = vec![read_at_checked(
        home_root,
        global_rel,
        "",
        parse_memory_hook,
    )];
    if project.is_some() {
        checks.push(read_at_checked(
            project,
            proj_rel,
            "project:",
            parse_memory_hook,
        ));
    }
    combine_checks(
        checks,
        "找到 memory-stop-guard 记忆 Hook 配置",
        "未找到记忆 Hook 配置",
        "Hook 配置无法安全确认",
    )
}

fn is_hub_mcp_command(command: &str, args: &[String]) -> bool {
    let base = Path::new(command.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if base.eq_ignore_ascii_case("t3-mcp-router") || base.eq_ignore_ascii_case("t3-hub") {
        return true;
    }
    if (base.eq_ignore_ascii_case("node") || base.eq_ignore_ascii_case("nodejs"))
        && let Some(first) = args.first()
        && Path::new(first.trim())
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|b| b.eq_ignore_ascii_case("t3-mcp-router"))
    {
        return true;
    }
    base == "sh" && args.iter().any(|a| a.contains("t3-mcp-router"))
}

fn parse_json_memory_mcp(text: &str) -> Result<bool, ()> {
    let val: Value = serde_json::from_str(text).map_err(|_| ())?;
    let obj = val.as_object().ok_or(())?;
    let servers = obj
        .get("mcpServers")
        .or_else(|| obj.get("servers"))
        .and_then(Value::as_object);
    let Some(servers) = servers else {
        return Ok(false);
    };
    let Some(entry) = servers.get("t3_hub").or_else(|| servers.get("t3-hub")) else {
        return Ok(false);
    };
    let eobj = entry.as_object().ok_or(())?;
    if eobj.get("enabled").and_then(Value::as_bool) == Some(false)
        || eobj.get("disabled").and_then(Value::as_bool) == Some(true)
    {
        return Ok(false);
    }
    let cmd = eobj.get("command").and_then(Value::as_str).unwrap_or("");
    let args: Vec<String> = eobj
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if is_hub_mcp_command(cmd, &args) {
        Ok(true)
    } else {
        Err(())
    }
}

fn parse_codex_memory_mcp(text: &str) -> Result<bool, ()> {
    let doc = text.parse::<toml_edit::DocumentMut>().map_err(|_| ())?;
    let Some(servers) = doc.get("mcp_servers").and_then(toml_edit::Item::as_table) else {
        return Ok(false);
    };
    let Some(item) = servers.get("t3_hub").or_else(|| servers.get("t3-hub")) else {
        return Ok(false);
    };
    let Some(tbl) = item.as_table() else {
        return Err(());
    };
    if tbl.get("enabled").and_then(toml_edit::Item::as_bool) == Some(false)
        || tbl.get("disabled").and_then(toml_edit::Item::as_bool) == Some(true)
    {
        return Ok(false);
    }
    let cmd = tbl
        .get("command")
        .and_then(toml_edit::Item::as_str)
        .unwrap_or("");
    let args: Vec<String> = tbl
        .get("args")
        .and_then(toml_edit::Item::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if is_hub_mcp_command(cmd, &args) {
        Ok(true)
    } else {
        Err(())
    }
}

fn parse_memory_skill(text: &str) -> Result<bool, ()> {
    Ok(text.contains("powercontext-memory") || text.contains("memory_search"))
}

fn parse_memory_hook(text: &str) -> Result<bool, ()> {
    let val: Value = serde_json::from_str(text).map_err(|_| ())?;
    if !val.is_object() {
        return Err(());
    }
    Ok(text.contains("memory-stop-hook") || text.contains("hook stop"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Result<Self, io::Error> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("t3-mem-conn-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn get_memory_connections_inspects_configured_and_missing_hosts() -> Result<(), io::Error> {
        let dir = TempDir::new("inspect")?;
        fs::create_dir_all(dir.0.join(".codex"))?;
        fs::write(
            dir.0.join(".codex").join("config.toml"),
            "[mcp_servers.t3_hub]\ncommand = \"/Users/test/.t3/bin/t3-mcp-router\"\nargs = [\"--memory-only\"]\n",
        )?;

        let res = get_memory_connections(&dir.0, None);
        assert_eq!(res["ok"], true);
        let agents = res["agents"].as_array().cloned().unwrap_or_default();
        assert_eq!(agents.len(), 6);
        let codex = agents.iter().find(|a| a["id"] == "codex");
        assert_eq!(
            codex.and_then(|c| c["mcp"]["status"].as_str()),
            Some("configured")
        );
        let muse = agents.iter().find(|a| a["id"] == "muse");
        assert_eq!(
            muse.and_then(|m| m["mcp"]["status"].as_str()),
            Some("missing")
        );
        Ok(())
    }
}
