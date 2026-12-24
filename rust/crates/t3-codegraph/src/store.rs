//! Subproject- and worktree-isolated CodeGraph storage and incremental Lazy Sync.

use crate::census::{DiscoveredFile, discover_source_files, module_bucket_for_path, read_git_head};
use crate::extract::extract_file;
use crate::schema::{SCHEMA_VERSION, open_readonly_offline, open_rw, sqlite_err};
use crate::types::SyncReport;
use rusqlite::{Connection, params};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity, sha256_hex};

/// Maximum bytes read from a single source file (matches [`crate::census::MAX_SOURCE_FILE_BYTES`]).
const MAX_READ_BYTES: u64 = crate::census::MAX_SOURCE_FILE_BYTES;

/// Computes the deterministic per-project CodeGraph storage directory:
/// `<hub_dir>/codegraph/<canonical_slug>-<scope_hash12>`.
#[must_use]
pub fn codegraph_dir_for(hub_dir: &Path, identity: &VerifiedProjectIdentity) -> PathBuf {
    let hash12: String = identity.scope_hash().chars().take(12).collect();
    let slug = identity.canonical_slug();
    hub_dir.join("codegraph").join(format!("{slug}-{hash12}"))
}

fn now_epoch_ms() -> i64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    i64::try_from(ms).unwrap_or(i64::MAX)
}

/// Handle to a project-bound SQLite CodeGraph (`graph.sqlite`).
pub struct CodeGraph {
    pub(crate) conn: Connection,
    pub(crate) db_path: PathBuf,
    pub(crate) canonical_slug: String,
    pub(crate) is_linked_worktree: bool,
    pub(crate) active_worktree_id: String,
    pub(crate) stale: bool,
    pub(crate) read_only: bool,
}

impl CodeGraph {
    /// Opens an existing `graph.sqlite` strictly read-only with ZERO writes, ZERO DDL,
    /// ZERO write locks, and ZERO Lazy Sync (safe for `<5ms` hooks).
    ///
    /// Returns `Ok(None)` when the project has not been indexed yet.
    pub fn open_readonly_offline(
        hub_dir: &Path,
        identity: &VerifiedProjectIdentity,
    ) -> T3Result<Option<Self>> {
        identity.verify_unchanged()?;
        let dir = codegraph_dir_for(hub_dir, identity);
        let db_path = dir.join("graph.sqlite");
        let Ok(meta) = fs::symlink_metadata(&db_path) else {
            return Ok(None);
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Ok(None);
        }
        let conn = open_readonly_offline(&db_path)?;
        let wt = identity.worktree();
        Ok(Some(Self {
            conn,
            db_path,
            canonical_slug: identity.canonical_slug().to_owned(),
            is_linked_worktree: wt.is_linked_worktree,
            active_worktree_id: if wt.is_linked_worktree {
                wt.worktree_id.clone()
            } else {
                String::new()
            },
            stale: false,
            read_only: true,
        }))
    }

    /// Opens or initializes `graph.sqlite` and performs an incremental, non-blocking
    /// `flock`-guarded Lazy Sync against the bound project/worktree.
    ///
    /// If another process currently holds `_state/codegraph.lock`, fails open into a
    /// read-only handle (`stale = true`) when `graph.sqlite` already exists so the
    /// caller is never blocked.
    pub fn open_or_sync(
        hub_dir: &Path,
        identity: &VerifiedProjectIdentity,
    ) -> T3Result<(Self, SyncReport)> {
        let start = Instant::now();
        identity.verify_unchanged()?;
        let dir = codegraph_dir_for(hub_dir, identity);
        let dir_guard = SafePathGuard::open_or_create_dir_no_follow(&dir)?;
        let state_guard = SafePathGuard::open_or_create_dir_no_follow(&dir.join("_state"))?;
        let db_path = dir.join("graph.sqlite");
        let wt = identity.worktree();
        let active_wt = if wt.is_linked_worktree {
            wt.worktree_id.clone()
        } else {
            String::new()
        };

        let _lock = match FlockGuard::try_lock_exclusive_in_guard(
            &state_guard,
            Path::new("codegraph.lock"),
        ) {
            Ok(guard) => guard,
            Err(T3Error::LockBusy { .. }) => {
                if let Some(mut ro) = Self::open_readonly_offline(hub_dir, identity)? {
                    ro.stale = true;
                    return Ok((
                        ro,
                        SyncReport {
                            skipped_lock_busy: true,
                            is_worktree_overlay: wt.is_linked_worktree,
                            elapsed_ms: u64::try_from(start.elapsed().as_millis())
                                .unwrap_or(u64::MAX),
                            ..SyncReport::default()
                        },
                    ));
                }
                // First-ever index is being written by another process: wait briefly.
                FlockGuard::lock_exclusive_in_guard(&state_guard, Path::new("codegraph.lock"))?
            }
            Err(err) => return Err(err),
        };

        let mut conn = open_rw(&db_path)?;
        let report = if wt.is_linked_worktree {
            let base_root = identity.canonical_project_path();
            if base_needs_sync(&conn, base_root)? {
                let _ = sync_tree_scope(&mut conn, base_root, "", None)?;
            }
            let base_shas = load_scope_shas(&conn, "")?;
            sync_tree_scope(
                &mut conn,
                identity.canonical_root(),
                &active_wt,
                Some(&base_shas),
            )?
        } else {
            sync_tree_scope(&mut conn, identity.canonical_root(), "", None)?
        };

        let head = read_git_head(identity.canonical_root());
        let meta_doc = json!({
            "schemaVersion": SCHEMA_VERSION,
            "canonicalProjectRoot": identity.canonical_project_path().to_string_lossy(),
            "canonicalSlug": identity.canonical_slug(),
            "scopeHash": identity.scope_hash(),
            "indexedHead": head,
            "updatedAtMs": now_epoch_ms(),
        });
        if let Ok(bytes) = serde_json::to_vec_pretty(&meta_doc) {
            let _ = dir_guard.atomic_write_0600("_meta.json", &bytes);
        }

        let mut report = report;
        report.is_worktree_overlay = wt.is_linked_worktree;
        report.elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

        Ok((
            Self {
                conn,
                db_path,
                canonical_slug: identity.canonical_slug().to_owned(),
                is_linked_worktree: wt.is_linked_worktree,
                active_worktree_id: active_wt,
                stale: false,
                read_only: false,
            },
            report,
        ))
    }

    /// Returns whether this handle was opened strictly read-only.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Returns whether synchronization was skipped due to a busy lock.
    #[must_use]
    pub const fn is_stale(&self) -> bool {
        self.stale
    }

    /// Returns the active SQLite database path.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }
}

fn base_needs_sync(conn: &Connection, base_root: &Path) -> T3Result<bool> {
    let base_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM cg_files WHERE worktree_id = ''",
            [],
            |r| r.get(0),
        )
        .map_err(sqlite_err)?;
    if base_count == 0 {
        return Ok(true);
    }
    let stored_resolver: Option<String> = conn
        .query_row(
            "SELECT value FROM cg_meta WHERE key = 'edge_resolver_version'",
            [],
            |r| r.get(0),
        )
        .ok();
    if stored_resolver.as_deref() != Some(EDGE_RESOLVER_VERSION) {
        return Ok(true);
    }
    let stored_head: Option<String> = conn
        .query_row(
            "SELECT value FROM cg_meta WHERE key = 'base_git_head'",
            [],
            |r| r.get(0),
        )
        .ok();
    let live_head = read_git_head(base_root);
    Ok(stored_head.as_deref() != Some(live_head.as_str()))
}

/// Bumped whenever cross-file edge resolution rules change so existing `graph.sqlite`
/// databases re-resolve edges in place on the next sync without re-parsing unchanged files.
const EDGE_RESOLVER_VERSION: &str = "2";

#[derive(Debug, Clone)]
struct StoredFileMeta {
    content_sha: String,
    size_bytes: u64,
    mtime_ns: i64,
    indexed_at_ms: i64,
    deleted: bool,
}

/// Racy-git guard window (ms): a file's mtime must be strictly older than its
/// index timestamp by at least 2 seconds before `(mtime_ns, size_bytes)` fast-skip
/// is permitted (covers 1s coarse-mtime filesystems plus 1s safety margin).
const METADATA_FAST_SKIP_GRACE_MS: i64 = 2_000;

fn meta_was_stable_at_index(stored: &StoredFileMeta) -> bool {
    if stored.deleted || stored.mtime_ns <= 0 {
        return false;
    }
    let mtime_ms = stored.mtime_ns / 1_000_000;
    stored.indexed_at_ms >= mtime_ms
        && stored.indexed_at_ms - mtime_ms >= METADATA_FAST_SKIP_GRACE_MS
}

fn meta_fast_matches(stored: &StoredFileMeta, live: &DiscoveredFile) -> bool {
    meta_was_stable_at_index(stored)
        && live.mtime_ns > 0
        && stored.mtime_ns == live.mtime_ns
        && stored.size_bytes == live.size_bytes
}

fn load_scope_shas(
    conn: &Connection,
    worktree_id: &str,
) -> T3Result<HashMap<String, StoredFileMeta>> {
    let mut stmt = conn
        .prepare(
            "SELECT rel_path, content_sha, size_bytes, mtime_ns, indexed_at_ms, deleted \
             FROM cg_files WHERE worktree_id = ?1",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map([worktree_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                StoredFileMeta {
                    content_sha: r.get(1)?,
                    size_bytes: u64::try_from(r.get::<_, i64>(2)?.max(0)).unwrap_or(0),
                    mtime_ns: r.get(3)?,
                    indexed_at_ms: r.get(4)?,
                    deleted: r.get::<_, i64>(5)? != 0,
                },
            ))
        })
        .map_err(sqlite_err)?;
    let mut map = HashMap::new();
    for row in rows {
        let (path, meta) = row.map_err(sqlite_err)?;
        map.insert(path, meta);
    }
    Ok(map)
}

fn sync_tree_scope(
    conn: &mut Connection,
    root: &Path,
    worktree_id: &str,
    base_shas: Option<&HashMap<String, StoredFileMeta>>,
) -> T3Result<SyncReport> {
    let guard = SafePathGuard::open_existing_dir_no_follow(root)?;
    let discovered: BTreeMap<String, DiscoveredFile> = discover_source_files(root)?;
    let existing = load_scope_shas(conn, worktree_id)?;
    let now_ms = now_epoch_ms();

    let mut indexed_files = 0usize;
    let mut deleted_files = 0usize;
    let mut unchanged_files = 0usize;
    let mut any_mutation = false;

    let tx = conn.transaction().map_err(sqlite_err)?;

    // 1. Upsert new or modified files (or drop redundant overlay rows that match base).
    for (rel_path, file_info) in &discovered {
        // Fast-path metadata skip (0 file reads, 0 SHA-256) ONLY against this worktree's own
        // previously verified row when it was already outside the racy-git window at index time.
        // Never fast-skip a linked worktree file against `base_shas` by metadata alone because
        // distinct files in separate worktrees can share identical `(mtime_ns, size_bytes)`.
        if let Some(prev) = existing.get(rel_path)
            && meta_fast_matches(prev, file_info)
        {
            unchanged_files += 1;
            continue;
        }

        let Ok(raw_bytes) = guard.read_regular_limited(Path::new(rel_path), MAX_READ_BYTES) else {
            continue;
        };
        let Ok(source) = std::str::from_utf8(&raw_bytes) else {
            continue;
        };
        let content_sha = sha256_hex(&raw_bytes);

        if let Some(base_map) = base_shas
            && let Some(base_meta) = base_map.get(rel_path)
            && !base_meta.deleted
            && base_meta.content_sha == content_sha
        {
            // Identical to base checkout: ensure no stale overlay row remains.
            if existing.contains_key(rel_path) {
                delete_file_rows(&tx, worktree_id, rel_path)?;
                any_mutation = true;
            }
            unchanged_files += 1;
            continue;
        }

        if let Some(prev) = existing.get(rel_path)
            && !prev.deleted
            && prev.content_sha == content_sha
        {
            // Refresh stored `(mtime_ns, size_bytes, indexed_at_ms)` when metadata drifted
            // OR when a previously-racy row has now been re-verified clean outside the grace window.
            let was_racy = !meta_was_stable_at_index(prev);
            let live_mtime_ms = file_info.mtime_ns / 1_000_000;
            let now_stable = file_info.mtime_ns > 0
                && now_ms >= live_mtime_ms
                && now_ms - live_mtime_ms >= METADATA_FAST_SKIP_GRACE_MS;
            if prev.mtime_ns != file_info.mtime_ns
                || prev.size_bytes != file_info.size_bytes
                || (was_racy && now_stable)
            {
                tx.execute(
                    "UPDATE cg_files SET mtime_ns = ?1, size_bytes = ?2, indexed_at_ms = ?3 \
                     WHERE worktree_id = ?4 AND rel_path = ?5",
                    params![
                        file_info.mtime_ns,
                        i64::try_from(file_info.size_bytes).unwrap_or(i64::MAX),
                        now_ms,
                        worktree_id,
                        rel_path
                    ],
                )
                .map_err(sqlite_err)?;
            }
            unchanged_files += 1;
            continue;
        }

        let extracted = extract_file(worktree_id, rel_path, file_info.lang, source)?;
        delete_file_rows(&tx, worktree_id, rel_path)?;
        tx.execute(
            "INSERT INTO cg_files \
             (worktree_id, rel_path, lang, content_sha, size_bytes, mtime_ns, line_count, deleted, indexed_at_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)",
            params![
                worktree_id,
                rel_path,
                file_info.lang.as_str(),
                content_sha,
                i64::try_from(file_info.size_bytes).unwrap_or(i64::MAX),
                file_info.mtime_ns,
                i64::from(extracted.line_count),
                now_ms
            ],
        )
        .map_err(sqlite_err)?;

        for sym in &extracted.symbols {
            tx.execute(
                "INSERT OR REPLACE INTO cg_symbols \
                 (id, worktree_id, rel_path, name, qualified_name, kind, signature, \
                  line_start, line_end, line_span, param_count, body_hash, visibility, is_exported) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    sym.id,
                    worktree_id,
                    rel_path,
                    sym.name,
                    sym.qualified_name,
                    sym.kind.as_str(),
                    sym.signature,
                    i64::from(sym.line_start),
                    i64::from(sym.line_end),
                    i64::from(sym.line_span),
                    i64::from(sym.param_count),
                    sym.body_hash,
                    sym.visibility,
                    i64::from(sym.is_exported)
                ],
            )
            .map_err(sqlite_err)?;
            tx.execute(
                "INSERT INTO cg_symbols_fts (symbol_id, worktree_id, name, qualified_name, rel_path, signature) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    sym.id,
                    worktree_id,
                    sym.name,
                    sym.qualified_name,
                    rel_path,
                    sym.signature
                ],
            )
            .map_err(sqlite_err)?;
        }

        for edge in &extracted.edges {
            tx.execute(
                "INSERT INTO cg_edges \
                 (worktree_id, src_symbol_id, src_rel_path, dst_name, dst_symbol_id, dst_rel_path, edge_kind, line, confidence) \
                 VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?6, ?7)",
                params![
                    worktree_id,
                    edge.src_symbol_id,
                    rel_path,
                    edge.dst_name,
                    edge.edge_kind.as_str(),
                    i64::from(edge.line),
                    edge.confidence
                ],
            )
            .map_err(sqlite_err)?;
        }

        indexed_files += 1;
        any_mutation = true;
    }

    // 2. Handle deleted files: remove in base mode, or record tombstone in worktree overlay.
    if let Some(base_map) = base_shas {
        // Any file in base that is no longer present in this linked worktree gets a tombstone.
        for (base_path, base_meta) in base_map {
            if base_meta.deleted {
                continue;
            }
            if !discovered.contains_key(base_path) {
                let already_tombstoned = existing.get(base_path).is_some_and(|m| m.deleted);
                if !already_tombstoned {
                    delete_file_rows(&tx, worktree_id, base_path)?;
                    tx.execute(
                        "INSERT INTO cg_files \
                         (worktree_id, rel_path, lang, content_sha, size_bytes, mtime_ns, line_count, deleted, indexed_at_ms) \
                         VALUES (?1, ?2, '', '', 0, 0, 0, 1, ?3)",
                        params![worktree_id, base_path, now_ms],
                    )
                    .map_err(sqlite_err)?;
                    deleted_files += 1;
                    any_mutation = true;
                }
            }
        }
        // Any overlay-only file that was subsequently deleted can be removed completely.
        for old_path in existing.keys() {
            if !discovered.contains_key(old_path) && !base_map.contains_key(old_path) {
                delete_file_rows(&tx, worktree_id, old_path)?;
                deleted_files += 1;
                any_mutation = true;
            }
        }
    } else {
        for old_path in existing.keys() {
            if !discovered.contains_key(old_path) {
                delete_file_rows(&tx, worktree_id, old_path)?;
                deleted_files += 1;
                any_mutation = true;
            }
        }
    }

    let resolver_key = if worktree_id.is_empty() {
        "edge_resolver_version".to_owned()
    } else {
        format!("edge_resolver_version:{worktree_id}")
    };
    let stored_resolver: Option<String> = tx
        .query_row(
            "SELECT value FROM cg_meta WHERE key = ?1",
            [&resolver_key],
            |r| r.get(0),
        )
        .ok();
    let needs_edge_reresolve = stored_resolver.as_deref() != Some(EDGE_RESOLVER_VERSION);

    if any_mutation || needs_edge_reresolve {
        resolve_edges(&tx, worktree_id)?;
        rebuild_module_deps(&tx, worktree_id)?;
        tx.execute(
            "INSERT OR REPLACE INTO cg_meta (key, value) VALUES (?1, ?2)",
            params![resolver_key, EDGE_RESOLVER_VERSION],
        )
        .map_err(sqlite_err)?;
    }

    let head = read_git_head(root);
    let head_key = if worktree_id.is_empty() {
        "base_git_head".to_owned()
    } else {
        format!("wt_git_head:{worktree_id}")
    };
    tx.execute(
        "INSERT OR REPLACE INTO cg_meta (key, value) VALUES (?1, ?2)",
        params![head_key, head],
    )
    .map_err(sqlite_err)?;
    tx.execute(
        "INSERT OR REPLACE INTO cg_meta (key, value) VALUES ('last_sync_ms', ?1)",
        [now_ms.to_string()],
    )
    .map_err(sqlite_err)?;

    tx.commit().map_err(sqlite_err)?;

    Ok(SyncReport {
        skipped_lock_busy: false,
        is_worktree_overlay: !worktree_id.is_empty(),
        indexed_files,
        deleted_files,
        unchanged_files,
        elapsed_ms: 0,
    })
}

fn delete_file_rows(tx: &Connection, worktree_id: &str, rel_path: &str) -> T3Result<()> {
    tx.execute(
        "DELETE FROM cg_symbols_fts WHERE worktree_id = ?1 AND rel_path = ?2",
        params![worktree_id, rel_path],
    )
    .map_err(sqlite_err)?;
    tx.execute(
        "DELETE FROM cg_symbols WHERE worktree_id = ?1 AND rel_path = ?2",
        params![worktree_id, rel_path],
    )
    .map_err(sqlite_err)?;
    tx.execute(
        "DELETE FROM cg_edges WHERE worktree_id = ?1 AND src_rel_path = ?2",
        params![worktree_id, rel_path],
    )
    .map_err(sqlite_err)?;
    tx.execute(
        "DELETE FROM cg_files WHERE worktree_id = ?1 AND rel_path = ?2",
        params![worktree_id, rel_path],
    )
    .map_err(sqlite_err)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum LangFamily {
    Rust,
    JsTs,
    Python,
    Go,
    Sql,
    Other,
}

fn lang_family(rel_path: &str) -> LangFamily {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => LangFamily::Rust,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => LangFamily::JsTs,
        "py" | "pyi" => LangFamily::Python,
        "go" => LangFamily::Go,
        "sql" => LangFamily::Sql,
        _ => LangFamily::Other,
    }
}

fn is_test_rel_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    for seg in lower.split('/') {
        if matches!(seg, "tests" | "__tests__" | "fixtures" | "testdata") {
            return true;
        }
    }
    let file = Path::new(&lower)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("");
    file == "tests.rs"
        || file == "test.rs"
        || (file.starts_with("tests_") && file.ends_with(".rs"))
        || file.contains(".test.")
        || file.contains(".spec.")
        || file.contains("_test.")
}

fn rust_crate_root(rel_path: &str) -> Option<String> {
    let parts: Vec<&str> = rel_path.split('/').collect();
    if parts.len() >= 3 && parts[0] == "rust" && parts[1] == "crates" {
        return Some(format!("rust/crates/{}/", parts[2]));
    }
    if parts.len() >= 2 && parts[0] == "crates" {
        return Some(format!("crates/{}/", parts[1]));
    }
    None
}

fn resolve_relative_import(
    src_rel: &str,
    import_spec: &str,
    file_set: &HashSet<String>,
) -> Option<String> {
    if !(import_spec.starts_with("./") || import_spec.starts_with("../")) {
        return None;
    }
    let base_dir = Path::new(src_rel).parent().unwrap_or_else(|| Path::new(""));
    let joined = base_dir.join(import_spec);
    let mut parts: Vec<&str> = Vec::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::Normal(os) => {
                if let Some(s) = os.to_str() {
                    parts.push(s);
                }
            }
            std::path::Component::ParentDir => {
                parts.pop();
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    let stem = parts.join("/");
    if file_set.contains(&stem) {
        return Some(stem);
    }
    for suffix in [
        ".ts",
        ".tsx",
        ".js",
        ".jsx",
        ".mjs",
        ".cjs",
        "/index.ts",
        "/index.tsx",
        "/index.js",
        "/index.mjs",
    ] {
        let cand = format!("{stem}{suffix}");
        if file_set.contains(&cand) {
            return Some(cand);
        }
    }
    None
}

/// Resolves `dst_symbol_id` and `dst_rel_path` for edges in `worktree_id` against
/// visible symbols using same-language disambiguation and unambiguous matching.
fn resolve_edges(tx: &Connection, worktree_id: &str) -> T3Result<()> {
    // Clear previous resolutions for this worktree slice so re-sync never leaves stale targets.
    tx.execute(
        "UPDATE cg_edges SET dst_symbol_id = NULL, dst_rel_path = NULL WHERE worktree_id = ?1",
        [worktree_id],
    )
    .map_err(sqlite_err)?;

    // Tuple: (id, rel_path, lang_family, module_bucket, is_exported)
    type Cand = (String, String, LangFamily, String, bool);
    let mut by_name: HashMap<String, Vec<Cand>> = HashMap::new();
    let mut by_qualified: HashMap<String, Vec<Cand>> = HashMap::new();
    let mut file_set: HashSet<String> = HashSet::new();
    // Keyed by (lang_family, stem) -> Some(rel) if unique, None if ambiguous
    let mut by_unique_stem: HashMap<(LangFamily, String), Option<String>> = HashMap::new();

    {
        let mut stmt = tx
            .prepare(
                "SELECT id, name, qualified_name, rel_path, is_exported FROM cg_symbols \
                 WHERE worktree_id = ?1 \
                    OR (worktree_id = '' AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([worktree_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)? != 0,
                ))
            })
            .map_err(sqlite_err)?;
        for row in rows {
            let (id, name, qualified_name, rel_path, exported) = row.map_err(sqlite_err)?;
            let lang = lang_family(&rel_path);
            let module = module_bucket_for_path(&rel_path);
            let cand = (id, rel_path, lang, module, exported);
            by_name.entry(name).or_default().push(cand.clone());
            by_qualified.entry(qualified_name).or_default().push(cand);
        }
    }

    {
        let mut stmt = tx
            .prepare(
                "SELECT rel_path FROM cg_files \
                 WHERE (worktree_id = ?1 AND deleted = 0) \
                    OR (worktree_id = '' AND deleted = 0 AND rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1))",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([worktree_id], |r| r.get::<_, String>(0))
            .map_err(sqlite_err)?;
        for row in rows {
            let rel = row.map_err(sqlite_err)?;
            let lang = lang_family(&rel);
            if let Some(stem) = Path::new(&rel).file_stem().and_then(|s| s.to_str())
                && !matches!(stem, "mod" | "lib" | "main" | "index" | "__init__")
            {
                let key = (lang, stem.to_owned());
                match by_unique_stem.get_mut(&key) {
                    Some(slot) => *slot = None,
                    None => {
                        by_unique_stem.insert(key, Some(rel.clone()));
                    }
                }
            }
            file_set.insert(rel);
        }
    }

    let edges_to_resolve: Vec<(i64, String, String, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, src_rel_path, dst_name, edge_kind FROM cg_edges WHERE worktree_id = ?1",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([worktree_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(sqlite_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sqlite_err)?
    };

    let mut rust_crate_roots: HashMap<String, String> = HashMap::new();
    for rel in &file_set {
        if let Some(root) = rust_crate_root(rel)
            && let Some(crate_dir) = root.trim_end_matches('/').rsplit('/').next()
        {
            rust_crate_roots.entry(crate_dir.to_owned()).or_insert(root);
        }
    }

    let mut update = tx
        .prepare("UPDATE cg_edges SET dst_symbol_id = ?1, dst_rel_path = ?2 WHERE id = ?3")
        .map_err(sqlite_err)?;

    for (edge_id, src_rel, dst_name, edge_kind) in edges_to_resolve {
        let src_lang = lang_family(&src_rel);
        let src_mod = module_bucket_for_path(&src_rel);
        let lookup_name = dst_name
            .rsplit(['/', ':', '.'])
            .find(|s| !s.is_empty())
            .unwrap_or(dst_name.as_str());

        // Relative JS/TS import resolution first for `imports`.
        if edge_kind == "imports"
            && let Some(dst_rel) = resolve_relative_import(&src_rel, &dst_name, &file_set)
        {
            update
                .execute(params![Option::<String>::None, dst_rel, edge_id])
                .map_err(sqlite_err)?;
            continue;
        }

        // Scope Rust `use` statements strictly by crate qualifier so `use std::...`,
        // third-party crates (`serde::...`, `thiserror::...`), and intra-crate `use crate::...`
        // never resolve to symbols in unrelated workspace crates.
        let mut required_path_prefix: Option<String> = None;
        if edge_kind == "imports" && src_lang == LangFamily::Rust {
            let trimmed = dst_name.trim_start_matches("::");
            let first_seg = trimmed.split("::").next().unwrap_or("");
            if matches!(first_seg, "std" | "core" | "alloc" | "proc_macro" | "test") {
                continue;
            }
            if matches!(first_seg, "crate" | "super" | "self") {
                required_path_prefix = rust_crate_root(&src_rel);
            } else if !first_seg.is_empty() && !rust_crate_roots.is_empty() {
                let normalized = first_seg.replace('_', "-");
                if let Some(target_root) = rust_crate_roots.get(&normalized) {
                    required_path_prefix = Some(target_root.clone());
                } else {
                    // External third-party crate not present in this workspace.
                    continue;
                }
            }
        }

        let target_lang = if edge_kind == "sql_table" {
            LangFamily::Sql
        } else {
            src_lang
        };
        let path_allowed = |rel: &str| {
            required_path_prefix
                .as_deref()
                .is_none_or(|prefix| rel.starts_with(prefix))
        };

        // 1. Exact qualified_name match within compatible language family.
        if let Some(cands) = by_qualified.get(&dst_name) {
            let compatible: Vec<&Cand> = cands
                .iter()
                .filter(|c| {
                    (target_lang == LangFamily::Other || c.2 == target_lang) && path_allowed(&c.1)
                })
                .collect();
            let chosen = compatible
                .iter()
                .copied()
                .find(|c| c.1 == src_rel)
                .or_else(|| (compatible.len() == 1).then(|| compatible[0]))
                .or_else(|| {
                    let exported: Vec<&Cand> = compatible.iter().copied().filter(|c| c.4).collect();
                    (exported.len() == 1).then(|| exported[0])
                });
            if let Some(c) = chosen {
                update
                    .execute(params![c.0, c.1, edge_id])
                    .map_err(sqlite_err)?;
                continue;
            }
        }

        // 2. Unambiguous symbol name match within compatible language family.
        if let Some(cands) = by_name.get(lookup_name) {
            let compatible: Vec<&Cand> = cands
                .iter()
                .filter(|c| {
                    (target_lang == LangFamily::Other || c.2 == target_lang) && path_allowed(&c.1)
                })
                .collect();
            let chosen = compatible
                .iter()
                .copied()
                .find(|c| c.1 == src_rel)
                .or_else(|| {
                    let same_mod_exp: Vec<&Cand> = compatible
                        .iter()
                        .copied()
                        .filter(|c| c.3 == src_mod && c.4)
                        .collect();
                    (same_mod_exp.len() == 1).then(|| same_mod_exp[0])
                })
                .or_else(|| (compatible.len() == 1).then(|| compatible[0]))
                .or_else(|| {
                    let exported: Vec<&Cand> = compatible.iter().copied().filter(|c| c.4).collect();
                    (exported.len() == 1).then(|| exported[0])
                });
            if let Some(c) = chosen {
                update
                    .execute(params![c.0, c.1, edge_id])
                    .map_err(sqlite_err)?;
                continue;
            }
        }

        // 3. Fallback: unique same-language file stem match for non-relative `imports`.
        if edge_kind == "imports" {
            let import_stem = Path::new(&dst_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(lookup_name);
            if let Some(Some(dst_rel)) = by_unique_stem.get(&(src_lang, import_stem.to_owned()))
                && path_allowed(dst_rel)
            {
                update
                    .execute(params![Option::<String>::None, dst_rel, edge_id])
                    .map_err(sqlite_err)?;
            } else if let Some(prefix) = required_path_prefix.as_deref()
                && src_lang == LangFamily::Rust
                && !src_rel.starts_with(prefix)
            {
                // Workspace crate import (`use t3_memory::...`) resolved at crate level
                // even when importing a re-exported item whose stem lives in `src/lib.rs`.
                let lib_rel = format!("{prefix}src/lib.rs");
                if file_set.contains(&lib_rel) {
                    update
                        .execute(params![Option::<String>::None, lib_rel, edge_id])
                        .map_err(sqlite_err)?;
                }
            }
        }
    }

    Ok(())
}

/// Rebuilds `cg_module_deps` for `worktree_id` from resolved cross-module production edges.
fn rebuild_module_deps(tx: &Connection, worktree_id: &str) -> T3Result<()> {
    tx.execute(
        "DELETE FROM cg_module_deps WHERE worktree_id = ?1",
        [worktree_id],
    )
    .map_err(sqlite_err)?;

    let mut counts: HashMap<(String, String), u32> = HashMap::new();
    {
        let mut stmt = tx
            .prepare(
                "SELECT src_rel_path, dst_rel_path, edge_kind, dst_name FROM cg_edges \
                 WHERE dst_rel_path IS NOT NULL AND dst_rel_path <> '' \
                   AND (worktree_id = ?1 \
                        OR (worktree_id = '' AND src_rel_path NOT IN (SELECT rel_path FROM cg_files WHERE worktree_id = ?1)))",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([worktree_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(sqlite_err)?;
        for row in rows {
            let (src_rel, dst_rel, edge_kind, dst_name) = row.map_err(sqlite_err)?;
            if is_test_rel_path(&src_rel) || is_test_rel_path(&dst_rel) {
                continue;
            }
            // Module dependency graph uses explicit `imports` edges only (`use` / `import` /
            // `require`) so method calls like `foo.open()` never fabricate false crate cycles.
            if edge_kind != "imports" {
                continue;
            }
            let _ = dst_name;
            let src_mod = module_bucket_for_path(&src_rel);
            let dst_mod = module_bucket_for_path(&dst_rel);
            if src_mod != dst_mod {
                let entry = counts.entry((src_mod, dst_mod)).or_insert(0);
                *entry = entry.saturating_add(1);
            }
        }
    }

    let mut ins = tx
        .prepare(
            "INSERT INTO cg_module_deps (worktree_id, src_module, dst_module, edge_count) \
             VALUES (?1, ?2, ?3, ?4)",
        )
        .map_err(sqlite_err)?;
    for ((src_mod, dst_mod), count) in counts {
        ins.execute(params![worktree_id, src_mod, dst_mod, i64::from(count)])
            .map_err(sqlite_err)?;
    }
    Ok(())
}
