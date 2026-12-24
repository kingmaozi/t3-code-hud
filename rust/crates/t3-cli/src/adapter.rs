//! Adapters wiring `t3-memory::MemoryVault`, trusted T3 project context
//! resolution, and local Hub plan/skill storage into `t3-mcp` traits.

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use t3_codegraph::{CodeGraph, ProjectSkeleton};
use t3_control::{MAX_PLAN_BYTES, acquire_task_board_lock};
use t3_core::{
    SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity, canonical_project_path,
    normalize_project_root, resolve_worktree_context, sha256_hex,
};
use t3_mcp::{CodeGraphBackend, CodeGraphHookBackend, MemoryBackend, PlanBackend, SkillBackend};
use t3_memory::{
    ConsolidateRequest, DEFAULT_EMBED_URL, EmbedProvider, LoopbackHttpEmbedClient, MemoryVault,
    MicroIndexRequest, NoopEmbedProvider, SaveOptions, VaultConfig,
};
use t3_protocol::memory::{
    RollbackRequest, RollbackResponse, SaveRequest, SearchDetailedResponse, SearchRequest,
    SearchResponse,
};

const SKILL_READ_MAX_BYTES: u64 = 64 * 1024;

/// Result of resolving a trusted T3 project identity for `t3-hub mcp`.
#[derive(Debug, Clone)]
pub struct McpBindingResolution {
    /// Verified, inode-pinned project identity (`None` when unbound).
    pub identity: Option<VerifiedProjectIdentity>,
    /// Provenance of the binding (`"cli-arg"`, `"t3-env"`, `"t3-thread"`, `"t3-workspace"`, `"t3-worktree"`).
    pub source: Option<String>,
    /// Machine-readable match/rejection reason matching `src/hub-memory-project-context.cjs`.
    pub reason: String,
}

impl McpBindingResolution {
    fn unbound(reason: impl Into<String>) -> Self {
        Self {
            identity: None,
            source: None,
            reason: reason.into(),
        }
    }

    fn bound(identity: VerifiedProjectIdentity, source: &'static str) -> Self {
        Self {
            identity: Some(identity),
            source: Some(source.to_owned()),
            reason: "matched".to_owned(),
        }
    }
}

/// Resolves the default T3 Hub directory (`$T3_HUB_DIR` or `$HOME/.t3/hub`).
#[must_use]
pub fn default_hub_dir() -> PathBuf {
    if let Ok(raw) = env::var("T3_HUB_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join(".t3").join("hub");
        }
    }
    env::temp_dir().join("t3-hub")
}

/// Resolves the default Memory Vault directory aligned with `src/memory-vault.cjs:743`:
/// `$T3_MEMORY_VAULT_DIR` -> `$T3_HUB_MEMORY_DIR` -> `$T3_HUB_DIR/memory` -> `~/.t3/hub/memory`.
#[must_use]
pub fn default_vault_dir() -> PathBuf {
    for var in ["T3_MEMORY_VAULT_DIR", "T3_HUB_MEMORY_DIR"] {
        if let Ok(raw) = env::var(var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
    }
    default_hub_dir().join("memory")
}

/// Returns host-level directories that must never be bound as a project root.
#[must_use]
pub fn host_forbidden_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(home) = env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            let home_path = PathBuf::from(trimmed);
            roots.push(normalize_project_root(&home_path));
            roots.push(normalize_project_root(&home_path.join(".t3")));
            roots.push(normalize_project_root(&home_path.join(".t3").join("hub")));
        }
    }
    roots.push(normalize_project_root(&default_hub_dir()));
    roots
}

/// Checks whether `root` is outside all denied system/home/config roots
/// (mirrors `safeProjectRoot` in `src/hub-memory-project-context.cjs`).
#[must_use]
pub fn is_safe_project_root(
    root: &Path,
    home_dir: Option<&Path>,
    t3_home: Option<&Path>,
    vault_dir: Option<&Path>,
) -> bool {
    if !root.is_absolute() || root.parent().is_none() {
        return false;
    }
    let canon_root = normalize_project_root(root);
    if canon_root.parent().is_none() {
        return false;
    }

    let mut denied: Vec<PathBuf> = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Library"),
    ];
    if let Some(home) = home_dir {
        let canon_home = normalize_project_root(home);
        if canon_root == canon_home {
            return false;
        }
        denied.push(canon_home.join(".t3"));
        denied.push(canon_home.join(".codex"));
        denied.push(canon_home.join(".agents"));
        denied.push(canon_home.join(".config"));
        denied.push(canon_home.join("Applications"));
    }
    if let Some(t3h) = t3_home {
        denied.push(normalize_project_root(t3h));
    }
    if let Some(vd) = vault_dir {
        denied.push(normalize_project_root(vd));
    }

    !denied.into_iter().any(|base| {
        let canon_base = normalize_project_root(&base);
        canon_root == canon_base || canon_root.starts_with(&canon_base)
    })
}

/// Builds an [`EmbedProvider`] from an explicit URL, `T3_EMBED_URL`, or default loopback endpoint.
///
/// Passing `force_offline = true` or a URL value of `"none"`, `"offline"`, `"disabled"`, or `"off"`
/// selects [`NoopEmbedProvider`] so zero network calls are attempted.
pub fn build_embed_provider(
    explicit_url: Option<&str>,
    force_offline: bool,
) -> T3Result<Arc<dyn EmbedProvider>> {
    if force_offline && explicit_url.is_none() {
        return Ok(Arc::new(NoopEmbedProvider));
    }

    let env_url = env::var("T3_EMBED_URL").ok();
    let chosen = explicit_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| env_url.as_deref().map(str::trim).filter(|s| !s.is_empty()));

    let url = match chosen {
        Some(raw) => {
            let low = raw.to_ascii_lowercase();
            if matches!(low.as_str(), "none" | "offline" | "disabled" | "off") {
                return Ok(Arc::new(NoopEmbedProvider));
            }
            raw
        }
        None => DEFAULT_EMBED_URL,
    };

    let client = LoopbackHttpEmbedClient::new(url)?;
    Ok(Arc::new(client))
}

/// Opens a [`MemoryVault`] configured with host forbidden roots and the requested embed provider.
pub fn open_vault(
    vault_dir: Option<&Path>,
    embed_url: Option<&str>,
    force_offline: bool,
) -> T3Result<MemoryVault> {
    let resolved_dir = vault_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_vault_dir);
    let mut cfg = VaultConfig::new(resolved_dir);
    cfg.forbidden_roots = host_forbidden_roots();
    let provider = build_embed_provider(embed_url, force_offline)?;
    MemoryVault::open_with_config(cfg, provider)
}

/// Reads the trusted process-launch main-session thread ID from environment.
#[must_use]
pub fn trusted_launch_thread_id() -> Option<String> {
    for var in ["T3CODE_THREAD_ID", "T3_THREAD_ID"] {
        if let Ok(raw) = env::var(var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !trimmed.contains('\0') {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Resolves and verifies a trusted [`VerifiedProjectIdentity`] for `t3-hub mcp`.
///
/// Trusted sources (in priority order):
/// 1. Explicit CLI flag (`--project` / `--project-root`)
/// 2. Trusted `T3_PROJECT_ROOT` launch environment variable
/// 3. Registered T3 projects & threads in read-only `statev2.sqlite` verified
///    against `cwd` and bidirectional Git worktree registration (mirrors
///    `src/hub-memory-project-context.cjs`).
///
/// Ordinary unregistered `cwd` directories are NEVER blindly bound; when context
/// cannot be confirmed, returns `identity: None` with an explicit reason.
#[must_use]
pub fn resolve_mcp_binding(
    explicit_project_root: Option<&Path>,
    vault_dir: &Path,
) -> McpBindingResolution {
    let home_dir = env::var("HOME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let t3_home = env::var("T3CODE_HOME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    if let Some(explicit) = explicit_project_root {
        return bind_trusted_path(
            explicit,
            "cli-arg",
            home_dir.as_deref(),
            t3_home.as_deref(),
            vault_dir,
        );
    }

    if let Ok(env_root) = env::var("T3_PROJECT_ROOT") {
        let trimmed = env_root.trim();
        if !trimmed.is_empty() {
            return bind_trusted_path(
                Path::new(trimmed),
                "t3-env",
                home_dir.as_deref(),
                t3_home.as_deref(),
                vault_dir,
            );
        }
    }

    let Ok(cwd_raw) = env::current_dir() else {
        return McpBindingResolution::unbound("invalid_context");
    };
    let thread_id = env::var("T3CODE_THREAD_ID")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    resolve_t3_projection_context(
        &cwd_raw,
        home_dir.as_deref(),
        t3_home.as_deref(),
        thread_id.as_deref(),
        None,
        vault_dir,
    )
}

fn bind_trusted_path(
    candidate: &Path,
    source: &'static str,
    home_dir: Option<&Path>,
    t3_home: Option<&Path>,
    vault_dir: &Path,
) -> McpBindingResolution {
    if !candidate.is_absolute() {
        return McpBindingResolution::unbound("invalid_context");
    }
    let Ok(identity) = VerifiedProjectIdentity::bind(candidate) else {
        return McpBindingResolution::unbound("invalid_context");
    };
    if identity.verify_unchanged().is_err() {
        return McpBindingResolution::unbound("invalid_context");
    }
    if !is_safe_project_root(
        identity.canonical_root(),
        home_dir,
        t3_home,
        Some(vault_dir),
    ) {
        return McpBindingResolution::unbound("invalid_context");
    }
    McpBindingResolution::bound(identity, source)
}

fn canonical_dir_or_none(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let real = fs::canonicalize(path).ok()?;
    if fs::metadata(&real).ok()?.is_dir() {
        Some(real)
    } else {
        None
    }
}

fn select_t3_state_db(
    explicit_db: Option<&Path>,
    home_dir: Option<&Path>,
    t3_home: Option<&Path>,
) -> Result<PathBuf, &'static str> {
    if let Some(db) = explicit_db {
        if !db.is_absolute() {
            return Err("invalid_context");
        }
        return Ok(db.to_path_buf());
    }
    if let Some(t3h) = t3_home {
        if !t3h.is_absolute() {
            return Err("invalid_context");
        }
        let candidates = [
            t3h.join("statev2.sqlite"),
            t3h.join("userdata").join("statev2.sqlite"),
        ];
        let mut present = Vec::new();
        for file in &candidates {
            match fs::metadata(file) {
                Ok(meta) => {
                    if !meta.is_file() {
                        return Err("database_unavailable");
                    }
                    present.push(file.clone());
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err("database_unavailable"),
            }
        }
        if present.len() > 1 {
            return Err("database_ambiguous");
        }
        return Ok(present
            .into_iter()
            .next()
            .unwrap_or_else(|| candidates[0].clone()));
    }
    let Some(home) = home_dir else {
        return Err("database_missing");
    };
    Ok(home.join(".t3").join("userdata").join("statev2.sqlite"))
}

fn resolve_session_project_root(
    workspace_root: &Path,
    worktree_path: Option<&Path>,
) -> Option<PathBuf> {
    let project = canonical_dir_or_none(workspace_root)?;
    let Some(wt_raw) = worktree_path else {
        return Some(project);
    };
    let target = canonical_dir_or_none(wt_raw)?;
    let project_ctx = resolve_worktree_context(&project).ok()?;
    let target_ctx = resolve_worktree_context(&target).ok()?;
    let project_repo = normalize_project_root(&project_ctx.canonical_project_root);
    let target_repo = normalize_project_root(&target_ctx.canonical_project_root);
    if project_repo != target_repo {
        return None;
    }
    let project_checkout = normalize_project_root(&project_ctx.worktree_path);
    let target_checkout = normalize_project_root(&target_ctx.worktree_path);
    let project_rel = project.strip_prefix(&project_checkout).ok()?;
    let target_rel = target.strip_prefix(&target_checkout).ok()?;
    if !target_rel.as_os_str().is_empty() && target_rel != project_rel {
        return None;
    }
    let candidate = if target_rel.as_os_str().is_empty() {
        target_checkout.join(project_rel)
    } else {
        target
    };
    let real = canonical_dir_or_none(&candidate)?;
    let real_rel = real.strip_prefix(&target_checkout).ok()?;
    if real_rel != project_rel {
        return None;
    }
    let real_canon = canonical_project_path(&real).ok()?;
    let proj_canon = canonical_project_path(&project).ok()?;
    if real_canon != proj_canon {
        return None;
    }
    Some(real)
}

#[derive(Debug, Clone)]
struct ProjectionProject {
    project_id: String,
    workspace_root: String,
}

#[derive(Debug, Clone)]
struct ProjectionThread {
    project_id: String,
    payload_valid: i64,
    worktree_path: Option<String>,
}

#[cfg(test)]
thread_local! {
    static PROJECTION_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Resolves a T3 project context strictly from `statev2.sqlite` projections + `cwd`
/// (Rust port of `resolveMemoryProjectContext` in `src/hub-memory-project-context.cjs`).
#[must_use]
pub fn resolve_t3_projection_context(
    cwd_raw: &Path,
    home_dir: Option<&Path>,
    t3_home: Option<&Path>,
    thread_id: Option<&str>,
    explicit_db: Option<&Path>,
    vault_dir: &Path,
) -> McpBindingResolution {
    #[cfg(test)]
    PROJECTION_LOOKUPS.set(PROJECTION_LOOKUPS.get() + 1);

    let Some(cwd) = canonical_dir_or_none(cwd_raw) else {
        return McpBindingResolution::unbound("invalid_context");
    };
    if !is_safe_project_root(&cwd, home_dir, t3_home, Some(vault_dir)) {
        return McpBindingResolution::unbound("invalid_context");
    }

    let db_path = match select_t3_state_db(explicit_db, home_dir, t3_home) {
        Ok(p) => p,
        Err(reason) => return McpBindingResolution::unbound(reason),
    };
    match fs::metadata(&db_path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return McpBindingResolution::unbound("database_unavailable"),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return McpBindingResolution::unbound("database_missing");
        }
        Err(_) => return McpBindingResolution::unbound("database_unavailable"),
    }

    let Ok(conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return McpBindingResolution::unbound("database_unavailable");
    };
    if conn.execute_batch("PRAGMA query_only=ON; BEGIN").is_err() {
        return McpBindingResolution::unbound("database_unavailable");
    }

    let result = query_t3_projection(&conn, &cwd, home_dir, t3_home, thread_id, vault_dir);
    let _ = conn.execute_batch("ROLLBACK");
    result
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>, ()> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql).map_err(|_| ())?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|_| ())?;
    let mut cols = HashSet::new();
    for name in rows {
        cols.insert(name.map_err(|_| ())?);
    }
    Ok(cols)
}

fn query_t3_projection(
    conn: &Connection,
    cwd: &Path,
    home_dir: Option<&Path>,
    t3_home: Option<&Path>,
    thread_id: Option<&str>,
    vault_dir: &Path,
) -> McpBindingResolution {
    let Ok(project_cols) = table_columns(conn, "projection_projects") else {
        return McpBindingResolution::unbound("database_unavailable");
    };
    let Ok(thread_cols) = table_columns(conn, "orchestration_v2_projection_threads") else {
        return McpBindingResolution::unbound("database_unavailable");
    };
    if !project_cols.contains("project_id")
        || !project_cols.contains("workspace_root")
        || !thread_cols.contains("thread_id")
        || !thread_cols.contains("project_id")
        || !thread_cols.contains("payload_json")
    {
        return McpBindingResolution::unbound("schema_unavailable");
    }

    let project_has_deleted = project_cols.contains("deleted_at");
    let thread_has_deleted = thread_cols.contains("deleted_at");

    let project_sql = if project_has_deleted {
        "SELECT project_id, workspace_root FROM projection_projects WHERE deleted_at IS NULL OR deleted_at = ''"
    } else {
        "SELECT project_id, workspace_root FROM projection_projects"
    };

    let Ok(mut proj_stmt) = conn.prepare(project_sql) else {
        return McpBindingResolution::unbound("database_unavailable");
    };
    let Ok(proj_iter) = proj_stmt.query_map([], |row| {
        Ok(ProjectionProject {
            project_id: row.get::<_, String>(0)?,
            workspace_root: row.get::<_, String>(1)?,
        })
    }) else {
        return McpBindingResolution::unbound("database_unavailable");
    };

    let mut projects = Vec::new();
    for p in proj_iter.flatten() {
        projects.push(p);
    }

    let mut by_id: HashMap<String, Option<ProjectionProject>> = HashMap::new();
    for project in &projects {
        if project.project_id.is_empty() {
            continue;
        }
        by_id
            .entry(project.project_id.clone())
            .and_modify(|slot| *slot = None)
            .or_insert_with(|| Some(project.clone()));
    }

    let make_candidate = |project: &ProjectionProject, wt: Option<&Path>| -> Option<PathBuf> {
        let root = resolve_session_project_root(Path::new(&project.workspace_root), wt)?;
        if is_safe_project_root(&root, home_dir, t3_home, Some(vault_dir)) {
            Some(root)
        } else {
            None
        }
    };

    let payload_valid_expr = "(CASE \
        WHEN payload_json IS NULL OR payload_json = '' THEN 1 \
        WHEN json_valid(payload_json) = 0 THEN 0 \
        WHEN json_type(payload_json) <> 'object' THEN 0 \
        WHEN COALESCE(json_type(payload_json, '$.worktreePath'), 'null') NOT IN ('null', 'text') THEN 0 \
        ELSE 1 END)";
    let extracted_path_expr = format!(
        "(CASE WHEN {payload_valid_expr} = 1 AND payload_json IS NOT NULL AND payload_json <> '' \
        THEN json_extract(payload_json, '$.worktreePath') ELSE NULL END)"
    );
    let deleted_filter = if thread_has_deleted {
        " AND (deleted_at IS NULL OR deleted_at = '')"
    } else {
        ""
    };

    // Case 1: Explicit launch thread ID (`T3CODE_THREAD_ID`).
    if let Some(tid) = thread_id.map(str::trim).filter(|s| !s.is_empty()) {
        let sql = format!(
            "SELECT project_id, {payload_valid_expr} AS payload_valid, {extracted_path_expr} AS worktree_path \
             FROM orchestration_v2_projection_threads WHERE thread_id = ?1{deleted_filter}"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            return McpBindingResolution::unbound("database_unavailable");
        };
        let Ok(rows) = stmt.query_map([tid], |row| {
            Ok(ProjectionThread {
                project_id: row.get::<_, String>(0)?,
                payload_valid: row.get::<_, i64>(1)?,
                worktree_path: row.get::<_, Option<String>>(2)?,
            })
        }) else {
            return McpBindingResolution::unbound("database_unavailable");
        };
        let threads: Vec<ProjectionThread> = rows.filter_map(Result::ok).collect();
        if threads.is_empty() {
            return McpBindingResolution::unbound("thread_not_found");
        }
        if threads.len() != 1 {
            return McpBindingResolution::unbound("invalid_context");
        }
        let thread = &threads[0];
        if thread.payload_valid != 1 {
            return McpBindingResolution::unbound("invalid_context");
        }
        let Some(Some(project)) = by_id.get(&thread.project_id) else {
            return McpBindingResolution::unbound("invalid_context");
        };

        let workspace = canonical_dir_or_none(Path::new(&project.workspace_root));
        if let Some(ref ws) = workspace
            && projects.iter().any(|other| {
                other.project_id != project.project_id
                    && canonical_dir_or_none(Path::new(&other.workspace_root)).as_ref() == Some(ws)
            })
        {
            return McpBindingResolution::unbound("ambiguous");
        }

        let wt_path = thread
            .worktree_path
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(Path::new);
        if let Some(wtp) = wt_path
            && !wtp.is_absolute()
        {
            return McpBindingResolution::unbound("invalid_context");
        }

        let Some(project_root) = make_candidate(project, wt_path) else {
            return McpBindingResolution::unbound("invalid_context");
        };
        let worktree_root = wt_path.and_then(canonical_dir_or_none);
        if wt_path.is_some() && worktree_root.is_none() {
            return McpBindingResolution::unbound("invalid_context");
        }
        if cwd != project_root && worktree_root.as_deref() != Some(cwd) {
            return McpBindingResolution::unbound("cwd_mismatch");
        }

        let Ok(identity) = VerifiedProjectIdentity::bind(&project_root) else {
            return McpBindingResolution::unbound("invalid_context");
        };
        return McpBindingResolution::bound(identity, "t3-thread");
    }

    // Case 2: Match `cwd` against registered projects and verified linked worktrees.
    let mut candidates: HashMap<PathBuf, (HashSet<&'static str>, HashSet<String>)> = HashMap::new();
    let insert_candidate =
        |map: &mut HashMap<PathBuf, (HashSet<&'static str>, HashSet<String>)>,
         root: PathBuf,
         source: &'static str,
         project_id: &str| {
            let entry = map.entry(root).or_default();
            entry.0.insert(source);
            entry.1.insert(project_id.to_owned());
        };

    for project in &projects {
        if canonical_dir_or_none(Path::new(&project.workspace_root)).as_deref() != Some(cwd) {
            continue;
        }
        if !matches!(by_id.get(&project.project_id), Some(Some(_))) {
            return McpBindingResolution::unbound("invalid_context");
        }
        let Some(root) = make_candidate(project, None) else {
            return McpBindingResolution::unbound("invalid_context");
        };
        insert_candidate(&mut candidates, root, "t3-workspace", &project.project_id);
    }

    let mut expanded_checkouts: HashSet<PathBuf> = HashSet::new();
    let expand_checkout_root =
        |checkout_root: &Path,
         expanded: &mut HashSet<PathBuf>,
         cand_map: &mut HashMap<PathBuf, (HashSet<&'static str>, HashSet<String>)>|
         -> Option<&'static str> {
            if expanded.contains(checkout_root) {
                return None;
            }
            let Ok(checkout) = resolve_worktree_context(checkout_root) else {
                return Some("invalid_context");
            };
            if canonical_dir_or_none(&checkout.worktree_path).as_deref() != Some(checkout_root) {
                return None;
            }
            expanded.insert(checkout_root.to_path_buf());
            let Some(repository) = canonical_dir_or_none(&checkout.canonical_project_root) else {
                return Some("invalid_context");
            };
            for registered in &projects {
                let reg_path = Path::new(&registered.workspace_root);
                if !reg_path.is_absolute() {
                    continue;
                }
                let Ok(reg_ctx) = resolve_worktree_context(reg_path) else {
                    continue;
                };
                if canonical_dir_or_none(&reg_ctx.canonical_project_root).as_ref()
                    != Some(&repository)
                {
                    continue;
                }
                if !matches!(by_id.get(&registered.project_id), Some(Some(_))) {
                    return Some("invalid_context");
                }
                let Some(mapped) = make_candidate(registered, Some(checkout_root)) else {
                    return Some("invalid_context");
                };
                insert_candidate(cand_map, mapped, "t3-worktree", &registered.project_id);
            }
            None
        };

    if candidates.contains_key(cwd)
        && let Some(err) = expand_checkout_root(cwd, &mut expanded_checkouts, &mut candidates)
    {
        return McpBindingResolution::unbound(err);
    }

    let mut inside_unmatched_worktree = false;
    let worktrees_sql = format!(
        "SELECT project_id, {payload_valid_expr} AS payload_valid, {extracted_path_expr} AS worktree_path \
         FROM orchestration_v2_projection_threads \
         WHERE {payload_valid_expr} = 1 AND {extracted_path_expr} IS NOT NULL AND {extracted_path_expr} <> ''{deleted_filter}"
    );
    let Ok(mut wt_stmt) = conn.prepare(&worktrees_sql) else {
        return McpBindingResolution::unbound("database_unavailable");
    };
    let Ok(wt_rows) = wt_stmt.query_map([], |row| {
        Ok(ProjectionThread {
            project_id: row.get::<_, String>(0)?,
            payload_valid: row.get::<_, i64>(1)?,
            worktree_path: row.get::<_, Option<String>>(2)?,
        })
    }) else {
        return McpBindingResolution::unbound("database_unavailable");
    };

    let mut considered: HashSet<(String, PathBuf)> = HashSet::new();
    for thread in wt_rows.filter_map(Result::ok) {
        let Some(wt_str) = thread.worktree_path.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(wt_root) = canonical_dir_or_none(Path::new(wt_str)) else {
            continue;
        };
        if !cwd.starts_with(&wt_root) {
            continue;
        }
        if !considered.insert((thread.project_id.clone(), wt_root.clone())) {
            continue;
        }
        let project_opt = by_id.get(&thread.project_id).and_then(Option::as_ref);
        let mapped_root = project_opt.and_then(|p| make_candidate(p, Some(Path::new(wt_str))));
        let Some(root) = mapped_root else {
            // Check whether this historical thread belongs to a different subproject in the same repo.
            if let Some(proj) = project_opt
                && let Some(ws) = canonical_dir_or_none(Path::new(&proj.workspace_root))
                && let Ok(src) = resolve_worktree_context(&ws)
                && cwd != wt_root
                && let Ok(tgt) = resolve_worktree_context(&wt_root)
                && let (Some(src_root), Some(tgt_root), Some(src_repo), Some(tgt_repo)) = (
                    canonical_dir_or_none(&src.worktree_path),
                    canonical_dir_or_none(&tgt.worktree_path),
                    canonical_dir_or_none(&src.canonical_project_root),
                    canonical_dir_or_none(&tgt.canonical_project_root),
                )
                && src_repo == tgt_repo
                && let Ok(rel) = ws.strip_prefix(&src_root)
                && tgt_root.join(rel) != cwd
            {
                continue;
            }
            return McpBindingResolution::unbound("invalid_context");
        };

        if let Some(proj) = project_opt {
            if cwd == wt_root || cwd == root {
                insert_candidate(&mut candidates, root, "t3-worktree", &proj.project_id);
            } else {
                inside_unmatched_worktree = true;
            }
        }

        if cwd == wt_root
            && let Some(err) =
                expand_checkout_root(&wt_root, &mut expanded_checkouts, &mut candidates)
        {
            return McpBindingResolution::unbound(err);
        }
    }

    if candidates.is_empty() {
        return McpBindingResolution::unbound(if inside_unmatched_worktree {
            "cwd_mismatch"
        } else {
            "unmatched"
        });
    }
    if candidates.len() != 1 {
        return McpBindingResolution::unbound("ambiguous");
    }

    let Some((project_root, (sources, project_ids))) = candidates.into_iter().next() else {
        return McpBindingResolution::unbound("unmatched");
    };
    if project_ids.len() != 1 {
        return McpBindingResolution::unbound("ambiguous");
    }

    let source = if sources.contains("t3-workspace") {
        "t3-workspace"
    } else {
        "t3-worktree"
    };
    let Ok(identity) = VerifiedProjectIdentity::bind(&project_root) else {
        return McpBindingResolution::unbound("invalid_context");
    };
    McpBindingResolution::bound(identity, source)
}

/// Adapter bridging [`MemoryVault`] to the object-safe [`MemoryBackend`] trait of `t3-mcp`.
pub struct VaultMemoryAdapter {
    vault: OnceCell<Arc<MemoryVault>>,
    dir: PathBuf,
    embed_url: Option<String>,
}

impl VaultMemoryAdapter {
    pub fn new(vault: Arc<MemoryVault>) -> Self {
        Self {
            dir: vault.vault_dir().to_owned(),
            vault: OnceCell::from(vault),
            embed_url: None,
        }
    }

    pub fn lazy(dir: PathBuf, embed_url: Option<String>) -> Self {
        Self {
            vault: OnceCell::new(),
            dir,
            embed_url,
        }
    }

    // Called only after the server has checked live access and pinned identity.
    fn vault(&self) -> T3Result<&MemoryVault> {
        if self.vault.get().is_none() {
            let vault = open_vault(Some(&self.dir), self.embed_url.as_deref(), false)?;
            let _ = self.vault.set(Arc::new(vault));
        }
        self.vault
            .get()
            .map(Arc::as_ref)
            .ok_or_else(|| T3Error::Other("vault initialization failed".into()))
    }

    fn search_error(err: T3Error) -> SearchResponse {
        SearchResponse {
            ok: false,
            project_slug: None,
            items: Vec::new(),
            error: Some(err.to_string()),
        }
    }
}

impl MemoryBackend for VaultMemoryAdapter {
    fn status(&self, identity: &VerifiedProjectIdentity) -> T3Result<Value> {
        identity.verify_unchanged()?;
        let canonical = identity.canonical_project_path();
        let wt = identity.worktree();
        let slug = identity.canonical_slug();
        let db_exists = self.dir.join("index.sqlite").try_exists()?;
        let indexed = if db_exists {
            self.vault()?.indexed_vector_count_for_identity(identity)?
        } else {
            0
        };

        Ok(json!({
            "ok": true,
            "state": "enabled",
            "vaultAvailable": db_exists,
            "vaultDir": self.dir.to_string_lossy(),
            "projectSlug": slug,
            "canonicalProjectRoot": canonical.to_string_lossy(),
            "isLinkedWorktree": wt.is_linked_worktree,
            "worktreeId": wt.worktree_id,
            "branchName": wt.branch_name,
            "indexedVectors": indexed,
        }))
    }

    fn search(&self, identity: &VerifiedProjectIdentity, req: &SearchRequest) -> SearchResponse {
        self.vault()
            .and_then(|v| v.search_with_identity(identity, req))
            .unwrap_or_else(Self::search_error)
    }

    fn search_detailed(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> SearchDetailedResponse {
        self.vault()
            .and_then(|v| v.search_detailed_with_identity(identity, req))
            .unwrap_or_else(|err| SearchDetailedResponse {
                response: Self::search_error(err),
                drift_warnings: Default::default(),
            })
    }

    fn session_start(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> SearchResponse {
        let scope_filter = req
            .scope_filter
            .unwrap_or(t3_protocol::memory::ScopeFilter::Auto);
        self.vault()
            .and_then(|v| {
                v.session_start_scoped_with_identity(
                    identity,
                    scope_filter,
                    req.limit.unwrap_or(20) as usize,
                )
            })
            .unwrap_or_else(Self::search_error)
    }

    fn read(&self, identity: &VerifiedProjectIdentity, req: &SearchRequest) -> SearchResponse {
        self.search(identity, req)
    }

    fn write(&self, identity: &VerifiedProjectIdentity, req: &SaveRequest) -> T3Result<Value> {
        let options = SaveOptions {
            auto_evolve: req.auto_evolve.unwrap_or(true),
        };
        let detailed = self
            .vault()?
            .save_detailed_with_identity(identity, req, options)?;
        serde_json::to_value(detailed)
            .map_err(|err| T3Error::Protocol(format!("failed to serialize save response: {err}")))
    }

    fn export_spec(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &t3_protocol::memory::ExportSpecRequest,
    ) -> T3Result<Value> {
        self.vault()?.export_spec_with_identity(identity, req)
    }
    fn candidate_review(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &t3_protocol::memory::CandidateReviewRequest,
    ) -> T3Result<Value> {
        self.vault()?.candidate_review_with_identity(identity, req)
    }
    fn consolidate(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ConsolidateRequest,
    ) -> T3Result<Value> {
        let resp = self.vault()?.consolidate_with_identity(identity, req)?;
        serde_json::to_value(resp)
            .map_err(|err| T3Error::Protocol(format!("failed to serialize consolidate: {err}")))
    }

    fn rollback(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &RollbackRequest,
    ) -> RollbackResponse {
        match self
            .vault()
            .and_then(|v| v.rollback_with_identity(identity, req))
        {
            Ok(resp) => resp,
            Err(err) => RollbackResponse {
                ok: false,
                action: None,
                restored_from_version: None,
                restored_from_revision_id: None,
                item: None,
                error: Some(err.to_string()),
            },
        }
    }

    fn micro_index(&self, identity: &VerifiedProjectIdentity) -> Option<String> {
        if !self.dir.join("index.sqlite").is_file() {
            return None;
        }
        let resp = self
            .vault()
            .ok()?
            .build_micro_index_with_identity(
                identity,
                &MicroIndexRequest {
                    project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
                    project_slug: None,
                    max_chars: Some(1400),
                    limit: None,
                    shared_only: false,
                },
            )
            .ok()?;
        if !resp.ok || resp.empty || resp.text.trim().is_empty() {
            return None;
        }
        Some(resp.text)
    }
}

/// Safe file-backed implementation of [`PlanBackend`] writing under `<hub_dir>/task-plans/`
/// in 100% contract alignment with `src/hub-task-board.cjs`.
pub struct LocalPlanBackend {
    plans_dir: PathBuf,
    default_project_root: Option<String>,
    trusted_thread_id: Option<String>,
}

impl LocalPlanBackend {
    /// Creates a new plan backend storing checklists under `plans_dir`, reading
    /// any trusted main-session thread ID from the process launch environment.
    #[must_use]
    pub fn new(plans_dir: PathBuf, default_project_root: Option<String>) -> Self {
        Self {
            plans_dir,
            default_project_root,
            trusted_thread_id: trusted_launch_thread_id(),
        }
    }

    /// Overrides the trusted main-session thread ID (primarily for deterministic tests).
    #[cfg(test)]
    #[must_use]
    pub fn with_trusted_thread_id(mut self, thread_id: Option<String>) -> Self {
        self.trusted_thread_id = thread_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self
    }

    fn resolve_plan_scope(
        &self,
        identity: Option<&VerifiedProjectIdentity>,
        args: &Value,
    ) -> T3Result<(String, String)> {
        // Always prioritize confirmed main-session thread identity over tool arguments.
        let thread_id = if let Some(trusted) = &self.trusted_thread_id {
            trusted.clone()
        } else {
            args.get("threadId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_default()
        };
        if thread_id.len() > 256 || thread_id.chars().any(|c| c.is_control()) {
            return Err(T3Error::Protocol("invalid plan threadId".to_owned()));
        }

        // Prioritize bound VerifiedProjectIdentity over tool arguments.
        let raw_project_root = if let Some(id) = identity {
            id.verify_unchanged()?;
            id.canonical_root().to_string_lossy().into_owned()
        } else if let Some(default_root) = &self.default_project_root {
            default_root.clone()
        } else {
            args.get("projectRoot")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_default()
        };

        let project_root = if raw_project_root.is_empty() {
            String::new()
        } else {
            let p = Path::new(&raw_project_root);
            if !p.is_absolute() || raw_project_root.contains('\0') {
                return Err(T3Error::Protocol(
                    "plan projectRoot must be an absolute path".to_owned(),
                ));
            }
            normalize_project_root(p).to_string_lossy().into_owned()
        };

        if thread_id.is_empty() && project_root.is_empty() {
            return Err(T3Error::Protocol(
                "updatePlan requires threadId or projectRoot".to_owned(),
            ));
        }

        Ok((thread_id, project_root))
    }
}

/// Computes the exact plan filename matching `planFileKey()` in `src/hub-task-board.cjs`.
#[must_use]
pub fn plan_file_key(thread_id: &str, project_root: &str) -> String {
    let tid = thread_id.trim();
    let canonical_root = if project_root.trim().is_empty() {
        String::new()
    } else {
        normalize_project_root(Path::new(project_root.trim()))
            .to_string_lossy()
            .into_owned()
    };

    if tid == "__NEW__" {
        let scope = if canonical_root.is_empty() {
            tid.to_owned()
        } else {
            format!("{tid}::{canonical_root}")
        };
        return format!("t-NEW.{}", sha256_hex(scope.as_bytes()));
    }
    if !tid.is_empty() && !canonical_root.is_empty() {
        return format!(
            "t-p.{}",
            sha256_hex(format!("{tid}::{canonical_root}").as_bytes())
        );
    }
    if !tid.is_empty() {
        let slug = plan_slugify(tid);
        if slug == tid {
            return format!("t-{slug}");
        }
        return format!("t-.{}", sha256_hex(tid.as_bytes()));
    }
    if !canonical_root.is_empty() {
        return format!("p-{}", sha256_hex(canonical_root.as_bytes()));
    }
    "default".to_owned()
}

fn plan_slugify(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "project".to_owned();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        let mapped = if ch == '/'
            || ch == '\\'
            || (ch as u32) <= 0x1f
            || (ch as u32) == 0x7f
            || ch.is_whitespace()
            || ch == '_'
        {
            Some('-')
        } else if ch.is_alphanumeric() || ch == '-' {
            Some(ch)
        } else {
            None
        };
        if let Some(c) = mapped {
            if c == '-' {
                if !prev_dash && !out.is_empty() {
                    out.push('-');
                    prev_dash = true;
                }
            } else {
                out.push(c);
                prev_dash = false;
            }
        }
    }
    let clean = out.trim_matches('-');
    let truncated: String = clean.chars().take(80).collect();
    if truncated.is_empty() {
        "project".to_owned()
    } else {
        truncated
    }
}

impl PlanBackend for LocalPlanBackend {
    fn update_plan(
        &self,
        identity: Option<&VerifiedProjectIdentity>,
        args: &Value,
    ) -> T3Result<Value> {
        let (thread_id, project_root) = self.resolve_plan_scope(identity, args)?;
        fs::create_dir_all(&self.plans_dir)?;
        let guard = SafePathGuard::new(&self.plans_dir)?;
        let key = plan_file_key(&thread_id, &project_root);
        let _lock = acquire_task_board_lock(&guard, &key)?;
        let filename = format!("{key}.json");

        if args.get("clear").and_then(Value::as_bool) == Some(true) {
            let deleted = match guard.remove_file_safe(&filename) {
                Ok(()) => 1_u64,
                Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => 0_u64,
                Err(err) => return Err(err),
            };
            return Ok(json!({
                "ok": true,
                "cleared": true,
                "deleted": deleted,
                "threadId": thread_id,
                "projectRoot": project_root,
            }));
        }

        let Some(raw_steps) = args.get("steps").and_then(Value::as_array) else {
            return Err(T3Error::Protocol("steps array required".to_owned()));
        };

        let mut normalized_steps = Vec::with_capacity(raw_steps.len());
        for (idx, step) in raw_steps.iter().enumerate() {
            let Some(obj) = step.as_object() else {
                return Err(T3Error::Protocol("each step must be an object".to_owned()));
            };
            let text = obj
                .get("text")
                .or_else(|| obj.get("title"))
                .or_else(|| obj.get("content"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| T3Error::Protocol("step.text required".to_owned()))?;
            let status_raw = obj
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            let status = normalize_step_status(status_raw);
            let id = obj
                .get("id")
                .or_else(|| obj.get("stepId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("step-{}", idx + 1));

            let mut step_obj = Map::new();
            step_obj.insert("id".to_owned(), Value::String(id));
            step_obj.insert("text".to_owned(), Value::String(text.to_owned()));
            step_obj.insert("status".to_owned(), Value::String(status.to_owned()));
            if let Some(note) = obj.get("note").and_then(Value::as_str).map(str::trim)
                && !note.is_empty()
            {
                step_obj.insert("note".to_owned(), Value::String(note.to_owned()));
            }
            if let Some(dur) = obj.get("durationMs").and_then(Value::as_f64)
                && dur.is_finite()
            {
                step_obj.insert("durationMs".to_owned(), json!(dur));
            }
            normalized_steps.push(Value::Object(step_obj));
        }

        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let background = args
            .get("background")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");

        let mut doc = Map::new();
        doc.insert("threadId".to_owned(), Value::String(thread_id));
        doc.insert("projectRoot".to_owned(), Value::String(project_root));
        doc.insert("title".to_owned(), Value::String(title.to_owned()));
        doc.insert(
            "background".to_owned(),
            Value::String(background.to_owned()),
        );
        doc.insert("steps".to_owned(), Value::Array(normalized_steps.clone()));
        doc.insert(
            "updatedAt".to_owned(),
            Value::String(t3_memory::time::now_iso()),
        );

        let mut encoded = serde_json::to_vec_pretty(&Value::Object(doc.clone()))
            .map_err(|err| T3Error::Protocol(format!("failed to encode plan JSON: {err}")))?;
        encoded.push(b'\n');
        if encoded.len() > MAX_PLAN_BYTES {
            return Err(T3Error::Protocol(format!(
                "plan payload exceeds maximum size of {MAX_PLAN_BYTES} bytes"
            )));
        }
        guard.write_atomic_private(&filename, &encoded, 0o600)?;

        Ok(json!({
            "ok": true,
            "plan": Value::Object(doc),
            "stepCount": normalized_steps.len(),
        }))
    }
}

fn normalize_step_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "done" | "complete" | "completed" | "finish" | "finished" | "✓" | "✔" | "x" | "checked" => {
            "completed"
        }
        "running" | "active" | "in_progress" | "in-progress" | "inprogress" | "current" | "◉"
        | "/" | "~" | "进行中" | "working" | "started" => "in_progress",
        "cancelled" | "canceled" | "cancel" | "skipped" | "skip" | "failed" | "error" => {
            "cancelled"
        }
        _ => "pending",
    }
}

/// Read skills from the bound project, local providers and installed Hub packages.
pub struct LocalSkillBackend {
    hub_dir: PathBuf,
    home: Option<PathBuf>,
}

fn skill_dirs(root: &Path, depth: usize, dirs: &mut Vec<PathBuf>) {
    if SafePathGuard::open_existing_dir_no_follow(root).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut children: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .map(|entry| entry.path())
        .collect();
    children.sort();
    for child in children {
        if child
            .file_name()
            .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
        {
            dirs.push(child.clone());
        }
        if depth > 0 {
            skill_dirs(&child, depth - 1, dirs);
        }
    }
}

fn read_skill_text(guard: &SafePathGuard, relative: &str) -> T3Result<(String, u64)> {
    use std::io::Read;
    let file = guard.open_regular_nofollow(relative)?;
    let size = file.metadata()?.len();
    let mut bytes = Vec::new();
    file.take(SKILL_READ_MAX_BYTES).read_to_end(&mut bytes)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), size))
}

fn skill_metadata(content: &str, slug: &str) -> (String, String) {
    let text = content.replace("\r\n", "\n");
    let (header, body) = text
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---"))
        .unwrap_or(("", &text));
    let field = |key: &str| {
        header
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .map(|v| v.trim().trim_matches(['"', '\'']))
            .filter(|s| !s.is_empty())
    };
    let name = field("name:")
        .or_else(|| {
            body.lines()
                .find_map(|line| line.strip_prefix("# "))
                .map(str::trim)
        })
        .unwrap_or(slug);
    let description = field("description:")
        .or_else(|| {
            body.lines()
                .map(str::trim)
                .find(|s| !s.is_empty() && !s.starts_with('#'))
        })
        .unwrap_or("");
    (name.to_owned(), description.chars().take(200).collect())
}

impl LocalSkillBackend {
    #[must_use]
    pub fn new(hub_dir: PathBuf) -> Self {
        let home = hub_dir
            .parent()
            .filter(|p| p.file_name().is_some_and(|name| name == ".t3"))
            .and_then(Path::parent)
            .map(Path::to_owned)
            .or_else(|| env::var_os("HOME").map(PathBuf::from));
        Self { hub_dir, home }
    }

    fn candidates(&self, identity: Option<&VerifiedProjectIdentity>) -> T3Result<Vec<PathBuf>> {
        let mut dirs = Vec::new();
        if let Some(id) = identity {
            id.verify_unchanged()?;
            for rel in [".agents/skills", ".claude/skills", ".codex/skills"] {
                skill_dirs(&id.canonical_root().join(rel), 0, &mut dirs);
            }
        }
        skill_dirs(&self.hub_dir.join("skills"), 0, &mut dirs);
        if let Some(home) = &self.home {
            for rel in [
                ".agents/skills",
                ".zcode/skills",
                ".claude/skills",
                ".config/muse/skills",
                ".pi/agent/skills",
                ".codex/skills",
            ] {
                skill_dirs(&home.join(rel), 0, &mut dirs);
            }
            let mut profiles = Vec::new();
            skill_dirs(
                &home.join(".t3/userdata/providers/antigravity"),
                0,
                &mut profiles,
            );
            for profile in profiles {
                skill_dirs(&profile.join("config/skills"), 0, &mut dirs);
            }
        }
        skill_dirs(&self.hub_dir.join("packages"), 4, &mut dirs);
        Ok(dirs)
    }
}

impl SkillBackend for LocalSkillBackend {
    fn read_skill(
        &self,
        slug: &str,
        relative_path: Option<&str>,
        identity: Option<&VerifiedProjectIdentity>,
    ) -> T3Result<Value> {
        let slug = slug.trim();
        if slug.is_empty() || slug.contains(['/', '\\', '\0']) || slug.contains("..") {
            return Err(T3Error::Protocol(format!("invalid skill slug: {slug}")));
        }
        let relative = relative_path.unwrap_or("SKILL.md");
        t3_mcp::backend::validate_skill_path(relative)?;
        let mut dirs = self.candidates(identity)?;
        let rank = |id: &str| {
            if id == slug {
                0
            } else if id.eq_ignore_ascii_case(slug) {
                1
            } else {
                2
            }
        };
        dirs.sort_by_key(|dir| rank(dir.file_name().and_then(|s| s.to_str()).unwrap_or("")));
        for dir in dirs {
            let Some(id) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(&dir) else {
                continue;
            };
            let Ok(meta) = read_skill_text(&guard, "SKILL.md") else {
                continue;
            };
            let (name, description) = skill_metadata(&meta.0, id);
            if rank(id) == 2 && !name.eq_ignore_ascii_case(slug) {
                continue;
            }
            if let Some(bound) = identity {
                bound.verify_unchanged()?;
            }
            let (content, size) = if relative == "SKILL.md" {
                meta
            } else {
                read_skill_text(&guard, relative)?
            };
            return Ok(json!({
                "ok":true, "slug":id, "name":name, "description":description,
                "path":dir.join(relative), "relativePath":relative, "content":content,
                "truncated":size > SKILL_READ_MAX_BYTES, "size":size,
            }));
        }
        Err(T3Error::Other(format!("skill not found: {slug}")))
    }
}

/// Local Rust + SQLite + Tree-sitter CodeGraph backend wiring [`t3_codegraph::CodeGraph`]
/// into `t3-mcp`'s [`CodeGraphBackend`] and [`CodeGraphHookBackend`] traits.
pub struct LocalCodeGraphBackend {
    hub_dir: PathBuf,
}

impl LocalCodeGraphBackend {
    /// Creates a new CodeGraph backend rooted at `hub_dir`.
    #[must_use]
    pub const fn new(hub_dir: PathBuf) -> Self {
        Self { hub_dir }
    }

    fn format_skeleton_block(skel: &ProjectSkeleton) -> Option<String> {
        if skel.total_files == 0 && skel.total_symbols == 0 {
            return None;
        }
        let mut out = format!(
            "[CodeGraph Skeleton] {} files, {} symbols, {} edges",
            skel.total_files, skel.total_symbols, skel.total_edges
        );
        if skel.cycle_count > 0 {
            out.push_str(&format!(", WARNING: {} module cycle(s)", skel.cycle_count));
        }
        if !skel.top_modules.is_empty() {
            let mods: Vec<String> = skel
                .top_modules
                .iter()
                .take(6)
                .map(|m| format!("{}({}f/{}s)", m.module, m.file_count, m.symbol_count))
                .collect();
            out.push_str("\n- Modules: ");
            out.push_str(&mods.join(", "));
        }
        if !skel.hub_symbols.is_empty() {
            let hubs: Vec<&str> = skel
                .hub_symbols
                .iter()
                .take(5)
                .map(String::as_str)
                .collect();
            out.push_str("\n- Hubs: ");
            out.push_str(&hubs.join("; "));
        }
        Some(out)
    }

    fn readonly_skeleton_inner(&self, identity: &VerifiedProjectIdentity) -> Option<String> {
        let cg = CodeGraph::open_readonly_offline(&self.hub_dir, identity).ok()??;
        let skel = cg.project_skeleton(6, 5).ok()?;
        Self::format_skeleton_block(&skel)
    }

    fn search_on_graph(
        cg: &CodeGraph,
        query: &str,
        kind: Option<&str>,
        path_prefix: Option<&str>,
        limit: usize,
    ) -> T3Result<Vec<t3_codegraph::SymbolHit>> {
        let cap = limit.clamp(1, 50);
        let norm_prefix = path_prefix
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_start_matches("./"));
        let fetch_limit = if norm_prefix.is_some() {
            cap.saturating_mul(3).clamp(1, 50)
        } else {
            cap
        };
        let mut hits = cg.search(query, None, kind, fetch_limit)?;
        if let Some(norm) = norm_prefix {
            hits.retain(|h| h.rel_path.starts_with(norm));
        }
        hits.truncate(cap);
        Ok(hits)
    }
}

impl CodeGraphHookBackend for LocalCodeGraphBackend {
    fn readonly_skeleton_summary(&self, identity: &VerifiedProjectIdentity) -> Option<String> {
        self.readonly_skeleton_inner(identity)
    }

    fn readonly_prompt_hits(
        &self,
        identity: &VerifiedProjectIdentity,
        prompt: &str,
        max_hits: usize,
    ) -> Option<String> {
        let tokens = t3_codegraph::query::extract_prompt_code_tokens(prompt);
        if tokens.is_empty() {
            return None;
        }
        let cg = CodeGraph::open_readonly_offline(&self.hub_dir, identity).ok()??;
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut lines: Vec<String> = Vec::new();
        let cap = max_hits.clamp(1, 5);

        for token in tokens.iter().take(4) {
            if lines.len() >= cap {
                break;
            }
            let Ok(hits) = cg.search(token, None, None, 3) else {
                continue;
            };
            for hit in hits {
                if lines.len() >= cap {
                    break;
                }
                if !seen_ids.insert(hit.id.clone()) {
                    continue;
                }
                let sig: String = hit.signature.chars().take(72).collect();
                lines.push(format!(
                    "- {} {} ({}:{}, callers={}): {}",
                    hit.kind,
                    hit.qualified_name,
                    hit.rel_path,
                    hit.line_start,
                    hit.caller_count,
                    sig
                ));
            }
        }
        if lines.is_empty() {
            return None;
        }
        Some(format!("[CodeGraph Hits]\n{}", lines.join("\n")))
    }
}

impl CodeGraphBackend for LocalCodeGraphBackend {
    fn status(&self, identity: &VerifiedProjectIdentity, refresh: bool) -> T3Result<Value> {
        if !refresh && let Some(ro) = CodeGraph::open_readonly_offline(&self.hub_dir, identity)? {
            let status = ro.status()?;
            let skeleton = ro.project_skeleton(8, 6)?;
            let bloat = ro.bloat_signals()?;
            return Ok(json!({
                "ok": true,
                "refreshed": false,
                "status": status,
                "skeleton": skeleton,
                "bloatSummary": {
                    "oversizedFiles": bloat.oversized_files.len(),
                    "oversizedFunctions": bloat.oversized_functions.len(),
                    "highParamFunctions": bloat.high_param_functions.len(),
                    "duplicateWheels": bloat.duplicate_wheels.len(),
                    "moduleCycles": bloat.module_cycles.len(),
                }
            }));
        }

        let (cg, sync) = CodeGraph::open_or_sync(&self.hub_dir, identity)?;
        let status = cg.status()?;
        let skeleton = cg.project_skeleton(8, 6)?;
        let bloat = cg.bloat_signals()?;
        Ok(json!({
            "ok": true,
            "refreshed": true,
            "sync": sync,
            "status": status,
            "skeleton": skeleton,
            "bloatSummary": {
                "oversizedFiles": bloat.oversized_files.len(),
                "oversizedFunctions": bloat.oversized_functions.len(),
                "highParamFunctions": bloat.high_param_functions.len(),
                "duplicateWheels": bloat.duplicate_wheels.len(),
                "moduleCycles": bloat.module_cycles.len(),
            }
        }))
    }

    fn search(
        &self,
        identity: &VerifiedProjectIdentity,
        query: &str,
        kind: Option<&str>,
        path_prefix: Option<&str>,
        limit: usize,
    ) -> T3Result<Value> {
        let (cg, sync) = CodeGraph::open_or_sync(&self.hub_dir, identity)?;
        let hits = Self::search_on_graph(&cg, query, kind, path_prefix, limit)?;
        Ok(json!({
            "ok": true,
            "query": query,
            "stale": sync.skipped_lock_busy,
            "count": hits.len(),
            "items": hits,
        }))
    }

    fn search_with_callers(
        &self,
        identity: &VerifiedProjectIdentity,
        query: &str,
        kind: Option<&str>,
        path_prefix: Option<&str>,
        limit: usize,
        include_callers: bool,
        max_caller_symbols: usize,
        callers_per_symbol: usize,
    ) -> T3Result<(Value, Vec<Value>)> {
        // Single CodeGraph sync snapshot for both symbol search and caller fan-out!
        let (cg, _sync) = CodeGraph::open_or_sync(&self.hub_dir, identity)?;
        let hits = Self::search_on_graph(&cg, query, kind, path_prefix, limit)?;
        let mut top_callers = Vec::new();
        if include_callers {
            let c_limit = callers_per_symbol.clamp(1, 50);
            for hit in hits.iter().take(max_caller_symbols) {
                if let Ok(callers) = cg.callers(&hit.id, 1, c_limit) {
                    top_callers.push(json!({
                        "symbol": hit.qualified_name,
                        "relPath": hit.rel_path,
                        "lineStart": hit.line_start,
                        "callers": callers,
                    }));
                }
            }
        }
        let items = serde_json::to_value(&hits).unwrap_or_else(|_| Value::Array(Vec::new()));
        Ok((items, top_callers))
    }

    fn callers(
        &self,
        identity: &VerifiedProjectIdentity,
        symbol: &str,
        depth: usize,
        limit: usize,
    ) -> T3Result<Value> {
        let (cg, sync) = CodeGraph::open_or_sync(&self.hub_dir, identity)?;
        let d = u32::try_from(depth.clamp(1, 4)).unwrap_or(2);
        let items = cg.callers(symbol, d, limit.clamp(1, 50))?;
        Ok(json!({
            "ok": true,
            "symbol": symbol,
            "depth": d,
            "stale": sync.skipped_lock_busy,
            "count": items.len(),
            "items": items,
        }))
    }

    fn callees(
        &self,
        identity: &VerifiedProjectIdentity,
        symbol: &str,
        depth: usize,
        limit: usize,
    ) -> T3Result<Value> {
        let (cg, sync) = CodeGraph::open_or_sync(&self.hub_dir, identity)?;
        let d = u32::try_from(depth.clamp(1, 4)).unwrap_or(2);
        let items = cg.callees(symbol, d, limit.clamp(1, 50))?;
        Ok(json!({
            "ok": true,
            "symbol": symbol,
            "depth": d,
            "stale": sync.skipped_lock_busy,
            "count": items.len(),
            "items": items,
        }))
    }

    fn impact(
        &self,
        identity: &VerifiedProjectIdentity,
        symbol: &str,
        depth: usize,
        limit: usize,
    ) -> T3Result<Value> {
        let (cg, sync) = CodeGraph::open_or_sync(&self.hub_dir, identity)?;
        let d = u32::try_from(depth.clamp(1, 4)).unwrap_or(3);
        let mut report = cg.impact(symbol, d)?;
        report.affected_symbols.truncate(limit.clamp(1, 50));
        Ok(json!({
            "ok": true,
            "stale": sync.skipped_lock_busy,
            "report": report,
        }))
    }

    fn readonly_skeleton_summary(&self, identity: &VerifiedProjectIdentity) -> Option<String> {
        self.readonly_skeleton_inner(identity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_control::{TASK_BOARD_LOCK_FILE, plan_write_lock_sqlite_name};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!("t3cli-adp-{label}-{}-{n}", std::process::id()));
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
    fn trusted_path_binds_without_projection_lookup() -> T3Result<()> {
        let root = TempDir::new("trusted-path")?;
        let project = root.0.join("project");
        fs::create_dir(&project)?;
        let before = PROJECTION_LOOKUPS.get();
        let binding = bind_trusted_path(
            &project,
            "cli-arg",
            Some(&root.0),
            None,
            &root.0.join("vault"),
        );
        assert_eq!(binding.source.as_deref(), Some("cli-arg"));
        assert_eq!(
            binding.identity.as_ref().map(|i| i.canonical_root()),
            Some(project.as_path())
        );
        assert_eq!(PROJECTION_LOOKUPS.get(), before);
        Ok(())
    }

    #[test]
    fn skills_resolve_aliases_bound_roots_and_bounded_relative_files() -> T3Result<()> {
        let root = TempDir::new("skills")?;
        let backend = LocalSkillBackend::new(root.0.join(".t3/hub"));
        let project = root.0.join("project");
        fs::create_dir_all(&project)?;
        let identity = VerifiedProjectIdentity::bind(&project)?;
        for (i, rel) in [
            "project/.agents/skills",
            ".agents/skills",
            ".config/muse/skills",
            ".codex/skills",
            ".claude/skills",
            ".t3/hub/skills",
            ".t3/hub/packages/sub/pkg/skills",
        ]
        .iter()
        .enumerate()
        {
            let dir = root.0.join(rel).join(format!("Example{i}"));
            fs::create_dir_all(dir.join("docs"))?;
            fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: Alias {i}\ndescription: 'guide'\n---\n# Heading"),
            )?;
            fs::write(dir.join("docs/help.txt"), vec![b'x'; 65537])?;
            let result = backend.read_skill(
                &format!("alias {i}"),
                Some("docs/help.txt"),
                Some(&identity),
            )?;
            assert_eq!(result["description"], "guide");
            assert_eq!(result["name"], format!("Alias {i}"));
            assert_eq!(result["size"], 65537);
            assert_eq!(result["content"].as_str().map(str::len), Some(65536));
            assert_eq!(result["truncated"], true);
            assert_eq!(
                backend.read_skill(&format!("example{i}"), None, Some(&identity))?["slug"],
                format!("Example{i}")
            );
        }
        assert!(backend.read_skill("example0", None, None).is_err());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root.0, project.join(".agents/skills/Example0/escape"))?;
        for path in [
            "escape/.agents/skills/Example1/SKILL.md",
            "../SKILL.md",
            "/etc/passwd",
            "docs/../SKILL.md",
        ] {
            assert!(
                backend
                    .read_skill("Example0", Some(path), Some(&identity))
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn local_plan_backend_shares_task_board_lock_and_enforces_max_plan_bytes() -> T3Result<()> {
        let dir = TempDir::new("plan-lock")?;
        let plans_dir = dir.0.join("task-plans");
        let proj_dir = dir.0.join("proj");
        fs::create_dir_all(&proj_dir)?;

        let backend = LocalPlanBackend::new(plans_dir.clone(), None)
            .with_trusted_thread_id(Some("thr-shared-lock".to_owned()));

        let ok_res = backend.update_plan(
            None,
            &json!({
                "projectRoot": proj_dir.to_string_lossy(),
                "title": "Shared Lock Plan",
                "steps": [{ "text": "Verify lock parity", "status": "in_progress" }]
            }),
        )?;
        assert_eq!(ok_res["ok"], true);

        let key = plan_file_key("thr-shared-lock", &proj_dir.to_string_lossy());
        assert!(plans_dir.join(TASK_BOARD_LOCK_FILE).is_file());
        assert!(plans_dir.join(plan_write_lock_sqlite_name(&key)).is_file());
        assert!(plans_dir.join(format!("{key}.json")).is_file());

        // Oversized plan (> 1 MiB MAX_PLAN_BYTES) must be rejected before writing.
        let huge_text = "x".repeat(MAX_PLAN_BYTES + 1024);
        let oversized = backend.update_plan(
            None,
            &json!({
                "projectRoot": proj_dir.to_string_lossy(),
                "title": "Too Big",
                "steps": [{ "text": huge_text, "status": "pending" }]
            }),
        );
        assert!(oversized.is_err());

        // Original small plan file remains intact.
        let stored: Value =
            serde_json::from_slice(&fs::read(plans_dir.join(format!("{key}.json")))?)
                .map_err(|e| T3Error::Protocol(e.to_string()))?;
        assert_eq!(stored["title"], "Shared Lock Plan");
        Ok(())
    }

    #[test]
    fn local_codegraph_backend_filters_by_kind_and_normalized_path_prefix() -> T3Result<()> {
        let dir = TempDir::new("cg-filter")?;
        let hub_dir = dir.0.join("hub");
        let proj = dir.0.join("proj");
        fs::create_dir_all(proj.join("src/alpha"))?;
        fs::create_dir_all(proj.join("src/beta"))?;
        fs::write(
            proj.join("src/alpha/mod.rs"),
            "pub struct AlphaTarget;\npub fn alpha_target() -> i32 { 1 }\n",
        )?;
        fs::write(
            proj.join("src/beta/mod.rs"),
            "pub fn alpha_target() -> i32 { 2 }\n",
        )?;
        fs::write(
            proj.join("src/caller.rs"),
            "pub fn invoke_alpha() -> i32 { crate::alpha::alpha_target() }\n",
        )?;

        let identity = VerifiedProjectIdentity::bind(&proj)?;
        let backend = LocalCodeGraphBackend::new(hub_dir);

        // 1. kind="function" only (must not be passed as lang!)
        let fn_only = backend.search(&identity, "alpha_target", Some("function"), None, 10)?;
        let fn_items = fn_only["items"]
            .as_array()
            .ok_or_else(|| T3Error::Protocol("missing items array".to_owned()))?;
        assert_eq!(fn_items.len(), 2, "expected both alpha_target functions");
        assert!(
            fn_items.iter().all(|item| item["kind"] == "function"),
            "kind filter must return functions only: {fn_items:?}"
        );

        // 2. path_prefix="./src/alpha/" normalizes leading "./"
        let prefix_only =
            backend.search(&identity, "alpha_target", None, Some("./src/alpha/"), 10)?;
        let prefix_items = prefix_only["items"]
            .as_array()
            .ok_or_else(|| T3Error::Protocol("missing items array".to_owned()))?;
        assert!(
            !prefix_items.is_empty(),
            "normalized ./src/alpha/ prefix must match src/alpha/mod.rs"
        );
        assert!(
            prefix_items
                .iter()
                .all(|item| item["relPath"] == "src/alpha/mod.rs"),
            "pathPrefix must filter to src/alpha/: {prefix_items:?}"
        );

        // 3. Combined kind + normalized pathPrefix through search_with_callers
        let (items_val, callers) = backend.search_with_callers(
            &identity,
            "alpha_target",
            Some("function"),
            Some("./src/alpha/"),
            10,
            true,
            2,
            5,
        )?;
        let combined = items_val
            .as_array()
            .ok_or_else(|| T3Error::Protocol("missing combined items".to_owned()))?;
        assert_eq!(combined.len(), 1, "expected exactly 1 filtered function");
        assert_eq!(combined[0]["kind"], "function");
        assert_eq!(combined[0]["relPath"], "src/alpha/mod.rs");
        assert_eq!(
            callers.len(),
            1,
            "caller fan-out must run on the filtered symbol"
        );
        Ok(())
    }
}
