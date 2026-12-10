//! Active thread & project context resolver (`hub:getContext`) for the Hub drawer UI.
//!
//! Parses T3 route hints (`t3code://app/#/<envId>/<threadId>`, `/_t3_env_/...`,
//! `/threads/<id>`, `/projects/<id>/draft`), detects Connect remote environments,
//! queries `statev2.sqlite` read-only, and validates `worktreePath` / `projectRoot`.

use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs;
use std::path::{Component, Path};
use t3_control::read_t3_environment_id;
use t3_core::{normalize_project_root, slug_from_project_root};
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
struct ParsedRoute {
    is_draft: bool,
    draft_project_id: Option<String>,
    environment_id: Option<String>,
    thread_id: Option<String>,
    invalid_route: bool,
}

/// Resolves the active T3 Hub context for `hub:getContext`.
#[must_use]
pub fn resolve_hub_context(payload: &Value, deps: &HubContextDeps<'_>) -> Value {
    let route_hint = non_empty_str(payload, "routeHint")
        .or_else(|| non_empty_str(payload, "route"))
        .or_else(|| non_empty_str(payload, "threadHint"))
        .or_else(|| non_empty_str(payload, "threadId"))
        .unwrap_or("");
    let direct_root =
        non_empty_str(payload, "projectRoot").or_else(|| non_empty_str(payload, "cwd"));
    let explicit_thread = non_empty_str(payload, "threadId");

    let parsed = parse_route_hint(route_hint, explicit_thread);
    if parsed.invalid_route {
        return json!({
            "ok": false,
            "error": "无效或非会话路由",
        });
    }

    let local_env = read_t3_environment_id(deps.t3_userdata_dir);
    let local_env_opt = (!local_env.trim().is_empty()).then_some(local_env.clone());

    if let Some(ref req_env) = parsed.environment_id {
        let matches_local = local_env_opt
            .as_deref()
            .is_some_and(|local| local.eq_ignore_ascii_case(req_env));
        if !matches_local {
            return json!({
                "ok": false,
                "isRemote": true,
                "environmentId": req_env,
                "localEnvironmentId": local_env_opt,
                "error": "无法确认当前运行环境，请切回本机工作区",
            });
        }
    }

    let db_path = deps.t3_userdata_dir.join("statev2.sqlite");
    if db_path.is_file()
        && let Ok(conn) = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    {
        if parsed.is_draft {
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
            if let Some(root) = direct_root.and_then(|r| validate_direct_dir(r, deps.home_dir)) {
                return build_context_success(
                    "__NEW__",
                    local_env_opt,
                    None,
                    &root,
                    String::new(),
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
            if direct_root.is_none() {
                return json!({
                    "ok": false,
                    "isRemote": false,
                    "environmentId": local_env_opt,
                    "error": "无法确认会话所属项目，请检查连接",
                });
            }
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
            parsed.is_draft,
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

fn normalize_route_hint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((_, hash)) = trimmed.split_once('#') {
        return hash.to_owned();
    }
    if let Some(idx) = trimmed.find("://") {
        let after_scheme = &trimmed[idx + 3..];
        if let Some(slash) = after_scheme.find('/') {
            return after_scheme[slash..].to_owned();
        }
        return "/".to_owned();
    }
    trimmed.to_owned()
}

fn parse_route_hint(raw_hint: &str, explicit_thread: Option<&str>) -> ParsedRoute {
    let mut out = ParsedRoute::default();
    let route = normalize_route_hint(raw_hint);
    if route.is_empty() {
        if let Some(tid) = explicit_thread {
            if tid == "__NEW__" {
                out.is_draft = true;
            } else if tid.starts_with("__ROUTE_") {
                out.invalid_route = true;
            } else {
                out.thread_id = Some(tid.to_owned());
            }
        }
        return out;
    }

    if route == "__NEW__" {
        out.is_draft = true;
        return out;
    }
    if route.starts_with("__ROUTE_") {
        out.invalid_route = true;
        return out;
    }

    let path_only = route.split(['?', '#']).next().unwrap_or("");
    let parts: Vec<&str> = path_only.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return out;
    }
    if parts.len() == 1 && !raw_hint.contains('/') && !raw_hint.contains(':') {
        out.thread_id = Some(parts[0].to_owned());
        return out;
    }

    let has_env_prefix = parts[0].eq_ignore_ascii_case("_t3_env_");
    let effective = if has_env_prefix {
        &parts[1..]
    } else {
        &parts[..]
    };
    if effective.is_empty() {
        return out;
    }
    let first_low = effective[0].to_ascii_lowercase();
    if matches!(
        first_low.as_str(),
        "settings" | "preferences" | "login" | "auth" | "onboarding"
    ) {
        out.invalid_route = true;
        return out;
    }

    let is_draft = effective
        .iter()
        .any(|p| p.eq_ignore_ascii_case("draft") || p.eq_ignore_ascii_case("new"));
    let is_project_draft = matches!(
        first_low.as_str(),
        "project" | "projects" | "workspace" | "workspaces"
    ) && effective.len() >= 3
        && matches!(effective[2].to_ascii_lowercase().as_str(), "new" | "draft");

    if is_draft {
        out.is_draft = true;
        if is_project_draft && is_uuid_like(effective[1]) {
            out.draft_project_id = Some(effective[1].to_owned());
        }
        return out;
    }

    if effective.len() >= 2
        && (has_env_prefix || !matches!(first_low.as_str(), "threads" | "_chat"))
    {
        let Some(decoded_env) = percent_decode(effective[0]) else {
            out.invalid_route = true;
            return out;
        };
        out.environment_id = Some(decoded_env);
        out.thread_id = Some(effective[1].to_owned());
        return out;
    }

    if effective.len() >= 2 && matches!(first_low.as_str(), "threads" | "_chat") {
        out.thread_id = Some(effective[1].to_owned());
        return out;
    }

    out.thread_id = explicit_thread.map(ToOwned::to_owned);
    out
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
