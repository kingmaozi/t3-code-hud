//! Cross-device T3 Connect local companion mirror (`.t3-hub/companion/`).
//!
//! Publishes sanitized, forgotten-filtered, `0600` atomic snapshots inside verified
//! local Git working trees excluded via `.git/info/exclude` so remote T3 Connect
//! clients can read companion state via `projects.readFile` with zero extra ports.
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use t3_core::{FlockGuard, SafePathGuard, T3Error, resolve_worktree_context, sha256_hex};
use t3_memory::time::now_epoch_ms;
use t3_telemetry::store::open_readonly_sqlite;

use crate::{Store, TurnLifecycleState, brief, redact, store, sync, types::ScopeKey, wiki};

const DIR: &str = ".t3-hub/companion";
const MIRROR_ROOTS_FILE: &str = "mirror-roots.json";
const MIRROR_ROOTS_LOCK: &str = ".mirror-roots.lock";
const MAX_MIRROR_ROOTS_BYTES: u64 = 256 * 1024;
const MAX_SWEEP_THREAD_FILES: usize = 1024;
const MAX_PROJECT_BYTES: u64 = 512 * 1024;
const MAX_THREAD_BYTES: u64 = 128 * 1024;
const MAX_PENDING_JOBS: usize = 64;
const MAX_KNOWN_ROOTS: usize = 256;
const MAX_CHAT_TURNS: usize = 40;
const MAX_PLACEHOLDER_BYTES: usize = 64;

pub(crate) struct MirrorJob {
    pub hub: PathBuf,
    pub policy: redact::Config,
    pub state_path: Option<PathBuf>,
    pub sweep_project_threads: bool,
    pub shutdown: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedMirrorRoot {
    project_id: String,
    project_root: String,
    worktree_id: String,
    thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state_path: Option<String>,
    #[serde(default)]
    updated_at_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedMirrorRootsFile {
    schema_version: u32,
    #[serde(default)]
    roots: Vec<PersistedMirrorRoot>,
}

fn is_valid_mirror_root(root: &Path) -> bool {
    !root.as_os_str().is_empty()
        && root.is_absolute()
        && root.parent().is_some()
        && root
            .to_str()
            .is_some_and(|s| !s.chars().any(char::is_control))
}

fn sanitize_state_path_str(path: Option<&str>) -> Option<String> {
    path.map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control) && Path::new(s).is_absolute())
        .map(str::to_owned)
}

fn same_root_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn read_persisted_roots_guarded(comp_guard: &SafePathGuard) -> Vec<PersistedMirrorRoot> {
    let Ok(file) = comp_guard.open_regular_nofollow(MIRROR_ROOTS_FILE) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > MAX_MIRROR_ROOTS_BYTES {
        return Vec::new();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || meta.uid() != crate::server::current_euid() {
            return Vec::new();
        }
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    if file
        .take(MAX_MIRROR_ROOTS_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_MIRROR_ROOTS_BYTES
    {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_slice::<PersistedMirrorRootsFile>(&buf) else {
        return Vec::new();
    };
    if parsed.schema_version != 1 {
        return Vec::new();
    }
    let mut by_key: HashMap<(String, String), PersistedMirrorRoot> = HashMap::new();
    for entry in parsed.roots {
        if ScopeKey::new(
            "local",
            &entry.project_id,
            &entry.worktree_id,
            &entry.thread_id,
        )
        .is_err()
            || !is_valid_mirror_root(Path::new(&entry.project_root))
        {
            continue;
        }
        let clean = PersistedMirrorRoot {
            state_path: sanitize_state_path_str(entry.state_path.as_deref()),
            ..entry
        };
        let key = (clean.project_id.clone(), clean.project_root.clone());
        match by_key.get_mut(&key) {
            Some(existing) if clean.updated_at_ms >= existing.updated_at_ms => {
                let merged_state = clean.state_path.or_else(|| existing.state_path.take());
                *existing = PersistedMirrorRoot {
                    state_path: merged_state,
                    ..clean
                };
            }
            Some(existing) if existing.state_path.is_none() => {
                existing.state_path = clean.state_path;
            }
            Some(_) => {}
            None => {
                by_key.insert(key, clean);
            }
        }
    }
    let mut out: Vec<PersistedMirrorRoot> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.project_id.cmp(&b.project_id))
            .then_with(|| a.project_root.cmp(&b.project_root))
    });
    out.truncate(MAX_KNOWN_ROOTS);
    out
}

fn load_persisted_mirror_roots(hub: &Path) -> Vec<PersistedMirrorRoot> {
    let Ok(comp_guard) = SafePathGuard::open_existing_dir_no_follow(&hub.join("companion")) else {
        return Vec::new();
    };
    read_persisted_roots_guarded(&comp_guard)
}

fn persist_mirror_root(
    hub: &Path,
    scope: &ScopeKey,
    root: &Path,
    state_path: Option<&Path>,
    now_ms: i64,
) {
    if scope.environment_id != "local" || !is_valid_mirror_root(root) {
        return;
    }
    let Some(root_str) = root.to_str() else {
        return;
    };
    let state_str = sanitize_state_path_str(state_path.and_then(Path::to_str));
    let Ok(comp_guard) = SafePathGuard::open_or_create_dir_no_follow(&hub.join("companion")) else {
        return;
    };
    let Ok(_lock) = FlockGuard::lock_exclusive_in_guard(&comp_guard, Path::new(MIRROR_ROOTS_LOCK))
    else {
        return;
    };
    let mut entries = read_persisted_roots_guarded(&comp_guard);
    let under_cap = entries.len() < MAX_KNOWN_ROOTS;
    if let Some(existing) = entries
        .iter_mut()
        .find(|e| e.project_id == scope.project_id && e.project_root == root_str)
    {
        let merged_state = state_str.or_else(|| existing.state_path.clone());
        if existing.worktree_id == scope.worktree_id
            && existing.thread_id == scope.thread_id
            && existing.state_path == merged_state
            && under_cap
            && now_ms.saturating_sub(existing.updated_at_ms) < 60_000
        {
            return;
        }
        existing.worktree_id = scope.worktree_id.clone();
        existing.thread_id = scope.thread_id.clone();
        existing.state_path = merged_state;
        existing.updated_at_ms = now_ms;
    } else {
        entries.push(PersistedMirrorRoot {
            project_id: scope.project_id.clone(),
            project_root: root_str.to_owned(),
            worktree_id: scope.worktree_id.clone(),
            thread_id: scope.thread_id.clone(),
            state_path: state_str,
            updated_at_ms: now_ms,
        });
    }
    entries.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.project_id.cmp(&b.project_id))
            .then_with(|| a.project_root.cmp(&b.project_root))
    });
    entries.truncate(MAX_KNOWN_ROOTS);
    let payload = PersistedMirrorRootsFile {
        schema_version: 1,
        roots: entries,
    };
    if let Ok(bytes) = serde_json::to_vec(&payload)
        && bytes.len() as u64 <= MAX_MIRROR_ROOTS_BYTES
    {
        let _ = comp_guard.atomic_write_0600(MIRROR_ROOTS_FILE, &bytes);
    }
}

pub(crate) fn persisted_lookup_root(
    hub: &Path,
    scope: &ScopeKey,
) -> Option<(PathBuf, Option<PathBuf>)> {
    if scope.environment_id != "local" {
        return None;
    }
    load_persisted_mirror_roots(hub)
        .into_iter()
        .find(|e| e.project_id == scope.project_id && e.worktree_id == scope.worktree_id)
        .map(|e| {
            (
                PathBuf::from(e.project_root),
                e.state_path.map(PathBuf::from),
            )
        })
}

pub(crate) fn persisted_lookup_state_for_root(
    hub: &Path,
    project_id: &str,
    root: &Path,
) -> Option<PathBuf> {
    load_persisted_mirror_roots(hub)
        .into_iter()
        .find(|e| e.project_id == project_id && same_root_path(Path::new(&e.project_root), root))
        .and_then(|e| e.state_path.map(PathBuf::from))
}

pub(crate) fn persisted_project_siblings(
    hub: &Path,
    project_id: &str,
) -> Vec<(ScopeKey, PathBuf, Option<PathBuf>)> {
    load_persisted_mirror_roots(hub)
        .into_iter()
        .filter(|e| e.project_id == project_id)
        .filter_map(|e| {
            let scope = ScopeKey::new("local", &e.project_id, &e.worktree_id, &e.thread_id).ok()?;
            Some((
                scope,
                PathBuf::from(e.project_root),
                e.state_path.map(PathBuf::from),
            ))
        })
        .collect()
}

pub(crate) fn persisted_all_local(hub: &Path) -> Vec<(ScopeKey, PathBuf, Option<PathBuf>)> {
    load_persisted_mirror_roots(hub)
        .into_iter()
        .filter_map(|e| {
            let scope = ScopeKey::new("local", &e.project_id, &e.worktree_id, &e.thread_id).ok()?;
            Some((
                scope,
                PathBuf::from(e.project_root),
                e.state_path.map(PathBuf::from),
            ))
        })
        .collect()
}

#[derive(Default)]
struct Jobs {
    running: bool,
    pending: VecDeque<((PathBuf, ScopeKey), MirrorJob)>,
    known_roots: HashMap<ScopeKey, (PathBuf, Option<PathBuf>)>,
}

#[derive(Default)]
pub(crate) struct MirrorQueue {
    jobs: Mutex<Jobs>,
    idle_cv: Condvar,
}

struct WorkerGuard<'a> {
    queue: &'a MirrorQueue,
}

impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut jobs) = self.queue.jobs.lock() {
            jobs.running = false;
            self.queue.idle_cv.notify_all();
        }
    }
}

impl MirrorQueue {
    pub(crate) fn remember_root(&self, scope: &ScopeKey, root: &Path, state_path: Option<&Path>) {
        if scope.environment_id != "local"
            || root.as_os_str().is_empty()
            || !root.is_absolute()
            || root.parent().is_none()
        {
            return;
        }
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        if !jobs.known_roots.contains_key(scope)
            && jobs.known_roots.len() >= MAX_KNOWN_ROOTS
            && let Some(victim) = jobs.known_roots.keys().next().cloned()
        {
            jobs.known_roots.remove(&victim);
        }
        let merged_state = state_path.map(Path::to_path_buf).or_else(|| {
            jobs.known_roots
                .get(scope)
                .and_then(|(_, prev_state)| prev_state.clone())
        });
        jobs.known_roots
            .insert(scope.clone(), (root.to_path_buf(), merged_state));
    }

    pub(crate) fn lookup_known_root(&self, scope: &ScopeKey) -> Option<(PathBuf, Option<PathBuf>)> {
        let jobs = self.jobs.lock().ok()?;
        if let Some(found) = jobs.known_roots.get(scope) {
            return Some(found.clone());
        }
        jobs.known_roots
            .iter()
            .find(|(k, _)| {
                k.environment_id == "local"
                    && k.project_id == scope.project_id
                    && k.worktree_id == scope.worktree_id
            })
            .map(|(_, v)| v.clone())
    }

    pub(crate) fn lookup_known_state_for_root(
        &self,
        project_id: &str,
        root: &Path,
    ) -> Option<PathBuf> {
        let jobs = self.jobs.lock().ok()?;
        jobs.known_roots
            .iter()
            .find(|(k, (r, st))| {
                k.environment_id == "local"
                    && k.project_id == project_id
                    && st.is_some()
                    && same_root_path(r, root)
            })
            .and_then(|(_, (_, st))| st.clone())
    }

    pub(crate) fn known_project_siblings(
        &self,
        project_id: &str,
    ) -> Vec<(ScopeKey, PathBuf, Option<PathBuf>)> {
        let Ok(jobs) = self.jobs.lock() else {
            return Vec::new();
        };
        jobs.known_roots
            .iter()
            .filter(|(k, _)| k.environment_id == "local" && k.project_id == project_id)
            .map(|(k, (root, state))| (k.clone(), root.clone(), state.clone()))
            .collect()
    }

    pub(crate) fn all_known_local(&self) -> Vec<(ScopeKey, PathBuf, Option<PathBuf>)> {
        let Ok(jobs) = self.jobs.lock() else {
            return Vec::new();
        };
        jobs.known_roots
            .iter()
            .filter(|(k, _)| k.environment_id == "local")
            .map(|(k, (root, state))| (k.clone(), root.clone(), state.clone()))
            .collect()
    }

    pub(crate) fn clear_pending(&self) {
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.pending.clear();
        }
    }

    pub(crate) fn enqueue(self: &Arc<Self>, root: PathBuf, scope: ScopeKey, job: MirrorJob) {
        if scope.environment_id != "local"
            || root.as_os_str().is_empty()
            || !root.is_absolute()
            || root.parent().is_none()
            || job.shutdown.load(Ordering::Acquire)
        {
            return;
        }
        self.remember_root(&scope, &root, job.state_path.as_deref());

        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        let key = (root, scope);
        if let Some((_, existing)) = jobs.pending.iter_mut().find(|(k, _)| *k == key) {
            let next_state = job.state_path.or_else(|| existing.state_path.take());
            let next_sweep = existing.sweep_project_threads || job.sweep_project_threads;
            *existing = MirrorJob {
                state_path: next_state,
                sweep_project_threads: next_sweep,
                ..job
            };
        } else {
            while jobs.pending.len() >= MAX_PENDING_JOBS {
                if let Some(pos) = jobs
                    .pending
                    .iter()
                    .position(|(_, j)| !j.sweep_project_threads)
                {
                    jobs.pending.remove(pos);
                } else {
                    jobs.pending.pop_front();
                }
            }
            jobs.pending.push_back((key, job));
        }
        if jobs.running {
            return;
        }
        jobs.running = true;
        let queue = Arc::clone(self);
        if std::thread::Builder::new()
            .name("companion-mirror".into())
            .spawn(move || {
                let _guard = WorkerGuard { queue: &queue };
                loop {
                    let next = {
                        let Ok(mut locked) = queue.jobs.lock() else {
                            break;
                        };
                        let Some(item) = locked.pending.pop_front() else {
                            locked.running = false;
                            queue.idle_cv.notify_all();
                            return;
                        };
                        if item.1.shutdown.load(Ordering::Acquire) {
                            locked.pending.clear();
                            locked.running = false;
                            queue.idle_cv.notify_all();
                            return;
                        }
                        item
                    };
                    let ((proj_root, item_scope), item_job) = next;
                    let _ = publish_mirror(&proj_root, &item_scope, &item_job);
                }
            })
            .is_err()
        {
            jobs.running = false;
            self.idle_cv.notify_all();
        }
    }

    pub(crate) fn wait_idle(&self) {
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while jobs.running {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match self.idle_cv.wait_timeout(jobs, remaining) {
                Ok((next, _)) => jobs = next,
                Err(_) => break,
            }
        }
    }
}

pub(crate) fn mirror_key(tid: &str) -> String {
    let is_uuid = tid.len() == 36
        && tid.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    if is_uuid {
        tid.to_ascii_lowercase()
    } else {
        let mut hex = sha256_hex(format!("t3-hub-companion-mirror-v1\0{tid}").as_bytes());
        hex.replace_range(12..13, "5");
        let variant = (hex.as_bytes()[16] as char)
            .to_digit(16)
            .unwrap_or_default()
            & 3;
        hex.replace_range(16..17, &format!("{:x}", variant | 8));
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    }
}

pub(crate) fn resolve_root_from_state(
    scope: &ScopeKey,
    state_path: Option<&Path>,
) -> Option<PathBuf> {
    let path = state_path?;
    let source = open_readonly_sqlite(path).ok()??;
    let thread_cols = sync::columns(&source, "orchestration_v2_projection_threads").ok()?;
    let proj_cols = sync::columns(&source, "projection_projects").ok()?;
    if !thread_cols.contains("thread_id")
        || !thread_cols.contains("project_id")
        || !proj_cols.contains("project_id")
        || !proj_cols.contains("workspace_root")
    {
        return None;
    }
    let sql = if thread_cols.contains("payload_json") {
        "SELECT coalesce(nullif(json_extract(t.payload_json,'$.worktreePath'),''),p.workspace_root)
         FROM orchestration_v2_projection_threads t
         JOIN projection_projects p ON p.project_id=t.project_id
         WHERE t.thread_id=?1 AND p.project_id=?2"
    } else {
        "SELECT p.workspace_root
         FROM orchestration_v2_projection_threads t
         JOIN projection_projects p ON p.project_id=t.project_id
         WHERE t.thread_id=?1 AND p.project_id=?2"
    };
    source
        .query_row(sql, [&scope.thread_id, &scope.project_id], |r| {
            r.get::<_, Option<String>>(0)
        })
        .optional()
        .ok()?
        .flatten()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
}

fn publish_mirror(root: &Path, scope: &ScopeKey, job: &MirrorJob) -> Option<()> {
    if scope.environment_id != "local"
        || job.shutdown.load(Ordering::Acquire)
        || root.as_os_str().is_empty()
        || !root.is_absolute()
        || root.parent().is_none()
    {
        return None;
    }
    let guard = SafePathGuard::open_existing_dir_no_follow(root).ok()?;
    let ctx = resolve_worktree_context(guard.anchor()).ok()?;
    if ctx.git_dir == ctx.worktree_path || guard.anchor().strip_prefix(&ctx.worktree_path).is_err()
    {
        return None;
    }
    guard
        .assert_no_symlink_segments(Path::new(".t3-hub"), true)
        .ok()?;

    let shard = brief::project_brief_key(&scope.project_id).ok()?;
    let shard_guard =
        SafePathGuard::open_or_create_dir_no_follow(&job.hub.join("companion").join(&shard))
            .ok()?;
    let now_ms = now_epoch_ms();
    let wrote_any = {
        let _lock =
            FlockGuard::lock_exclusive_in_guard(&shard_guard, Path::new(".connect-mirror.lock"))
                .ok()?;
        if job.shutdown.load(Ordering::Acquire) {
            return None;
        }

        let db_path = shard_guard.anchor().join("companion.sqlite");
        if !db_path.is_file() {
            return None;
        }
        let mut db = Store::open(&db_path, job.policy.clone()).ok()?;

        let project_rel = Path::new(DIR).join("project.json");
        let thread_rel = Path::new(DIR)
            .join("threads")
            .join(format!("{}.json", mirror_key(&scope.thread_id)));

        let wrote_project = build_project_payload(&mut db, scope, &guard, job, now_ms)
            .and_then(|(proj_hash, proj_bytes)| {
                write_mirror_file(
                    &guard,
                    &ctx,
                    &WriteSpec {
                        rel: &project_rel,
                        max_bytes: MAX_PROJECT_BYTES,
                        expected_project_id: &scope.project_id,
                        expected_thread_id: None,
                        new_content_hash: &proj_hash,
                        bytes: &proj_bytes,
                    },
                )
            })
            .is_some();

        if job.shutdown.load(Ordering::Acquire) {
            return None;
        }

        let wrote_thread = build_thread_payload(&mut db, scope, job, now_ms)
            .and_then(|(thr_hash, thr_bytes)| {
                write_mirror_file(
                    &guard,
                    &ctx,
                    &WriteSpec {
                        rel: &thread_rel,
                        max_bytes: MAX_THREAD_BYTES,
                        expected_project_id: &scope.project_id,
                        expected_thread_id: Some(&scope.thread_id),
                        new_content_hash: &thr_hash,
                        bytes: &thr_bytes,
                    },
                )
            })
            .is_some();

        let wrote_sibling = if job.sweep_project_threads && !job.shutdown.load(Ordering::Acquire) {
            sweep_project_thread_mirrors(&guard, &ctx, &mut db, scope, job, now_ms)
        } else {
            false
        };
        wrote_project || wrote_thread || wrote_sibling
    };

    if wrote_any && !job.shutdown.load(Ordering::Acquire) {
        persist_mirror_root(
            &job.hub,
            scope,
            guard.anchor(),
            job.state_path.as_deref(),
            now_ms,
        );
    }
    Some(())
}

fn resolve_thread_scope_from_db(
    db: &Store,
    project_id: &str,
    fallback_worktree_id: &str,
    thread_id: &str,
) -> Option<ScopeKey> {
    let sql = "SELECT scope_key FROM (
        SELECT scope_key FROM companion_session
        UNION
        SELECT scope_key FROM companion_messages
        UNION
        SELECT scope_key FROM sync_cursors
        UNION
        SELECT scope_key FROM companion_exchanges
        UNION
        SELECT scope_key FROM companion_chat_turns
        UNION
        SELECT scope_key FROM claims
        UNION
        SELECT scope_key FROM companion_observations
        UNION
        SELECT scope_key FROM companion_risk_alerts
        UNION
        SELECT scope_key FROM blocked_messages
    ) WHERE json_valid(scope_key)=1
      AND json_extract(scope_key,'$[0]')='local'
      AND json_extract(scope_key,'$[1]')=?1
      AND json_extract(scope_key,'$[3]')=?2
    ORDER BY (json_extract(scope_key,'$[2]')=?3) DESC, scope_key ASC
    LIMIT 1";
    if let Ok(Some(raw_key)) = db
        .db
        .query_row(sql, [project_id, thread_id, fallback_worktree_id], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        && let Ok([env, proj, wt, tid]) = serde_json::from_str::<[String; 4]>(&raw_key)
        && let Ok(parsed) = ScopeKey::new(&env, &proj, &wt, &tid)
    {
        return Some(parsed);
    }
    ScopeKey::new("local", project_id, fallback_worktree_id, thread_id).ok()
}

fn list_thread_mirror_filenames(guard: &SafePathGuard, threads_rel: &Path) -> Vec<String> {
    #[cfg(unix)]
    let (dir_dev, dir_ino) = {
        let Ok((_dir_fd, dev, ino)) = guard.open_verified_dir(threads_rel, false) else {
            return Vec::new();
        };
        (dev, ino)
    };
    #[cfg(not(unix))]
    if guard
        .assert_no_symlink_segments(threads_rel, false)
        .is_err()
    {
        return Vec::new();
    }

    let threads_abs = guard.anchor().join(threads_rel);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::symlink_metadata(&threads_abs) else {
            return Vec::new();
        };
        if !meta.is_dir() || meta.dev() != dir_dev || meta.ino() != dir_ino {
            return Vec::new();
        }
    }
    let Ok(entries) = std::fs::read_dir(&threads_abs) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.take(MAX_SWEEP_THREAD_FILES) {
        let Ok(entry) = entry else {
            continue;
        };
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        if !name.ends_with(".json")
            || name.starts_with('.')
            || name.contains('/')
            || name.contains('\\')
            || name.chars().any(char::is_control)
        {
            continue;
        }
        names.push(name.to_owned());
    }
    names.sort();
    names
}

fn read_verified_thread_mirror(guard: &SafePathGuard, rel: &Path) -> Option<Value> {
    let file = guard.open_regular_nofollow(rel).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_THREAD_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || meta.uid() != crate::server::current_euid() {
            return None;
        }
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(MAX_THREAD_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_THREAD_BYTES {
        return None;
    }
    serde_json::from_slice::<Value>(&buf).ok()
}

fn sweep_project_thread_mirrors(
    guard: &SafePathGuard,
    ctx: &t3_core::WorktreeContext,
    db: &mut Store,
    scope: &ScopeKey,
    job: &MirrorJob,
    now_ms: i64,
) -> bool {
    let threads_rel = Path::new(DIR).join("threads");
    let mut wrote_any = false;
    for name in list_thread_mirror_filenames(guard, &threads_rel) {
        if job.shutdown.load(Ordering::Acquire) {
            break;
        }
        let rel = threads_rel.join(&name);
        let Some(old) = read_verified_thread_mirror(guard, &rel) else {
            continue;
        };
        if old["schemaVersion"] != 1 || old["projectId"].as_str() != Some(scope.project_id.as_str())
        {
            continue;
        }
        let Some(tid) = old["threadId"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && *s != scope.thread_id)
        else {
            continue;
        };
        if name != format!("{}.json", mirror_key(tid)) {
            continue;
        }
        let Some(sib_scope) =
            resolve_thread_scope_from_db(db, &scope.project_id, &scope.worktree_id, tid)
        else {
            continue;
        };
        if let Some((sib_hash, sib_bytes)) = build_thread_payload(db, &sib_scope, job, now_ms)
            && write_mirror_file(
                guard,
                ctx,
                &WriteSpec {
                    rel: &rel,
                    max_bytes: MAX_THREAD_BYTES,
                    expected_project_id: &scope.project_id,
                    expected_thread_id: Some(tid),
                    new_content_hash: &sib_hash,
                    bytes: &sib_bytes,
                },
            )
            .is_some()
        {
            wrote_any = true;
        }
    }
    wrote_any
}

fn sanitize_clean_text(
    db: &mut Store,
    scope: &ScopeKey,
    raw: &str,
) -> Result<Option<String>, crate::Error> {
    if store::v3::is_forgotten_in_project_with_store(db, scope, raw)? {
        return Ok(None);
    }
    let cleaned = match db.session(scope)?.clean(raw) {
        Ok(c) => c,
        Err(crate::Error::Blocked) => return Ok(None),
        Err(e) => return Err(e),
    };
    if store::v3::is_forgotten_in_project_with_store(db, scope, &cleaned)? {
        return Ok(None);
    }
    Ok(Some(cleaned))
}

fn sanitize_clean_non_empty(
    db: &mut Store,
    scope: &ScopeKey,
    raw: &str,
) -> Result<Option<String>, crate::Error> {
    Ok(sanitize_clean_text(db, scope, raw)?.filter(|s| !s.trim().is_empty()))
}

fn clip_preserving_placeholder(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let mut end = text.floor_char_boundary(limit);
    let from = text.ceil_char_boundary(end.saturating_sub(MAX_PLACEHOLDER_BYTES));
    let to = text.ceil_char_boundary((end + 1).min(text.len()));
    if let Some(offset) = text[from..to].rfind("{{") {
        let start = from + offset;
        let stop = text.floor_char_boundary((start + MAX_PLACEHOLDER_BYTES).min(text.len()));
        if let Some((inner, _)) = text[start + 2..stop].split_once("}}")
            && start + inner.len() + 4 > end
            && redact::placeholder_kind(&text[start..start + inner.len() + 4]).is_some()
        {
            end = start;
        }
    }
    text.truncate(end);
}

fn sanitize_json_value(
    db: &mut Store,
    scope: &ScopeKey,
    value: &Value,
) -> Result<Option<Value>, crate::Error> {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(Some(value.clone())),
        Value::String(s) => {
            if s.is_empty() {
                return Ok(Some(Value::String(String::new())));
            }
            Ok(sanitize_clean_text(db, scope, s)?.map(Value::String))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if let Some(cleaned) = sanitize_json_value(db, scope, item)? {
                    out.push(cleaned);
                }
            }
            Ok(Some(Value::Array(out)))
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let Some(clean_k) = sanitize_clean_non_empty(db, scope, k)? else {
                    continue;
                };
                if let Some(clean_v) = sanitize_json_value(db, scope, v)? {
                    out.insert(clean_k, clean_v);
                }
            }
            Ok(Some(Value::Object(out)))
        }
    }
}

fn sanitize_wiki_markdown(
    db: &mut Store,
    scope: &ScopeKey,
    raw_md: &str,
) -> Result<String, crate::Error> {
    let mut kept = Vec::new();
    for line in raw_md.lines() {
        if line.is_empty() {
            kept.push(String::new());
            continue;
        }
        if let Some(cleaned) = sanitize_clean_text(db, scope, line)? {
            kept.push(cleaned);
        }
    }
    Ok(kept.join("\n"))
}

fn sanitize_wiki_snapshot(
    db: &mut Store,
    scope: &ScopeKey,
    mut raw_wiki: Value,
    cursor_has_timestamp: bool,
) -> Option<Value> {
    let obj = raw_wiki.as_object_mut()?;
    obj.insert("isolated".into(), json!(true));
    obj.insert("wikiDir".into(), Value::Null);
    obj.insert("riskAlert".into(), Value::Null);

    if let Some(docs) = obj.get("docs").and_then(Value::as_array).cloned() {
        let mut clean_docs = Vec::with_capacity(docs.len());
        for doc in docs {
            let slug = doc["slug"].as_str().unwrap_or_default();
            let raw_title = doc["title"].as_str().unwrap_or_default();
            let title = sanitize_clean_text(db, scope, raw_title)
                .ok()?
                .unwrap_or_default();
            let raw_body = doc["bodyMd"].as_str().unwrap_or_default();
            let body_md = sanitize_wiki_markdown(db, scope, raw_body).ok()?;
            clean_docs.push(json!({
                "slug": slug,
                "title": title,
                "bodyMd": body_md,
                "revision": doc["revision"].as_i64().unwrap_or(0),
                "updatedAtMs": doc["updatedAtMs"].as_i64().unwrap_or(0),
            }));
        }
        obj.insert("docs".into(), Value::Array(clean_docs));
    } else {
        obj.insert("docs".into(), json!([]));
    }

    if let Some(hub_mem) = obj.get("hubMemory").and_then(Value::as_object).cloned() {
        let available = hub_mem
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut clean_refs = Vec::new();
        if let Some(refs) = hub_mem.get("boundaries").and_then(Value::as_array) {
            for item in refs {
                let id_raw = item["id"].as_str().unwrap_or_default();
                let cat_raw = item["category"].as_str().unwrap_or_default();
                let sum_raw = item["summary"].as_str().unwrap_or_default();
                let (Some(id), Some(summary)) = (
                    sanitize_clean_non_empty(db, scope, id_raw).ok()?,
                    sanitize_clean_non_empty(db, scope, sum_raw).ok()?,
                ) else {
                    continue;
                };
                let category = if cat_raw.is_empty() {
                    String::new()
                } else {
                    let Some(c) = sanitize_clean_text(db, scope, cat_raw).ok()? else {
                        continue;
                    };
                    c
                };
                clean_refs.push(json!({
                    "id": id,
                    "category": category,
                    "summary": summary,
                }));
            }
        }
        obj.insert(
            "hubMemory".into(),
            json!({
                "available": available,
                "readonly": true,
                "boundaryCount": clean_refs.len(),
                "boundaries": clean_refs,
            }),
        );
    }

    if let Some(bounds) = obj.get("boundaries").and_then(Value::as_array).cloned() {
        let mut clean_bounds = Vec::with_capacity(bounds.len());
        for b in bounds {
            let plain_raw = b["plainText"].as_str().unwrap_or_default();
            let trig_raw = b["triggerText"].as_str().unwrap_or_default();
            let tech_raw = b["techText"].as_str().unwrap_or_default();
            let Some(plain) = sanitize_clean_non_empty(db, scope, plain_raw).ok()? else {
                continue;
            };
            let trigger = if trig_raw.is_empty() {
                String::new()
            } else {
                let Some(t) = sanitize_clean_text(db, scope, trig_raw).ok()? else {
                    continue;
                };
                t
            };
            let tech = if tech_raw.is_empty() {
                String::new()
            } else {
                let Some(t) = sanitize_clean_text(db, scope, tech_raw).ok()? else {
                    continue;
                };
                t
            };
            clean_bounds.push(json!({
                "boundaryId": b["boundaryId"].as_str().unwrap_or_default(),
                "level": b["level"].as_str().unwrap_or("amber"),
                "plainText": plain,
                "triggerText": trigger,
                "techText": tech,
                "sourceKind": b["sourceKind"].as_str().unwrap_or("hub"),
                "status": b["status"].as_str().unwrap_or("pending"),
                "updatedAtMs": b["updatedAtMs"].as_i64().unwrap_or(0),
            }));
        }
        obj.insert("boundaries".into(), Value::Array(clean_bounds));
    } else {
        obj.insert("boundaries".into(), json!([]));
    }

    if let Some(scan) = obj.get("projectScan").and_then(Value::as_object).cloned() {
        let overall = scan
            .get("overallCompletionPct")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let files_count = scan
            .get("scannedFilesCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let scanned_at = if cursor_has_timestamp {
            scan.get("scannedAtMs").and_then(Value::as_i64).unwrap_or(0)
        } else {
            0
        };
        let status_raw = scan
            .get("statusSummary")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let status_clean = sanitize_clean_text(db, scope, status_raw)
            .ok()?
            .unwrap_or_default();
        let mut clean_mods = Vec::new();
        if let Some(mods) = scan.get("modules").and_then(Value::as_array) {
            for m in mods {
                let name_raw = m["name"].as_str().unwrap_or_default();
                let Some(name) = sanitize_clean_non_empty(db, scope, name_raw).ok()? else {
                    continue;
                };
                let summary =
                    sanitize_clean_text(db, scope, m["summary"].as_str().unwrap_or_default())
                        .ok()?
                        .unwrap_or_default();
                let role = sanitize_clean_text(db, scope, m["role"].as_str().unwrap_or_default())
                    .ok()?
                    .unwrap_or_default();
                let coop =
                    sanitize_clean_text(db, scope, m["cooperation"].as_str().unwrap_or_default())
                        .ok()?
                        .unwrap_or_default();
                let next_step =
                    sanitize_clean_text(db, scope, m["nextStep"].as_str().unwrap_or_default())
                        .ok()?
                        .unwrap_or_default();
                clean_mods.push(json!({
                    "step": format!("{:02}", clean_mods.len() + 1),
                    "name": name,
                    "summary": summary,
                    "completionPct": m["completionPct"].as_u64().unwrap_or(overall),
                    "role": role,
                    "cooperation": coop,
                    "nextStep": next_step,
                }));
            }
        }
        obj.insert(
            "projectScan".into(),
            json!({
                "overallCompletionPct": overall,
                "scannedModulesCount": clean_mods.len(),
                "scannedFilesCount": files_count,
                "scannedAtMs": scanned_at,
                "statusSummary": status_clean,
                "modules": clean_mods,
            }),
        );
    }

    let clean_graph = match obj.get("architectureGraph") {
        Some(v) if !v.is_null() => {
            match crate::wiki_graph::sanitize_value_graph(db, scope, v).ok()? {
                Some(graph) => serde_json::to_value(graph).ok()?,
                None => Value::Null,
            }
        }
        _ => Value::Null,
    };
    let clean_handoff = match obj.get("handoffBrief") {
        Some(v) if !v.is_null() => {
            match crate::wiki_graph::sanitize_value_handoff(db, scope, v).ok()? {
                Some(brief) => serde_json::to_value(brief).ok()?,
                None => Value::Null,
            }
        }
        _ => Value::Null,
    };

    Some(json!({
        "projectKey": obj.get("projectKey").cloned().unwrap_or(Value::Null),
        "isolated": true,
        "wikiDir": Value::Null,
        "compiledByLlm": obj.get("compiledByLlm").and_then(Value::as_bool).unwrap_or(false),
        "lastMode": obj.get("lastMode").and_then(Value::as_str).unwrap_or("baseline"),
        "docs": obj.get("docs").cloned().unwrap_or_else(|| json!([])),
        "hubMemory": obj.get("hubMemory").cloned().unwrap_or_else(|| json!({
            "available": false,
            "readonly": true,
            "boundaryCount": 0,
            "boundaries": [],
        })),
        "riskAlert": Value::Null,
        "projectScan": obj.get("projectScan").cloned().unwrap_or(Value::Null),
        "boundaries": obj.get("boundaries").cloned().unwrap_or_else(|| json!([])),
        "architectureGraph": clean_graph,
        "handoffBrief": clean_handoff,
    }))
}

fn encode_project_snapshot(
    project_id: &str,
    now_ms: i64,
    strategy_card: &Value,
    wiki_val: &Value,
) -> Option<(String, Vec<u8>)> {
    let core = json!({
        "schemaVersion": 1,
        "projectId": project_id,
        "strategyCard": strategy_card,
        "wiki": wiki_val,
    });
    let hash = sha256_hex(&serde_json::to_vec(&core).ok()?);
    let payload = json!({
        "schemaVersion": 1,
        "projectId": project_id,
        "contentHash": hash,
        "updatedAtMs": now_ms,
        "strategyCard": strategy_card,
        "wiki": wiki_val,
    });
    let bytes = serde_json::to_vec(&payload).ok()?;
    Some((hash, bytes))
}

fn build_project_payload(
    db: &mut Store,
    scope: &ScopeKey,
    guard: &SafePathGuard,
    job: &MirrorJob,
    now_ms: i64,
) -> Option<(String, Vec<u8>)> {
    let raw_card = store::v3::card(&db.db, scope).ok()?;
    let card_rev = raw_card["revision"].as_i64().unwrap_or(0);
    let card_mode = if raw_card["mode"].as_str() == Some("active") {
        "active"
    } else {
        "stable"
    };
    let mut card_items = Vec::new();
    if let Some(items) = raw_card["items"].as_array() {
        for item in items {
            let Some(id_raw) = item["id"].as_str() else {
                continue;
            };
            let Some(kind_raw) = item["kind"].as_str() else {
                continue;
            };
            let Some(text_raw) = item["text"].as_str() else {
                continue;
            };
            let source_raw = item["source"].as_str().unwrap_or("manual");
            let (Some(clean_id), Some(clean_text)) = (
                sanitize_clean_non_empty(db, scope, id_raw).ok()?,
                sanitize_clean_non_empty(db, scope, text_raw).ok()?,
            ) else {
                continue;
            };
            card_items.push(json!({
                "id": clean_id,
                "kind": kind_raw,
                "text": clean_text,
                "source": source_raw,
            }));
        }
    }
    let clean_prefs = sanitize_json_value(db, scope, &raw_card["preferences"])
        .ok()?
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut strategy_card = json!({
        "revision": card_rev,
        "mode": card_mode,
        "items": card_items,
        "preferences": clean_prefs,
    });

    let raw_wiki = wiki::refresh(
        db,
        scope,
        &job.hub,
        Some(guard.anchor()),
        job.state_path.as_deref(),
    )
    .ok()?;
    let project_key = wiki::key(scope).ok()?;
    let cursor_has_ts = db
        .db
        .query_row(
            "SELECT updated_at_ms FROM companion_wiki_cursor WHERE project_key=?1",
            [&project_key],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .ok()?
        .is_some_and(|ts| ts > 0);
    let mut wiki_val = sanitize_wiki_snapshot(db, scope, raw_wiki, cursor_has_ts)?;

    fit_project_snapshot(&scope.project_id, now_ms, &mut strategy_card, &mut wiki_val)
}

fn fit_project_snapshot(
    project_id: &str,
    now_ms: i64,
    strategy_card: &mut Value,
    wiki_val: &mut Value,
) -> Option<(String, Vec<u8>)> {
    let (mut hash, mut bytes) =
        encode_project_snapshot(project_id, now_ms, strategy_card, wiki_val)?;
    if bytes.len() > MAX_PROJECT_BYTES as usize
        && let Some(md) = wiki_val
            .get("handoffBrief")
            .and_then(|h| h.get("aiHandoffMd"))
            .and_then(Value::as_str)
    {
        let mut clipped = md.to_owned();
        clip_preserving_placeholder(&mut clipped, 512);
        wiki_val["handoffBrief"]["aiHandoffMd"] = Value::String(clipped);
        (hash, bytes) = encode_project_snapshot(project_id, now_ms, strategy_card, wiki_val)?;
    }
    while bytes.len() > MAX_PROJECT_BYTES as usize {
        let Some(nodes) = wiki_val
            .get_mut("architectureGraph")
            .and_then(|g| g.get_mut("nodes"))
            .and_then(Value::as_array_mut)
        else {
            break;
        };
        if nodes.len() <= 3 {
            break;
        }
        let removed_id = nodes
            .pop()
            .and_then(|n| n.get("id").and_then(Value::as_str).map(str::to_owned));
        if let (Some(rid), Some(edges)) = (
            removed_id,
            wiki_val
                .get_mut("architectureGraph")
                .and_then(|g| g.get_mut("edges"))
                .and_then(Value::as_array_mut),
        ) {
            edges.retain(|e| {
                e.get("from").and_then(Value::as_str) != Some(rid.as_str())
                    && e.get("to").and_then(Value::as_str) != Some(rid.as_str())
            });
        }
        (hash, bytes) = encode_project_snapshot(project_id, now_ms, strategy_card, wiki_val)?;
    }
    if bytes.len() > MAX_PROJECT_BYTES as usize
        && (!wiki_val["handoffBrief"].is_null() || !wiki_val["architectureGraph"].is_null())
    {
        wiki_val["handoffBrief"] = Value::Null;
        wiki_val["architectureGraph"] = Value::Null;
        (hash, bytes) = encode_project_snapshot(project_id, now_ms, strategy_card, wiki_val)?;
    }
    if bytes.len() > MAX_PROJECT_BYTES as usize {
        if let Some(docs) = wiki_val.get_mut("docs").and_then(Value::as_array_mut) {
            for doc in docs {
                if let Some(body) = doc.get("bodyMd").and_then(Value::as_str) {
                    let mut clipped = body.to_owned();
                    clip_preserving_placeholder(&mut clipped, 2048);
                    doc["bodyMd"] = Value::String(clipped);
                }
            }
        }
        wiki_val["boundaries"] = json!([]);
        wiki_val["hubMemory"]["boundaries"] = json!([]);
        wiki_val["hubMemory"]["boundaryCount"] = json!(0);
        (hash, bytes) = encode_project_snapshot(project_id, now_ms, strategy_card, wiki_val)?;
    }
    while bytes.len() > MAX_PROJECT_BYTES as usize {
        let Some(items) = strategy_card.get_mut("items").and_then(Value::as_array_mut) else {
            break;
        };
        if items.is_empty() {
            break;
        }
        items.remove(0);
        (hash, bytes) = encode_project_snapshot(project_id, now_ms, strategy_card, wiki_val)?;
    }
    (bytes.len() <= MAX_PROJECT_BYTES as usize).then_some((hash, bytes))
}

fn scope_has_live_block(db: &mut Store, scope: &ScopeKey) -> Option<bool> {
    if wiki::has_blocked_messages(&db.db, scope).ok()? {
        return Some(true);
    }
    let key = scope.canonical().ok()?;
    let texts: Vec<String> = {
        let mut stmt = db
            .db
            .prepare(
                "SELECT redacted_text FROM companion_messages WHERE scope_key=?1 AND deleted=0",
            )
            .ok()?;
        stmt.query_map([&key], |r| r.get::<_, String>(0))
            .ok()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .ok()?
    };
    let vault = db.session(scope).ok()?;
    for t in texts {
        if matches!(vault.clean(&t), Err(crate::Error::Blocked)) {
            return Some(true);
        }
    }
    Some(false)
}

fn read_anchor_and_busy(
    state_path: Option<&Path>,
    thread_id: &str,
) -> (Option<String>, bool, Option<i64>) {
    let Some(path) = state_path else {
        return (None, false, None);
    };
    let Ok(Some(proj_db)) = open_readonly_sqlite(path) else {
        return (None, false, None);
    };
    let snapshot = proj_db.unchecked_transaction().ok();
    let conn: &rusqlite::Connection = snapshot.as_deref().unwrap_or(&proj_db);

    let anchor_hash = sync::columns(conn, "orchestration_v2_projection_messages")
        .ok()
        .filter(|cols| {
            cols.contains("thread_id")
                && cols.contains("message_id")
                && cols.contains("role")
                && cols.contains("created_at")
        })
        .and_then(|cols| {
            let sql = if cols.contains("streaming") {
                "SELECT message_id FROM orchestration_v2_projection_messages
                 WHERE thread_id=?1 AND role='assistant' AND streaming=0
                 ORDER BY created_at DESC, message_id DESC LIMIT 1"
            } else if cols.contains("payload_json") {
                "SELECT message_id FROM orchestration_v2_projection_messages
                 WHERE thread_id=?1 AND role='assistant'
                   AND COALESCE(CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.streaming') END, 0)=0
                 ORDER BY created_at DESC, message_id DESC LIMIT 1"
            } else {
                return None;
            };
            conn.query_row(sql, [thread_id], |r| r.get::<_, String>(0))
                .optional()
                .ok()
                .flatten()
                .filter(|id| !id.trim().is_empty())
                .map(|id| sha256_hex(id.as_bytes()))
        });

    let busy = sync::columns(conn, "orchestration_v2_projection_runs")
        .ok()
        .filter(|c| !c.is_empty())
        .and_then(|_| sync::local_state(conn, thread_id).ok())
        .is_some_and(|st| {
            matches!(
                st,
                TurnLifecycleState::Running | TurnLifecycleState::WaitingUser
            )
        });

    let live_seq = sync::columns(conn, "orchestration_events")
        .ok()
        .filter(|c| {
            c.contains("sequence") && c.contains("aggregate_kind") && c.contains("stream_id")
        })
        .and_then(|event_cols| {
            let event_filter = sync::message_event_filter(&event_cols);
            let sql = format!(
                "SELECT MAX(sequence) FROM orchestration_events \
                 WHERE aggregate_kind='thread' AND stream_id=?1 {event_filter}"
            );
            conn.query_row(&sql, [thread_id], |r| r.get::<_, Option<i64>>(0))
                .ok()
                .flatten()
                .filter(|&s| s > 0)
        });

    (anchor_hash, busy, live_seq)
}

fn sanitize_risk_alert(db: &mut Store, scope: &ScopeKey, raw: Value) -> Option<Value> {
    if raw.is_null() {
        return Some(Value::Null);
    }
    let obj = raw.as_object()?;
    let seq = obj.get("sequence").and_then(Value::as_i64).unwrap_or(0);
    let fp = obj
        .get("fingerprint")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let created_at = obj.get("createdAtMs").and_then(Value::as_i64).unwrap_or(0);
    let summary_raw = obj
        .get("boundarySummary")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let question_raw = obj
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (Some(summary), Some(question)) = (
        sanitize_clean_non_empty(db, scope, summary_raw).ok()?,
        sanitize_clean_non_empty(db, scope, question_raw).ok()?,
    ) else {
        return Some(Value::Null);
    };
    let mut clean_opts = Vec::new();
    if let Some(opts) = obj.get("options").and_then(Value::as_array) {
        for opt in opts {
            let id_raw = opt["id"].as_str().unwrap_or_default();
            let label_raw = opt["label"].as_str().unwrap_or_default();
            let sum_raw = opt["summary"].as_str().unwrap_or_default();
            let (Some(id), Some(label)) = (
                sanitize_clean_non_empty(db, scope, id_raw).ok()?,
                sanitize_clean_non_empty(db, scope, label_raw).ok()?,
            ) else {
                return Some(Value::Null);
            };
            let opt_sum = if sum_raw.is_empty() {
                String::new()
            } else {
                let Some(s) = sanitize_clean_text(db, scope, sum_raw).ok()? else {
                    return Some(Value::Null);
                };
                s
            };
            let mut item = json!({
                "id": id,
                "label": label,
                "summary": opt_sum,
            });
            if let Some(rec) = opt.get("recommended").and_then(Value::as_bool) {
                item["recommended"] = json!(rec);
            }
            clean_opts.push(item);
        }
    }
    Some(json!({
        "sequence": seq,
        "fingerprint": fp,
        "boundarySummary": summary,
        "question": question,
        "options": clean_opts,
        "createdAtMs": created_at,
    }))
}

struct ThreadSnapshot<'a> {
    project_id: &'a str,
    thread_id: &'a str,
    now_ms: i64,
    blocked: bool,
    sync_sequence: Option<i64>,
    tab_suggestion: &'a Value,
    anchor_hash: &'a Value,
    claims: &'a [Value],
    risk_alert: &'a Value,
    chat_turns: &'a [Value],
}

struct MutableThreadSnapshot<'a> {
    project_id: &'a str,
    thread_id: &'a str,
    now_ms: i64,
    sync_sequence: Option<i64>,
    anchor_hash: &'a Value,
    tab_suggestion: &'a mut Value,
    claims: &'a mut Vec<Value>,
    risk_alert: &'a mut Value,
    chat_turns: &'a mut Vec<Value>,
}

struct WriteSpec<'a> {
    rel: &'a Path,
    max_bytes: u64,
    expected_project_id: &'a str,
    expected_thread_id: Option<&'a str>,
    new_content_hash: &'a str,
    bytes: &'a [u8],
}

fn encode_thread_snapshot(snap: &ThreadSnapshot<'_>) -> Option<(String, Vec<u8>)> {
    let core = json!({
        "schemaVersion": 1,
        "projectId": snap.project_id,
        "threadId": snap.thread_id,
        "blocked": snap.blocked,
        "syncSequence": snap.sync_sequence,
        "tabSuggestion": snap.tab_suggestion,
        "anchorMessageIdHash": snap.anchor_hash,
        "claims": snap.claims,
        "riskAlert": snap.risk_alert,
        "chatTurns": snap.chat_turns,
    });
    let hash = sha256_hex(&serde_json::to_vec(&core).ok()?);
    let payload = json!({
        "schemaVersion": 1,
        "projectId": snap.project_id,
        "threadId": snap.thread_id,
        "contentHash": hash,
        "updatedAtMs": snap.now_ms,
        "blocked": snap.blocked,
        "syncSequence": snap.sync_sequence,
        "tabSuggestion": snap.tab_suggestion,
        "anchorMessageIdHash": snap.anchor_hash,
        "claims": snap.claims,
        "riskAlert": snap.risk_alert,
        "chatTurns": snap.chat_turns,
    });
    let bytes = serde_json::to_vec(&payload).ok()?;
    Some((hash, bytes))
}

fn fit_thread_snapshot(snap: MutableThreadSnapshot<'_>) -> Option<(String, Vec<u8>)> {
    let (mut hash, mut bytes) = encode_thread_snapshot(&ThreadSnapshot {
        project_id: snap.project_id,
        thread_id: snap.thread_id,
        now_ms: snap.now_ms,
        blocked: false,
        sync_sequence: snap.sync_sequence,
        tab_suggestion: snap.tab_suggestion,
        anchor_hash: snap.anchor_hash,
        claims: snap.claims,
        risk_alert: snap.risk_alert,
        chat_turns: snap.chat_turns,
    })?;
    while bytes.len() > MAX_THREAD_BYTES as usize {
        if !snap.chat_turns.is_empty() {
            snap.chat_turns.remove(0);
        } else if !snap.claims.is_empty() {
            snap.claims.remove(0);
        } else if !snap.risk_alert.is_null() {
            *snap.risk_alert = Value::Null;
        } else if snap
            .tab_suggestion
            .get("directions")
            .and_then(Value::as_array)
            .is_some_and(|dirs| !dirs.is_empty())
        {
            snap.tab_suggestion["directions"] = json!([]);
        } else if !snap.tab_suggestion.is_null() {
            *snap.tab_suggestion = Value::Null;
        } else {
            return None;
        }
        (hash, bytes) = encode_thread_snapshot(&ThreadSnapshot {
            project_id: snap.project_id,
            thread_id: snap.thread_id,
            now_ms: snap.now_ms,
            blocked: false,
            sync_sequence: snap.sync_sequence,
            tab_suggestion: snap.tab_suggestion,
            anchor_hash: snap.anchor_hash,
            claims: snap.claims,
            risk_alert: snap.risk_alert,
            chat_turns: snap.chat_turns,
        })?;
    }
    Some((hash, bytes))
}

fn build_thread_payload(
    db: &mut Store,
    scope: &ScopeKey,
    job: &MirrorJob,
    now_ms: i64,
) -> Option<(String, Vec<u8>)> {
    let blocked = scope_has_live_block(db, scope)?;
    if blocked {
        return encode_thread_snapshot(&ThreadSnapshot {
            project_id: &scope.project_id,
            thread_id: &scope.thread_id,
            now_ms,
            blocked: true,
            sync_sequence: None,
            tab_suggestion: &Value::Null,
            anchor_hash: &Value::Null,
            claims: &[],
            risk_alert: &Value::Null,
            chat_turns: &[],
        });
    }

    let (raw_turns, _) = db.list_chat_turns(scope, 80, false).ok()?;
    let mut chat_turns = Vec::with_capacity(raw_turns.len().min(MAX_CHAT_TURNS));
    for turn in raw_turns {
        if turn.thread_id != scope.thread_id {
            continue;
        }
        let Some(clean_text) = sanitize_clean_non_empty(db, scope, &turn.text).ok()? else {
            continue;
        };
        let draft_prompt = match turn.draft_prompt.as_deref() {
            Some(raw_draft) => sanitize_clean_non_empty(db, scope, raw_draft).ok()?,
            None => None,
        };
        let mode_val = match turn.decision_kind.as_deref().or(turn.verdict.as_deref()) {
            Some(raw_mode) if !raw_mode.trim().is_empty() => {
                sanitize_clean_non_empty(db, scope, raw_mode).ok()?
            }
            _ => None,
        };
        chat_turns.push(json!({
            "id": turn.id,
            "threadId": turn.thread_id,
            "role": turn.role,
            "text": clean_text,
            "draftPrompt": draft_prompt,
            "createdAtMs": turn.created_at_ms,
            "mode": mode_val,
        }));
    }
    if chat_turns.len() > MAX_CHAT_TURNS {
        let drop_n = chat_turns.len() - MAX_CHAT_TURNS;
        chat_turns.drain(0..drop_n);
    }

    let scope_key = scope.canonical().ok()?;
    let cursor_seq: Option<i64> = db
        .db
        .query_row(
            "SELECT sequence FROM sync_cursors WHERE scope_key=?1",
            [&scope_key],
            |r| r.get(0),
        )
        .optional()
        .ok()?
        .filter(|&s| s > 0);

    let (anchor_opt, busy, live_seq) =
        read_anchor_and_busy(job.state_path.as_deref(), &scope.thread_id);
    let anchor_val = anchor_opt.map_or(Value::Null, Value::String);
    let effective_seq: Option<i64> = cursor_seq.into_iter().chain(live_seq).max();

    let mut tab_suggestion = match store::v3::read_tab_suggestion_full(&db.db, scope).ok()? {
        Some((seq, raw_text, raw_dirs))
            if seq > 0 && !busy && effective_seq.is_none_or(|cs| cs == seq) =>
        {
            match sanitize_clean_non_empty(db, scope, &raw_text).ok()? {
                Some(cleaned) => {
                    let mut clean_dirs = Vec::with_capacity(raw_dirs.len());
                    for dir in raw_dirs {
                        let (Ok(Some(tag)), Ok(Some(label)), Ok(Some(prompt))) = (
                            sanitize_clean_non_empty(db, scope, &dir.tag),
                            sanitize_clean_non_empty(db, scope, &dir.label),
                            sanitize_clean_non_empty(db, scope, &dir.prompt),
                        ) else {
                            continue;
                        };
                        if crate::server::tab_predict::contains_redaction_placeholder(&tag)
                            || crate::server::tab_predict::contains_redaction_placeholder(&label)
                            || crate::server::tab_predict::contains_redaction_placeholder(&prompt)
                        {
                            continue;
                        }
                        clean_dirs.push(store::v3::TabDirection {
                            tag,
                            tone: dir.tone,
                            label,
                            prompt,
                        });
                    }
                    let clean_dirs = store::v3::normalize_tab_directions(clean_dirs);
                    json!({
                        "sequence": seq,
                        "text": cleaned.trim(),
                        "directions": clean_dirs,
                    })
                }
                None => Value::Null,
            }
        }
        _ => Value::Null,
    };

    let raw_claims = db.claims(scope).ok()?;
    let mut claims = Vec::with_capacity(raw_claims.len());
    for mut claim in raw_claims {
        let Some(clean_text) = sanitize_clean_non_empty(db, scope, &claim.text).ok()? else {
            continue;
        };
        if db.session(scope).ok()?.sensitive_id(&claim.id)
            || store::v3::is_forgotten_in_project_with_store(db, scope, &claim.id).ok()?
        {
            continue;
        }
        claim.text = clean_text;
        claims.push(serde_json::to_value(&claim).ok()?);
    }

    let tab_seq = tab_suggestion
        .get("sequence")
        .and_then(Value::as_i64)
        .filter(|&s| s > 0);
    let host_seq: Option<i64> = effective_seq.into_iter().chain(tab_seq).max();

    let raw_alert = if busy {
        Value::Null
    } else {
        let candidate = wiki::alert(db, scope).ok()?;
        if candidate.is_null() {
            Value::Null
        } else {
            let alert_seq = candidate
                .get("sequence")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if host_seq.is_some_and(|hs| alert_seq <= 0 || alert_seq < hs) {
                Value::Null
            } else {
                candidate
            }
        }
    };
    let mut risk_alert = sanitize_risk_alert(db, scope, raw_alert)?;

    fit_thread_snapshot(MutableThreadSnapshot {
        project_id: &scope.project_id,
        thread_id: &scope.thread_id,
        now_ms,
        sync_sequence: host_seq,
        anchor_hash: &anchor_val,
        tab_suggestion: &mut tab_suggestion,
        claims: &mut claims,
        risk_alert: &mut risk_alert,
        chat_turns: &mut chat_turns,
    })
}

fn write_mirror_file(
    guard: &SafePathGuard,
    ctx: &t3_core::WorktreeContext,
    spec: &WriteSpec<'_>,
) -> Option<()> {
    if spec.bytes.len() > spec.max_bytes as usize {
        return None;
    }

    match guard.read_regular_limited(spec.rel, spec.max_bytes) {
        Ok(prev) => {
            let old: Value = serde_json::from_slice(&prev).ok()?;
            if old["schemaVersion"] != 1
                || old["projectId"].as_str() != Some(spec.expected_project_id)
            {
                return None;
            }
            if let Some(tid) = spec.expected_thread_id
                && old["threadId"].as_str() != Some(tid)
            {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let meta = guard
                    .open_regular_nofollow(spec.rel)
                    .ok()?
                    .metadata()
                    .ok()?;
                if meta.nlink() != 1 || meta.uid() != crate::server::current_euid() {
                    return None;
                }
                // Zero-write, zero-Git-subprocess fast path when core contentHash & 0600 match.
                if old["contentHash"].as_str() == Some(spec.new_content_hash)
                    && (meta.mode() & 0o777) == 0o600
                {
                    return Some(());
                }
            }
        }
        Err(T3Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }

    ensure_ignored(guard, ctx, spec.rel)?;
    ctx.verify_unchanged().ok()?;
    guard.atomic_write_0600(spec.rel, spec.bytes).ok()
}

fn ensure_ignored(guard: &SafePathGuard, ctx: &t3_core::WorktreeContext, rel: &Path) -> Option<()> {
    let git = |args: &[&str], path: &Path| {
        Command::new("git")
            .current_dir(guard.anchor())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "core.fsmonitor=false"])
            .args(args)
            .arg("--")
            .arg(path)
            .output()
            .ok()
    };
    let tracked = git(&["ls-files", "-z"], Path::new(DIR))?;
    if !tracked.status.success() || !tracked.stdout.is_empty() {
        return None;
    }
    let ignored = || git(&["check-ignore", "-q"], rel).is_some_and(|out| out.status.success());
    if ignored() {
        return Some(());
    }
    let relative = guard
        .anchor()
        .strip_prefix(&ctx.worktree_path)
        .ok()?
        .join(DIR);
    let mut pattern = String::from("/");
    for ch in relative.to_str()?.chars() {
        if ch.is_control() {
            return None;
        }
        if matches!(ch, '\\' | '*' | '?' | '[' | ']' | ' ') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('/');
    let git_guard =
        SafePathGuard::open_existing_dir_no_follow(&ctx.canonical_project_root.join(".git"))
            .ok()?;
    let exclude = Path::new("info/exclude");
    let content = match git_guard.read_regular_limited(exclude, 1024 * 1024) {
        Ok(bytes) => String::from_utf8(bytes).ok()?,
        Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    if content.lines().any(|line| line == pattern) {
        return None;
    }
    let newline = if content.is_empty() || content.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let addition =
        format!("{newline}# t3-hub connect companion mirror v1 (local only)\n{pattern}\n");
    append_exclude(&git_guard, addition.as_bytes())?;
    ignored().then_some(())
}

#[cfg(unix)]
fn append_exclude(guard: &SafePathGuard, addition: &[u8]) -> Option<()> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;

    let (parent, _) = guard
        .open_parent_dirfd(Path::new("info/exclude"), true)
        .ok()?;
    let flags = libc::O_WRONLY
        | libc::O_APPEND
        | libc::O_CREAT
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | libc::O_CLOEXEC;
    // SAFETY: `parent` is a live directory descriptor, `"exclude\0"` is a constant
    // NUL-terminated leaf name, and `0o600` is promoted to `c_uint` for variadic `openat`.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c"exclude".as_ptr(),
            flags,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: `fd >= 0` is a freshly opened descriptor whose ownership transfers to `File`.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != crate::server::current_euid() {
        return None;
    }
    file.write_all(addition).ok()?;
    file.sync_all().ok()
}

#[cfg(not(unix))]
fn append_exclude(_guard: &SafePathGuard, _addition: &[u8]) -> Option<()> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU64;

    fn temp_dir(label: &str) -> crate::Result<PathBuf> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().canonicalize()?.join(format!(
            "connect-mirror-unit-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn mirror_key_matches_uuid_lowercase_and_fixed_v5_vector() {
        assert_eq!(
            mirror_key("AABBCCDD-EEEE-4FFF-8AAA-1234567890AB"),
            "aabbccdd-eeee-4fff-8aaa-1234567890ab"
        );
        assert_eq!(
            mirror_key("thread:project:bdd43d:e9e45c"),
            "2aab7518-a7f2-5a7f-969e-0400ea25b5a2"
        );
        // 36-byte string with non-hex character must hash to UUIDv5 rather than pass through.
        let non_hex = "gabbccdd-eeee-4fff-8aaa-1234567890ab";
        let hashed = mirror_key(non_hex);
        assert_eq!(hashed.len(), 36);
        assert_ne!(hashed, non_hex);
        assert_eq!(&hashed[14..15], "5");
    }

    #[test]
    fn fast_path_skips_disk_write_and_git_when_content_hash_and_0600_match() -> crate::Result<()> {
        let root = temp_dir("fast-path")?;
        let repo = root.join("repo");
        fs::create_dir_all(&repo)?;
        let git_ok = Command::new("git")
            .current_dir(&repo)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &root)
            .args(["init", "-q"])
            .status()?;
        assert!(git_ok.success());

        let guard =
            SafePathGuard::open_existing_dir_no_follow(&repo).map_err(|_| crate::Error::Invalid)?;
        let ctx = resolve_worktree_context(guard.anchor()).map_err(|_| crate::Error::Invalid)?;
        let rel = Path::new(".t3-hub/companion/project.json");

        let (hash, bytes_t1) = encode_project_snapshot(
            "p-fast",
            1000,
            &json!({ "revision": 0, "mode": "stable", "items": [], "preferences": {} }),
            &json!({ "projectKey": "k", "isolated": true, "wikiDir": null }),
        )
        .ok_or(crate::Error::Invalid)?;
        assert!(
            write_mirror_file(
                &guard,
                &ctx,
                &WriteSpec {
                    rel,
                    max_bytes: MAX_PROJECT_BYTES,
                    expected_project_id: "p-fast",
                    expected_thread_id: None,
                    new_content_hash: &hash,
                    bytes: &bytes_t1,
                },
            )
            .is_some()
        );

        // Track `.t3-hub/companion/canary.txt` AFTER initial write so any Git `ls-files` call
        // would fail `ensure_ignored` and return `None`. Fast-path must return `Some(())`
        // without invoking Git or rewriting `updatedAtMs`!
        fs::write(repo.join(".t3-hub/companion/canary.txt"), "x")?;
        let add_ok = Command::new("git")
            .current_dir(&repo)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &root)
            .args(["add", "-f", ".t3-hub/companion/canary.txt"])
            .status()?;
        assert!(add_ok.success());

        let (hash2, bytes_t2) = encode_project_snapshot(
            "p-fast",
            9999,
            &json!({ "revision": 0, "mode": "stable", "items": [], "preferences": {} }),
            &json!({ "projectKey": "k", "isolated": true, "wikiDir": null }),
        )
        .ok_or(crate::Error::Invalid)?;
        assert_eq!(hash, hash2);
        assert!(
            write_mirror_file(
                &guard,
                &ctx,
                &WriteSpec {
                    rel,
                    max_bytes: MAX_PROJECT_BYTES,
                    expected_project_id: "p-fast",
                    expected_thread_id: None,
                    new_content_hash: &hash2,
                    bytes: &bytes_t2,
                },
            )
            .is_some(),
            "unchanged contentHash with 0600 mode must take 0-git, 0-write fast path"
        );
        let on_disk: Value = serde_json::from_slice(&fs::read(repo.join(rel))?)?;
        assert_eq!(on_disk["updatedAtMs"], 1000);
        assert!(on_disk.get("chatTurns").is_none());

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn non_git_directory_and_oversized_payload_trimming_behave_safely() -> crate::Result<()> {
        let root = temp_dir("non-git-trim")?;
        let plain_dir = root.join("plain");
        fs::create_dir_all(&plain_dir)?;
        let scope = ScopeKey::new("local", "p1", "w1", "t1")?;
        let job = MirrorJob {
            hub: root.join("hub"),
            policy: redact::Config::default(),
            state_path: None,
            sweep_project_threads: false,
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        assert!(publish_mirror(&plain_dir, &scope, &job).is_none());
        assert!(!plain_dir.join(".t3-hub").exists());

        let huge_doc_body = "维基文档长正文裁剪校验".repeat(20_000);
        let huge_card_text = "策略条目超限裁剪校验".repeat(1_000);
        let card_items: Vec<Value> = (1..=30)
            .map(|i| {
                json!({
                    "id": format!("c-{i}"),
                    "kind": "constraint",
                    "text": huge_card_text,
                    "source": "manual",
                })
            })
            .collect();
        let mut card = json!({
            "revision": 1,
            "mode": "stable",
            "items": card_items,
            "preferences": {},
        });
        let mut wiki_val = json!({
            "projectKey": "k",
            "isolated": true,
            "wikiDir": null,
            "docs": [{ "slug": "overview", "title": "总览", "bodyMd": huge_doc_body }],
            "boundaries": [{ "boundaryId": "b1", "plainText": "p" }],
            "hubMemory": {
                "available": true,
                "readonly": true,
                "boundaryCount": 1,
                "boundaries": [{ "id": "m1", "category": "redline", "summary": "s" }],
            },
        });
        let (_, fitted) = fit_project_snapshot("p1", 100, &mut card, &mut wiki_val)
            .ok_or(crate::Error::Invalid)?;
        assert!(fitted.len() <= MAX_PROJECT_BYTES as usize);
        let parsed: Value = serde_json::from_slice(&fitted)?;
        assert!(parsed.get("chatTurns").is_none());
        assert_eq!(wiki_val["boundaries"], json!([]));
        assert_eq!(wiki_val["hubMemory"]["boundaryCount"], 0);
        assert!(
            card["items"]
                .as_array()
                .is_some_and(|items| items.len() < 30),
            "strategyCard items should trim oldest entries once wiki clipping still exceeds MAX_PROJECT_BYTES"
        );

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn fit_project_snapshot_progressively_trims_graph_and_handoff_preserving_core_wiki()
    -> crate::Result<()> {
        let mut card = json!({
            "revision": 1,
            "mode": "stable",
            "items": [{ "id": "c1", "kind": "goal", "text": "核心目标保留", "source": "manual" }],
            "preferences": {},
        });
        let huge_md = "交接正文超长内容".repeat(40_000);
        let huge_nodes: Vec<Value> = (1..=9)
            .map(|i| {
                json!({
                    "id": format!("n{i}"),
                    "title": format!("节点{i}"),
                    "subtitle": "sub",
                    "layerId": "L2",
                    "column": 0,
                    "status": "wip",
                    "completionPct": 50,
                    "idea": "超长节点描述".repeat(12_000),
                    "redlines": [],
                    "anchors": [],
                })
            })
            .collect();
        let mut wiki_val = json!({
            "projectKey": "k",
            "isolated": true,
            "wikiDir": null,
            "docs": [{ "slug": "overview", "title": "总览", "bodyMd": "核心总览保留" }],
            "boundaries": [{ "boundaryId": "b1", "plainText": "核心红线保留" }],
            "hubMemory": {
                "available": true,
                "readonly": true,
                "boundaryCount": 1,
                "boundaries": [{ "id": "m1", "category": "redline", "summary": "s" }],
            },
            "projectScan": { "overallCompletionPct": 60, "modules": [] },
            "architectureGraph": {
                "source": "llm",
                "summary": "超大图谱",
                "layers": [{ "id": "L2", "label": "核心", "order": 0 }],
                "nodes": huge_nodes,
                "edges": [],
                "flows": [],
            },
            "handoffBrief": {
                "source": "llm",
                "oneLiner": "超长交接",
                "branch": "main",
                "overallCompletionPct": 60,
                "mainFlows": [],
                "doneSummary": [],
                "nextSteps": [],
                "redlines": [],
                "aiHandoffMd": huge_md,
            },
        });
        let (_, fitted) = fit_project_snapshot("p1", 100, &mut card, &mut wiki_val)
            .ok_or(crate::Error::Invalid)?;
        assert!(fitted.len() <= MAX_PROJECT_BYTES as usize);
        assert_eq!(wiki_val["architectureGraph"], Value::Null);
        assert_eq!(wiki_val["handoffBrief"], Value::Null);
        assert_eq!(wiki_val["docs"][0]["bodyMd"], "核心总览保留");
        assert_eq!(wiki_val["boundaries"][0]["plainText"], "核心红线保留");
        assert_eq!(wiki_val["projectScan"]["overallCompletionPct"], 60);
        Ok(())
    }

    #[test]
    fn fit_thread_snapshot_trims_oldest_chat_turns_first() -> crate::Result<()> {
        let big_text = "线程侧聊超限裁剪校验".repeat(400);
        let mut turns: Vec<Value> = (1..=40)
            .map(|i| {
                json!({
                    "id": i,
                    "threadId": "t1",
                    "role": "assistant",
                    "text": big_text,
                    "draftPrompt": big_text,
                    "createdAtMs": i,
                    "mode": "execution",
                })
            })
            .collect();
        let mut tab = json!({ "sequence": 7, "text": "继续验证" });
        let mut claims = vec![json!({ "id": "cl-1", "text": "保留不裁" })];
        let mut alert = json!({ "alertId": "al-1", "boundarySummary": "保留告警" });
        let anchor = json!("anchor-hash-1");

        let (_, fitted) = fit_thread_snapshot(MutableThreadSnapshot {
            project_id: "p1",
            thread_id: "t1",
            now_ms: 200,
            sync_sequence: Some(7),
            anchor_hash: &anchor,
            tab_suggestion: &mut tab,
            claims: &mut claims,
            risk_alert: &mut alert,
            chat_turns: &mut turns,
        })
        .ok_or(crate::Error::Invalid)?;

        assert!(fitted.len() <= MAX_THREAD_BYTES as usize);
        assert!(!turns.is_empty() && turns.len() < 40);
        assert_eq!(turns.last().and_then(|t| t["id"].as_i64()), Some(40));
        assert_eq!(claims.len(), 1);
        assert!(!alert.is_null());
        assert!(!tab.is_null());
        let parsed: Value = serde_json::from_slice(&fitted)?;
        assert_eq!(
            parsed["chatTurns"].as_array().map(Vec::len),
            Some(turns.len())
        );
        Ok(())
    }

    #[test]
    fn fit_thread_snapshot_strips_tab_directions_before_dropping_tab_suggestion()
    -> crate::Result<()> {
        let huge_dir_prompt = "多方向超限裁剪校验负载".repeat(2500);
        let mut turns = Vec::new();
        let mut claims = Vec::new();
        let mut alert = Value::Null;
        let anchor = json!("anchor-hash-dirs");
        let mut tab = json!({
            "sequence": 9,
            "text": "保留主推荐文本不丢失",
            "directions": [
                { "tag": "推进", "tone": "green", "label": "方向一", "prompt": huge_dir_prompt },
                { "tag": "优化", "tone": "amber", "label": "方向二", "prompt": huge_dir_prompt },
                { "tag": "探讨", "tone": "blue", "label": "方向三", "prompt": huge_dir_prompt },
            ],
        });

        let (_, fitted) = fit_thread_snapshot(MutableThreadSnapshot {
            project_id: "p1",
            thread_id: "t1",
            now_ms: 300,
            sync_sequence: Some(9),
            anchor_hash: &anchor,
            tab_suggestion: &mut tab,
            claims: &mut claims,
            risk_alert: &mut alert,
            chat_turns: &mut turns,
        })
        .ok_or(crate::Error::Invalid)?;

        assert!(fitted.len() <= MAX_THREAD_BYTES as usize);
        assert_eq!(tab["sequence"], 9);
        assert_eq!(tab["text"], "保留主推荐文本不丢失");
        assert_eq!(tab["directions"], json!([]));
        let parsed: Value = serde_json::from_slice(&fitted)?;
        assert_eq!(
            parsed["tabSuggestion"],
            json!({
                "sequence": 9,
                "text": "保留主推荐文本不丢失",
                "directions": [],
            })
        );

        // If main tabSuggestion.text itself exceeds MAX_THREAD_BYTES, stripping directions is not enough
        // so the next step drops tabSuggestion to Null cleanly without infinite-looping.
        let mut oversized_tab = json!({
            "sequence": 10,
            "text": "超长主建议".repeat(12000),
            "directions": [
                { "tag": "推进", "tone": "green", "label": "方向一", "prompt": "常规子建议" }
            ],
        });
        let (_, fitted_null) = fit_thread_snapshot(MutableThreadSnapshot {
            project_id: "p1",
            thread_id: "t1",
            now_ms: 301,
            sync_sequence: Some(10),
            anchor_hash: &anchor,
            tab_suggestion: &mut oversized_tab,
            claims: &mut claims,
            risk_alert: &mut alert,
            chat_turns: &mut turns,
        })
        .ok_or(crate::Error::Invalid)?;
        assert!(fitted_null.len() <= MAX_THREAD_BYTES as usize);
        let parsed_null: Value = serde_json::from_slice(&fitted_null)?;
        assert_eq!(parsed_null["tabSuggestion"], Value::Null);
        Ok(())
    }

    #[test]
    fn sanitize_wiki_snapshot_preserves_hub_memory_boundaries_and_filters_leaks()
    -> crate::Result<()> {
        let root = temp_dir("wiki-hub-mem")?;
        let mut policy = redact::Config::default();
        policy.rules.push(redact::Rule::Prefix {
            prefix: "BLKSECRET_".into(),
            action: redact::Action::Block,
        });
        let mut db = Store::open(&root.join("companion.sqlite"), policy)?;
        let scope = ScopeKey::new("local", "p-wiki", "w1", "t1")?;
        let scope_key = scope.canonical()?;
        db.db.execute(
            "INSERT INTO forgotten_rules(scope_key,term,raw_len,digest) VALUES(?1,'忘却禁词',12,'d-wiki-1')",
            [&scope_key],
        )?;

        let raw_wiki = json!({
            "projectKey": "pk-1",
            "docs": [],
            "hubMemory": {
                "available": true,
                "readonly": true,
                "boundaryCount": 4,
                "boundaries": [
                    {
                        "id": "mem-1",
                        "category": "redline",
                        "summary": "严禁触碰前端目录",
                    },
                    {
                        "id": "mem-2",
                        "category": "",
                        "summary": "允许空分类边界原样保留为空串",
                    },
                    {
                        "id": "mem-3",
                        "category": "redline",
                        "summary": "包含忘却禁词的摘要必须被剔除",
                    },
                    {
                        "id": "mem-4",
                        "category": "BLKSECRET_CATEGORY",
                        "summary": "命中阻断规则的分类条目必须被剔除",
                    }
                ],
            },
        });

        let cleaned =
            sanitize_wiki_snapshot(&mut db, &scope, raw_wiki, true).ok_or(crate::Error::Invalid)?;
        assert_eq!(cleaned["hubMemory"]["available"], true);
        assert_eq!(cleaned["hubMemory"]["readonly"], true);
        assert_eq!(cleaned["hubMemory"]["boundaryCount"], 2);
        assert_eq!(
            cleaned["hubMemory"]["boundaries"],
            json!([
                {
                    "id": "mem-1",
                    "category": "redline",
                    "summary": "严禁触碰前端目录",
                },
                {
                    "id": "mem-2",
                    "category": "",
                    "summary": "允许空分类边界原样保留为空串",
                }
            ])
        );
        if let Some(arr) = cleaned["hubMemory"]["boundaries"].as_array() {
            for item in arr {
                assert!(item.get("module").is_none());
                assert!(item.get("kind").is_none());
            }
        }

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn mirror_roots_registry_persists_dedups_and_ignores_corrupt_files() -> crate::Result<()> {
        let root = temp_dir("mirror-roots-reg")?;
        let hub = root.join("hub");
        let repo_a = root.join("repo-a");
        let repo_b = root.join("repo-b");
        fs::create_dir_all(&repo_a)?;
        fs::create_dir_all(&repo_b)?;
        let state_a = root.join("state-a.sqlite");

        let scope_a1 = ScopeKey::new("local", "p1", "wt-a", "t1")?;
        let scope_a2 = ScopeKey::new("local", "p1", "wt-a", "t2")?;
        let scope_b = ScopeKey::new("local", "p2", "wt-b", "t3")?;

        persist_mirror_root(&hub, &scope_a1, &repo_a, Some(&state_a), 1_000);
        persist_mirror_root(&hub, &scope_a2, &repo_a, None, 2_000);
        persist_mirror_root(&hub, &scope_b, &repo_b, None, 3_000);

        let all = persisted_all_local(&hub);
        assert_eq!(all.len(), 2);
        let p1_sibs = persisted_project_siblings(&hub, "p1");
        assert_eq!(p1_sibs.len(), 1);
        assert_eq!(p1_sibs[0].0.thread_id, "t2");
        assert_eq!(p1_sibs[0].1, repo_a);
        assert_eq!(p1_sibs[0].2.as_deref(), Some(state_a.as_path()));

        // Corrupt JSON must be ignored gracefully without panicking.
        fs::write(hub.join("companion").join(MIRROR_ROOTS_FILE), "{corrupt")?;
        assert!(persisted_all_local(&hub).is_empty());

        // Merging pending jobs preserves sweep_project_threads=true.
        let queue = Arc::new(MirrorQueue::default());
        let shutdown = Arc::new(AtomicBool::new(false));
        {
            let mut locked = queue.jobs.lock().map_err(|_| crate::Error::Unavailable)?;
            locked.running = true;
        }
        queue.enqueue(
            repo_a.clone(),
            scope_a1.clone(),
            MirrorJob {
                hub: hub.clone(),
                policy: redact::Config::default(),
                state_path: Some(state_a.clone()),
                sweep_project_threads: true,
                shutdown: Arc::clone(&shutdown),
            },
        );
        queue.enqueue(
            repo_a,
            scope_a1,
            MirrorJob {
                hub,
                policy: redact::Config::default(),
                state_path: None,
                sweep_project_threads: false,
                shutdown,
            },
        );
        {
            let mut locked = queue.jobs.lock().map_err(|_| crate::Error::Unavailable)?;
            assert_eq!(locked.pending.len(), 1);
            assert!(locked.pending[0].1.sweep_project_threads);
            assert_eq!(
                locked.pending[0].1.state_path.as_deref(),
                Some(state_a.as_path())
            );
            locked.pending.clear();
            locked.running = false;
        }

        fs::remove_dir_all(&root)?;
        Ok(())
    }
}
