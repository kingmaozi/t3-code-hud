//! Whitelist-only bounded retention pruning for T3 Hub backup and archive directories.
//!
//! Strictly limited to three fixed locations under `<t3_root>` without touching
//! `memory/` or primary configs:
//! 1. `<t3_root>/hud-plugin/` direct children strictly starting with `.backup-`
//! 2. `<t3_root>/hub/backups/` direct children (regular files or directories)
//! 3. `<t3_root>/hub/retired-agents/` direct child regular files (subdirectories skipped)

#[cfg(unix)]
mod fs_ops;
#[cfg(all(test, unix))]
mod tests;

use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result};

pub const DEFAULT_KEEP_RECENT: usize = 5;
pub const DEFAULT_MAX_AGE_DAYS: u64 = 7;

pub(crate) const SECONDS_PER_DAY: u64 = 86_400;
const NANOS_PER_SEC: i128 = 1_000_000_000;
const RETENTION_LOCK_FILE: &str = ".retention-prune.lock";
const DEFAULT_LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(3);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionPolicy {
    pub keep_recent: usize,
    pub max_age_days: u64,
    pub dry_run: bool,
    #[serde(default)]
    pub excluded_paths: Vec<PathBuf>,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            keep_recent: DEFAULT_KEEP_RECENT,
            max_age_days: DEFAULT_MAX_AGE_DAYS,
            dry_run: false,
            excluded_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionBucketResult {
    pub bucket: String,
    pub path: PathBuf,
    pub exists: bool,
    pub skipped_reason: Option<String>,
    pub scanned: usize,
    pub kept: usize,
    pub would_prune: usize,
    pub pruned: usize,
    pub would_free_bytes: u64,
    pub freed_bytes: u64,
    pub would_prune_items: Vec<String>,
    pub pruned_items: Vec<String>,
    pub skipped_symlinks: usize,
    pub skipped_other: usize,
    pub skipped_excluded: usize,
    pub skipped_changed: usize,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetentionReport {
    pub ok: bool,
    pub cancelled: bool,
    pub t3_root: PathBuf,
    pub policy: RetentionPolicy,
    pub now_epoch_secs: u64,
    pub buckets: Vec<RetentionBucketResult>,
    pub total_scanned: usize,
    pub total_kept: usize,
    pub total_would_prune: usize,
    pub total_pruned: usize,
    pub total_would_free_bytes: u64,
    pub total_freed_bytes: u64,
    pub total_skipped_symlinks: usize,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

pub(super) type BucketSpec = (&'static str, &'static str, Option<&'static str>, bool);

const WHITELIST_BUCKETS: [BucketSpec; 3] = [
    ("hud-plugin-backups", "hud-plugin", Some(".backup-"), true),
    ("hub-backups", "hub/backups", None, true),
    ("hub-retired-agents", "hub/retired-agents", None, false),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Timestamp {
    pub secs: i64,
    pub nanos: i64,
}

impl Timestamp {
    pub(super) const fn new(secs: i64, nanos: i64) -> Self {
        Self { secs, nanos }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TestHookStage {
    BeforePreCheck,
    AfterPreCheckBeforeRename,
}

#[cfg(test)]
pub(super) type TestHook<'a> = &'a dyn Fn(TestHookStage, &Path, &str);

pub(super) struct PruneContext<'a> {
    pub policy: &'a RetentionPolicy,
    pub excluded: &'a [PathBuf],
    pub now: Timestamp,
    pub max_age_secs: u64,
    pub cancel: Option<&'a AtomicBool>,
    #[cfg(test)]
    pub hook: Option<TestHook<'a>>,
}

/// Runs whitelist-only bounded retention pruning under `t3_root`.
pub fn run_retention_prune(
    t3_root: &Path,
    policy: &RetentionPolicy,
    now_epoch_secs: Option<u64>,
) -> T3Result<RetentionReport> {
    run_retention_prune_with_cancel(t3_root, policy, now_epoch_secs, None)
}

/// Runs whitelist-only bounded retention pruning under `t3_root` with cooperative cancellation.
pub fn run_retention_prune_with_cancel(
    t3_root: &Path,
    policy: &RetentionPolicy,
    now_epoch_secs: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> T3Result<RetentionReport> {
    let now = resolve_now(now_epoch_secs)?;
    run_retention_prune_internal(
        t3_root,
        policy,
        now,
        cancel,
        DEFAULT_LOCK_WAIT_TIMEOUT,
        #[cfg(test)]
        None,
    )
}

pub(super) fn run_retention_prune_internal(
    t3_root: &Path,
    policy: &RetentionPolicy,
    now: Timestamp,
    cancel: Option<&AtomicBool>,
    lock_wait_timeout: Duration,
    #[cfg(test)] hook: Option<TestHook<'_>>,
) -> T3Result<RetentionReport> {
    let max_age_secs = policy
        .max_age_days
        .checked_mul(SECONDS_PER_DAY)
        .ok_or_else(|| {
            T3Error::Protocol(format!(
                "max_age_days overflow: {} exceeds u64 seconds bound",
                policy.max_age_days
            ))
        })?;
    let raw = t3_root.as_os_str();
    let bad = raw.is_empty()
        || raw.as_encoded_bytes().contains(&0)
        || t3_root.components().any(|c| c == Component::ParentDir);
    if bad {
        return Err(T3Error::InvalidProjectScope(format!(
            "invalid t3_root: {}",
            t3_root.display()
        )));
    }
    let abs_root = if t3_root.is_absolute() {
        t3_root.to_path_buf()
    } else {
        env::current_dir().and_then(fs::canonicalize)?.join(t3_root)
    };
    let root_guard = match SafePathGuard::open_existing_dir_no_follow(&abs_root) {
        Ok(guard) => Some(guard),
        Err(T3Error::Io(err)) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    let anchor = root_guard
        .as_ref()
        .map_or(abs_root.as_path(), SafePathGuard::anchor);
    let now_epoch_secs = u64::try_from(now.secs).unwrap_or(0);
    let mut cancelled = is_cancelled(cancel);

    let _lock = if cancelled {
        None
    } else if let Some(guard) = root_guard.as_ref() {
        match acquire_retention_lock_if_available(guard, lock_wait_timeout, cancel)? {
            LockOutcome::Acquired(l) => Some(l),
            LockOutcome::NotApplicable => None,
            LockOutcome::Cancelled => {
                cancelled = true;
                None
            }
        }
    } else {
        None
    };

    let excluded_normalized = normalize_excluded_paths(&policy.excluded_paths);
    let ctx = PruneContext {
        policy,
        excluded: &excluded_normalized,
        now,
        max_age_secs,
        cancel,
        #[cfg(test)]
        hook,
    };
    let mut buckets = Vec::with_capacity(WHITELIST_BUCKETS.len());
    for spec in WHITELIST_BUCKETS {
        if cancelled || is_cancelled(cancel) {
            cancelled = true;
            buckets.push(RetentionBucketResult {
                bucket: spec.0.to_owned(),
                path: anchor.join(spec.1),
                skipped_reason: Some("cancelled".to_owned()),
                ..Default::default()
            });
            continue;
        }
        let res = match root_guard.as_ref() {
            Some(guard) => prune_bucket(guard, spec, &ctx, &mut cancelled),
            None => RetentionBucketResult {
                bucket: spec.0.to_owned(),
                path: anchor.join(spec.1),
                ..Default::default()
            },
        };
        buckets.push(res);
    }

    let warnings: Vec<String> = buckets
        .iter()
        .flat_map(|b| b.warnings.iter().map(move |w| format!("{}: {w}", b.bucket)))
        .collect();
    let errors: Vec<String> = buckets
        .iter()
        .flat_map(|b| b.errors.iter().map(move |e| format!("{}: {e}", b.bucket)))
        .collect();

    Ok(RetentionReport {
        ok: errors.is_empty(),
        cancelled,
        t3_root: anchor.to_path_buf(),
        policy: policy.clone(),
        now_epoch_secs,
        total_scanned: buckets.iter().map(|b| b.scanned).sum(),
        total_kept: buckets.iter().map(|b| b.kept).sum(),
        total_would_prune: buckets.iter().map(|b| b.would_prune).sum(),
        total_pruned: buckets.iter().map(|b| b.pruned).sum(),
        total_would_free_bytes: buckets.iter().map(|b| b.would_free_bytes).sum(),
        total_freed_bytes: buckets.iter().map(|b| b.freed_bytes).sum(),
        total_skipped_symlinks: buckets.iter().map(|b| b.skipped_symlinks).sum(),
        buckets,
        warnings,
        errors,
    })
}

pub(super) fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
}

pub(super) fn is_expired(now: Timestamp, mtime: Timestamp, max_age_secs: u64) -> bool {
    let now_ns = i128::from(now.secs) * NANOS_PER_SEC + i128::from(now.nanos);
    let mtime_ns = i128::from(mtime.secs) * NANOS_PER_SEC + i128::from(mtime.nanos);
    let age_ns = now_ns - mtime_ns;
    if age_ns <= 0 {
        return false;
    }
    let max_age_ns = i128::from(max_age_secs) * NANOS_PER_SEC;
    age_ns > max_age_ns
}

fn resolve_now(now_epoch_secs: Option<u64>) -> T3Result<Timestamp> {
    match now_epoch_secs {
        Some(secs) => {
            let secs_i64 = i64::try_from(secs).map_err(|_| {
                T3Error::Protocol(format!("now_epoch_secs out of i64 range: {secs}"))
            })?;
            Ok(Timestamp::new(secs_i64, 0))
        }
        None => {
            let dur = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let secs_i64 = i64::try_from(dur.as_secs()).unwrap_or(i64::MAX);
            Ok(Timestamp::new(secs_i64, i64::from(dur.subsec_nanos())))
        }
    }
}

enum LockOutcome {
    Acquired(FlockGuard),
    NotApplicable,
    Cancelled,
}

#[cfg(unix)]
fn select_lock_rel_path(root_guard: &SafePathGuard) -> T3Result<Option<PathBuf>> {
    for dir in ["hub", "hud-plugin"] {
        match root_guard.open_verified_dir(Path::new(dir), false) {
            Ok(_) => return Ok(Some(Path::new(dir).join(RETENTION_LOCK_FILE))),
            Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(T3Error::SymlinkEscape { .. } | T3Error::InvalidProjectScope(_)) => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

#[cfg(not(unix))]
fn select_lock_rel_path(_root_guard: &SafePathGuard) -> T3Result<Option<PathBuf>> {
    Ok(None)
}

fn acquire_retention_lock_if_available(
    root_guard: &SafePathGuard,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> T3Result<LockOutcome> {
    let Some(lock_rel) = select_lock_rel_path(root_guard)? else {
        return Ok(LockOutcome::NotApplicable);
    };
    let deadline = Instant::now() + timeout;
    loop {
        if is_cancelled(cancel) {
            return Ok(LockOutcome::Cancelled);
        }
        match FlockGuard::try_lock_exclusive_in_guard(root_guard, &lock_rel) {
            Ok(guard) => return Ok(LockOutcome::Acquired(guard)),
            Err(T3Error::LockBusy { path }) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(T3Error::LockBusy { path });
                }
                let remaining = deadline.saturating_duration_since(now);
                thread::sleep(remaining.min(LOCK_POLL_INTERVAL));
            }
            Err(err) => return Err(err),
        }
    }
}

fn normalize_excluded_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let cwd = env::current_dir().ok();
    let mut out = Vec::with_capacity(paths.len() * 2);
    for raw in paths {
        if raw.as_os_str().is_empty() {
            continue;
        }
        let abs = if raw.is_absolute() {
            raw.clone()
        } else if let Some(ref c) = cwd {
            c.join(raw)
        } else {
            raw.clone()
        };
        let lexical = normalize_lexical(&abs);
        push_unique(&mut out, lexical.clone());
        if let Some(canon) = canonicalize_longest_existing_prefix(&lexical) {
            push_unique(&mut out, canon);
        }
    }
    out
}

fn push_unique(list: &mut Vec<PathBuf>, item: PathBuf) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(rest) = out.strip_prefix("/tmp") {
            return Path::new("/private/tmp").join(rest);
        }
        if let Ok(rest) = out.strip_prefix("/var") {
            return Path::new("/private/var").join(rest);
        }
    }
    out
}

fn canonicalize_longest_existing_prefix(path: &Path) -> Option<PathBuf> {
    let mut suffix = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(canon) = fs::canonicalize(cur) {
            let mut full = canon;
            for part in suffix.into_iter().rev() {
                full.push(part);
            }
            return Some(full);
        }
        let name = cur.file_name()?;
        suffix.push(name.to_os_string());
        cur = cur.parent()?;
    }
}

pub(super) fn is_path_excluded(candidate: &Path, excluded: &[PathBuf]) -> bool {
    if excluded.is_empty() {
        return false;
    }
    let cand_norm = normalize_lexical(candidate);
    excluded.iter().any(|excl| {
        cand_norm == *excl || cand_norm.starts_with(excl) || excl.starts_with(&cand_norm)
    })
}

#[cfg(unix)]
use fs_ops::prune_bucket;

#[cfg(not(unix))]
fn prune_bucket(
    root_guard: &SafePathGuard,
    (id, rel_path, _, _): BucketSpec,
    _ctx: &PruneContext<'_>,
    _cancelled: &mut bool,
) -> RetentionBucketResult {
    RetentionBucketResult {
        bucket: id.to_owned(),
        path: root_guard.anchor().join(rel_path),
        skipped_reason: Some("unsupported_platform".to_owned()),
        ..Default::default()
    }
}
