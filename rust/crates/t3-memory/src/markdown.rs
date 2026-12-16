//! 100% compatible Markdown parser, serializer, and zero-write-lock incremental
//! reconciler (`sync_from_markdown_if_changed`) aligned with `src/memory-vault.cjs`.

use crate::schema::{
    HistoryUnknownFields, MEMORY_SELECT_COLS, delete_record_by_id, get_raw_history_json_by_ids,
    get_vault_sync, history_has_secret_branch, parse_history_json_with_extras, put_vault_sync,
    row_to_record, run_in_immediate_tx, serialize_history_preserving_extras, sqlite_err,
    upsert_record_with_history_extras,
};
use crate::time::{deterministic_md_entry_id, now_iso};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use t3_core::{
    SECRET_ERROR, SafePathGuard, T3Error, T3Result, contains_secret, content_hash_for,
    module_default_kind, module_file_name, module_header, sha256_hex,
};
use t3_protocol::memory::{MemoryModule, MemoryRecord, MemoryRevision, MemoryScope};

/// Maximum Markdown file size read safely (16 MiB).
const MAX_MARKDOWN_BYTES: u64 = 16 * 1024 * 1024;

/// All four canonical memory modules in deterministic display order.
pub const ALL_MODULES: [MemoryModule; 4] = [
    MemoryModule::Constraints,
    MemoryModule::Architecture,
    MemoryModule::Pitfalls,
    MemoryModule::Topics,
];

/// Entry parsed from a module Markdown file (`## <title>` + `<!-- mem:... -->` + `<!-- meta: ... -->`).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedMarkdownEntry {
    /// Record ID (`None` for manually-added entries not yet assigned an ID).
    pub id: Option<String>,
    /// Heading title.
    pub title: String,
    /// Semantic kind.
    pub kind: String,
    /// Authoring agent or `"user"`.
    pub agent: String,
    /// Tags array.
    pub tags: Vec<String>,
    /// Optional ISO-8601 creation timestamp.
    pub created_at: Option<String>,
    /// Optional ISO-8601 modification timestamp.
    pub updated_at: Option<String>,
    /// Optional scope from `<!-- mem:... -->`.
    pub scope: Option<String>,
    /// Optional worktree ID from `<!-- mem:... -->`.
    pub worktree_id: Option<String>,
    /// Optional branch name from `<!-- mem:... -->`.
    pub branch_name: Option<String>,
    /// Trimmed Markdown body.
    pub content: String,
    /// Monotonic revision version.
    pub version: u32,
    /// Recall hit counter.
    pub hit_count: u64,
    /// Optional ISO-8601 timestamp of last recall.
    pub last_recalled_at: Option<String>,
    /// Optional superseded memory ID.
    pub supersedes_id: Option<String>,
    /// Historical revision list (at most 10 entries).
    pub history: Vec<MemoryRevision>,
    /// Preserved unknown JSON fields per historical `revision_id`.
    pub history_extras: HistoryUnknownFields,
    /// Whether a `<!-- meta: ... -->` comment was present.
    pub has_meta: bool,
    /// Whether a `<!-- mem:... -->` comment was present.
    pub has_marker: bool,
}

/// Summary statistics returned by Markdown reconciliation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStats {
    /// `true` if at least one Markdown file changed and was reconciled.
    pub synced: bool,
    /// Count of changed Markdown files processed.
    pub changed_files: usize,
    /// Count of records inserted or updated in SQLite.
    pub upserted: usize,
    /// Count of records deleted from SQLite because they were removed from Markdown.
    pub deleted: usize,
    /// Record IDs whose vectors were deleted or invalidated (for `VectorIndex` sync).
    pub invalidated_vector_ids: Vec<String>,
}

/// Returns `vault_dir/projects/<slug>`.
#[must_use]
pub fn project_dir_for(vault_dir: &Path, slug: &str) -> PathBuf {
    vault_dir.join("projects").join(slug)
}

/// Returns `vault_dir/projects/<slug>/<module>.md`.
#[must_use]
pub fn module_file_for(vault_dir: &Path, slug: &str, module: MemoryModule) -> PathBuf {
    let file_name = module_file_name(module.as_str()).unwrap_or("topics.md");
    project_dir_for(vault_dir, slug).join(file_name)
}

/// Returns `vault_dir/projects/<slug>/_worktrees/<worktree_id>` (matching `src/memory-vault.cjs`).
#[must_use]
pub fn worktree_dir_for(vault_dir: &Path, slug: &str, worktree_id: &str) -> PathBuf {
    project_dir_for(vault_dir, slug)
        .join("_worktrees")
        .join(worktree_id)
}

/// Returns `vault_dir/projects/<slug>/_worktrees/<worktree_id>/<module>.md`.
#[must_use]
pub fn worktree_module_file_for(
    vault_dir: &Path,
    slug: &str,
    worktree_id: &str,
    module: MemoryModule,
) -> PathBuf {
    let file_name = module_file_name(module.as_str()).unwrap_or("topics.md");
    worktree_dir_for(vault_dir, slug, worktree_id).join(file_name)
}

fn json_str_field(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            match v {
                Value::String(s) if !s.is_empty() => return Some(s.clone()),
                Value::Number(n) => return Some(n.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn is_injectable_body_payload(s: &str) -> bool {
    if s.starts_with("## ") {
        return true;
    }
    let trimmed = s.trim_start_matches([' ', '\t']);
    trimmed.starts_with("<!-- mem:")
        || trimmed.starts_with("<!-- meta:")
        || trimmed.starts_with("<!-- t3-mem")
}

/// Reversibly escapes lines inside memory body text that could otherwise forge
/// a new `## ` heading or internal `<!-- mem:` / `<!-- meta:` / `<!-- t3-mem`
/// metadata comment when serialized to Markdown.
///
/// Uses an inductive leading-backslash escape (`\## `, `\<!-- ...`) that is a
/// strict bijection on all UTF-8 strings while leaving ordinary Markdown lines
/// completely untouched.
#[must_use]
pub fn escape_markdown_body(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    for (idx, line) in content.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let stripped_cr = line.strip_suffix('\r').unwrap_or(line);
        let rest = stripped_cr.trim_start_matches('\\');
        if is_injectable_body_payload(rest) {
            out.push('\\');
        }
        out.push_str(stripped_cr);
    }
    out
}

/// Reverses [`escape_markdown_body`] for a single parsed body line.
#[must_use]
pub fn unescape_markdown_body_line(line: &str) -> &str {
    if let Some(after_one) = line.strip_prefix('\\') {
        let rest = after_one.trim_start_matches('\\');
        if is_injectable_body_payload(rest) {
            return after_one;
        }
    }
    line
}

fn entry_contains_secret(entry: &ParsedMarkdownEntry) -> bool {
    contains_secret(&entry.title)
        || contains_secret(&entry.content)
        || contains_secret(&entry.kind)
        || contains_secret(&entry.agent)
        || entry.branch_name.as_deref().is_some_and(contains_secret)
        || entry.tags.iter().any(|t| contains_secret(t))
        || entry.history.iter().any(|h| {
            contains_secret(&h.title) || contains_secret(&h.content) || contains_secret(&h.agent)
        })
        || history_has_secret_branch(&entry.history_extras)
}

fn extract_revision_meta(
    mem_id: Option<&str>,
    meta_obj: Option<&Map<String, Value>>,
    marker_obj: Option<&Map<String, Value>>,
    raw_history_json: Option<&str>,
) -> (
    u32,
    u64,
    Option<String>,
    Option<String>,
    Vec<MemoryRevision>,
    HistoryUnknownFields,
) {
    let src = meta_obj.or(marker_obj);
    let Some(obj) = src else {
        return (1, 0, None, None, Vec::new(), HashMap::new());
    };
    let version = obj
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or(1);
    let hit_count = obj
        .get("hitCount")
        .or_else(|| obj.get("hit_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let last_recalled_at = json_str_field(obj, &["lastRecalledAt", "last_recalled_at"]);
    let supersedes_id = json_str_field(obj, &["supersedesId", "supersedes_id"]);
    let (history, history_extras) = if let Some(raw) = raw_history_json {
        parse_history_json_with_extras(mem_id.unwrap_or(""), raw)
    } else if let Some(v) = obj.get("history") {
        let raw = serde_json::to_string(v).unwrap_or_else(|_| "[]".to_owned());
        parse_history_json_with_extras(mem_id.unwrap_or(""), &raw)
    } else {
        (Vec::new(), HashMap::new())
    };
    (
        version,
        hit_count,
        last_recalled_at,
        supersedes_id,
        history,
        history_extras,
    )
}

/// Extracts the raw `"history":[...]` JSON array substring from a raw `<!-- meta: ... -->`
/// JSON object string so legacy entries missing `revisionId` preserve original key order.
fn extract_raw_history_array_from_meta(meta_json: &str) -> Option<String> {
    let key_pos = meta_json.find("\"history\"")?;
    let after_key = &meta_json[key_pos + "\"history\"".len()..];
    let colon_pos = after_key.find(':')?;
    let after_colon = after_key[colon_pos + 1..].trim_start();
    if !after_colon.starts_with('[') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (byte_idx, ch) in after_colon.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(after_colon[..=byte_idx].to_owned());
                }
            }
            _ => {}
        }
    }
    None
}

/// Parses a T3 Hub Memory Vault module Markdown file into structured entries.
///
/// 100% compatible with `parseMarkdownEntries` in `src/memory-vault.cjs`, with
/// reversible unescaping of injected body lines (`\## `, `\<!-- mem:`, `\<!-- meta:`,
/// `\<!-- t3-mem`).
#[must_use]
pub fn parse_markdown_entries(text: &str, fallback_kind: &str) -> Vec<ParsedMarkdownEntry> {
    if text.is_empty() {
        return Vec::new();
    }

    struct Acc {
        title: String,
        marker: Option<Map<String, Value>>,
        meta: Option<Map<String, Value>>,
        raw_history_json: Option<String>,
        content_lines: Vec<String>,
        body_started: bool,
    }

    let mut entries = Vec::new();
    let mut cur: Option<Acc> = None;

    let flush = |cur_opt: &mut Option<Acc>, out: &mut Vec<ParsedMarkdownEntry>| {
        let Some(acc) = cur_opt.take() else {
            return;
        };
        let marker_ref = acc.marker.as_ref();
        let meta_ref = acc.meta.as_ref();
        let id = marker_ref.and_then(|m| json_str_field(m, &["id"]));
        let kind = marker_ref
            .and_then(|m| json_str_field(m, &["kind"]))
            .unwrap_or_else(|| fallback_kind.to_owned());
        let agent = marker_ref
            .and_then(|m| json_str_field(m, &["agent"]))
            .unwrap_or_else(|| "user".to_owned());
        let tags = marker_ref
            .and_then(|m| m.get("tags"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let created_at = marker_ref.and_then(|m| json_str_field(m, &["createdAt", "created_at"]));
        let updated_at = marker_ref.and_then(|m| json_str_field(m, &["updatedAt", "updated_at"]));
        let scope =
            marker_ref.and_then(|m| json_str_field(m, &["scope", "memory_scope", "memoryScope"]));
        let worktree_id =
            marker_ref.and_then(|m| json_str_field(m, &["worktree_id", "worktreeId"]));
        let branch_name =
            marker_ref.and_then(|m| json_str_field(m, &["branch", "branch_name", "branchName"]));
        let (version, hit_count, last_recalled_at, supersedes_id, history, history_extras) =
            extract_revision_meta(
                id.as_deref(),
                meta_ref,
                marker_ref,
                acc.raw_history_json.as_deref(),
            );
        let content = acc.content_lines.join("\n").trim_matches('\n').to_owned();

        out.push(ParsedMarkdownEntry {
            id,
            title: if acc.title.is_empty() {
                "(无标题)".to_owned()
            } else {
                acc.title
            },
            kind,
            agent,
            tags,
            created_at,
            updated_at,
            scope,
            worktree_id,
            branch_name,
            content,
            version,
            hit_count,
            last_recalled_at,
            supersedes_id,
            history,
            history_extras,
            has_meta: acc.meta.is_some(),
            has_marker: acc.marker.is_some(),
        });
    };

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(title_rest) = line.strip_prefix("## ") {
            flush(&mut cur, &mut entries);
            cur = Some(Acc {
                title: title_rest.trim().to_owned(),
                marker: None,
                meta: None,
                raw_history_json: None,
                content_lines: Vec::new(),
                body_started: false,
            });
            continue;
        }
        if let Some(acc) = cur.as_mut() {
            let trimmed = line.trim();
            if !acc.body_started {
                if acc.meta.is_none()
                    && let Some(inner) = trimmed
                        .strip_prefix("<!-- meta:")
                        .and_then(|s| s.strip_suffix("-->"))
                {
                    let inner_trimmed = inner.trim();
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(inner_trimmed) {
                        acc.raw_history_json = extract_raw_history_array_from_meta(inner_trimmed);
                        acc.meta = Some(map);
                    }
                    continue;
                }
                if acc.marker.is_none()
                    && let Some(inner) = trimmed
                        .strip_prefix("<!-- mem:")
                        .and_then(|s| s.strip_suffix("-->"))
                {
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(inner.trim()) {
                        acc.marker = Some(map);
                    } else {
                        acc.marker = None;
                    }
                    continue;
                }
                if !trimmed.is_empty() {
                    acc.body_started = true;
                }
            }
            acc.content_lines
                .push(unescape_markdown_body_line(line).to_owned());
        }
    }
    flush(&mut cur, &mut entries);
    entries
}

/// Serializes module entries into T3 Hub Markdown format.
///
/// Escapes `<` -> `\u003c` and `>` -> `\u003e` inside `<!-- meta: ... -->` comments,
/// and reversibly escapes body lines starting with `## ` or `<!-- mem:` / `<!-- meta:`
/// / `<!-- t3-mem` so body content cannot forge new records or metadata.
#[must_use]
pub fn serialize_entries(module: MemoryModule, entries: &[MemoryRecord]) -> String {
    serialize_entries_with_extras(module, entries, &HashMap::new())
}

/// Serializes module entries while preserving unknown JSON fields on historical
/// revisions (keyed by memory ID -> `HistoryUnknownFields`).
#[must_use]
pub fn serialize_entries_with_extras(
    module: MemoryModule,
    entries: &[MemoryRecord],
    extras_by_record: &HashMap<String, HistoryUnknownFields>,
) -> String {
    let header = module_header(module.as_str()).unwrap_or("# 记忆");
    let default_kind = module_default_kind(module.as_str()).unwrap_or("fact");
    let mut parts: Vec<String> = Vec::with_capacity(entries.len() * 5 + 2);
    parts.push(header.to_owned());
    parts.push(String::new());
    let empty_extras: HistoryUnknownFields = HashMap::new();

    for e in entries {
        let now = now_iso();
        let created_at = if !e.created_at.is_empty() {
            e.created_at.as_str()
        } else if !e.updated_at.is_empty() {
            e.updated_at.as_str()
        } else {
            now.as_str()
        };
        let updated_at = if !e.updated_at.is_empty() {
            e.updated_at.as_str()
        } else {
            now.as_str()
        };

        let mut marker = Map::new();
        marker.insert("id".to_owned(), Value::String(e.id.clone()));
        marker.insert(
            "kind".to_owned(),
            Value::String(if e.kind.is_empty() {
                default_kind.to_owned()
            } else {
                e.kind.clone()
            }),
        );
        marker.insert(
            "agent".to_owned(),
            Value::String(if e.agent.is_empty() {
                "user".to_owned()
            } else {
                e.agent.clone()
            }),
        );
        marker.insert(
            "tags".to_owned(),
            Value::Array(e.tags.iter().cloned().map(Value::String).collect()),
        );
        marker.insert("createdAt".to_owned(), Value::String(created_at.to_owned()));
        marker.insert("updatedAt".to_owned(), Value::String(updated_at.to_owned()));
        marker.insert(
            "scope".to_owned(),
            Value::String(e.scope.as_str().to_owned()),
        );
        if !e.worktree_id.is_empty() {
            marker.insert(
                "worktree_id".to_owned(),
                Value::String(e.worktree_id.clone()),
            );
        }
        if !e.branch_name.is_empty() {
            marker.insert("branch".to_owned(), Value::String(e.branch_name.clone()));
        }

        let record_extras = extras_by_record.get(&e.id).unwrap_or(&empty_extras);
        let history_val = serialize_history_preserving_extras(&e.history, record_extras)
            .unwrap_or_else(|_| Value::Array(Vec::new()));

        let mut meta = Map::new();
        meta.insert(
            "version".to_owned(),
            Value::Number(serde_json::Number::from(e.version.max(1))),
        );
        meta.insert(
            "hitCount".to_owned(),
            Value::Number(serde_json::Number::from(e.hit_count)),
        );
        meta.insert(
            "lastRecalledAt".to_owned(),
            match &e.last_recalled_at {
                Some(ts) => Value::String(ts.clone()),
                None => Value::Null,
            },
        );
        meta.insert(
            "supersedesId".to_owned(),
            match &e.supersedes_id {
                Some(sid) => Value::String(sid.clone()),
                None => Value::Null,
            },
        );
        meta.insert("history".to_owned(), history_val);

        let marker_json = serde_json::to_string(&Value::Object(marker))
            .unwrap_or_default()
            .replace('<', "\\u003c")
            .replace('>', "\\u003e");
        let meta_json = serde_json::to_string(&Value::Object(meta))
            .unwrap_or_default()
            .replace('<', "\\u003c")
            .replace('>', "\\u003e");

        let safe_title = if e.title.is_empty() {
            "(无标题)".to_owned()
        } else {
            e.title.replace(['\r', '\n'], " ")
        };

        parts.push(format!("## {safe_title}"));
        parts.push(format!("<!-- mem:{marker_json} -->"));
        parts.push(format!("<!-- meta: {meta_json} -->"));
        parts.push(escape_markdown_body(&e.content));
        parts.push(String::new());
    }

    normalize_markdown_newlines(&parts.join("\n"))
}

fn normalize_markdown_newlines(raw: &str) -> String {
    // Mirrors JS: `.replace(/\n{3,}$/g, "\n\n").replace(/\n{3,}/g, "\n\n\n")`
    let trailing_newlines = raw.bytes().rev().take_while(|&b| b == b'\n').count();
    let trimmed_tail = if trailing_newlines >= 3 {
        let keep_prefix = &raw[..raw.len() - trailing_newlines];
        let mut s = String::with_capacity(keep_prefix.len() + 2);
        s.push_str(keep_prefix);
        s.push_str("\n\n");
        s
    } else {
        raw.to_owned()
    };

    let mut out = String::with_capacity(trimmed_tail.len());
    let mut run = 0usize;
    for ch in trimmed_tail.chars() {
        if ch == '\n' {
            run += 1;
            if run <= 3 {
                out.push('\n');
            }
        } else {
            run = 0;
            out.push(ch);
        }
    }
    out
}

fn file_mtime_ms(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

#[derive(Debug)]
struct FileCheck {
    path: PathBuf,
    path_str: String,
    mtime_ms: f64,
    size: u64,
    content_hash: String,
    text: String,
}

fn inspect_markdown_file(
    conn: &Connection,
    guard: &SafePathGuard,
    file_path: &Path,
) -> T3Result<Option<FileCheck>> {
    let meta = match fs::symlink_metadata(file_path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(T3Error::Io(err)),
    };
    if meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: file_path.to_path_buf(),
        });
    }
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    // A large generated projection remains usable on subsequent writes.
    // Only verify an already tracked size, never parse oversized external input.
    if meta.len() > MAX_MARKDOWN_BYTES
        && let Some(snap) = get_vault_sync(conn, &file_path.to_string_lossy())?
        && snap.file_size == Some(meta.len())
    {
        let file = guard.open_regular_nofollow(file_path)?;
        let limited = std::io::Read::take(file, meta.len().saturating_add(1));
        if t3_core::project::sha256_reader(limited)? == snap.content_hash {
            return Ok(None);
        }
    }
    let bytes = guard.read_regular_limited(file_path, MAX_MARKDOWN_BYTES)?;
    let size = bytes.len() as u64;
    let text = String::from_utf8(bytes).map_err(|e| {
        T3Error::Other(format!(
            "invalid UTF-8 in markdown file {}: {e}",
            file_path.display()
        ))
    })?;
    let mtime_ms = file_mtime_ms(&meta);
    let content_hash = sha256_hex(text.as_bytes());
    let path_str = file_path.to_string_lossy().into_owned();
    Ok(Some(FileCheck {
        path: file_path.to_path_buf(),
        path_str,
        mtime_ms,
        size,
        content_hash,
        text,
    }))
}

fn is_markdown_file_changed_fast(
    conn: &Connection,
    guard: &SafePathGuard,
    file_path: &Path,
) -> T3Result<bool> {
    let Some(check) = inspect_markdown_file(conn, guard, file_path)? else {
        return Ok(false);
    };
    let Some(snap) = get_vault_sync(conn, &check.path_str)? else {
        return Ok(true);
    };
    // Verify SHA-256 content hash alongside `(size, mtime_ms)` metadata so:
    // - Same-mtime / same-size replacements are NEVER missed;
    // - Unchanged content (including `touch`-only mtime bumps) returns `false`
    //   with zero write locks and zero SQLite writes.
    Ok(snap.content_hash != check.content_hash)
}

/// Pure read-only check determining whether any tracked shared or worktree
/// Markdown file for `(slug, worktree_id)` differs from `vault_sync`.
///
/// Acquires **ZERO write locks** and executes **ZERO SQLite write statements**.
/// Inspects `(size, mtime_ms)` metadata and verifies SHA-256 `content_hash`
/// against `vault_sync` so same-mtime / same-size replacements are never missed;
/// when content matches, returns `false` with zero write locks and zero SQL writes.
pub fn has_any_markdown_changed(
    conn: &Connection,
    guard: &SafePathGuard,
    vault_dir: &Path,
    slug: &str,
    worktree_id: &str,
) -> T3Result<bool> {
    let proj_dir = project_dir_for(vault_dir, slug);
    if !proj_dir.is_dir() {
        return Ok(false);
    }

    for module in ALL_MODULES {
        let f = module_file_for(vault_dir, slug, module);
        if is_markdown_file_changed_fast(conn, guard, &f)? {
            return Ok(true);
        }
    }

    if !worktree_id.is_empty() {
        for module in ALL_MODULES {
            let f = worktree_module_file_for(vault_dir, slug, worktree_id, module);
            if is_markdown_file_changed_fast(conn, guard, &f)? {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

fn assert_markdown_ownership(
    conn: &Connection,
    entries: &[ParsedMarkdownEntry],
    slug: &str,
    module: MemoryModule,
    expected_scope: MemoryScope,
    expected_worktree_id: &str,
) -> T3Result<()> {
    let source = crate::schema::read_source(conn)?;
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT project_slug, module, memory_scope, worktree_id FROM {source} WHERE id = ?1"
        ))
        .map_err(sqlite_err)?;

    for entry in entries {
        let entry_scope = entry
            .scope
            .as_deref()
            .unwrap_or(expected_scope.as_str())
            .trim()
            .to_ascii_lowercase();
        if entry_scope != expected_scope.as_str() {
            return Err(T3Error::InvalidProjectScope(
                "memory file contains a different scope".to_owned(),
            ));
        }
        if expected_scope == MemoryScope::Worktree
            && let Some(wid) = &entry.worktree_id
            && !wid.is_empty()
            && wid != expected_worktree_id
        {
            return Err(T3Error::InvalidProjectScope(
                "memory file contains a different scope".to_owned(),
            ));
        }

        let Some(id) = &entry.id else {
            continue;
        };
        let row: Option<(String, String, String, String)> = stmt
            .query_row(params![id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, Option<String>>(2)?
                        .unwrap_or_else(|| "shared".to_owned()),
                    r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                ))
            })
            .optional()
            .map_err(sqlite_err)?;

        if let Some((row_slug, row_mod, row_scope, row_wid)) = row {
            let norm_row_scope = {
                let s = row_scope.trim().to_ascii_lowercase();
                if s.is_empty() { "shared".to_owned() } else { s }
            };
            if row_slug != slug
                || row_mod != module.as_str()
                || norm_row_scope != expected_scope.as_str()
                || (expected_scope == MemoryScope::Worktree && row_wid != expected_worktree_id)
            {
                return Err(T3Error::InvalidProjectScope(
                    "memory file contains an ID from another scope".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn load_existing_scope_rows(
    conn: &Connection,
    slug: &str,
    module: MemoryModule,
    scope: MemoryScope,
    worktree_id: &str,
) -> T3Result<Vec<MemoryRecord>> {
    let source = crate::schema::read_source(conn)?;
    let mut rows = Vec::new();
    match scope {
        MemoryScope::Shared => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM {source}
                 WHERE project_slug = ?1 AND module = ?2 AND vault_tier='verified' AND lifecycle_state='active'
                   AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = '')"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            let iter = stmt
                .query_map(params![slug, module.as_str()], row_to_record)
                .map_err(sqlite_err)?;
            for r in iter {
                rows.push(r.map_err(sqlite_err)?);
            }
        }
        MemoryScope::Worktree => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM {source}
                 WHERE project_slug = ?1 AND module = ?2 AND vault_tier='verified' AND lifecycle_state='active'
                   AND memory_scope = 'worktree' AND worktree_id = ?3"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            let iter = stmt
                .query_map(params![slug, module.as_str(), worktree_id], row_to_record)
                .map_err(sqlite_err)?;
            for r in iter {
                rows.push(r.map_err(sqlite_err)?);
            }
        }
    }
    Ok(rows)
}

#[derive(Default)]
struct PendingDeletes {
    original_count: usize,
    ids: Vec<String>,
}

fn excessive_deletion(count: usize, original: usize) -> bool {
    count >= 2 && count > original / 5
}

struct PendingRewrite {
    file_path: PathBuf,
    module: MemoryModule,
    records: Vec<MemoryRecord>,
    extras: HashMap<String, HistoryUnknownFields>,
}

struct SyncScopeTarget<'a> {
    file_path: &'a Path,
    slug: &'a str,
    project_root: &'a str,
    module: MemoryModule,
    scope: MemoryScope,
    worktree_id: &'a str,
}

fn sync_one_scope_file(
    conn: &Connection,
    guard: &SafePathGuard,
    target: &SyncScopeTarget<'_>,
    stats: &mut SyncStats,
    rewrites: &mut Vec<PendingRewrite>,
    deletes: &mut PendingDeletes,
) -> T3Result<()> {
    let SyncScopeTarget {
        file_path,
        slug,
        project_root,
        module,
        scope,
        worktree_id,
    } = *target;
    let Some(check) = inspect_markdown_file(conn, guard, file_path)? else {
        return Ok(());
    };
    if let Some(snap) = get_vault_sync(conn, &check.path_str)?
        && snap.content_hash == check.content_hash
    {
        // Content hash unchanged (e.g., `touch` updated only mtime): refresh sync metadata
        // without parsing, mutating records, or rewriting the Markdown file.
        if (snap.mtime_ms - check.mtime_ms).abs() >= 1e-3 || snap.file_size != Some(check.size) {
            put_vault_sync(
                conn,
                &check.path_str,
                check.mtime_ms,
                &check.content_hash,
                Some(check.size),
            )?;
        }
        return Ok(());
    }

    let fallback_kind = module_default_kind(module.as_str()).unwrap_or("topic");
    let mut entries = parse_markdown_entries(&check.text, fallback_kind);
    assert_markdown_ownership(conn, &entries, slug, module, scope, worktree_id)?;

    // Validate every entry and its history before applying any Markdown changes.
    if entries.iter().any(entry_contains_secret) {
        return Err(T3Error::SecretDetected {
            context: SECRET_ERROR.to_owned(),
        });
    }

    let existing = load_existing_scope_rows(conn, slug, module, scope, worktree_id)?;
    let by_id: HashMap<String, MemoryRecord> = existing
        .iter()
        .cloned()
        .map(|r| (r.id.clone(), r))
        .collect();

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut needs_rewrite = false;
    let now = now_iso();

    for entry in &mut entries {
        if entry.id.is_none() {
            let ch = content_hash_for(&entry.content);
            let dup = existing
                .iter()
                .find(|r| r.content_hash.as_deref() == Some(ch.as_str()) && r.title == entry.title);
            let assigned = if let Some(d) = dup {
                d.id.clone()
            } else {
                deterministic_md_entry_id(
                    slug,
                    module.as_str(),
                    scope.as_str(),
                    worktree_id,
                    &ch,
                    &entry.title,
                )
            };
            entry.id = Some(assigned);
            if entry.created_at.is_none() {
                entry.created_at = Some(now.clone());
            }
            if entry.updated_at.is_none() {
                entry.updated_at = Some(now.clone());
            }
            needs_rewrite = true;
        } else {
            let id_ref = entry.id.as_deref().unwrap_or("");
            if entry.created_at.is_none() {
                let fallback_created = by_id
                    .get(id_ref)
                    .map_or_else(|| now.clone(), |r| r.created_at.clone());
                entry.created_at = Some(fallback_created);
            }
            if entry.updated_at.is_none() {
                entry.updated_at = Some(now.clone());
            }
        }
        if let Some(id) = &entry.id {
            seen_ids.insert(id.clone());
        }
    }

    assert_markdown_ownership(conn, &entries, slug, module, scope, worktree_id)?;

    let missing = existing.iter().filter(|r| !seen_ids.contains(&r.id));
    let delete_count = missing.clone().count();
    let orphan_marker = check
        .text
        .lines()
        .filter(|line| line.trim_start().starts_with("<!-- mem:"))
        .count()
        > entries.iter().filter(|e| e.has_marker).count();
    let unsafe_reason = if check.size == 0 || (entries.is_empty() && !existing.is_empty()) {
        Some("empty file or no valid level-2 headings")
    } else if delete_count > 0
        && (orphan_marker || check.text.lines().any(|line| line.trim() == "##"))
    {
        Some("damaged Markdown headings or orphaned markers")
    } else if missing
        .clone()
        .any(crate::anti_pollution::is_pinned_or_core)
    {
        Some("would remove a pinned/core memory")
    } else if excessive_deletion(delete_count, existing.len()) {
        Some("would remove more than 20% of this module")
    } else {
        None
    };
    if let Some(reason) = unsafe_reason {
        return Err(T3Error::Other(format!(
            "unsafe Markdown import for {}: {reason}",
            module.as_str()
        )));
    }

    let mut file_upserted = 0usize;
    deletes.original_count += existing.len();
    deletes.ids.extend(missing.map(|row| row.id.clone()));

    for entry in &mut entries {
        let Some(id) = entry.id.clone() else {
            continue;
        };
        let existing_row = by_id.get(&id);

        if existing_row.is_none() && conn.query_row("SELECT EXISTS(SELECT 1 FROM records WHERE id=?1 AND (vault_tier='candidate' OR lifecycle_state!='active'))",[&id],|r|r.get::<_,bool>(0)).map_err(sqlite_err)? {
            return Err(T3Error::Other("unsafe Markdown import: hidden record requires review".into()));
        }
        if let Some(row) = existing_row {
            if !entry.has_meta {
                entry.version = row.version;
                entry.hit_count = row.hit_count;
                entry.last_recalled_at = row.last_recalled_at.clone();
                entry.supersedes_id = row.supersedes_id.clone();
                entry.history = row.history.clone();
            } else {
                // Preserve SQLite-only recall stats bumped by `track_read` / `track_hits`.
                if row.hit_count > entry.hit_count {
                    entry.hit_count = row.hit_count;
                }
                if let Some(db_rec) = &row.last_recalled_at {
                    let take_db = entry
                        .last_recalled_at
                        .as_ref()
                        .is_none_or(|md_rec| db_rec.as_str() > md_rec.as_str());
                    if take_db {
                        entry.last_recalled_at = Some(db_rec.clone());
                    }
                }
            }
        }

        let ch = content_hash_for(&entry.content);
        let wid = match scope {
            MemoryScope::Worktree => entry
                .worktree_id
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| worktree_id.to_owned()),
            MemoryScope::Shared => String::new(),
        };
        let branch = entry.branch_name.clone().unwrap_or_default();

        match existing_row {
            None => {
                let rec = MemoryRecord {
                    id: id.clone(),
                    project_slug: slug.to_owned(),
                    project_root: Some(project_root.to_owned()),
                    module,
                    kind: entry.kind.clone(),
                    title: entry.title.clone(),
                    content: entry.content.clone(),
                    agent: entry.agent.clone(),
                    tags: entry.tags.clone(),
                    content_hash: Some(ch),
                    created_at: entry.created_at.clone().unwrap_or_else(|| now.clone()),
                    updated_at: entry.updated_at.clone().unwrap_or_else(|| now.clone()),
                    scope,
                    worktree_id: wid,
                    branch_name: branch,
                    version: entry.version.max(1),
                    hit_count: entry.hit_count,
                    last_recalled_at: entry.last_recalled_at.clone(),
                    supersedes_id: entry.supersedes_id.clone(),
                    history: entry.history.clone(),
                    spec: Default::default(),
                    score: None,
                };
                upsert_record_with_history_extras(conn, &rec, Some(&entry.history_extras))?;
                stats.invalidated_vector_ids.push(id);
                file_upserted += 1;
            }
            Some(row) => {
                let same = row.title == entry.title
                    && row.content == entry.content
                    && row.kind == entry.kind
                    && row.agent == entry.agent
                    && row.tags == entry.tags
                    && row.content_hash.as_deref() == Some(ch.as_str())
                    && row.version == entry.version.max(1)
                    && row.supersedes_id == entry.supersedes_id
                    && row.history == entry.history;
                if !same
                    && (crate::is_pinned_or_core(row)
                        || entry.tags.iter().any(|t| {
                            matches!(t.trim().to_ascii_lowercase().as_str(), "pinned" | "core")
                        }))
                {
                    return Err(T3Error::Other(
                        "unsafe Markdown import: changes a pinned/core memory".into(),
                    ));
                }
                if !same {
                    let fresh_ts = now_iso();
                    let rec = MemoryRecord {
                        id: id.clone(),
                        project_slug: slug.to_owned(),
                        project_root: Some(project_root.to_owned()),
                        module,
                        kind: entry.kind.clone(),
                        title: entry.title.clone(),
                        content: entry.content.clone(),
                        agent: entry.agent.clone(),
                        tags: entry.tags.clone(),
                        content_hash: Some(ch),
                        created_at: row.created_at.clone(),
                        updated_at: fresh_ts.clone(),
                        scope,
                        worktree_id: wid,
                        branch_name: branch,
                        version: entry.version.max(1),
                        hit_count: entry.hit_count,
                        last_recalled_at: entry.last_recalled_at.clone(),
                        supersedes_id: entry.supersedes_id.clone(),
                        history: entry.history.clone(),
                        spec: Default::default(),
                        score: None,
                    };
                    upsert_record_with_history_extras(conn, &rec, Some(&entry.history_extras))?;
                    if row.title != entry.title || row.content != entry.content {
                        crate::schema::delete_vector(conn, &id)?;
                        stats.invalidated_vector_ids.push(id);
                    }
                    entry.updated_at = Some(fresh_ts);
                    file_upserted += 1;
                    needs_rewrite = true;
                }
            }
        }
    }

    if needs_rewrite {
        let mut extras_by_rec: HashMap<String, HistoryUnknownFields> = HashMap::new();
        let records: Vec<MemoryRecord> = entries
            .into_iter()
            .filter_map(|e| {
                let id = e.id?;
                if !e.history_extras.is_empty() {
                    extras_by_rec.insert(id.clone(), e.history_extras);
                }
                let wid = match scope {
                    MemoryScope::Worktree => e
                        .worktree_id
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| worktree_id.to_owned()),
                    MemoryScope::Shared => String::new(),
                };
                Some(MemoryRecord {
                    id,
                    project_slug: slug.to_owned(),
                    project_root: Some(project_root.to_owned()),
                    module,
                    kind: e.kind,
                    title: e.title,
                    content: e.content,
                    agent: e.agent,
                    tags: e.tags,
                    content_hash: None,
                    created_at: e.created_at.unwrap_or_else(|| now.clone()),
                    updated_at: e.updated_at.unwrap_or_else(|| now.clone()),
                    scope,
                    worktree_id: wid,
                    branch_name: e.branch_name.unwrap_or_default(),
                    version: e.version.max(1),
                    hit_count: e.hit_count,
                    last_recalled_at: e.last_recalled_at,
                    supersedes_id: e.supersedes_id,
                    history: e.history,
                    spec: Default::default(),
                    score: None,
                })
            })
            .collect();
        rewrites.push(PendingRewrite {
            file_path: check.path,
            module,
            records,
            extras: extras_by_rec,
        });
    } else {
        put_vault_sync(
            conn,
            &check.path_str,
            check.mtime_ms,
            &check.content_hash,
            Some(check.size),
        )?;
    }

    if file_upserted > 0 || delete_count > 0 || needs_rewrite {
        stats.changed_files += 1;
        stats.synced = true;
    }
    stats.upserted += file_upserted;
    Ok(())
}

/// Reconciles changed Markdown files for `(slug, worktree_id)` into SQLite.
///
/// Caller MUST hold the exclusive vault [`t3_core::FlockGuard`] lock before calling.
/// Executes all SQLite mutations atomically inside `BEGIN IMMEDIATE` ... `COMMIT`,
/// then atomically rewrites any Markdown files that needed ID/timestamp assignment.
pub fn sync_project_markdown_under_lock(
    conn: &Connection,
    guard: &SafePathGuard,
    vault_dir: &Path,
    slug: &str,
    project_root: &str,
    worktree_id: &str,
) -> T3Result<SyncStats> {
    let proj_dir = project_dir_for(vault_dir, slug);
    if !proj_dir.is_dir() {
        return Ok(SyncStats::default());
    }

    let mut stats = SyncStats::default();
    let mut rewrites = Vec::new();
    let mut deletes = PendingDeletes::default();

    run_in_immediate_tx(conn, |conn| {
        for module in ALL_MODULES {
            let f = module_file_for(vault_dir, slug, module);
            sync_one_scope_file(
                conn,
                guard,
                &SyncScopeTarget {
                    file_path: &f,
                    slug,
                    project_root,
                    module,
                    scope: MemoryScope::Shared,
                    worktree_id: "",
                },
                &mut stats,
                &mut rewrites,
                &mut deletes,
            )?;
        }
        if !worktree_id.is_empty() {
            for module in ALL_MODULES {
                let f = worktree_module_file_for(vault_dir, slug, worktree_id, module);
                sync_one_scope_file(
                    conn,
                    guard,
                    &SyncScopeTarget {
                        file_path: &f,
                        slug,
                        project_root,
                        module,
                        scope: MemoryScope::Worktree,
                        worktree_id,
                    },
                    &mut stats,
                    &mut rewrites,
                    &mut deletes,
                )?;
            }
        }
        // Do not let several individually small edits bypass the batch limit.
        if excessive_deletion(deletes.ids.len(), deletes.original_count) {
            return Err(T3Error::Other(
                "unsafe Markdown import: would remove more than 20% of changed modules".to_owned(),
            ));
        }
        stats.deleted = deletes.ids.len();
        for id in deletes.ids {
            delete_record_by_id(conn, &id)?;
            stats.invalidated_vector_ids.push(id);
        }
        Ok(())
    })?;

    for rw in rewrites {
        let rendered = serialize_entries_with_extras(rw.module, &rw.records, &rw.extras);
        publish_rendered(conn, guard, &rw.file_path, rendered.as_bytes())?;
    }

    Ok(stats)
}

/// Records the current `(mtime_ms, size, sha256)` of `file_path` in `vault_sync`.
pub fn record_file_sync_state(
    conn: &Connection,
    guard: &SafePathGuard,
    file_path: &Path,
) -> T3Result<()> {
    if let Some(check) = inspect_markdown_file(conn, guard, file_path)? {
        run_in_immediate_tx(conn, |conn| {
            put_vault_sync(
                conn,
                &check.path_str,
                check.mtime_ms,
                &check.content_hash,
                Some(check.size),
            )
        })?;
    }
    Ok(())
}

/// Hash exactly the bytes published. The import size limit does not apply
/// to a projection built from trusted, committed SQLite state.
fn publish_rendered(
    conn: &Connection,
    guard: &SafePathGuard,
    path: &Path,
    bytes: &[u8],
) -> T3Result<()> {
    guard.atomic_write_0600(path, bytes)?;
    let mtime_ms = file_mtime_ms(&fs::symlink_metadata(path)?);
    let hash = sha256_hex(bytes);
    run_in_immediate_tx(conn, |conn| {
        put_vault_sync(
            conn,
            &path.to_string_lossy(),
            mtime_ms,
            &hash,
            Some(bytes.len() as u64),
        )
    })
}

fn load_history_extras_for_records(
    conn: &Connection,
    records: &[MemoryRecord],
) -> T3Result<HashMap<String, HistoryUnknownFields>> {
    let ids: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
    let raw_map = get_raw_history_json_by_ids(conn, &ids)?;
    let mut out = HashMap::new();
    for (id, raw) in raw_map {
        let (_, extras) = parse_history_json_with_extras(&id, &raw);
        if !extras.is_empty() {
            out.insert(id, extras);
        }
    }
    Ok(out)
}

/// Atomically rewrites the affected shared and worktree Markdown module files
/// from committed SQLite state and updates `vault_sync`.
pub fn rewrite_project_modules(
    conn: &Connection,
    guard: &SafePathGuard,
    vault_dir: &Path,
    slug: &str,
    modules: &[MemoryModule],
    scope_worktree_id: Option<&str>,
    deleted_worktree_hints: &[String],
) -> T3Result<()> {
    let source = crate::schema::read_source(conn)?;
    let mut seen_mods = HashSet::new();
    for &module in modules {
        if !seen_mods.insert(module) {
            continue;
        }

        // Rewrite shared module file.
        let shared_sql = format!(
            "SELECT {MEMORY_SELECT_COLS} FROM {source}
             WHERE project_slug = ?1 AND module = ?2 AND vault_tier='verified' AND lifecycle_state='active'
               AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = '')
             ORDER BY created_at ASC, id ASC"
        );
        let shared_rows: Vec<MemoryRecord> = {
            let mut stmt = conn.prepare_cached(&shared_sql).map_err(sqlite_err)?;
            let iter = stmt
                .query_map(params![slug, module.as_str()], row_to_record)
                .map_err(sqlite_err)?;
            let mut out = Vec::new();
            for r in iter {
                out.push(r.map_err(sqlite_err)?);
            }
            out
        };
        let shared_extras = load_history_extras_for_records(conn, &shared_rows)?;
        let shared_path = module_file_for(vault_dir, slug, module);
        let shared_text = serialize_entries_with_extras(module, &shared_rows, &shared_extras);
        publish_rendered(conn, guard, &shared_path, shared_text.as_bytes())?;

        // Determine which worktree directories to rewrite.
        let mut wt_ids: HashSet<String> = HashSet::new();
        for h in deleted_worktree_hints {
            if !h.is_empty() {
                wt_ids.insert(h.clone());
            }
        }
        match scope_worktree_id {
            Some(wid) if !wid.is_empty() => {
                // Only rewrite active worktree file if it has rows, already exists, or was hinted.
                let wt_file = worktree_module_file_for(vault_dir, slug, wid, module);
                let has_rows = {
                    let mut stmt = conn
                        .prepare_cached(
                            &format!("SELECT 1 FROM {source} WHERE project_slug = ?1 AND module = ?2 AND memory_scope = 'worktree' AND worktree_id = ?3 LIMIT 1"),
                        )
                        .map_err(sqlite_err)?;
                    stmt.query_row(params![slug, module.as_str(), wid], |r| r.get::<_, i64>(0))
                        .optional()
                        .map_err(sqlite_err)?
                        .is_some()
                };
                if has_rows || wt_file.exists() {
                    wt_ids.insert(wid.to_owned());
                }
            }
            Some(_) => {}
            None => {
                let mut stmt = conn
                    .prepare_cached(&format!(
                        "SELECT DISTINCT worktree_id FROM {source}
                         WHERE project_slug = ?1 AND module = ?2 AND memory_scope = 'worktree'"
                    ))
                    .map_err(sqlite_err)?;
                let iter = stmt
                    .query_map(params![slug, module.as_str()], |r| r.get::<_, String>(0))
                    .map_err(sqlite_err)?;
                for wid in iter {
                    let w = wid.map_err(sqlite_err)?;
                    if !w.is_empty() {
                        wt_ids.insert(w);
                    }
                }
                let wt_root = project_dir_for(vault_dir, slug).join("_worktrees");
                if let Ok(read_dir) = fs::read_dir(&wt_root) {
                    for ent in read_dir.flatten() {
                        if let Ok(ft) = ent.file_type()
                            && ft.is_dir()
                        {
                            wt_ids.insert(ent.file_name().to_string_lossy().into_owned());
                        }
                    }
                }
            }
        }

        let wt_sql = format!(
            "SELECT {MEMORY_SELECT_COLS} FROM {source}
             WHERE project_slug = ?1 AND module = ?2 AND vault_tier='verified' AND lifecycle_state='active'
               AND memory_scope = 'worktree' AND worktree_id = ?3
             ORDER BY created_at ASC, id ASC"
        );
        for wid in wt_ids {
            let wt_rows: Vec<MemoryRecord> = {
                let mut stmt = conn.prepare_cached(&wt_sql).map_err(sqlite_err)?;
                let iter = stmt
                    .query_map(params![slug, module.as_str(), wid], row_to_record)
                    .map_err(sqlite_err)?;
                let mut out = Vec::new();
                for r in iter {
                    out.push(r.map_err(sqlite_err)?);
                }
                out
            };
            let wt_extras = load_history_extras_for_records(conn, &wt_rows)?;
            let wt_path = worktree_module_file_for(vault_dir, slug, &wid, module);
            let wt_text = serialize_entries_with_extras(module, &wt_rows, &wt_extras);
            publish_rendered(conn, guard, &wt_path, wt_text.as_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_roundtrip_escapes_angle_brackets_and_restores_history() {
        let rec = MemoryRecord {
            id: "mem_0123456789abcdef01234567".to_owned(),
            project_slug: "t3-hub".to_owned(),
            project_root: Some("/repo/t3-hub".to_owned()),
            module: MemoryModule::Constraints,
            kind: "constraint".to_owned(),
            title: "Safe HTML Comment Rule".to_owned(),
            content: "Always escape `<!-- comment -->` inside meta JSON.".to_owned(),
            agent: "neon".to_owned(),
            tags: vec!["pinned".to_owned(), "core".to_owned()],
            content_hash: None,
            created_at: "2026-12-01T00:00:00.000Z".to_owned(),
            updated_at: "2026-12-09T00:00:00.000Z".to_owned(),
            scope: MemoryScope::Worktree,
            worktree_id: "~abc123".to_owned(),
            branch_name: "feat/rust".to_owned(),
            version: 2,
            hit_count: 5,
            last_recalled_at: Some("2026-12-09T01:00:00.000Z".to_owned()),
            supersedes_id: None,
            history: vec![MemoryRevision {
                revision_id: "rev_1".to_owned(),
                version: 1,
                title: "Old <tag> --> break".to_owned(),
                content: "Content with --> comment closer".to_owned(),
                updated_at: "2026-12-01T00:00:00.000Z".to_owned(),
                agent: "user".to_owned(),
                reason: Some("updated".to_owned()),
            }],
            spec: Default::default(),
            score: None,
        };

        let md = serialize_entries(MemoryModule::Constraints, std::slice::from_ref(&rec));
        assert!(md.starts_with("# 📌 项目铁律与约束\n\n"));
        assert!(md.contains("\\u003ctag\\u003e --\\u003e break"));
        // Verify no raw `-->` appears inside the meta JSON payload.
        let meta_line = md.lines().find(|l| l.starts_with("<!-- meta:")).unwrap();
        let inner = meta_line
            .strip_prefix("<!-- meta:")
            .unwrap()
            .strip_suffix("-->")
            .unwrap();
        assert!(!inner.contains('<'));
        assert!(!inner.contains('>'));

        let parsed = parse_markdown_entries(&md, "constraint");
        assert_eq!(parsed.len(), 1);
        let p = &parsed[0];
        assert_eq!(p.id.as_deref(), Some(rec.id.as_str()));
        assert_eq!(p.title, rec.title);
        assert_eq!(p.content, rec.content);
        assert_eq!(p.scope.as_deref(), Some("worktree"));
        assert_eq!(p.worktree_id.as_deref(), Some("~abc123"));
        assert_eq!(p.branch_name.as_deref(), Some("feat/rust"));
        assert_eq!(p.version, 2);
        assert_eq!(p.hit_count, 5);
        assert_eq!(p.history.len(), 1);
        assert_eq!(p.history[0].title, "Old <tag> --> break");
        assert_eq!(p.history[0].content, "Content with --> comment closer");
    }

    #[test]
    fn markdown_body_injection_lines_roundtrip_safely_without_forging_entries() {
        let injected_body = [
            "Normal paragraph",
            "## Forged Heading Inside Body",
            r"\## Literal Backslash Heading",
            r#"<!-- mem:{"id":"mem_forged","scope":"shared"} -->"#,
            r#"<!-- meta: {"version":999} -->"#,
            "  <!-- t3-mem:forged -->",
            "Final line",
        ]
        .join("\n");

        let rec = MemoryRecord {
            id: "mem_real_entry_0001".to_owned(),
            project_slug: "t3-hub".to_owned(),
            project_root: Some("/repo/t3-hub".to_owned()),
            module: MemoryModule::Constraints,
            kind: "constraint".to_owned(),
            title: "Legitimate Entry".to_owned(),
            content: injected_body.clone(),
            agent: "user".to_owned(),
            tags: Vec::new(),
            content_hash: None,
            created_at: "2026-12-01T00:00:00.000Z".to_owned(),
            updated_at: "2026-12-09T00:00:00.000Z".to_owned(),
            scope: MemoryScope::Shared,
            worktree_id: String::new(),
            branch_name: String::new(),
            version: 1,
            hit_count: 0,
            last_recalled_at: None,
            supersedes_id: None,
            history: Vec::new(),
            spec: Default::default(),
            score: None,
        };

        let md = serialize_entries(MemoryModule::Constraints, std::slice::from_ref(&rec));
        // Only ONE real `## ` heading line may appear in the serialized Markdown!
        assert_eq!(md.lines().filter(|l| l.starts_with("## ")).count(), 1);

        let parsed = parse_markdown_entries(&md, "constraint");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id.as_deref(), Some("mem_real_entry_0001"));
        assert_eq!(parsed[0].version, 1);
        assert_eq!(parsed[0].content, injected_body);
    }
}
