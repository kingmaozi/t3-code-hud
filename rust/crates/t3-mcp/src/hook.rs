//! Ultra-fast (`<5ms`), strictly read-only silent memory recall hook engine.
//!
//! Designed for `SessionStart` and `UserPromptSubmit` / `PreToolUse` hooks:
//! - Never writes to the Memory Vault and never invokes an LLM.
//! - Fail-open on all errors (returns [`HookInjectOutput::silent_noop`]) so the
//!   host conversation is never blocked.
//! - Deduplicates injected facts per `(host, project_slug, worktree_id, session_id)`
//!   via a bounded 500-entry `0600` atomic JSON file protected by [`SafePathGuard`]
//!   and serialized across concurrent hook invocations with [`FlockGuard`].

use crate::backend::{CodeGraphHookBackend, MemoryBackend};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};
use t3_core::T3Error;
use t3_core::fs_guard::SafePathGuard;
use t3_core::lock::FlockGuard;
use t3_core::project::{VerifiedProjectIdentity, normalize_space, sha256_hex};
use t3_protocol::hook::{HookInjectOutput, PreInvocationPayload, SessionStartPayload};
use t3_protocol::memory::{MemoryRecord, ScopeFilter, SearchRequest};

/// Hard character budget for `SessionStart` context injection (Memory + CodeGraph skeleton).
pub const SESSION_START_CHAR_BUDGET: usize = 2200;

/// Hard character budget for `PreInvocation` (`UserPromptSubmit`) context injection (Memory + CodeGraph hits).
pub const PRE_INVOCATION_CHAR_BUDGET: usize = 1200;

/// Maximum character reservation for the CodeGraph skeleton block on `SessionStart`.
const CODEGRAPH_SESSION_START_MAX_CHARS: usize = 550;

/// Maximum character reservation for the CodeGraph symbol hit block on `PreInvocation`.
const CODEGRAPH_PRE_INVOCATION_MAX_CHARS: usize = 360;

/// Minimum trimmed prompt length (in Unicode scalar values) required before querying.
pub const MIN_PRE_INVOCATION_PROMPT_CHARS: usize = 4;

/// Maximum number of `fact_hash` entries persisted per session dedup file.
pub const MAX_SESSION_DEDUP_HASHES: usize = 500;

/// Maximum time spent retrying the per-session dedup `flock` before failing open.
pub const DEDUP_LOCK_TIMEOUT: Duration = Duration::from_millis(50);

/// Backoff sleep between non-blocking `flock` retry attempts.
const DEDUP_LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(2);

/// Maximum byte size accepted when reading a session dedup state file.
const MAX_DEDUP_STATE_BYTES: u64 = 64 * 1024;

/// Recent window on `SessionStart`, independent of protected rules.
const SESSION_START_FETCH_LIMIT: u32 = 20;

/// Maximum candidate records requested on `PreInvocation`.
const PRE_INVOCATION_FETCH_LIMIT: u32 = 6;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionDedupFile {
    #[serde(default)]
    hashes: Vec<String>,
}

/// Strips a leading `[YYYY-MM-DD]` date prefix (plus surrounding whitespace),
/// normalizes whitespace, and returns the first 16 lowercase SHA-256 hex characters.
#[must_use]
pub fn fact_hash(text: &str) -> String {
    let stripped = strip_leading_date_marker(text);
    let normalized = normalize_space(stripped);
    let digest = sha256_hex(normalized.as_bytes());
    digest.chars().take(16).collect()
}

fn strip_leading_date_marker(input: &str) -> &str {
    let trimmed = input.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 12
        && bytes[0] == b'['
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
        && bytes[5] == b'-'
        && bytes[6].is_ascii_digit()
        && bytes[7].is_ascii_digit()
        && bytes[8] == b'-'
        && bytes[9].is_ascii_digit()
        && bytes[10].is_ascii_digit()
        && bytes[11] == b']'
    {
        return trimmed[12..].trim_start();
    }
    trimmed
}

fn dedup_key_hex(host: &str, project_slug: &str, worktree_id: &str, session_id: &str) -> String {
    let norm_host = host.trim().to_ascii_lowercase();
    let norm_slug = project_slug.trim();
    let norm_wt = worktree_id.trim();
    let norm_session = session_id.trim();
    let composite = format!("{norm_host}\0{norm_slug}\0{norm_wt}\0{norm_session}");
    let digest = sha256_hex(composite.as_bytes());
    digest.chars().take(16).collect()
}

/// Computes the deterministic composite dedup filename `recall-<hash>.json`
/// keyed by `(host, project_slug, worktree_id, session_id)`.
#[must_use]
pub fn session_dedup_filename_for(
    host: &str,
    project_slug: &str,
    worktree_id: &str,
    session_id: &str,
) -> String {
    let short = dedup_key_hex(host, project_slug, worktree_id, session_id);
    format!("recall-{short}.json")
}

fn session_dedup_lock_filename_for(
    host: &str,
    project_slug: &str,
    worktree_id: &str,
    session_id: &str,
) -> String {
    let short = dedup_key_hex(host, project_slug, worktree_id, session_id);
    format!("recall-{short}.lock")
}

/// Computes a legacy session-only dedup filename `recall-<session_hash>.json`.
///
/// Prefer [`session_dedup_filename_for`] for composite `(host, project_slug,
/// worktree_id, session_id)` isolation.
#[must_use]
pub fn session_dedup_filename(session_id: &str) -> String {
    let digest = sha256_hex(session_id.as_bytes());
    let short: String = digest.chars().take(16).collect();
    format!("recall-{short}.json")
}

/// Executes the read-only `SessionStart` recall hook.
///
/// Fetches pinned/core and recent project memories using a verified project
/// identity, deduplicates under an exclusive `flock` keyed by
/// `(host, project_slug, worktree_id, session_id)`, enforces the character
/// budget, and fails open to [`HookInjectOutput::silent_noop`] on any error.
#[must_use]
pub fn run_session_start(
    payload: &SessionStartPayload,
    backend: &dyn MemoryBackend,
    state_dir: &Path,
) -> HookInjectOutput {
    run_session_start_with_codegraph(payload, backend, None, state_dir)
}

/// Executes the read-only `SessionStart` recall hook with optional zero-write
/// CodeGraph project skeleton injection (`<5ms`).
#[must_use]
pub fn run_session_start_with_codegraph(
    payload: &SessionStartPayload,
    backend: &dyn MemoryBackend,
    codegraph: Option<&dyn CodeGraphHookBackend>,
    state_dir: &Path,
) -> HookInjectOutput {
    let Some(identity) =
        resolve_verified_project_identity(payload.project_root.as_deref(), payload.cwd.as_deref())
    else {
        return HookInjectOutput::silent_noop();
    };

    let req = SearchRequest {
        project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
        project_slug: None,
        query: None,
        module: None,
        scope: None,
        scope_filter: Some(ScopeFilter::Auto),
        id: None,
        limit: Some(SESSION_START_FETCH_LIMIT),
        min_cosine: None,
        check_code_anchors: Some(false),
        track_hits: Some(false),
        include_history: false,
        include_candidates: false,
        track_read: None,
    };

    let resp = backend.session_start(&identity, &req);
    let cg_block = codegraph
        .and_then(|cg| cg.readonly_skeleton_summary(&identity))
        .map(|s| truncate_chars(s.trim(), CODEGRAPH_SESSION_START_MAX_CHARS))
        .filter(|s| !s.is_empty());

    if (!resp.ok || resp.items.is_empty()) && cg_block.is_none() {
        return HookInjectOutput::silent_noop();
    }

    let mut ordered: Vec<_> = if resp.ok {
        resp.items.iter().collect()
    } else {
        Vec::new()
    };
    ordered.sort_by_key(|record| {
        if is_pinned_or_core(record) {
            0
        } else if record.module == t3_protocol::memory::MemoryModule::Constraints {
            1
        } else {
            2
        }
    });

    let mut header = String::from("[T3 Memory Context]");
    if let Some(map) = backend
        .micro_index(&identity)
        .filter(|m| m.starts_with("# MAP.md"))
    {
        header.push('\n');
        header.extend(map.chars().take(450));
    }
    let host = payload.host.as_deref().unwrap_or("");
    let Some((context, recalled_ids)) = dedup_and_render_locked(
        state_dir,
        host,
        identity.canonical_slug(),
        &identity.worktree().worktree_id,
        &payload.session_id,
        &header,
        &ordered,
        cg_block.as_deref(),
        SESSION_START_CHAR_BUDGET,
        DEDUP_LOCK_TIMEOUT,
    ) else {
        return HookInjectOutput::silent_noop();
    };

    HookInjectOutput::inject_context("SessionStart", context, recalled_ids)
}

/// Executes the read-only `PreInvocation` (`UserPromptSubmit` / `PreToolUse`) recall hook.
///
/// Short-circuits immediately with zero backend or filesystem work when `prompt`
/// is missing or shorter than 4 characters.
#[must_use]
pub fn run_pre_invocation(
    payload: &PreInvocationPayload,
    backend: &dyn MemoryBackend,
    state_dir: &Path,
) -> HookInjectOutput {
    run_pre_invocation_with_codegraph(payload, None, backend, None, state_dir)
}

/// Executes the read-only `PreInvocation` recall hook with an explicit optional `host`
/// identifier for composite `(host, project_slug, worktree_id, session_id)` deduplication.
#[must_use]
pub fn run_pre_invocation_with_host(
    payload: &PreInvocationPayload,
    host: Option<&str>,
    backend: &dyn MemoryBackend,
    state_dir: &Path,
) -> HookInjectOutput {
    run_pre_invocation_with_codegraph(payload, host, backend, None, state_dir)
}

/// Executes the read-only `PreInvocation` recall hook with optional zero-write
/// CodeGraph symbol hit injection for identifiers referenced in `prompt`.
#[must_use]
pub fn run_pre_invocation_with_codegraph(
    payload: &PreInvocationPayload,
    host: Option<&str>,
    backend: &dyn MemoryBackend,
    codegraph: Option<&dyn CodeGraphHookBackend>,
    state_dir: &Path,
) -> HookInjectOutput {
    let Some(prompt) = payload.prompt.as_deref().map(str::trim) else {
        return HookInjectOutput::silent_noop();
    };
    if prompt.chars().count() < MIN_PRE_INVOCATION_PROMPT_CHARS {
        return HookInjectOutput::silent_noop();
    }

    let Some(identity) =
        resolve_verified_project_identity(payload.project_root.as_deref(), payload.cwd.as_deref())
    else {
        return HookInjectOutput::silent_noop();
    };

    let req = SearchRequest {
        project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
        project_slug: None,
        query: Some(prompt.to_owned()),
        module: None,
        scope: None,
        scope_filter: Some(ScopeFilter::Auto),
        id: None,
        limit: Some(PRE_INVOCATION_FETCH_LIMIT),
        min_cosine: Some(0.40),
        check_code_anchors: Some(false),
        track_hits: Some(false),
        include_history: false,
        include_candidates: false,
        track_read: None,
    };

    let resp = backend.search(&identity, &req);
    let cg_block = codegraph
        .and_then(|cg| cg.readonly_prompt_hits(&identity, prompt, 3))
        .map(|s| truncate_chars(s.trim(), CODEGRAPH_PRE_INVOCATION_MAX_CHARS))
        .filter(|s| !s.is_empty());

    if (!resp.ok || resp.items.is_empty()) && cg_block.is_none() {
        return HookInjectOutput::silent_noop();
    }

    let ordered: Vec<&MemoryRecord> = if resp.ok {
        resp.items.iter().collect()
    } else {
        Vec::new()
    };
    let effective_host = host.unwrap_or("");
    let Some((context, recalled_ids)) = dedup_and_render_locked(
        state_dir,
        effective_host,
        identity.canonical_slug(),
        &identity.worktree().worktree_id,
        &payload.session_id,
        "[T3 Memory Recall]",
        &ordered,
        cg_block.as_deref(),
        PRE_INVOCATION_CHAR_BUDGET,
        DEDUP_LOCK_TIMEOUT,
    ) else {
        return HookInjectOutput::silent_noop();
    };

    let event_name = payload
        .hook_event_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("UserPromptSubmit");

    HookInjectOutput::inject_context(event_name, context, recalled_ids)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    text.chars().take(max_chars).collect()
}

fn resolve_verified_project_identity(
    explicit_root: Option<&str>,
    cwd: Option<&str>,
) -> Option<VerifiedProjectIdentity> {
    let candidate = explicit_root
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| cwd.map(str::trim).filter(|s| !s.is_empty()))?;

    let path = Path::new(candidate);
    if !path.is_absolute() {
        return None;
    }

    let identity = VerifiedProjectIdentity::bind(path).ok()?;
    identity.verify_unchanged().ok()?;
    Some(identity)
}

use t3_protocol::memory::is_pinned_or_core;

fn record_fact_hash(record: &MemoryRecord) -> String {
    let source = if record.content.trim().is_empty() {
        record.title.as_str()
    } else {
        record.content.as_str()
    };
    fact_hash(source)
}

fn format_record_line(record: &MemoryRecord) -> String {
    let title = normalize_space(&record.title);
    let content = normalize_space(&record.content);
    let pinned = if is_pinned_or_core(record) {
        "[pinned] "
    } else {
        ""
    };
    if title.is_empty() {
        format!("- {pinned}[{}] {content}", record.module.as_str())
    } else if content.is_empty() {
        format!("- {pinned}[{}] {title}", record.module.as_str())
    } else {
        format!("- {pinned}[{}] {title}: {content}", record.module.as_str())
    }
}

// Keep the legacy hashes array readable. New entries distinguish a title
// hint from full delivery and permit a revised record to be recalled again.
fn delivery_key(record: &MemoryRecord, kind: &str) -> String {
    format!(
        "{kind}:{}:{}",
        record.version,
        sha256_hex(record.id.as_bytes())
    )
}

fn render_recall_context(
    header: &str,
    records: &[&MemoryRecord],
    already_seen: &HashSet<String>,
    char_budget: usize,
) -> Option<(String, Vec<String>, Vec<String>)> {
    let header_chars = header.chars().count();
    if header_chars >= char_budget {
        return None;
    }

    let mut out = String::from(header);
    let mut used_chars = header_chars;
    let mut recalled_ids = Vec::new();
    let mut new_hashes = Vec::new();
    let mut batch_seen: HashSet<String> = HashSet::new();

    for record in records {
        let hash = record_fact_hash(record);
        let fact = format!("fact:{}:{hash}", record.version);
        let full = delivery_key(record, "full");
        if already_seen.contains(&hash)
            || already_seen.contains(&fact)
            || already_seen.contains(&full)
            || batch_seen.contains(&hash)
        {
            continue;
        }

        let line = format_record_line(record);
        let needed = line.chars().count() + 1;
        if needed > char_budget.saturating_sub(used_chars) {
            continue;
        }
        out.push('\n');
        out.push_str(&line);
        used_chars += needed;
        recalled_ids.push(record.id.clone());
        batch_seen.insert(hash);
        new_hashes.extend([full, fact]);
    }

    if recalled_ids.is_empty() {
        let first = records.first()?;
        let hint = delivery_key(first, "title");
        let hash = record_fact_hash(first);
        if already_seen.contains(&hint)
            || already_seen.contains(&delivery_key(first, "full"))
            || already_seen.contains(&hash)
            || already_seen.contains(&format!("fact:{}:{hash}", first.version))
            || format_record_line(first).chars().count() < char_budget - header_chars
        {
            return None;
        }
        let line = format!(
            "\n- [title only] {} — memory_read(id={})",
            normalize_space(&first.title),
            first.id
        );
        if line.chars().count() > char_budget - header_chars {
            return None;
        }
        out.push_str(&line);
        new_hashes.push(hint);
    }

    Some((out, recalled_ids, new_hashes))
}

#[derive(Default)]
struct LoadedDedup {
    ordered: Vec<String>,
    seen: HashSet<String>,
}

impl LoadedDedup {
    fn from_hashes(hashes: Vec<String>) -> Self {
        let mut state = Self::default();
        state.record_hashes(&hashes);
        state
    }

    fn record_hashes(&mut self, incoming: &[String]) {
        for h in incoming {
            let trimmed = h.trim();
            if trimmed.is_empty() {
                continue;
            }
            if self.seen.insert(trimmed.to_owned()) {
                self.ordered.push(trimmed.to_owned());
            }
        }
        if self.ordered.len() > MAX_SESSION_DEDUP_HASHES {
            let overflow = self.ordered.len() - MAX_SESSION_DEDUP_HASHES;
            for evicted in self.ordered.drain(..overflow) {
                self.seen.remove(&evicted);
            }
        }
    }
}

fn try_lock_dedup_with_retry(
    guard: &SafePathGuard,
    lock_filename: &str,
    timeout: Duration,
) -> Option<FlockGuard> {
    let deadline = Instant::now() + timeout;
    loop {
        match FlockGuard::try_lock_exclusive_in_guard(guard, Path::new(lock_filename)) {
            Ok(lock) => return Some(lock),
            Err(T3Error::LockBusy { .. }) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(DEDUP_LOCK_RETRY_INTERVAL);
            }
            Err(_) => return None,
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "dedup critical section bundles composite identity keys, render options, and lock timeout"
)]
fn dedup_and_render_locked(
    state_dir: &Path,
    host: &str,
    project_slug: &str,
    worktree_id: &str,
    session_id: &str,
    header: &str,
    ordered: &[&MemoryRecord],
    extra_block: Option<&str>,
    char_budget: usize,
    lock_timeout: Duration,
) -> Option<(String, Vec<String>)> {
    if session_id.trim().is_empty() {
        let empty = HashSet::new();
        let (ctx, ids, _) =
            render_with_extra_block(header, ordered, extra_block, &empty, char_budget)?;
        return Some((ctx, ids));
    }

    let guard = SafePathGuard::new(state_dir).ok()?;
    let lock_name = session_dedup_lock_filename_for(host, project_slug, worktree_id, session_id);
    let _lock = try_lock_dedup_with_retry(&guard, &lock_name, lock_timeout)?;

    let filename = session_dedup_filename_for(host, project_slug, worktree_id, session_id);
    let mut dedup_state = load_session_dedup_in_guard(&guard, &filename);
    let (context, recalled_ids, new_hashes) =
        render_with_extra_block(header, ordered, extra_block, &dedup_state.seen, char_budget)?;

    if !new_hashes.is_empty() {
        dedup_state.record_hashes(&new_hashes);
        save_session_dedup_in_guard(&guard, &filename, &dedup_state);
    }

    Some((context, recalled_ids))
}

fn render_with_extra_block(
    header: &str,
    records: &[&MemoryRecord],
    extra_block: Option<&str>,
    already_seen: &HashSet<String>,
    char_budget: usize,
) -> Option<(String, Vec<String>, Vec<String>)> {
    let extra_unseen = extra_block
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .and_then(|block| {
            let key = format!("cg:{}", fact_hash(block));
            if already_seen.contains(&key) {
                None
            } else {
                Some((block, key))
            }
        });

    let extra_reserve = extra_unseen
        .as_ref()
        .map_or(0, |(b, _)| b.chars().count() + 1);
    let mem_budget = char_budget.saturating_sub(extra_reserve);

    let mem_part = if records.is_empty() {
        None
    } else {
        render_recall_context(header, records, already_seen, mem_budget)
    };

    match (mem_part, extra_unseen) {
        (Some((mut out, ids, mut hashes)), Some((block, cg_key))) => {
            if out.chars().count() + block.chars().count() < char_budget {
                out.push('\n');
                out.push_str(block);
                hashes.push(cg_key);
            }
            Some((out, ids, hashes))
        }
        (Some(res), None) => Some(res),
        (None, Some((block, cg_key))) => {
            let trimmed = truncate_chars(block, char_budget);
            if trimmed.is_empty() {
                None
            } else {
                Some((trimmed, Vec::new(), vec![cg_key]))
            }
        }
        (None, None) => None,
    }
}

fn load_session_dedup_in_guard(guard: &SafePathGuard, filename: &str) -> LoadedDedup {
    let bytes = match guard.read_regular_limited(filename, MAX_DEDUP_STATE_BYTES) {
        Ok(b) => b,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return LoadedDedup::default();
        }
        Err(_) => return LoadedDedup::default(),
    };
    let Ok(parsed) = serde_json::from_slice::<SessionDedupFile>(&bytes) else {
        return LoadedDedup::default();
    };
    LoadedDedup::from_hashes(parsed.hashes)
}

fn save_session_dedup_in_guard(guard: &SafePathGuard, filename: &str, state: &LoadedDedup) {
    let payload = SessionDedupFile {
        hashes: state.ordered.clone(),
    };
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let _ = guard.write_atomic_private(filename, &bytes, 0o600);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_core::T3Result;
    use t3_protocol::memory::{
        ConsolidateRequest, MemoryModule, MemoryScope, RollbackRequest, RollbackResponse,
        SaveRequest, SearchResponse,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("t3-mcp-hook-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct HookMockBackend {
        items: Vec<MemoryRecord>,
        ok: bool,
        search_calls: AtomicUsize,
        write_calls: AtomicUsize,
        last_track_hits_false: AtomicUsize,
    }

    impl HookMockBackend {
        fn new(items: Vec<MemoryRecord>) -> Self {
            Self {
                items,
                ok: true,
                search_calls: AtomicUsize::new(0),
                write_calls: AtomicUsize::new(0),
                last_track_hits_false: AtomicUsize::new(0),
            }
        }
    }

    impl MemoryBackend for HookMockBackend {
        fn status(&self, _identity: &VerifiedProjectIdentity) -> T3Result<Value> {
            Ok(json!({ "ok": true }))
        }

        fn search(
            &self,
            _identity: &VerifiedProjectIdentity,
            req: &SearchRequest,
        ) -> SearchResponse {
            self.search_calls.fetch_add(1, Ordering::SeqCst);
            if req.track_hits == Some(false) {
                self.last_track_hits_false.fetch_add(1, Ordering::SeqCst);
            }
            SearchResponse {
                ok: self.ok,
                project_slug: Some("demo".to_owned()),
                items: if self.ok {
                    self.items.clone()
                } else {
                    Vec::new()
                },
                error: if self.ok {
                    None
                } else {
                    Some("backend failure".to_owned())
                },
            }
        }

        fn read(
            &self,
            _identity: &VerifiedProjectIdentity,
            _req: &SearchRequest,
        ) -> SearchResponse {
            SearchResponse {
                ok: false,
                project_slug: None,
                items: Vec::new(),
                error: Some("unexpected read".to_owned()),
            }
        }

        fn write(
            &self,
            _identity: &VerifiedProjectIdentity,
            _req: &SaveRequest,
        ) -> T3Result<Value> {
            self.write_calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!({ "ok": false, "error": "unexpected write" }))
        }

        fn consolidate(
            &self,
            _identity: &VerifiedProjectIdentity,
            _req: &ConsolidateRequest,
        ) -> T3Result<Value> {
            Ok(json!({ "ok": false }))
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
                error: Some("unexpected rollback".to_owned()),
            }
        }

        fn micro_index(&self, _identity: &VerifiedProjectIdentity) -> Option<String> {
            None
        }
    }

    fn make_rec(id: &str, title: &str, content: &str, tags: &[&str]) -> MemoryRecord {
        MemoryRecord {
            id: id.to_owned(),
            project_slug: "demo".to_owned(),
            project_root: None,
            module: MemoryModule::Constraints,
            kind: "constraint".to_owned(),
            title: title.to_owned(),
            content: content.to_owned(),
            agent: "user".to_owned(),
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            content_hash: None,
            created_at: "2026-12-09T00:00:00Z".to_owned(),
            updated_at: "2026-12-09T00:00:00Z".to_owned(),
            scope: MemoryScope::Shared,
            worktree_id: String::new(),
            branch_name: "main".to_owned(),
            version: 1,
            hit_count: 0,
            last_recalled_at: None,
            supersedes_id: None,
            history: Vec::new(),
            spec: Default::default(),
            score: Some(0.9),
        }
    }

    #[test]
    fn fact_hash_strips_leading_date_normalizes_whitespace_and_returns_16_hex() {
        let h1 = fact_hash("[2026-12-09]   Never   restart\nT3   ");
        let h2 = fact_hash("Never restart T3");
        let h3 = fact_hash("  [2025-01-01]Never\trestart T3");
        assert_eq!(h1.len(), 16);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(h1, h2);
        assert_eq!(h1, h3);

        let h4 = fact_hash("[not-a-date] Never restart T3");
        assert_ne!(h4, h2);
    }

    #[test]
    fn composite_dedup_key_isolates_host_project_worktree_and_session() {
        let k_base = session_dedup_filename_for("claude", "proj-a", "wt-1", "sess-1");
        let k_host = session_dedup_filename_for("codex", "proj-a", "wt-1", "sess-1");
        let k_proj = session_dedup_filename_for("claude", "proj-b", "wt-1", "sess-1");
        let k_wt = session_dedup_filename_for("claude", "proj-a", "wt-2", "sess-1");
        let k_sess = session_dedup_filename_for("claude", "proj-a", "wt-1", "sess-2");

        assert_ne!(k_base, k_host);
        assert_ne!(k_base, k_proj);
        assert_ne!(k_base, k_wt);
        assert_ne!(k_base, k_sess);
        assert_eq!(
            k_base,
            session_dedup_filename_for(" CLAUDE ", "proj-a", "wt-1", "sess-1")
        );
    }

    #[test]
    fn session_start_prioritizes_pinned_dedups_and_enforces_1600_budget()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = TempDir::new("proj")?;
        let state = TempDir::new("state")?;
        let identity = VerifiedProjectIdentity::bind(&project.0)?;
        let root = identity.canonical_root().to_string_lossy().into_owned();

        let items = vec![
            make_rec("mem_recent", "Recent item", "Recent detail", &[]),
            make_rec(
                "mem_pinned",
                "Ironclad rule",
                "[2026-12-09] Never restart T3 app",
                &["pinned"],
            ),
            make_rec(
                "mem_dup",
                "Duplicate date",
                "[2026-11-01] Never   restart T3 app",
                &[],
            ),
            make_rec("mem_long", "Long memory", &"中".repeat(2500), &[]),
        ];

        let backend = HookMockBackend::new(items);
        let payload = SessionStartPayload {
            session_id: "sess-alpha".to_owned(),
            cwd: None,
            project_root: Some(root),
            source: Some("startup".to_owned()),
            host: Some("claude".to_owned()),
            hook_event_name: Some("SessionStart".to_owned()),
        };

        let out = run_session_start(&payload, &backend, &state.0);
        assert_eq!(backend.write_calls.load(Ordering::SeqCst), 0);
        assert_eq!(backend.last_track_hits_false.load(Ordering::SeqCst), 1);
        assert_eq!(out.continue_execution, Some(true));
        assert_eq!(out.suppress_output, Some(true));

        let ctx = out.additional_context.as_deref().ok_or("missing context")?;
        assert!(ctx.chars().count() <= SESSION_START_CHAR_BUDGET);
        let pinned_pos = ctx.find("Ironclad rule").ok_or("missing pinned")?;
        let recent_pos = ctx.find("Recent item").ok_or("missing recent")?;
        assert!(pinned_pos < recent_pos);
        assert!(!out.recalled_ids.contains(&"mem_dup".to_owned()));
        assert_eq!(
            out.hook_specific_output
                .as_ref()
                .map(|h| h.hook_event_name.as_str()),
            Some("SessionStart")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dedup_path = state.0.join(session_dedup_filename_for(
                "claude",
                identity.canonical_slug(),
                &identity.worktree().worktree_id,
                "sess-alpha",
            ));
            let mode = fs::symlink_metadata(&dedup_path)?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let out2 = run_session_start(&payload, &backend, &state.0);
        assert_eq!(out2, HookInjectOutput::silent_noop());
        Ok(())
    }

    #[test]
    fn skip_whole_rules_and_allow_full_delivery_after_a_title_hint()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut long = make_rec(
            "mem_long",
            "Exception",
            &format!("{} unless approved.", "abc ".repeat(245)),
            &["core"],
        );
        let short = make_rec("mem_short", "Small", "Keep backups.", &[]);
        let mut seen = HashSet::new();
        let (mixed, ids, _) =
            render_recall_context("H", &[&long, &short], &seen, 900).ok_or("short context")?;
        assert_eq!(ids, ["mem_short"]);
        assert!(!mixed.contains("abc") && !mixed.contains("Exception"));
        let (hint, ids, keys) = render_recall_context("H", &[&long], &seen, 900).ok_or("hint")?;
        assert!(ids.is_empty());
        assert!(
            hint.contains("Exception") && hint.contains("memory_read") && hint.contains("mem_long")
        );
        assert!(!hint.contains("abc"));
        seen.extend(keys);
        assert!(render_recall_context("H", &[&long], &seen, 900).is_none());
        let (full, ids, keys) =
            render_recall_context("H", &[&long], &seen, 1600).ok_or("full recall")?;
        assert!(full.ends_with("unless approved."));
        assert_eq!(ids, ["mem_long"]);
        seen.extend(keys);
        assert!(render_recall_context("H", &[&long], &seen, 1600).is_none());
        long.version += 1;
        assert!(render_recall_context("H", &[&long], &seen, 1600).is_some());
        let legacy = serde_json::from_value::<SessionDedupFile>(
            json!({"hashes":[record_fact_hash(&short)]}),
        )?;
        assert!(
            render_recall_context(
                "H",
                &[&short],
                &LoadedDedup::from_hashes(legacy.hashes).seen,
                900
            )
            .is_none()
        );
        Ok(())
    }

    #[test]
    fn concurrent_hooks_are_serialized_by_flock_and_inject_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = TempDir::new("conc-proj")?;
        let state = TempDir::new("conc-state")?;
        let root = fs::canonicalize(&project.0)?.to_string_lossy().into_owned();

        let backend = Arc::new(HookMockBackend::new(vec![make_rec(
            "mem_once",
            "Concurrent rule",
            "Inject strictly once across parallel hooks",
            &["pinned"],
        )]));

        let barrier = Arc::new(std::sync::Barrier::new(6));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let b = Arc::clone(&backend);
            let bar = Arc::clone(&barrier);
            let r = root.clone();
            let s_dir = state.0.clone();
            handles.push(std::thread::spawn(move || {
                bar.wait();
                let payload = SessionStartPayload {
                    session_id: "sess-race".to_owned(),
                    cwd: None,
                    project_root: Some(r),
                    source: Some("startup".to_owned()),
                    host: Some("claude".to_owned()),
                    hook_event_name: Some("SessionStart".to_owned()),
                };
                run_session_start(&payload, b.as_ref(), &s_dir)
            }));
        }

        let mut injected_count = 0usize;
        for h in handles {
            let out = h.join().map_err(|_| "worker thread panicked")?;
            if out.additional_context.is_some() {
                injected_count += 1;
            }
        }
        assert_eq!(
            injected_count, 1,
            "exactly one concurrent hook must inject while siblings dedup"
        );
        Ok(())
    }

    #[test]
    fn lock_contention_timeout_fails_open_without_blocking()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = TempDir::new("lock-proj")?;
        let state = TempDir::new("lock-state")?;
        let identity = VerifiedProjectIdentity::bind(&project.0)?;
        let guard = SafePathGuard::new(&state.0)?;

        let lock_name = session_dedup_lock_filename_for(
            "claude",
            identity.canonical_slug(),
            &identity.worktree().worktree_id,
            "sess-busy",
        );
        let _held = FlockGuard::try_lock_exclusive_in_guard(&guard, Path::new(&lock_name))?;

        let backend = HookMockBackend::new(vec![make_rec("m1", "Rule", "Body", &[])]);
        let started = Instant::now();
        let out = run_session_start(
            &SessionStartPayload {
                session_id: "sess-busy".to_owned(),
                cwd: None,
                project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
                source: None,
                host: Some("claude".to_owned()),
                hook_event_name: None,
            },
            &backend,
            &state.0,
        );
        assert_eq!(out, HookInjectOutput::silent_noop());
        assert!(started.elapsed() < Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn pre_invocation_short_circuits_short_prompts_dedups_and_enforces_900_budget()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = TempDir::new("pre-proj")?;
        let state = TempDir::new("pre-state")?;
        let root = project.0.to_string_lossy().into_owned();

        let backend = HookMockBackend::new(vec![
            make_rec("mem_a", "Rule A", "Use WAL mode for SQLite", &["core"]),
            make_rec("mem_b", "Rule B", &"B".repeat(1400), &[]),
        ]);

        let short_payload = PreInvocationPayload {
            session_id: "sess-beta".to_owned(),
            cwd: Some(root.clone()),
            project_root: None,
            prompt: Some("ok!".to_owned()),
            tool_name: None,
            tool_input: None,
            hook_event_name: Some("UserPromptSubmit".to_owned()),
        };
        assert_eq!(
            run_pre_invocation(&short_payload, &backend, &state.0),
            HookInjectOutput::silent_noop()
        );
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);

        let tool_only = PreInvocationPayload {
            session_id: "sess-beta".to_owned(),
            cwd: Some(root.clone()),
            project_root: None,
            prompt: None,
            tool_name: Some("read_file".to_owned()),
            tool_input: Some(json!({"path": "Cargo.toml"})),
            hook_event_name: Some("PreToolUse".to_owned()),
        };
        assert_eq!(
            run_pre_invocation(&tool_only, &backend, &state.0),
            HookInjectOutput::silent_noop()
        );
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 0);

        let real_payload = PreInvocationPayload {
            session_id: "sess-beta".to_owned(),
            cwd: Some(root),
            project_root: None,
            prompt: Some("configure sqlite wal".to_owned()),
            tool_name: None,
            tool_input: None,
            hook_event_name: Some("UserPromptSubmit".to_owned()),
        };
        let out = run_pre_invocation(&real_payload, &backend, &state.0);
        assert_eq!(backend.search_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.last_track_hits_false.load(Ordering::SeqCst), 1);
        let ctx = out.additional_context.as_deref().ok_or("missing context")?;
        assert!(ctx.chars().count() <= PRE_INVOCATION_CHAR_BUDGET);
        assert!(ctx.contains("Use WAL mode"));

        let out2 = run_pre_invocation(&real_payload, &backend, &state.0);
        assert_eq!(out2, HookInjectOutput::silent_noop());
        Ok(())
    }

    #[test]
    fn fail_open_on_missing_project_backend_error_and_caps_dedup_at_500()
    -> Result<(), Box<dyn std::error::Error>> {
        let state = TempDir::new("failopen-state")?;
        let mut backend = HookMockBackend::new(vec![make_rec("m1", "T", "C", &[])]);

        let bad_proj = SessionStartPayload {
            session_id: "s1".to_owned(),
            cwd: None,
            project_root: Some("/definitely/does/not/exist/t3-mcp-test".to_owned()),
            source: None,
            host: None,
            hook_event_name: None,
        };
        assert_eq!(
            run_session_start(&bad_proj, &backend, &state.0),
            HookInjectOutput::silent_noop()
        );

        let valid_proj = TempDir::new("valid-proj")?;
        backend.ok = false;
        let payload = PreInvocationPayload {
            session_id: "s2".to_owned(),
            cwd: None,
            project_root: Some(valid_proj.0.to_string_lossy().into_owned()),
            prompt: Some("investigate database lock".to_owned()),
            tool_name: None,
            tool_input: None,
            hook_event_name: None,
        };
        assert_eq!(
            run_pre_invocation(&payload, &backend, &state.0),
            HookInjectOutput::silent_noop()
        );

        let mut dedup = LoadedDedup::default();
        let batch: Vec<String> = (0..620).map(|i| format!("{i:016x}")).collect();
        dedup.record_hashes(&batch);
        assert_eq!(dedup.ordered.len(), MAX_SESSION_DEDUP_HASHES);
        assert_eq!(dedup.seen.len(), MAX_SESSION_DEDUP_HASHES);
        assert!(!dedup.seen.contains(&format!("{:016x}", 0)));
        assert!(dedup.seen.contains(&format!("{:016x}", 619)));
        Ok(())
    }

    #[test]
    fn cross_hook_session_dedup_skips_facts_already_injected_at_session_start()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = TempDir::new("cross-proj")?;
        let state = TempDir::new("cross-state")?;
        let root = project.0.to_string_lossy().into_owned();

        let rec_a = make_rec(
            "mem_a",
            "Rule A",
            "[2026-12-01] Keep SQLite WAL enabled",
            &["pinned"],
        );
        let rec_b = make_rec(
            "mem_b",
            "Rule B",
            "Use SafePathGuard for atomic writes",
            &[],
        );

        let start_backend = HookMockBackend::new(vec![rec_a.clone()]);
        let start_out = run_session_start(
            &SessionStartPayload {
                session_id: "sess-shared".to_owned(),
                cwd: None,
                project_root: Some(root.clone()),
                source: Some("startup".to_owned()),
                host: Some("antigravity".to_owned()),
                hook_event_name: Some("SessionStart".to_owned()),
            },
            &start_backend,
            &state.0,
        );
        assert_eq!(start_out.recalled_ids, vec!["mem_a".to_owned()]);

        let mut rec_a_redated = rec_a;
        rec_a_redated.id = "mem_a_dup".to_owned();
        rec_a_redated.content = "[2026-12-09] Keep SQLite WAL enabled".to_owned();

        let pre_backend = HookMockBackend::new(vec![rec_a_redated, rec_b]);
        let pre_out = run_pre_invocation_with_host(
            &PreInvocationPayload {
                session_id: "sess-shared".to_owned(),
                cwd: Some(root),
                project_root: None,
                prompt: Some("write atomic config file".to_owned()),
                tool_name: None,
                tool_input: None,
                hook_event_name: Some("UserPromptSubmit".to_owned()),
            },
            Some("antigravity"),
            &pre_backend,
            &state.0,
        );
        assert_eq!(pre_out.recalled_ids, vec!["mem_b".to_owned()]);
        let ctx = pre_out.additional_context.as_deref().ok_or("missing ctx")?;
        assert!(!ctx.contains("Keep SQLite WAL enabled"));
        assert!(ctx.contains("SafePathGuard"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_dedup_file_never_overwrites_outside_target_and_fails_open()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;

        let project = TempDir::new("sym-proj")?;
        let state = TempDir::new("sym-state")?;
        let outside = TempDir::new("sym-outside")?;
        let identity = VerifiedProjectIdentity::bind(&project.0)?;
        let victim = outside.0.join("victim.json");
        fs::write(&victim, b"DO-NOT-TOUCH")?;

        let link = state.0.join(session_dedup_filename_for(
            "",
            identity.canonical_slug(),
            &identity.worktree().worktree_id,
            "sess-sym",
        ));
        symlink(&victim, &link)?;

        let backend = HookMockBackend::new(vec![make_rec("m1", "T1", "Safe fact", &[])]);
        let out = run_session_start(
            &SessionStartPayload {
                session_id: "sess-sym".to_owned(),
                cwd: Some(project.0.to_string_lossy().into_owned()),
                project_root: None,
                source: None,
                host: None,
                hook_event_name: None,
            },
            &backend,
            &state.0,
        );
        assert_eq!(out.recalled_ids, vec!["m1".to_owned()]);
        assert_eq!(fs::read(&victim)?, b"DO-NOT-TOUCH");
        Ok(())
    }

    struct MockCodeGraphHook {
        skeleton: Option<String>,
        hits: Option<String>,
    }

    impl CodeGraphHookBackend for MockCodeGraphHook {
        fn readonly_skeleton_summary(&self, _identity: &VerifiedProjectIdentity) -> Option<String> {
            self.skeleton.clone()
        }

        fn readonly_prompt_hits(
            &self,
            _identity: &VerifiedProjectIdentity,
            _prompt: &str,
            _max_hits: usize,
        ) -> Option<String> {
            self.hits.clone()
        }
    }

    #[test]
    fn hooks_inject_and_dedup_codegraph_skeleton_and_prompt_hits_within_budget()
    -> Result<(), Box<dyn std::error::Error>> {
        let project = TempDir::new("cg-hook-proj")?;
        let state = TempDir::new("cg-hook-state")?;
        let root = project.0.to_string_lossy().into_owned();

        let empty_mem = HookMockBackend::new(Vec::new());
        let cg = MockCodeGraphHook {
            skeleton: Some(
                "[CodeGraph Skeleton] 12 files, 80 symbols; hubs: src/core.rs".to_owned(),
            ),
            hits: Some(
                "[CodeGraph Hits]\n- fn verify_and_finalize (src/verify.rs:42, callers=3)"
                    .to_owned(),
            ),
        };

        // SessionStart works even with empty memory vault when CodeGraph skeleton exists.
        let ss_payload = SessionStartPayload {
            session_id: "sess-cg".to_owned(),
            cwd: None,
            project_root: Some(root.clone()),
            source: Some("startup".to_owned()),
            host: Some("claude".to_owned()),
            hook_event_name: Some("SessionStart".to_owned()),
        };
        let out1 = run_session_start_with_codegraph(&ss_payload, &empty_mem, Some(&cg), &state.0);
        let ctx1 = out1
            .additional_context
            .as_deref()
            .ok_or("expected skeleton context")?;
        assert!(ctx1.contains("[CodeGraph Skeleton]"));
        assert!(ctx1.chars().count() <= SESSION_START_CHAR_BUDGET);

        // Second identical SessionStart dedups cleanly to noop.
        let out2 = run_session_start_with_codegraph(&ss_payload, &empty_mem, Some(&cg), &state.0);
        assert_eq!(out2, HookInjectOutput::silent_noop());

        // PreInvocation injects symbol hits alongside memory recall and enforces 1200 budget.
        let mem = HookMockBackend::new(vec![make_rec(
            "m1",
            "Rule",
            "Always validate root",
            &["pinned"],
        )]);
        let pre_payload = PreInvocationPayload {
            session_id: "sess-cg".to_owned(),
            cwd: Some(root),
            project_root: None,
            prompt: Some("refactor verify_and_finalize".to_owned()),
            tool_name: None,
            tool_input: None,
            hook_event_name: Some("UserPromptSubmit".to_owned()),
        };
        let pre1 = run_pre_invocation_with_codegraph(
            &pre_payload,
            Some("claude"),
            &mem,
            Some(&cg),
            &state.0,
        );
        let pre_ctx = pre1
            .additional_context
            .as_deref()
            .ok_or("expected pre context")?;
        assert!(pre_ctx.contains("Always validate root"));
        assert!(pre_ctx.contains("verify_and_finalize"));
        assert!(pre_ctx.chars().count() <= PRE_INVOCATION_CHAR_BUDGET);

        let pre2 = run_pre_invocation_with_codegraph(
            &pre_payload,
            Some("claude"),
            &mem,
            Some(&cg),
            &state.0,
        );
        assert_eq!(pre2, HookInjectOutput::silent_noop());
        Ok(())
    }
}
