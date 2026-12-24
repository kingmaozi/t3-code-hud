//! Fail-open CLI runner for `t3-hub hook session-start`, `t3-hub hook pre-invocation`,
//! and `t3-hub hook stop`.
//!
//! Strictly validates stdin JSON and project identity BEFORE touching the vault,
//! never creates directories/files or writes to SQLite on read-only checks, and
//! keeps stop-hook recent-memory checks vector-free (SQLite indexed query +
//! project Markdown mtime check) with bounded non-blocking stdin reads.

use crate::adapter::{
    LocalCodeGraphBackend, VaultMemoryAdapter, default_hub_dir, default_vault_dir,
};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
#[cfg(not(unix))]
use std::io::Read;
use std::io::{self, IsTerminal};
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use t3_codegraph::codegraph_dir_for;
use t3_core::{
    SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity, canonical_project_path,
    normalize_project_root, scope_hash_for, slug_from_project_root,
};
use t3_mcp::stop_hook::{StopHookConfig, StopHookOutput, run_stop_hook};
use t3_mcp::{
    MIN_PRE_INVOCATION_PROMPT_CHARS, MemoryBackend, run_pre_invocation_with_codegraph,
    run_session_start_with_codegraph,
};
use t3_memory::MemoryVault;
use t3_memory::schema::{VaultDb, is_global_identifier, parse_scope_strict};
use t3_memory::time::{format_epoch_ms_iso, parse_iso_to_epoch_ms};
use t3_protocol::hook::{HookInjectOutput, PreInvocationPayload, SessionStartPayload};
use t3_protocol::memory::{
    ConsolidateRequest, MemoryScope, RollbackRequest, RollbackResponse, SaveRequest, SearchRequest,
    SearchResponse,
};

const MAX_HOOK_STDIN_BYTES: usize = 1024 * 1024;
const MAX_STOP_HOOK_STDIN_BYTES: usize = 4 * 1024 * 1024;
const HOOK_STDIN_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_PROJECT_META_BYTES: u64 = 1024 * 1024;
const MAX_MARKDOWN_SCAN_DEPTH: usize = 4;
const TIMEZONE_SLACK_MS: u64 = 24 * 60 * 60 * 1000;

/// Hook trigger mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// `SessionStart` silent memory context injection.
    SessionStart,
    /// `UserPromptSubmit` / `PreToolUse` silent recall injection.
    PreInvocation,
    /// `Stop` end-of-turn memory reminder hook.
    Stop,
}

enum ParsedHookInput {
    SessionStart {
        payload: SessionStartPayload,
        identity: VerifiedProjectIdentity,
    },
    PreInvocation {
        payload: PreInvocationPayload,
        host: Option<String>,
        identity: VerifiedProjectIdentity,
    },
}

fn parse_and_validate_hook_input(kind: HookKind, stdin_bytes: &[u8]) -> Option<ParsedHookInput> {
    let json_str = std::str::from_utf8(stdin_bytes)
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    match kind {
        HookKind::SessionStart => {
            let payload: SessionStartPayload = serde_json::from_str(json_str).ok()?;
            let identity = verify_hook_project_candidate(
                payload.project_root.as_deref(),
                payload.cwd.as_deref(),
            )?;
            Some(ParsedHookInput::SessionStart { payload, identity })
        }
        HookKind::PreInvocation => {
            let raw: Value = serde_json::from_str(json_str).ok()?;
            let host = raw
                .get("host")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let payload: PreInvocationPayload = serde_json::from_value(raw).ok()?;
            let prompt = payload.prompt.as_deref().map(str::trim)?;
            if prompt.chars().count() < MIN_PRE_INVOCATION_PROMPT_CHARS {
                return None;
            }
            let identity = verify_hook_project_candidate(
                payload.project_root.as_deref(),
                payload.cwd.as_deref(),
            )?;
            Some(ParsedHookInput::PreInvocation {
                payload,
                host,
                identity,
            })
        }
        HookKind::Stop => None,
    }
}

struct EmptyReadonlyMemoryBackend;

impl MemoryBackend for EmptyReadonlyMemoryBackend {
    fn status(&self, _identity: &VerifiedProjectIdentity) -> T3Result<Value> {
        Ok(serde_json::json!({ "ok": true, "vaultAvailable": false }))
    }

    fn search(&self, _identity: &VerifiedProjectIdentity, _req: &SearchRequest) -> SearchResponse {
        SearchResponse {
            ok: true,
            project_slug: None,
            items: Vec::new(),
            error: None,
        }
    }

    fn read(&self, _identity: &VerifiedProjectIdentity, _req: &SearchRequest) -> SearchResponse {
        SearchResponse {
            ok: false,
            project_slug: None,
            items: Vec::new(),
            error: Some("vault absent".to_owned()),
        }
    }

    fn write(&self, _identity: &VerifiedProjectIdentity, _req: &SaveRequest) -> T3Result<Value> {
        Err(T3Error::Other("read-only hook backend".to_owned()))
    }

    fn consolidate(
        &self,
        _identity: &VerifiedProjectIdentity,
        _req: &ConsolidateRequest,
    ) -> T3Result<Value> {
        Err(T3Error::Other("read-only hook backend".to_owned()))
    }

    fn rollback(
        &self,
        _identity: &VerifiedProjectIdentity,
        _req: &RollbackRequest,
    ) -> RollbackResponse {
        RollbackResponse {
            ok: false,
            action: None,
            restored_from_version: None,
            restored_from_revision_id: None,
            item: None,
            error: Some("read-only hook backend".to_owned()),
        }
    }

    fn micro_index(&self, _identity: &VerifiedProjectIdentity) -> Option<String> {
        None
    }
}

fn is_regular_non_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
        .unwrap_or(false)
}

fn verify_hook_project_candidate(
    explicit_root: Option<&str>,
    cwd: Option<&str>,
) -> Option<VerifiedProjectIdentity> {
    let candidate = explicit_root
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| cwd.map(str::trim).filter(|s| !s.is_empty()))?;
    let p = Path::new(candidate);
    if !p.is_absolute() {
        return None;
    }
    let identity = VerifiedProjectIdentity::bind(p).ok()?;
    identity.verify_unchanged().ok()?;
    Some(identity)
}

/// Runs a 100% read-only silent recall hook, returning a [`HookInjectOutput`] and
/// failing open to [`HookInjectOutput::silent_noop`] on every error path.
#[must_use]
pub fn execute_hook_bytes(
    kind: HookKind,
    stdin_bytes: &[u8],
    vault_dir: Option<&Path>,
    state_dir: Option<&Path>,
    hub_dir: Option<&Path>,
    home_dir: Option<&Path>,
) -> HookInjectOutput {
    if stdin_bytes.len() > MAX_HOOK_STDIN_BYTES {
        return HookInjectOutput::silent_noop();
    }
    // 1. Parse and validate hook stdin JSON BEFORE touching the vault or state dir.
    let Some(parsed) = parse_and_validate_hook_input(kind, stdin_bytes) else {
        return HookInjectOutput::silent_noop();
    };

    let (cfg, resolved_vault) = resolve_hook_paths(vault_dir, hub_dir, None, home_dir, None);
    if !t3_mcp::server::read_memory_feature_access(&cfg.hub_dir).enabled {
        return HookInjectOutput::silent_noop();
    }

    let identity = match &parsed {
        ParsedHookInput::SessionStart { identity, .. }
        | ParsedHookInput::PreInvocation { identity, .. } => identity,
    };

    // 2. Strictly read-only fast path: if NEITHER vault DB nor codegraph DB exists,
    //    return silent_noop immediately without creating any directories or files.
    let db_path = resolved_vault.join("index.sqlite");
    let has_vault = is_regular_non_symlink(&db_path);
    let cg_db_path = codegraph_dir_for(&cfg.hub_dir, identity).join("graph.sqlite");
    let has_codegraph = is_regular_non_symlink(&cg_db_path);
    if !has_vault && !has_codegraph {
        return HookInjectOutput::silent_noop();
    }

    // 3. Open vault strictly read-only offline when present (SQLITE_OPEN_READ_ONLY, 0 DDL, 0 migrations).
    let vault_adapter = if has_vault {
        MemoryVault::open_readonly_offline(&resolved_vault)
            .ok()
            .map(|v| VaultMemoryAdapter::new(Arc::new(v)))
    } else {
        None
    };
    if vault_adapter.is_none() && !has_codegraph {
        return HookInjectOutput::silent_noop();
    }

    let resolved_state: PathBuf = state_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| resolved_vault.join("_state"));
    if !resolved_state.is_dir() && fs::create_dir_all(&resolved_state).is_err() {
        return HookInjectOutput::silent_noop();
    }

    let empty_backend = EmptyReadonlyMemoryBackend;
    let mem_backend: &dyn MemoryBackend = match &vault_adapter {
        Some(adapter) => adapter,
        None => &empty_backend,
    };
    let cg_adapter = LocalCodeGraphBackend::new(cfg.hub_dir);
    let cg_opt = has_codegraph.then_some(&cg_adapter as &dyn t3_mcp::CodeGraphHookBackend);

    match parsed {
        ParsedHookInput::SessionStart { payload, .. } => {
            run_session_start_with_codegraph(&payload, mem_backend, cg_opt, &resolved_state)
        }
        ParsedHookInput::PreInvocation { payload, host, .. } => run_pre_invocation_with_codegraph(
            &payload,
            host.as_deref(),
            mem_backend,
            cg_opt,
            &resolved_state,
        ),
    }
}

/// Reads bounded stdin bytes, runs the hook, and prints JSON to stdout.
///
/// Always fails open (prints `HookInjectOutput::silent_noop()`) and never returns an error.
pub fn run_hook_cli(
    kind: HookKind,
    vault_dir: Option<&Path>,
    state_dir: Option<&Path>,
    hub_dir: Option<&Path>,
    home_dir: Option<&Path>,
) {
    let output = read_hook_stdin_bounded(MAX_HOOK_STDIN_BYTES)
        .map_or_else(HookInjectOutput::silent_noop, |buf| {
            execute_hook_bytes(kind, &buf, vault_dir, state_dir, hub_dir, home_dir)
        });

    let serialized = serde_json::to_string(&output)
        .unwrap_or_else(|_| r#"{"continue":true,"suppressOutput":true}"#.to_owned());
    println!("{serialized}");
}

fn resolve_hook_paths(
    vault_dir: Option<&Path>,
    hub_dir: Option<&Path>,
    run_dir: Option<&Path>,
    home_dir: Option<&Path>,
    now_ms: Option<u64>,
) -> (StopHookConfig, PathBuf) {
    let resolved_home = home_dir
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(std::env::temp_dir);

    let resolved_hub = hub_dir.map(Path::to_path_buf).unwrap_or_else(|| {
        if home_dir.is_some() {
            resolved_home.join(".t3").join("hub")
        } else {
            default_hub_dir()
        }
    });

    let resolved_run = run_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| resolved_hub.join("run"));

    let resolved_vault = vault_dir.map(Path::to_path_buf).unwrap_or_else(|| {
        if hub_dir.is_some() || home_dir.is_some() {
            resolved_hub.join("memory")
        } else {
            default_vault_dir()
        }
    });

    (
        StopHookConfig {
            home_dir: resolved_home,
            hub_dir: resolved_hub,
            run_dir: resolved_run,
            now_ms,
        },
        resolved_vault,
    )
}

fn candidate_slugs_for_root(canonical_root: &Path) -> [String; 3] {
    let base_raw = slug_from_project_root(canonical_root);
    let base = if is_global_identifier(&base_raw) {
        format!("{base_raw}-project")
    } else {
        base_raw
    };
    let hash = scope_hash_for(canonical_root);
    let hash6: String = hash.chars().take(6).collect();
    [
        base.clone(),
        format!("{base}-{hash6}"),
        format!("{base}-{hash}"),
    ]
}

fn project_meta_matches_root(meta: Option<&Value>, canonical_root: &Path) -> bool {
    let Some(Value::Object(map)) = meta else {
        return false;
    };
    if let Some(Value::String(pr)) = map.get("projectRoot")
        && Path::new(pr).is_absolute()
    {
        let p = Path::new(pr);
        let resolved = canonical_project_path(p).unwrap_or_else(|_| normalize_project_root(p));
        return resolved == canonical_root;
    }
    if let Some(Value::String(sh)) = map.get("scopeHash") {
        return *sh == scope_hash_for(canonical_root);
    }
    false
}

fn row_project_matches(project_root: Option<&str>, expected_canonical: &Path) -> bool {
    let Some(pr) = project_root.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let p = Path::new(pr);
    if !p.is_absolute() {
        return false;
    }
    let resolved = canonical_project_path(p).unwrap_or_else(|_| normalize_project_root(p));
    resolved == expected_canonical
}

fn read_project_meta_readonly(vault_guard: &SafePathGuard, slug: &str) -> Option<Value> {
    let rel_dir = Path::new("projects").join(slug);
    for name in ["_meta.json", "meta.json"] {
        let rel_path = rel_dir.join(name);
        if let Ok(bytes) = vault_guard.read_regular_limited(&rel_path, MAX_PROJECT_META_BYTES)
            && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
            && val.is_object()
        {
            return Some(val);
        }
    }
    None
}

fn resolve_bound_project_dir_slug(
    vault_guard: &SafePathGuard,
    candidates: &[String; 3],
    canonical_root: &Path,
) -> Option<String> {
    for slug in candidates {
        let rel_dir = Path::new("projects").join(slug);
        let full_dir = vault_guard.anchor().join(&rel_dir);
        let Ok(meta) = fs::symlink_metadata(&full_dir) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let meta_json = read_project_meta_readonly(vault_guard, slug);
        if project_meta_matches_root(meta_json.as_ref(), canonical_root) {
            return Some(slug.clone());
        }
    }
    None
}

fn query_table_columns_readonly(conn: &Connection, table: &str) -> Option<HashSet<String>> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql).ok()?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1)).ok()?;
    let mut cols = HashSet::new();
    for col in rows.flatten() {
        cols.insert(col);
    }
    (!cols.is_empty()).then_some(cols)
}

struct CandidateTimeRow {
    project_root: Option<String>,
    memory_scope: Option<String>,
    worktree_id: String,
    created_at: String,
    updated_at: String,
}

fn row_matches_recent_project_memory(
    row: &CandidateTimeRow,
    slug_verified_by_meta: bool,
    canonical_root: &Path,
    current_worktree_id: &str,
    cutoff_ms: u64,
) -> bool {
    let scope_ok = match parse_scope_strict(row.memory_scope.as_deref()) {
        Ok(MemoryScope::Shared) => true,
        Ok(MemoryScope::Worktree) => {
            !current_worktree_id.is_empty() && row.worktree_id == current_worktree_id
        }
        Err(_) => false,
    };
    if !scope_ok {
        return false;
    }

    let root_ok = match row
        .project_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(pr) => row_project_matches(Some(pr), canonical_root),
        None => slug_verified_by_meta,
    };
    if !root_ok {
        return false;
    }

    let updated_recent = parse_iso_to_epoch_ms(&row.updated_at)
        .and_then(|ms| u64::try_from(ms).ok())
        .is_some_and(|ms| ms >= cutoff_ms);
    if updated_recent {
        return true;
    }
    parse_iso_to_epoch_ms(&row.created_at)
        .and_then(|ms| u64::try_from(ms).ok())
        .is_some_and(|ms| ms >= cutoff_ms)
}

fn collect_rows_from_stmt<P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
) -> Vec<CandidateTimeRow> {
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let Ok(mapped) = stmt.query_map(params, |r| {
        Ok(CandidateTimeRow {
            project_root: r.get(0)?,
            memory_scope: r.get(1)?,
            worktree_id: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            created_at: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            updated_at: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        })
    }) else {
        return Vec::new();
    };
    mapped.flatten().collect()
}

fn has_recent_memory_in_sqlite(
    db_path: &Path,
    bound_dir_slug: Option<&str>,
    candidates: &[String; 3],
    canonical_root: &Path,
    current_worktree_id: &str,
    cutoff_ms: u64,
) -> bool {
    let Ok(db_meta) = fs::symlink_metadata(db_path) else {
        return false;
    };
    if db_meta.file_type().is_symlink() || !db_meta.file_type().is_file() {
        return false;
    }

    // Strict read-only SQLite open (symlink/sidecar checked, SQLITE_OPEN_READ_ONLY | NO_MUTEX,
    // PRAGMA busy_timeout=2000, PRAGMA query_only=ON) — zero DDL, zero migrations, zero vector load.
    let Ok(db) = VaultDb::open_readonly(db_path) else {
        return false;
    };
    let conn = db.conn();
    let Some(cols) = query_table_columns_readonly(conn, "memories") else {
        return false;
    };
    if !cols.contains("project_slug")
        || !cols.contains("created_at")
        || !cols.contains("updated_at")
    {
        return false;
    }

    let has_scope = cols.contains("memory_scope");
    let has_wt = cols.contains("worktree_id");
    let has_root = cols.contains("project_root");
    let has_deleted_at = cols.contains("deleted_at");

    let root_expr = if has_root { "project_root" } else { "NULL" };
    let scope_expr = if has_scope {
        "memory_scope"
    } else {
        "'shared'"
    };
    let wt_expr = if has_wt { "worktree_id" } else { "''" };
    let not_deleted_clause = if has_deleted_at {
        " AND (deleted_at IS NULL OR deleted_at = '')"
    } else {
        ""
    };

    let floor_ms = i64::try_from(cutoff_ms.saturating_sub(TIMEZONE_SLACK_MS)).unwrap_or(0);
    let floor_iso = format_epoch_ms_iso(floor_ms);

    let slugs_to_check: Vec<(&str, bool)> = match bound_dir_slug {
        Some(slug) => vec![(slug, true)],
        None => candidates
            .iter()
            .filter(|s| !is_global_identifier(s))
            .map(|s| (s.as_str(), false))
            .collect(),
    };

    for (slug, slug_verified_by_meta) in slugs_to_check {
        if is_global_identifier(slug) {
            continue;
        }

        // 1. Indexed fast path for shared scope (`idx_memories_slug_scope_updated`).
        let shared_sql = if has_scope {
            format!(
                "SELECT {root_expr}, {scope_expr}, {wt_expr}, created_at, updated_at \
                 FROM memories \
                 WHERE project_slug = ?1 \
                   AND (memory_scope IS NULL OR memory_scope = '' OR lower(trim(memory_scope)) = 'shared') \
                   AND updated_at >= ?2{not_deleted_clause} \
                 ORDER BY updated_at DESC \
                 LIMIT 16"
            )
        } else {
            format!(
                "SELECT {root_expr}, {scope_expr}, {wt_expr}, created_at, updated_at \
                 FROM memories \
                 WHERE project_slug = ?1 \
                   AND updated_at >= ?2{not_deleted_clause} \
                 ORDER BY updated_at DESC \
                 LIMIT 16"
            )
        };
        for row in collect_rows_from_stmt(conn, &shared_sql, params![slug, &floor_iso]) {
            if row_matches_recent_project_memory(
                &row,
                slug_verified_by_meta,
                canonical_root,
                current_worktree_id,
                cutoff_ms,
            ) {
                return true;
            }
        }

        // 2. Indexed fast path for current worktree scope (`idx_memories_slug_scope_wt_updated`).
        if has_scope && has_wt && !current_worktree_id.is_empty() {
            let wt_sql = format!(
                "SELECT {root_expr}, {scope_expr}, {wt_expr}, created_at, updated_at \
                 FROM memories \
                 WHERE project_slug = ?1 \
                   AND lower(trim(memory_scope)) = 'worktree' \
                   AND worktree_id = ?2 \
                   AND updated_at >= ?3{not_deleted_clause} \
                 ORDER BY updated_at DESC \
                 LIMIT 16"
            );
            for row in collect_rows_from_stmt(
                conn,
                &wt_sql,
                params![slug, current_worktree_id, &floor_iso],
            ) {
                if row_matches_recent_project_memory(
                    &row,
                    slug_verified_by_meta,
                    canonical_root,
                    current_worktree_id,
                    cutoff_ms,
                ) {
                    return true;
                }
            }
        }

        // 3. Fallback check for rows where `created_at >= cutoff` even if `updated_at` is older/blank.
        let created_sql = format!(
            "SELECT {root_expr}, {scope_expr}, {wt_expr}, created_at, updated_at \
             FROM memories \
             WHERE project_slug = ?1 \
               AND created_at >= ?2{not_deleted_clause} \
             ORDER BY created_at DESC \
             LIMIT 16"
        );
        for row in collect_rows_from_stmt(conn, &created_sql, params![slug, &floor_iso]) {
            if row_matches_recent_project_memory(
                &row,
                slug_verified_by_meta,
                canonical_root,
                current_worktree_id,
                cutoff_ms,
            ) {
                return true;
            }
        }
    }

    false
}

fn system_time_ms(t: SystemTime) -> Option<u64> {
    u64::try_from(t.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

fn scan_markdown_dir_recent(
    dir: &Path,
    current_worktree_id: &str,
    cutoff_ms: u64,
    depth: usize,
) -> bool {
    if depth > MAX_MARKDOWN_SCAN_DEPTH {
        return false;
    }
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for ent in entries.flatten() {
        let name = ent.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let path = ent.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_file() {
            if !name_str.ends_with(".md") || name_str.starts_with('.') {
                continue;
            }
            if meta.len() > 0
                && meta
                    .modified()
                    .ok()
                    .and_then(system_time_ms)
                    .is_some_and(|ms| ms >= cutoff_ms)
            {
                return true;
            }
        } else if meta.file_type().is_dir() {
            if name_str == "_worktrees" {
                if !current_worktree_id.is_empty() {
                    let wt_dir = path.join(current_worktree_id);
                    if scan_markdown_dir_recent(&wt_dir, current_worktree_id, cutoff_ms, depth + 1)
                    {
                        return true;
                    }
                }
            } else if !name_str.starts_with('.')
                && scan_markdown_dir_recent(&path, current_worktree_id, cutoff_ms, depth + 1)
            {
                return true;
            }
        }
    }
    false
}

/// Checks strictly read-only whether `project_root` has any memory updated/created at or after
/// `cutoff_ms` without creating any directories, databases, migrations, write locks, or loading
/// vectors into memory. Checks both the indexed SQLite `memories` table and the project Markdown
/// directory.
#[must_use]
pub fn has_recent_memory_readonly(vault_dir: &Path, project_root: &Path, cutoff_ms: u64) -> bool {
    // 1. Bind & verify project identity BEFORE touching the vault.
    if !project_root.is_absolute() {
        return false;
    }
    let Ok(identity) = VerifiedProjectIdentity::bind(project_root) else {
        return false;
    };
    if identity.verify_unchanged().is_err() {
        return false;
    }
    let canonical_root = identity.canonical_project_path();
    if canonical_root.parent().is_none() {
        return false;
    }
    if canonical_root == normalize_project_root(vault_dir).as_path() {
        return false;
    }

    let Ok(vault_guard) = SafePathGuard::open_existing_dir_no_follow(vault_dir) else {
        return false;
    };
    let candidates = candidate_slugs_for_root(canonical_root);
    let bound_dir_slug = resolve_bound_project_dir_slug(&vault_guard, &candidates, canonical_root);
    let current_worktree_id = identity.worktree().worktree_id.as_str();

    // 2. Direct read-only SQLite indexed query (no `MemoryVault`, no vector loading).
    let db_path = vault_guard.anchor().join("index.sqlite");
    if has_recent_memory_in_sqlite(
        &db_path,
        bound_dir_slug.as_deref(),
        &candidates,
        canonical_root,
        current_worktree_id,
        cutoff_ms,
    ) {
        return true;
    }

    // 3. Fallback: project Markdown directory recent-write check (matches `memory-stop-hook.mjs`).
    if let Some(slug) = bound_dir_slug {
        let project_md_dir = vault_guard.anchor().join("projects").join(slug);
        if scan_markdown_dir_recent(&project_md_dir, current_worktree_id, cutoff_ms, 0) {
            return true;
        }
    }

    false
}

/// Executes the stop hook against raw stdin bytes, returning `Some(StopHookOutput)`
/// only when a reminder block decision is triggered.
#[must_use]
pub fn execute_stop_hook_bytes(
    stdin_bytes: &[u8],
    vault_dir: Option<&Path>,
    hub_dir: Option<&Path>,
    run_dir: Option<&Path>,
    home_dir: Option<&Path>,
    now_ms: Option<u64>,
) -> Option<StopHookOutput> {
    let (cfg, resolved_vault) = resolve_hook_paths(vault_dir, hub_dir, run_dir, home_dir, now_ms);
    run_stop_hook(stdin_bytes, &cfg, |project_root, cutoff_ms| {
        has_recent_memory_readonly(&resolved_vault, project_root, cutoff_ms)
    })
}

#[cfg(unix)]
struct NonBlockingFdGuard {
    fd: RawFd,
    orig_flags: libc::c_int,
}

#[cfg(unix)]
impl NonBlockingFdGuard {
    fn activate(fd: RawFd) -> Option<Self> {
        // SAFETY: `fcntl(F_GETFL)` inspects file status flags on an open descriptor without pointer access.
        let orig_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if orig_flags < 0 {
            return None;
        }
        if orig_flags & libc::O_NONBLOCK == 0 {
            // SAFETY: Setting `O_NONBLOCK` on `fd` with flags obtained from `F_GETFL`; restored on drop.
            let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, orig_flags | libc::O_NONBLOCK) };
            if rc < 0 {
                return None;
            }
        }
        Some(Self { fd, orig_flags })
    }
}

#[cfg(unix)]
impl Drop for NonBlockingFdGuard {
    fn drop(&mut self) {
        if self.orig_flags & libc::O_NONBLOCK == 0 {
            // SAFETY: Restoring original file status flags saved by `NonBlockingFdGuard::activate`.
            let _ = unsafe { libc::fcntl(self.fd, libc::F_SETFL, self.orig_flags) };
        }
    }
}

#[cfg(unix)]
fn read_bounded_fd_until_json(fd: RawFd, max_bytes: usize, timeout: Duration) -> Option<Vec<u8>> {
    let _nb_guard = NonBlockingFdGuard::activate(fd)?;
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let poll_ms = i32::try_from(remaining.as_millis())
            .unwrap_or(i32::MAX)
            .max(1);
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid stack-allocated `pollfd` for the duration of `poll`.
        let rc = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if rc == 0 {
            break;
        }
        if pfd.revents & libc::POLLNVAL != 0 {
            return None;
        }

        let mut eof = false;
        let mut read_any = false;
        loop {
            if Instant::now() >= deadline {
                return None;
            }
            // SAFETY: `chunk` is a valid stack buffer of `chunk.len()` bytes; `read` writes at most `chunk.len()`.
            let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n > 0 {
                let count = usize::try_from(n).ok()?;
                if buf.len().saturating_add(count) > max_bytes {
                    return None;
                }
                buf.extend_from_slice(&chunk[..count]);
                read_any = true;
            } else if n == 0 {
                eof = true;
                break;
            } else {
                match io::Error::last_os_error().kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => break,
                    _ => return None,
                }
            }
        }

        if read_any && serde_json::from_slice::<Value>(&buf).is_ok() {
            return Some(buf);
        }
        if eof || ((pfd.revents & (libc::POLLHUP | libc::POLLERR)) != 0 && !read_any) {
            break;
        }
    }

    Some(buf)
}

fn read_hook_stdin_bounded(max_bytes: usize) -> Option<Vec<u8>> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return None;
    }
    #[cfg(unix)]
    {
        read_bounded_fd_until_json(stdin.lock().as_raw_fd(), max_bytes, HOOK_STDIN_TIMEOUT)
    }
    #[cfg(not(unix))]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let mut buf = Vec::new();
                if stdin
                    .take(max_bytes as u64 + 1)
                    .read_to_end(&mut buf)
                    .is_ok()
                    && buf.len() <= max_bytes
                {
                    let _ = tx.send(buf);
                }
            })
            .ok()?;
        rx.recv_timeout(HOOK_STDIN_TIMEOUT).ok()
    }
}

/// Reads bounded stdin bytes (`<= 4 MiB`, 250ms deadline, returns immediately once a complete JSON
/// payload is received even if the caller leaves the pipe open), runs the `Stop` hook, and prints
/// `{"decision":"block","reason":"..."}` on hit or stays completely silent on skip/error.
pub fn run_stop_hook_cli(
    vault_dir: Option<&Path>,
    hub_dir: Option<&Path>,
    run_dir: Option<&Path>,
    home_dir: Option<&Path>,
) {
    let Some(buf) = read_hook_stdin_bounded(MAX_STOP_HOOK_STDIN_BYTES) else {
        return;
    };

    if let Some(output) = execute_stop_hook_bytes(&buf, vault_dir, hub_dir, run_dir, home_dir, None)
        && let Ok(serialized) = serde_json::to_string(&output)
    {
        println!("{serialized}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_protocol::memory::{MemoryModule, SaveRequest};

    struct HookTempDir(PathBuf);

    impl HookTempDir {
        fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("t3-hook-cmd-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for HookTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn has_recent_memory_readonly_respects_cutoff_and_never_creates_db()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = HookTempDir::new("recent-mem")?;
        let missing_vault = tmp.0.join("missing-vault");
        let proj_a = tmp.0.join("proj-a");
        let proj_b = tmp.0.join("proj-b");
        fs::create_dir_all(&proj_a)?;
        fs::create_dir_all(&proj_b)?;

        assert!(!has_recent_memory_readonly(&missing_vault, &proj_a, 0));
        assert!(
            !missing_vault.exists(),
            "read-only check must not create missing vault"
        );

        let vault_dir = tmp.0.join("vault");
        let vault = MemoryVault::open_offline(&vault_dir)?;
        let saved = vault.save(&SaveRequest {
            project_root: Some(proj_a.to_string_lossy().into_owned()),
            project_slug: None,
            id: None,
            supersedes_id: None,
            module: Some(MemoryModule::Pitfalls),
            kind: None,
            title: "Stop hook test".to_owned(),
            content: "Verified recent memory timestamp check.".to_owned(),
            agent: None,
            tags: Vec::new(),
            scope: None,
            worktree_id: None,
            branch_name: None,
            record_history: None,
            reject_protected_supersedes: None,
            conflict_guard: None,
            spec: Default::default(),
            auto_evolve: None,
        })?;
        assert!(saved.ok);

        let now_ms = u64::try_from(t3_memory::time::now_epoch_ms()).unwrap_or(0);
        assert!(has_recent_memory_readonly(
            &vault_dir,
            &proj_a,
            now_ms.saturating_sub(60_000)
        ));
        assert!(!has_recent_memory_readonly(
            &vault_dir,
            &proj_a,
            now_ms.saturating_add(60_000)
        ));
        assert!(!has_recent_memory_readonly(
            &vault_dir,
            &proj_b,
            now_ms.saturating_sub(60_000)
        ));
        Ok(())
    }

    #[test]
    fn has_recent_memory_readonly_detects_markdown_only_without_db_and_isolates_projects()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = HookTempDir::new("md-only")?;
        let vault_dir = tmp.0.join("vault");
        let proj_a = tmp.0.join("proj-a");
        let proj_b = tmp.0.join("proj-b");
        fs::create_dir_all(&proj_a)?;
        fs::create_dir_all(&proj_b)?;

        let slug_a = slug_from_project_root(&proj_a);
        let proj_md_dir = vault_dir.join("projects").join(&slug_a);
        fs::create_dir_all(&proj_md_dir)?;
        let meta = serde_json::json!({
            "slug": slug_a,
            "projectRoot": proj_a.to_string_lossy(),
            "scopeHash": scope_hash_for(&proj_a),
        });
        fs::write(proj_md_dir.join("_meta.json"), serde_json::to_vec(&meta)?)?;
        fs::write(
            proj_md_dir.join("pitfalls.md"),
            "# Pitfalls\n\n## Recent manual note\nVerified root cause.\n",
        )?;

        assert!(!vault_dir.join("index.sqlite").exists());
        let now_ms = u64::try_from(t3_memory::time::now_epoch_ms()).unwrap_or(0);
        assert!(has_recent_memory_readonly(
            &vault_dir,
            &proj_a,
            now_ms.saturating_sub(60_000)
        ));
        assert!(!has_recent_memory_readonly(
            &vault_dir,
            &proj_a,
            now_ms.saturating_add(60_000)
        ));
        assert!(!has_recent_memory_readonly(
            &vault_dir,
            &proj_b,
            now_ms.saturating_sub(60_000)
        ));
        assert!(
            !vault_dir.join("index.sqlite").exists(),
            "Markdown fallback check must never create index.sqlite"
        );

        // Also test stale DB index + recent Markdown file (DB lags behind Markdown write)
        let db_vault = tmp.0.join("stale-db-vault");
        let vault = MemoryVault::open_offline(&db_vault)?;
        let saved = vault.save(&SaveRequest {
            project_root: Some(proj_a.to_string_lossy().into_owned()),
            project_slug: None,
            id: None,
            supersedes_id: None,
            module: Some(MemoryModule::Pitfalls),
            kind: None,
            title: "Old DB entry".to_owned(),
            content: "Saved earlier and then backdated in SQLite.".to_owned(),
            agent: None,
            tags: Vec::new(),
            scope: None,
            worktree_id: None,
            branch_name: None,
            record_history: None,
            reject_protected_supersedes: None,
            conflict_guard: None,
            spec: Default::default(),
            auto_evolve: None,
        })?;
        assert!(saved.ok);
        drop(vault);

        // Backdate all SQLite timestamps to 1 day ago, while rewriting project Markdown now.
        let conn = Connection::open(db_vault.join("index.sqlite"))?;
        conn.execute(
            "UPDATE records SET created_at = '2020-01-01T00:00:00.000Z', updated_at = '2020-01-01T00:00:00.000Z'",
            [],
        )?;
        drop(conn);

        let stale_proj_md = db_vault.join("projects").join(&slug_a).join("pitfalls.md");
        fs::write(
            &stale_proj_md,
            "# Pitfalls\n\n## Fresh edit after stale DB\nVerified fallback.\n",
        )?;
        assert!(has_recent_memory_readonly(
            &db_vault,
            &proj_a,
            now_ms.saturating_sub(60_000)
        ));
        Ok(())
    }

    #[test]
    fn has_recent_memory_readonly_rejects_relative_or_missing_project_before_opening_vault()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = HookTempDir::new("invalid-proj")?;
        let vault_dir = tmp.0.join("vault");
        fs::create_dir_all(&vault_dir)?;
        assert!(!has_recent_memory_readonly(
            &vault_dir,
            Path::new("relative/project"),
            0
        ));
        assert!(!has_recent_memory_readonly(
            &vault_dir,
            &tmp.0.join("does-not-exist"),
            0
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn recall_fd_rejects_oversize_and_times_out_without_eof()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        let (reader, mut writer) = UnixStream::pair()?;
        writer.write_all(b"{")?;
        let start = Instant::now();
        let partial = read_bounded_fd_until_json(
            reader.as_raw_fd(),
            MAX_HOOK_STDIN_BYTES,
            Duration::from_millis(20),
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(partial.is_none_or(|b| serde_json::from_slice::<Value>(&b).is_err()));
        writer.write_all(br#"{"x":true}"#)?;
        assert!(read_bounded_fd_until_json(reader.as_raw_fd(), 4, HOOK_STDIN_TIMEOUT).is_none());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn bounded_fd_reader_returns_immediately_on_complete_json_with_open_pipe()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element array for `libc::pipe`.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (read_fd, write_fd) = (fds[0], fds[1]);

        let payload = br#"{"cwd":"/tmp/demo","session_id":"open-pipe"}"#;
        // SAFETY: Writing `payload` bytes to a valid open pipe write descriptor; keeping write_fd open!
        let written = unsafe { libc::write(write_fd, payload.as_ptr().cast(), payload.len()) };
        assert_eq!(usize::try_from(written).ok(), Some(payload.len()));

        let start = Instant::now();
        let got =
            read_bounded_fd_until_json(read_fd, MAX_STOP_HOOK_STDIN_BYTES, Duration::from_secs(2));
        let elapsed = start.elapsed();

        // SAFETY: Closing both pipe ends after the read completes.
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }

        assert_eq!(got.as_deref(), Some(payload.as_slice()));
        assert!(
            elapsed < Duration::from_millis(200),
            "expected immediate return on complete JSON with open pipe, took {elapsed:?}"
        );
        Ok(())
    }
}
