//! Active thread & project context resolver (`hub:getContext`) for the Hub drawer UI.
//!
//! Parses T3 route hints (`t3code://app/#/<envId>/<threadId>`, `/_t3_env_/...`,
//! `/threads/<id>`, `/projects/<id>/draft`), detects Connect remote environments,
//! queries `statev2.sqlite` read-only, and validates `worktreePath` / `projectRoot`.

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs;
use std::path::{Component, Path};
use t3_core::{SafePathGuard, normalize_project_root, slug_from_project_root};
use t3_memory::MemoryVault;

/// Resolved context inputs for `hub:getContext`.
pub struct HubContextDeps<'a> {
    /// T3 Code userdata directory containing `statev2.sqlite` and `environment-id`.
    pub t3_userdata_dir: &'a Path,
    /// User home directory used to block sensitive roots.
    pub home_dir: &'a Path,
    /// Memory Vault used for best-effort `counts.projectMemories`.
    pub memory_vault: &'a MemoryVault,
    /// Whether the `t3-hub-memory` plugin is currently enabled.
    pub memory_enabled: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ParsedRoute {
    draft_project_id: Option<String>,
    environment_id: Option<String>,
    pub(crate) thread_id: Option<String>,
}

/// Resolves the active T3 Hub context for `hub:getContext`.
#[must_use]
pub fn resolve_hub_context(payload: &Value, deps: &HubContextDeps<'_>) -> Value {
    let local_env_opt = local_environment_id(deps.t3_userdata_dir);
    let parsed = match verified_route(payload, local_env_opt.as_deref()) {
        Ok(parsed) => parsed,
        Err(err) => return err,
    };
    resolve_verified_context(payload, deps, parsed, local_env_opt)
}

pub(crate) fn resolve_verified_context(
    payload: &Value,
    deps: &HubContextDeps<'_>,
    parsed: ParsedRoute,
    local_env_opt: Option<String>,
) -> Value {
    // A CLI-only cwd is allowed. A chat must resolve through its exact database row.
    let direct_root = if parsed.thread_id.is_none() && parsed.environment_id.is_none() {
        non_empty_str(payload, "projectRoot").or_else(|| non_empty_str(payload, "cwd"))
    } else {
        None
    };

    let db_path = deps.t3_userdata_dir.join("statev2.sqlite");
    if db_path.is_file()
        && let Ok(conn) = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    {
        if parsed.thread_id.as_deref() == Some("__NEW__") {
            if let Some(ref proj_id) = parsed.draft_project_id
                && let Some(proj) = lookup_project_by_id(&conn, proj_id)
            {
                return build_context_success(
                    "__NEW__",
                    local_env_opt,
                    Some(proj.project_id),
                    &proj.workspace_root,
                    proj.title,
                    None,
                    None,
                    true,
                    deps,
                );
            }
            return json!({
                "ok": false,
                "isRemote": false,
                "environmentId": local_env_opt,
                "error": "无法确认新会话所属项目，请先选择项目",
            });
        }

        if let Some(ref tid) = parsed.thread_id {
            if let Some(thread) = lookup_thread_row(&conn, tid) {
                let Some(proj) = lookup_project_by_id(&conn, &thread.project_id) else {
                    return json!({
                        "ok": false,
                        "isRemote": false,
                        "environmentId": local_env_opt,
                        "error": "无法确认会话所属项目，请检查连接",
                    });
                };
                let effective_root = thread
                    .worktree_path
                    .as_deref()
                    .and_then(|wt| validate_direct_dir(wt, deps.home_dir))
                    .unwrap_or_else(|| proj.workspace_root.clone());
                let (provider, model) = lookup_provider_session(&conn, &thread.thread_id)
                    .unwrap_or((thread.default_provider, thread.model_selection));
                let title = if !proj.title.is_empty() {
                    proj.title
                } else {
                    thread.title
                };
                return build_context_success(
                    &thread.thread_id,
                    local_env_opt,
                    Some(proj.project_id),
                    &effective_root,
                    title,
                    provider,
                    model,
                    false,
                    deps,
                );
            }
            // Thread ID was explicitly requested but not found in local SQLite.
            return json!({
                "ok": false,
                "isRemote": false,
                "environmentId": local_env_opt,
                "error": "无法确认会话所属项目，请检查连接",
            });
        }
    }

    if let Some(root) = direct_root.and_then(|r| validate_direct_dir(r, deps.home_dir)) {
        let tid = parsed.thread_id.unwrap_or_default();
        return build_context_success(
            &tid,
            local_env_opt,
            None,
            &root,
            String::new(),
            None,
            None,
            false,
            deps,
        );
    }

    if !db_path.is_file() {
        return json!({
            "ok": false,
            "isRemote": false,
            "environmentId": local_env_opt,
            "error": "statev2.sqlite not found",
        });
    }

    json!({
        "ok": false,
        "isRemote": false,
        "environmentId": local_env_opt,
        "error": "无法确认当前会话所属项目，请先选择项目",
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "context response builder passes explicit resolved thread/project fields"
)]
fn build_context_success(
    thread_id: &str,
    environment_id: Option<String>,
    project_id: Option<String>,
    project_root: &str,
    title_hint: String,
    active_provider: Option<String>,
    active_model: Option<String>,
    draft_verified: bool,
    deps: &HubContextDeps<'_>,
) -> Value {
    let norm_root = normalize_project_root(Path::new(project_root));
    let root_str = norm_root.to_string_lossy().into_owned();
    let slug = slug_from_project_root(&norm_root);
    let project_title = if !title_hint.trim().is_empty() {
        title_hint
    } else {
        norm_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };

    let project_memories = if deps.memory_enabled {
        deps.memory_vault
            .overview(&root_str, Some(&slug))
            .ok()
            .map(|ov| ov.total_memories)
            .unwrap_or(0)
    } else {
        0
    };

    let mut out = json!({
        "ok": true,
        "threadId": thread_id,
        "environmentId": environment_id,
        "isRemote": false,
        "projectId": project_id,
        "projectRoot": root_str,
        "projectSlug": slug,
        "projectTitle": project_title,
        "activeProvider": active_provider,
        "activeModel": active_model,
        "counts": {
            "activePlugins": 0,
            "activeSkills": 0,
            "activeMcps": 0,
            "activeHooks": 0,
            "projectMemories": project_memories,
            "subagents": 0,
        },
    });
    if draft_verified && let Some(obj) = out.as_object_mut() {
        obj.insert("draftProjectVerified".to_owned(), Value::Bool(true));
    }
    out
}

fn valid_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..") && id.trim() == id && !id.chars().any(char::is_control)
}

/// Imported Connect environments can be opaque aliases. Only UUIDs are case-insensitive.
pub(crate) fn local_environment_id(userdata: &Path) -> Option<String> {
    let guard = SafePathGuard::open_existing_dir_no_follow(userdata).ok()?;
    let bytes = guard
        .read_regular_limited(Path::new("environment-id"), 128)
        .ok()?;
    let text = std::str::from_utf8(&bytes).ok()?.trim();
    valid_id(text).then(|| text.to_owned())
}

fn same_environment(a: &str, b: &str) -> bool {
    a == b || (is_uuid_like(a) && a.eq_ignore_ascii_case(b))
}

fn invalid_route() -> Value {
    json!({ "ok": false, "isRemote": false, "error": "无效或非会话路由" })
}

/// Check every supplied identity. A conflicting URL must not be shadowed by a raw thread ID.
pub(crate) fn verified_route(payload: &Value, local: Option<&str>) -> Result<ParsedRoute, Value> {
    let field = |key| match payload.get(key) {
        None => Ok(None),
        Some(Value::String(s)) if valid_id(s) => Ok(Some(s.clone())),
        _ => Err(invalid_route()),
    };
    let mut route = ParsedRoute {
        thread_id: field("threadId")?,
        environment_id: field("environmentId")?,
        draft_project_id: None,
    };
    for key in ["routeHint", "route", "pathname", "threadHint"] {
        let Some(hint) = field(key)? else { continue };
        let next = parse_route_hint(&hint).ok_or_else(invalid_route)?;
        if route.thread_id.is_some() && route.thread_id != next.thread_id
            || route
                .environment_id
                .as_deref()
                .zip(next.environment_id.as_deref())
                .is_some_and(|(a, b)| !same_environment(a, b))
            || route.draft_project_id.is_some() && route.draft_project_id != next.draft_project_id
        {
            return Err(invalid_route());
        }
        route.environment_id = route.environment_id.or(next.environment_id);
        route.thread_id = next.thread_id;
        route.draft_project_id = next.draft_project_id;
    }
    if route
        .thread_id
        .as_deref()
        .is_some_and(|id| id.starts_with("__ROUTE_") || id.starts_with('/'))
    {
        return Err(invalid_route());
    }
    if let Some(env) = &route.environment_id
        && !local.is_some_and(|id| same_environment(id, env))
    {
        return Err(json!({
            "ok": false, "isRemote": true, "environmentId": env,
            "localEnvironmentId": local, "error": "无法确认当前运行环境，请切回本机工作区",
        }));
    }
    Ok(route)
}

fn parse_route_hint(raw: &str) -> Option<ParsedRoute> {
    if raw.starts_with("thread:") {
        return Some(ParsedRoute {
            thread_id: Some(raw.to_owned()),
            ..Default::default()
        });
    }
    let route = if let Some((scheme, url)) = raw.split_once("://")
        && !scheme.contains('/')
    {
        if let Some((_, hash)) = url.split_once("#/") {
            hash
        } else {
            url.split_once('/')?.1
        }
    } else {
        let path = raw.strip_prefix('#').unwrap_or(raw);
        path.strip_prefix('/').unwrap_or(path)
    };
    let route = route.split(['?', '#']).next()?;
    let segments: Vec<_> = route
        .strip_suffix('/')
        .unwrap_or(route)
        .split('/')
        .collect();
    let scoped = segments.first()?.eq_ignore_ascii_case("_t3_env_");
    let raw_parts = &segments[usize::from(scoped)..];
    let parts = raw_parts
        .iter()
        .map(|s| percent_decode(s).filter(|s| valid_id(s)))
        .collect::<Option<Vec<_>>>()?;
    let head = parts.first()?.to_ascii_lowercase();
    let draft = |id: &str| id.eq_ignore_ascii_case("new") || id.eq_ignore_ascii_case("draft");
    let project = matches!(
        head.as_str(),
        "project" | "projects" | "workspace" | "workspaces"
    );
    let reserved = |id: &str| {
        matches!(
            id.to_ascii_lowercase().as_str(),
            "settings" | "preferences" | "login" | "auth" | "onboarding" | "usage" | "pair"
        )
    };
    let mut out = ParsedRoute::default();
    let thread = match parts.as_slice() {
        [_, pid, kind, ..] if project && draft(kind) && parts.len() <= 4 && is_uuid_like(pid) => {
            out.draft_project_id = Some(pid.clone());
            "__NEW__"
        }
        [env, tid] | [env, tid, _] if scoped && (parts.len() == 2 || draft(tid)) => {
            out.environment_id = Some(env.clone());
            tid
        }
        _ if scoped || project || reserved(&head) => return None,
        [first, ..] if draft(first) && parts.len() <= 2 => "__NEW__",
        [_, kind, tid]
            if raw_parts[0].eq_ignore_ascii_case("t3")
                && matches!(kind.to_ascii_lowercase().as_str(), "thread" | "threads") =>
        {
            tid
        }
        [_, tid]
            if matches!(
                raw_parts[0].to_ascii_lowercase().as_str(),
                "thread" | "threads" | "_chat"
            ) =>
        {
            tid
        }
        _ if matches!(
            head.as_str(),
            "t3" | "thread" | "threads" | "_chat" | "_t3_env_" | "new" | "draft"
        ) =>
        {
            return None;
        }
        [tid] => tid,
        [env, tid] | [env, tid, _] if parts.len() == 2 || draft(tid) => {
            out.environment_id = Some(env.clone());
            tid
        }
        _ => return None,
    };
    if reserved(thread) || thread.starts_with("__ROUTE_") {
        return None;
    }
    out.thread_id = Some(if draft(thread) { "__NEW__" } else { thread }.to_owned());
    Some(out)
}

fn is_uuid_like(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit())
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let val = u8::from_str_radix(hex, 16).ok()?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

struct ThreadRow {
    thread_id: String,
    project_id: String,
    title: String,
    default_provider: Option<String>,
    worktree_path: Option<String>,
    model_selection: Option<String>,
}

struct ProjectRow {
    project_id: String,
    workspace_root: String,
    title: String,
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name = ?1 LIMIT 1",
        [name],
        |_| Ok(()),
    )
    .is_ok()
}

fn lookup_thread_row(conn: &Connection, thread_id: &str) -> Option<ThreadRow> {
    let table = if table_exists(conn, "orchestration_v2_projection_threads") {
        "orchestration_v2_projection_threads"
    } else if table_exists(conn, "projection_threads") {
        "projection_threads"
    } else {
        return None;
    };
    let sql = format!(
        "SELECT thread_id, COALESCE(project_id, ''), COALESCE(title, ''), default_provider, COALESCE(payload_json, '{{}}') \
         FROM {table} WHERE thread_id = ?1 LIMIT 1"
    );
    conn.query_row(&sql, [thread_id], |row| {
        let tid: String = row.get(0)?;
        let pid: String = row.get(1)?;
        let title: String = row.get(2)?;
        let provider: Option<String> = row.get(3)?;
        let payload_json: String = row.get(4)?;
        let parsed: Value = serde_json::from_str(&payload_json).unwrap_or(Value::Null);
        let worktree_path = parsed
            .get("worktreePath")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let model_selection = parsed
            .get("modelSelection")
            .and_then(|m| m.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Ok(ThreadRow {
            thread_id: tid,
            project_id: pid,
            title,
            default_provider: provider,
            worktree_path,
            model_selection,
        })
    })
    .ok()
}

fn lookup_project_by_id(conn: &Connection, project_id: &str) -> Option<ProjectRow> {
    if project_id.trim().is_empty() || !table_exists(conn, "projection_projects") {
        return None;
    }
    conn.query_row(
        "SELECT project_id, COALESCE(workspace_root, ''), COALESCE(title, '') \
         FROM projection_projects \
         WHERE project_id = ?1 COLLATE NOCASE AND deleted_at IS NULL LIMIT 1",
        [project_id],
        |row| {
            Ok(ProjectRow {
                project_id: row.get(0)?,
                workspace_root: row.get(1)?,
                title: row.get(2)?,
            })
        },
    )
    .ok()
    .filter(|p| !p.workspace_root.trim().is_empty())
}

fn lookup_provider_session(
    conn: &Connection,
    thread_id: &str,
) -> Option<(Option<String>, Option<String>)> {
    if !table_exists(conn, "orchestration_v2_projection_provider_sessions") {
        return None;
    }
    conn.query_row(
        "SELECT driver, provider, model FROM orchestration_v2_projection_provider_sessions \
         WHERE thread_id = ?1 ORDER BY updated_at DESC LIMIT 1",
        [thread_id],
        |row| {
            let driver: Option<String> = row.get(0)?;
            let provider: Option<String> = row.get(1)?;
            let model: Option<String> = row.get(2)?;
            Ok((driver.or(provider), model))
        },
    )
    .ok()
}

fn validate_direct_dir(raw: &str, home_dir: &Path) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let p = Path::new(trimmed);
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let meta = fs::symlink_metadata(p).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    let canon = fs::canonicalize(p).ok()?;
    if canon == normalize_project_root(home_dir) || canon.parent().is_none() {
        return None;
    }
    Some(canon.to_string_lossy().into_owned())
}

fn non_empty_str<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_core::{T3Error, T3Result};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3d-ctx-{label}-{}-{n}", std::process::id()));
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
    fn resolve_hub_context_resolves_local_thread_and_detects_remote_env() -> T3Result<()> {
        let dir = TempDir::new("resolve")?;
        let userdata = dir.0.join("userdata");
        let proj = dir.0.join("workspace-app");
        let vault_dir = dir.0.join("vault");
        fs::create_dir_all(&userdata)?;
        fs::create_dir_all(&proj)?;
        fs::create_dir_all(&vault_dir)?;
        let local_env = "11111111-2222-4333-8444-555555555555";
        let remote_env = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        fs::write(userdata.join("environment-id"), format!("{local_env}\n"))?;

        let db = Connection::open(userdata.join("statev2.sqlite"))
            .map_err(|e| T3Error::Other(e.to_string()))?;
        db.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT, title TEXT, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, default_provider TEXT, updated_at TEXT, payload_json TEXT);",
        )
        .map_err(|e| T3Error::Other(e.to_string()))?;
        db.execute(
            "INSERT INTO projection_projects VALUES (?1, ?2, ?3, NULL)",
            ["proj-1", proj.to_string_lossy().as_ref(), "Workspace App"],
        )
        .map_err(|e| T3Error::Other(e.to_string()))?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES (?1, ?2, ?3, ?4, '2026-12-10T00:00:00Z', '{}')",
            ["thr-99", "proj-1", "Main Chat", "antigravity"],
        )
        .map_err(|e| T3Error::Other(e.to_string()))?;
        drop(db);

        let vault = MemoryVault::open_offline(&vault_dir)?;
        let deps = HubContextDeps {
            t3_userdata_dir: &userdata,
            home_dir: &dir.0,
            memory_vault: &vault,
            memory_enabled: true,
        };

        let local_ctx = resolve_hub_context(
            &json!({ "threadHint": format!("t3code://app/#/{local_env}/thr-99") }),
            &deps,
        );
        assert_eq!(local_ctx["ok"], true);
        assert_eq!(local_ctx["threadId"], "thr-99");
        assert_eq!(local_ctx["isRemote"], false);
        assert_eq!(local_ctx["environmentId"], local_env);
        assert_eq!(local_ctx["projectRoot"], proj.to_string_lossy().as_ref());

        let remote_ctx = resolve_hub_context(
            &json!({ "threadHint": format!("t3code://app/#/{remote_env}/thr-99") }),
            &deps,
        );
        assert_eq!(remote_ctx["ok"], false);
        assert_eq!(remote_ctx["isRemote"], true);
        assert_eq!(remote_ctx["environmentId"], remote_env);

        // Direct cwd fallback works when no thread route is passed.
        let direct = resolve_hub_context(&json!({ "cwd": proj.to_string_lossy() }), &deps);
        assert_eq!(direct["ok"], true);
        assert_eq!(direct["projectRoot"], proj.to_string_lossy().as_ref());
        Ok(())
    }
}
