//! Hub-level persistent 24h autoloop dispatch budget.
//!
//! The budget is a single hub-wide truth (`<hub>/companion/autoloop-budget.json`),
//! shared by every project database, so per-project shards can never each
//! spend a fresh allowance. Consumption follows a lease protocol: the
//! caller checks availability under the in-process mutex plus the
//! cross-process flock, commits its SQLite transaction, and only then calls
//! [`BudgetLease::commit_consume`] to increment and atomically persist. A
//! lease dropped without commit (SQLite failure, exhaustion, redline)
//! consumes nothing.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use t3_core::{FlockGuard, SafePathGuard};
use t3_memory::time::now_epoch_ms;

pub const AUTOLOOP_GLOBAL_DISPATCH_CAP_DEFAULT: i64 = 20;
pub const AUTOLOOP_WINDOW_MS: i64 = 86_400_000;
const BUDGET_FILE: &str = "autoloop-budget.json";
const BUDGET_LOCK_FILE: &str = ".autoloop-budget.lock";
const MAX_BUDGET_BYTES: u64 = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HubBudgetSnapshot {
    pub used: i64,
    pub cap: i64,
    pub window_start_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HubBudgetFile {
    global_dispatch_used: i64,
    global_dispatch_cap: i64,
    window_start_ms: i64,
}

#[derive(Debug, Clone, Copy, Default)]
struct HubBudgetState {
    used: i64,
    window_start_ms: i64,
}

pub struct HubAutoloopBudget {
    state: Mutex<HubBudgetState>,
    cap: i64,
    hub: Option<PathBuf>,
}

impl std::fmt::Debug for HubAutoloopBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubAutoloopBudget")
            .field("snapshot", &self.snapshot())
            .field("persistent", &self.hub.is_some())
            .finish()
    }
}

impl HubAutoloopBudget {
    /// Load the persisted budget from `<hub>/companion/autoloop-budget.json`.
    /// Missing or unreadable files yield the default empty window (used=0,
    /// cap=20) without creating anything on disk.
    #[must_use]
    pub fn load(hub: &Path) -> Self {
        let mut state = HubBudgetState::default();
        let mut cap = AUTOLOOP_GLOBAL_DISPATCH_CAP_DEFAULT;
        let dir = hub.join("companion");
        if let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(&dir)
            && let Ok(bytes) = guard.read_regular_limited(BUDGET_FILE, MAX_BUDGET_BYTES)
            && let Ok(parsed) = serde_json::from_slice::<HubBudgetFile>(&bytes)
        {
            state.used = parsed.global_dispatch_used.max(0);
            state.window_start_ms = parsed.window_start_ms;
            if parsed.global_dispatch_cap >= 0 {
                cap = parsed.global_dispatch_cap;
            }
        }
        Self {
            state: Mutex::new(state),
            cap,
            hub: Some(hub.to_path_buf()),
        }
    }

    /// Process-local budget with no persistence, for isolated unit tests.
    #[must_use]
    pub fn in_memory(cap: i64) -> Self {
        Self {
            state: Mutex::new(HubBudgetState::default()),
            cap: cap.max(0),
            hub: None,
        }
    }

    /// Read-only view of current 24h budget usage. If the fixed 24h window has
    /// expired, `used` is derived as `0` without writing to disk so snapshot
    /// callers and UI never stay stuck on "budget exhausted" after expiry.
    #[must_use]
    pub fn snapshot(&self) -> HubBudgetSnapshot {
        self.snapshot_at(now_epoch_ms())
    }

    #[must_use]
    pub fn snapshot_at(&self, now_ms: i64) -> HubBudgetSnapshot {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = state.window_start_ms > 0
            && now_ms.saturating_sub(state.window_start_ms) >= AUTOLOOP_WINDOW_MS;
        HubBudgetSnapshot {
            used: if expired { 0 } else { state.used },
            cap: self.cap,
            window_start_ms: if expired { 0 } else { state.window_start_ms },
        }
    }

    /// Acquire a consumption lease under the budget mutex + cross-process
    /// flock. The lease reports whether one dispatch may proceed against
    /// the (possibly just-expired) fixed window; nothing is consumed until
    /// [`BudgetLease::commit_consume`] runs after the caller's transaction
    /// has committed.
    #[must_use]
    pub fn lease(&self) -> BudgetLease<'_> {
        let mut dir_guard = None;
        let mut flock = None;
        let mut lock_failed = false;
        if let Some(hub) = &self.hub {
            match SafePathGuard::open_or_create_dir_no_follow(&hub.join("companion")) {
                Ok(guard) => {
                    match FlockGuard::lock_exclusive_in_guard(&guard, Path::new(BUDGET_LOCK_FILE)) {
                        Ok(holder) => {
                            flock = Some(holder);
                            dir_guard = Some(guard);
                        }
                        Err(_) => {
                            lock_failed = true;
                            dir_guard = Some(guard);
                        }
                    }
                }
                Err(_) => {
                    lock_failed = true;
                }
            }
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // Under cross-process flock, refresh from disk if another instance updated the budget.
        if !lock_failed
            && let Some(guard) = dir_guard.as_ref()
            && let Ok(bytes) = guard.read_regular_limited(BUDGET_FILE, MAX_BUDGET_BYTES)
            && let Ok(parsed) = serde_json::from_slice::<HubBudgetFile>(&bytes)
        {
            state.used = parsed.global_dispatch_used.max(0);
            state.window_start_ms = parsed.window_start_ms;
        }
        let now = now_epoch_ms();
        let (effective_used, effective_window_ms) = if state.window_start_ms <= 0
            || now.saturating_sub(state.window_start_ms) >= AUTOLOOP_WINDOW_MS
        {
            (0, now)
        } else {
            (state.used, state.window_start_ms)
        };
        let allowed = !lock_failed && effective_used < self.cap;
        BudgetLease {
            budget: self,
            state,
            _dir_guard: dir_guard,
            _flock: flock,
            effective_used,
            effective_window_ms,
            cap: self.cap,
            allowed,
        }
    }

    fn persist(&self, used: i64, window_start_ms: i64) -> Result<()> {
        let Some(hub) = &self.hub else {
            return Ok(());
        };
        let payload = HubBudgetFile {
            global_dispatch_used: used,
            global_dispatch_cap: self.cap,
            window_start_ms,
        };
        let bytes = serde_json::to_vec(&payload).map_err(|_| Error::Unavailable)?;
        let guard = SafePathGuard::open_or_create_dir_no_follow(&hub.join("companion"))
            .map_err(|_| Error::Unavailable)?;
        guard
            .atomic_write_0600(BUDGET_FILE, &bytes)
            .map_err(|_| Error::Unavailable)?;
        Ok(())
    }
}

pub struct BudgetLease<'a> {
    budget: &'a HubAutoloopBudget,
    state: MutexGuard<'a, HubBudgetState>,
    _dir_guard: Option<SafePathGuard>,
    _flock: Option<FlockGuard>,
    effective_used: i64,
    effective_window_ms: i64,
    cap: i64,
    allowed: bool,
}

impl BudgetLease<'_> {
    #[must_use]
    pub const fn allowed(&self) -> bool {
        self.allowed
    }

    /// Effective used count after lazy window expiry (pre-consume value).
    #[must_use]
    pub const fn used(&self) -> i64 {
        self.effective_used
    }

    #[must_use]
    pub const fn cap(&self) -> i64 {
        self.cap
    }

    #[must_use]
    pub const fn window_start_ms(&self) -> i64 {
        self.effective_window_ms
    }

    /// Increment and persist after the caller's SQLite transaction has
    /// committed. Persisting happens before the in-memory update, so a
    /// failed write leaves both counters untouched (fail-closed).
    pub fn commit_consume(self) -> Result<()> {
        if !self.allowed {
            return Ok(());
        }
        let used = self.effective_used.saturating_add(1);
        self.budget.persist(used, self.effective_window_ms)?;
        let mut state = self.state;
        state.used = used;
        state.window_start_ms = self.effective_window_ms;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_hub(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "t3-autoloop-budget-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!("autoloop budget test hub {}: {e}", dir.display());
        }
        dir
    }

    fn cleanup(dir: &Path) {
        if let Err(e) = std::fs::remove_dir_all(dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("autoloop budget cleanup {}: {e}", dir.display());
        }
    }

    #[test]
    fn lease_commit_increments_until_cap_and_drop_is_free() -> Result<()> {
        let budget = HubAutoloopBudget::in_memory(2);
        let first = budget.lease();
        assert!(first.allowed());
        assert_eq!(first.used(), 0);
        first.commit_consume()?;
        assert_eq!(budget.snapshot().used, 1);

        // Dropping an uncommitted lease consumes nothing.
        let dropped = budget.lease();
        assert!(dropped.allowed());
        drop(dropped);
        assert_eq!(budget.snapshot().used, 1);

        budget.lease().commit_consume()?;
        assert_eq!(budget.snapshot().used, 2);

        let exhausted = budget.lease();
        assert!(!exhausted.allowed());
        assert_eq!(exhausted.used(), 2);
        assert_eq!(exhausted.cap(), 2);
        // Committing an exhausted lease is a no-op.
        exhausted.commit_consume()?;
        assert_eq!(budget.snapshot().used, 2);
        Ok(())
    }

    #[test]
    fn expired_window_resets_effective_used_on_lease() -> Result<()> {
        let budget = HubAutoloopBudget::in_memory(1);
        budget.lease().commit_consume()?;
        assert_eq!(budget.snapshot().used, 1);
        assert!(!budget.lease().allowed());
        {
            let mut state = budget.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.window_start_ms -= AUTOLOOP_WINDOW_MS + 1;
        }
        // Read-only snapshot MUST immediately reflect expiry as used=0 without any lease/commit.
        let expired_snap = budget.snapshot();
        assert_eq!(expired_snap.used, 0);
        assert_eq!(expired_snap.window_start_ms, 0);
        let lease = budget.lease();
        assert!(lease.allowed());
        assert_eq!(lease.used(), 0);
        lease.commit_consume()?;
        let snap = budget.snapshot();
        assert_eq!(snap.used, 1);
        assert!(snap.window_start_ms > 0);
        Ok(())
    }

    #[test]
    fn cap_zero_blocks_everything() {
        let budget = HubAutoloopBudget::in_memory(0);
        assert!(!budget.lease().allowed());
    }

    #[test]
    fn commits_persist_and_reload_from_hub_file() -> Result<()> {
        let hub = temp_hub("persist");
        {
            let budget = HubAutoloopBudget::load(&hub);
            assert_eq!(budget.snapshot().cap, AUTOLOOP_GLOBAL_DISPATCH_CAP_DEFAULT);
            assert_eq!(budget.snapshot().used, 0);
            budget.lease().commit_consume()?;
            budget.lease().commit_consume()?;
        }
        assert!(hub.join("companion").join(BUDGET_FILE).is_file());
        let reloaded = HubAutoloopBudget::load(&hub);
        let snap = reloaded.snapshot();
        assert_eq!(snap.used, 2);
        assert_eq!(snap.cap, AUTOLOOP_GLOBAL_DISPATCH_CAP_DEFAULT);
        assert!(snap.window_start_ms > 0);
        cleanup(&hub);
        Ok(())
    }

    #[test]
    fn load_missing_hub_is_default_and_creates_nothing() {
        let hub = temp_hub("missing");
        let budget = HubAutoloopBudget::load(&hub);
        assert_eq!(budget.snapshot().used, 0);
        assert_eq!(budget.snapshot().cap, 20);
        assert!(!hub.join("companion").join(BUDGET_FILE).exists());
        cleanup(&hub);
    }

    #[test]
    fn reloaded_expired_file_reports_zero_used_in_readonly_snapshot() -> Result<()> {
        let hub = temp_hub("expired-reload");
        let expired_start = now_epoch_ms() - AUTOLOOP_WINDOW_MS - 5_000;
        let bytes = serde_json::to_vec(&HubBudgetFile {
            global_dispatch_used: 20,
            global_dispatch_cap: 20,
            window_start_ms: expired_start,
        })
        .map_err(|_| Error::Unavailable)?;
        SafePathGuard::open_or_create_dir_no_follow(&hub.join("companion"))
            .map_err(|_| Error::Unavailable)?
            .atomic_write_0600(BUDGET_FILE, &bytes)
            .map_err(|_| Error::Unavailable)?;
        let reloaded = HubAutoloopBudget::load(&hub);
        let snap = reloaded.snapshot();
        assert_eq!(snap.used, 0);
        assert_eq!(snap.cap, 20);
        assert_eq!(snap.window_start_ms, 0);
        cleanup(&hub);
        Ok(())
    }
}
