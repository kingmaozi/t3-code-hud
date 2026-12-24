//! Zero-delta FleetScheduler, bounded concurrency semaphore, and short fleet RPCs.
use super::*;
use crate::{
    store::fleet::{
        CLAIMED_DISPATCH_TIMEOUT_MS, FLEET_AUTH_GENERATION_KEY, FLEET_GLOBAL_PAUSED_KEY,
        FleetSnapshot, FleetStats, FleetThreadRow,
    },
    whip_engine::{GrillOptionSpec, PeriodicSkillInput, WhipEvalInput},
    work_bus::{
        ClaimWorkItemOptions, CompleteWorkItemInput, EnqueueWorkItemInput, WorkBusSnapshot,
        WorkBusStats,
    },
};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs, io,
    sync::{Condvar, PoisonError},
    time::SystemTime,
};
use t3_core::{ProjectBinding, sha256_hex};
use t3_memory::time::now_epoch_ms;
use t3_telemetry::store::open_readonly_sqlite;

pub const DEFAULT_FLEET_CONCURRENCY: usize = 4;
pub const MIN_FLEET_CONCURRENCY: usize = 1;
pub const MAX_FLEET_CONCURRENCY: usize = 6;
pub const FLEET_GLOBAL_FILE: &str = "fleet-global.json";
const MAX_FLEET_GLOBAL_BYTES: u64 = 16 * 1024;

const TEST_ITEM_MARKERS: [&str; 13] = [
    "cargo test",
    "cargo clippy",
    "npm test",
    "pnpm test",
    "yarn test",
    "node --test",
    "pytest",
    "vitest",
    "jest",
    "go test",
    "rust-gate",
    "verify",
    "unit test",
];

type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

pub struct BoundedSemaphore {
    capacity: usize,
    available: Mutex<usize>,
    cv: Condvar,
}

pub struct SemaphorePermit<'a> {
    sem: &'a BoundedSemaphore,
}

impl Default for BoundedSemaphore {
    fn default() -> Self {
        Self::new(DEFAULT_FLEET_CONCURRENCY)
    }
}

impl BoundedSemaphore {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let clamped = capacity.clamp(MIN_FLEET_CONCURRENCY, MAX_FLEET_CONCURRENCY);
        Self {
            capacity: clamped,
            available: Mutex::new(clamped),
            cv: Condvar::new(),
        }
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn available_permits(&self) -> usize {
        *self
            .available
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn active_permits(&self) -> usize {
        self.capacity.saturating_sub(self.available_permits())
    }

    pub fn try_acquire(&self) -> Option<SemaphorePermit<'_>> {
        let mut guard = self
            .available
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *guard > 0 {
            *guard -= 1;
            Some(SemaphorePermit { sem: self })
        } else {
            None
        }
    }

    pub fn acquire(&self, stop: &AtomicBool) -> Option<SemaphorePermit<'_>> {
        let mut guard = self
            .available
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if stop.load(Ordering::Acquire) {
                return None;
            }
            if *guard > 0 {
                *guard -= 1;
                return Some(SemaphorePermit { sem: self });
            }
            let (next_guard, _) = self
                .cv
                .wait_timeout(guard, Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner);
            guard = next_guard;
        }
    }

    pub fn notify_all(&self) {
        self.cv.notify_all();
    }
}

impl Drop for SemaphorePermit<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .sem
            .available
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = (*guard + 1).min(self.sem.capacity);
        drop(guard);
        self.sem.cv.notify_one();
    }
}

#[derive(Default)]
pub struct InflightScopes {
    active: Mutex<HashSet<String>>,
}

pub struct ScopeGuard<'a> {
    scopes: &'a InflightScopes,
    key: String,
}

impl InflightScopes {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn try_enter(&self, scope_key: impl Into<String>) -> Option<ScopeGuard<'_>> {
        let key = scope_key.into();
        let mut guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.insert(key.clone()) {
            Some(ScopeGuard { scopes: self, key })
        } else {
            None
        }
    }

    #[must_use]
    pub fn contains(&self, scope_key: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(scope_key)
    }
}

impl Drop for ScopeGuard<'_> {
    fn drop(&mut self) {
        self.scopes
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key);
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetTickReport {
    pub scanned: usize,
    pub delta_candidates: usize,
    pub skipped_zero_delta: usize,
    pub paused: bool,
}

struct FleetCandidate {
    scope: ScopeKey,
    canon: String,
    root: PathBuf,
    seq: i64,
    watched: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct FleetGlobalState {
    global_paused: bool,
    auth_generation: i64,
    updated_at_ms: i64,
}

fn persist_fleet_global_state(
    hub: &Path,
    paused: bool,
    auth_generation: i64,
    now_ms: i64,
) -> Result<()> {
    let payload = FleetGlobalState {
        global_paused: paused,
        auth_generation: auth_generation.max(1),
        updated_at_ms: now_ms,
    };
    let bytes = serde_json::to_vec(&payload)?;
    SafePathGuard::open_or_create_dir_no_follow(&hub.join("companion"))?
        .atomic_write_0600(FLEET_GLOBAL_FILE, &bytes)?;
    Ok(())
}

pub(super) fn load_initial_global_fleet_state(hub: &Path) -> (bool, i64) {
    let comp_dir = hub.join("companion");
    let Ok(comp_guard) = SafePathGuard::open_existing_dir_no_follow(&comp_dir) else {
        return (false, 1);
    };
    match comp_guard.read_regular_limited(FLEET_GLOBAL_FILE, MAX_FLEET_GLOBAL_BYTES) {
        Ok(bytes) => {
            if let Ok(val) = serde_json::from_slice::<Value>(&bytes)
                && let Some(paused) = val.get("globalPaused").and_then(Value::as_bool)
            {
                let auth_gen = val
                    .get("authGeneration")
                    .and_then(Value::as_i64)
                    .filter(|&g| g >= 1)
                    .unwrap_or(1);
                return (paused, auth_gen);
            }
        }
        Err(t3_core::T3Error::Io(ref e)) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return (false, 1),
    }
    let Ok(entries) = fs::read_dir(comp_guard.anchor()) else {
        return (false, 1);
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .ok()
                .is_some_and(|ft| ft.is_dir() && !ft.is_symlink())
        })
        .map(|entry| entry.path())
        .collect();
    subdirs.sort();

    let mut latest: Option<(i64, bool)> = None;
    let mut max_auth_gen: i64 = 1;
    for subdir in subdirs {
        let db_path = subdir.join("companion.sqlite");
        let Ok(db_meta) = fs::symlink_metadata(&db_path) else {
            continue;
        };
        if !db_meta.file_type().is_file() {
            continue;
        }
        let Ok(Some(conn)) = open_readonly_sqlite(&db_path) else {
            continue;
        };
        let row: Option<(String, i64)> = conn
            .query_row(
                "SELECT value, updated_at_ms FROM companion_fleet_meta WHERE key = ?1",
                [FLEET_GLOBAL_PAUSED_KEY],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        if let Some((val, updated_at_ms)) = row {
            let paused = matches!(val.as_str(), "true" | "1");
            if latest.is_none_or(|(prev_ts, _)| updated_at_ms >= prev_ts) {
                latest = Some((updated_at_ms, paused));
            }
        }
        let gen_raw: Option<String> = conn
            .query_row(
                "SELECT value FROM companion_fleet_meta WHERE key = ?1",
                [FLEET_AUTH_GENERATION_KEY],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(parsed) = gen_raw
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&g| g >= 1)
        {
            max_auth_gen = max_auth_gen.max(parsed);
        }
    }
    (latest.is_some_and(|(_, paused)| paused), max_auth_gen)
}

fn read_projection_test_sig(db: &Connection, thread_id: &str) -> Result<String> {
    let cols = sync::columns(db, "orchestration_v2_projection_turn_items")?;
    let required = [
        "thread_id",
        "type",
        "status",
        "payload_json",
        "ordinal",
        "turn_item_id",
    ];
    if !required.iter().all(|c| cols.contains(*c)) {
        return Ok(String::new());
    }
    let mut stmt = db.prepare(
        "SELECT turn_item_id, type, status, CASE WHEN json_valid(payload_json) THEN substr(
            CASE WHEN json_type(payload_json,'$.title')='text' THEN json_extract(payload_json,'$.title')
                 WHEN json_type(payload_json,'$.toolName')='text' THEN json_extract(payload_json,'$.toolName')
                 WHEN json_type(payload_json,'$.summary')='text' THEN json_extract(payload_json,'$.summary')
                 WHEN json_type(payload_json,'$.command')='text' THEN json_extract(payload_json,'$.command')
            END, 1, 120) END
         FROM orchestration_v2_projection_turn_items
         WHERE thread_id = ?1
         ORDER BY ordinal DESC, turn_item_id DESC
         LIMIT 10",
    )?;
    let mut matched: Vec<(String, String, String, String)> = Vec::new();
    let mut rows = stmt.query([thread_id])?;
    while let Some(row) = rows.next()? {
        let item_id: String = row.get(0)?;
        let item_type: String = row.get(1)?;
        let status: String = row.get(2)?;
        let label = row.get::<_, Option<String>>(3)?.unwrap_or_default();
        let ty_lower = item_type.to_ascii_lowercase();
        let label_lower = label.to_ascii_lowercase();
        if TEST_ITEM_MARKERS
            .iter()
            .any(|m| ty_lower.contains(m) || label_lower.contains(m))
        {
            matched.push((item_id, item_type, status, label));
        }
    }
    if matched.is_empty() {
        Ok(String::new())
    } else {
        let bytes = serde_json::to_vec(&matched).unwrap_or_default();
        Ok(sha256_hex(&bytes))
    }
}

pub struct FleetWorker {
    service: Arc<Service>,
    stop: Option<Arc<AtomicBool>>,
    started_at_unix_secs: i64,
    stamps: Option<(Stamp, Stamp)>,
    semaphore: Arc<BoundedSemaphore>,
    inflight: Arc<InflightScopes>,
    last_diff_hash_computations: usize,
}

impl FleetWorker {
    #[must_use]
    pub fn new(service: Arc<Service>) -> Self {
        Self::with_concurrency(service, DEFAULT_FLEET_CONCURRENCY)
    }

    #[must_use]
    pub fn with_concurrency(service: Arc<Service>, concurrency: usize) -> Self {
        Self {
            service,
            stop: None,
            started_at_unix_secs: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_secs()).ok())
                .unwrap_or_default(),
            stamps: None,
            semaphore: Arc::new(BoundedSemaphore::new(concurrency)),
            inflight: Arc::new(InflightScopes::new()),
            last_diff_hash_computations: 0,
        }
    }

    #[must_use]
    pub fn semaphore(&self) -> &Arc<BoundedSemaphore> {
        &self.semaphore
    }

    #[must_use]
    pub fn inflight(&self) -> &Arc<InflightScopes> {
        &self.inflight
    }

    #[must_use]
    pub const fn last_tick_diff_hash_computations(&self) -> usize {
        self.last_diff_hash_computations
    }

    pub fn reset_stamp(&mut self) {
        self.stamps = None;
    }

    fn effective_stop(&self) -> Arc<AtomicBool> {
        self.stop
            .as_ref()
            .cloned()
            .unwrap_or_else(|| self.service.shutdown_token())
    }

    pub fn run_once(&mut self) -> FleetTickReport {
        match self.run_once_inner() {
            Ok(report) => report,
            Err(e) => {
                eprintln!("companion fleet: {e}");
                FleetTickReport::default()
            }
        }
    }

    fn run_once_inner(&mut self) -> Result<FleetTickReport> {
        self.last_diff_hash_computations = 0;
        let stop = self.effective_stop();
        if stop.load(Ordering::Acquire) {
            return Ok(FleetTickReport::default());
        }
        if self.service.is_fleet_paused() {
            return Ok(FleetTickReport {
                paused: true,
                ..FleetTickReport::default()
            });
        }
        self.sweep_expired_work_bus_leases(&stop)?;
        let Some(path) = self.service.projection_path() else {
            return Ok(FleetTickReport::default());
        };
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        let stamps = (stamp(path), stamp(Path::new(&wal)));
        if stamps.0.is_none() {
            self.stamps = None;
            return Ok(FleetTickReport::default());
        }
        // Tier 1: Zero SQLite/LLM work when projection file (mtime, len) stamps are unchanged.
        if self.stamps == Some(stamps) {
            return Ok(FleetTickReport::default());
        }

        let Some(source) = open_readonly_sqlite(path)? else {
            return Ok(FleetTickReport::default());
        };
        let cfg = lock(&self.service.config)?.clone();
        let snapshot = source.unchecked_transaction()?;
        let mut candidates = self.scan_candidates(&snapshot, &cfg, &stop)?;
        if stop.load(Ordering::Acquire) {
            return Ok(FleetTickReport::default());
        }
        if self.service.is_fleet_paused() {
            return Ok(FleetTickReport {
                paused: true,
                ..FleetTickReport::default()
            });
        }

        // Prioritize watched == 1 ahead of background threads while preserving updated_at DESC.
        candidates.sort_by_key(|c| !c.watched);

        let mut report = FleetTickReport {
            scanned: candidates.len(),
            ..FleetTickReport::default()
        };

        let mut diff_hash_by_root: HashMap<PathBuf, String> = HashMap::new();
        for candidate in candidates {
            if stop.load(Ordering::Acquire) {
                return Ok(report);
            }
            if self.service.is_fleet_paused() {
                report.paused = true;
                return Ok(report);
            }
            let Some(_scope_guard) = self.inflight.try_enter(&candidate.canon) else {
                continue;
            };
            let Some(_permit) = self.semaphore.acquire(&stop) else {
                return Ok(report);
            };

            let diff_hash = if let Some(cached) = diff_hash_by_root.get(&candidate.root) {
                cached.clone()
            } else {
                self.last_diff_hash_computations += 1;
                let computed = workspace::Workspace::local(
                    &candidate.scope,
                    &candidate.root,
                    &self.service.hub,
                    path,
                )
                .map(|w| w.fleet_diff_hash())
                .unwrap_or_default();
                diff_hash_by_root.insert(candidate.root.clone(), computed.clone());
                computed
            };
            let test_sig = read_projection_test_sig(&snapshot, &candidate.scope.thread_id)?;

            let mut slot = None;
            let db = self.service.store(&candidate.scope, &cfg, &mut slot)?;
            // Tier 3: Compare (seq, diff_hash, test_sig) against project store.
            if db.fleet_fingerprint_matches(
                &candidate.canon,
                candidate.seq,
                &diff_hash,
                &test_sig,
            )? {
                report.skipped_zero_delta += 1;
                continue;
            }

            let existing = db.fleet_thread(&candidate.canon)?;
            if existing.as_ref().is_some_and(|r| {
                matches!(
                    r.fleet_state.as_str(),
                    "paused_circuit" | "held_quota" | "done"
                )
            }) {
                continue;
            }

            report.delta_candidates += 1;
            let has_open_cards =
                db.has_open_needs_you_cards(&candidate.scope.project_id, &candidate.canon)?;
            let mut next = existing.unwrap_or_else(|| {
                FleetThreadRow::new(
                    &candidate.scope.project_id,
                    &candidate.canon,
                    &candidate.scope.thread_id,
                )
            });
            next.project_id.clone_from(&candidate.scope.project_id);
            next.thread_id.clone_from(&candidate.scope.thread_id);
            next.last_seq = candidate.seq;
            next.last_diff_hash = diff_hash;
            next.last_test_sig = test_sig;
            next.fleet_state = if has_open_cards {
                "needs_you".to_owned()
            } else if next.autopilot_mode != "off" {
                "cruising".to_owned()
            } else {
                "quiet".to_owned()
            };
            next.updated_at_ms = now_epoch_ms();
            db.upsert_fleet_thread(&next)?;
        }
        snapshot.commit()?;
        self.stamps = Some(stamps);
        Ok(report)
    }

    fn scan_candidates(
        &self,
        db: &Connection,
        cfg: &Settings,
        stop: &AtomicBool,
    ) -> Result<Vec<FleetCandidate>> {
        let mut out = Vec::new();
        let thread_cols = sync::columns(db, "orchestration_v2_projection_threads")?;
        if thread_cols.is_empty() {
            return Ok(out);
        }
        let proj_cols = sync::columns(db, "projection_projects")?;
        if proj_cols.is_empty() {
            return Ok(out);
        }
        let Some(home) = std::env::home_dir() else {
            return Ok(out);
        };
        let home = t3_core::normalize_project_root(&home);

        let mut lookup = db.prepare(
            if proj_cols.iter().any(|c| c.eq_ignore_ascii_case("deleted_at")) {
                "SELECT project_id, workspace_root FROM projection_projects WHERE project_id = ?1 COLLATE NOCASE AND deleted_at IS NULL LIMIT 1"
            } else {
                "SELECT project_id, workspace_root FROM projection_projects WHERE project_id = ?1 COLLATE NOCASE LIMIT 1"
            },
        )?;
        let mut stmt = db.prepare(
            "SELECT thread_id, project_id,
                    CASE WHEN json_type(payload_json,'$.worktreePath') = 'text'
                         THEN json_extract(payload_json,'$.worktreePath') END
             FROM orchestration_v2_projection_threads
             WHERE deleted_at IS NULL AND archived_at IS NULL
               AND updated_at >= strftime('%Y-%m-%dT%H:%M:%S.000Z', min(?1, unixepoch()) - 1800, 'unixepoch')
               AND json_valid(payload_json)
               AND COALESCE(json_extract(payload_json,'$.lineage.relationshipToParent'), '') NOT IN ('subagent', 'sideChat')
             ORDER BY updated_at DESC
             LIMIT 64 OFFSET ?2",
        )?;
        let filter = sync::message_event_filter(&sync::columns(db, "orchestration_events")?);
        let mut latest = db.prepare(&format!(
            "SELECT COALESCE(MAX(sequence), 0) FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1 {filter}"
        ))?;
        let has_messages = !sync::columns(db, "orchestration_v2_projection_messages")?.is_empty();

        let mut offset = 0_i64;
        loop {
            let mut rows = stmt.query([self.started_at_unix_secs, offset])?;
            let mut count = 0_i64;
            while let Some(row) = rows.next()? {
                if stop.load(Ordering::Acquire) {
                    return Ok(out);
                }
                count += 1;
                let id: String = row.get(0)?;
                if cfg.muted_threads.contains(&id) {
                    continue;
                }
                let seq: i64 = latest.query_row([&id], |r| r.get(0))?;
                if seq <= 0 {
                    continue;
                }
                if has_messages {
                    let done = db
                        .query_row(
                            "SELECT role='assistant' AND streaming=0
                             FROM orchestration_v2_projection_messages
                             WHERE thread_id = ?1
                             ORDER BY created_at DESC, message_id DESC
                             LIMIT 1",
                            [&id],
                            |r| r.get::<_, Option<bool>>(0),
                        )
                        .optional()?
                        .flatten();
                    if done != Some(true) {
                        continue;
                    }
                } else {
                    continue;
                }
                if matches!(
                    sync::local_state(db, &id)?,
                    TurnLifecycleState::Running | TurnLifecycleState::WaitingUser
                ) {
                    continue;
                }
                let Some(pid) = row
                    .get::<_, Option<String>>(1)?
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let Some((project, workspace)) = lookup
                    .query_row([pid], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                    })
                    .optional()?
                else {
                    continue;
                };
                let Some(workspace) = workspace.filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                let Some(root) = row
                    .get::<_, Option<String>>(2)?
                    .as_deref()
                    .and_then(|raw| prewarm::validate_direct_dir(raw, &home))
                    .or_else(|| prewarm::validate_direct_dir(&workspace, &home))
                else {
                    continue;
                };
                let Ok(identity) = ProjectBinding::bind(&root).and_then(|b| b.resolve_identity())
                else {
                    continue;
                };
                let Ok(scope) =
                    ScopeKey::new("local", &project, &identity.worktree().worktree_id, &id)
                else {
                    continue;
                };
                let Ok(canon) = scope.canonical() else {
                    continue;
                };

                let mut slot = None;
                let store = self.service.store(&scope, cfg, &mut slot)?;
                let existing = store.fleet_thread(&canon)?;
                if existing.as_ref().is_some_and(|r| {
                    matches!(
                        r.fleet_state.as_str(),
                        "paused_circuit" | "held_quota" | "done"
                    )
                }) {
                    continue;
                }
                let watched = existing.as_ref().is_some_and(|r| r.watched);
                out.push(FleetCandidate {
                    scope,
                    canon,
                    root,
                    seq,
                    watched,
                });
            }
            if count < 64 {
                break;
            }
            offset += count;
        }
        Ok(out)
    }

    pub fn spawn(
        service: Arc<Service>,
        stop: Arc<AtomicBool>,
    ) -> io::Result<thread::JoinHandle<()>> {
        thread::Builder::new()
            .name("companion-fleet".into())
            .spawn(move || {
                let mut worker = Self::new(service);
                worker.stop = Some(Arc::clone(&stop));
                loop {
                    for _ in 0..50 {
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    let _ = worker.run_once();
                }
            })
    }

    fn sweep_expired_work_bus_leases(&self, stop: &AtomicBool) -> Result<()> {
        let comp_dir = self.service.hub.join("companion");
        let Ok(comp_guard) = SafePathGuard::open_existing_dir_no_follow(&comp_dir) else {
            return Ok(());
        };
        let Ok(entries) = fs::read_dir(comp_guard.anchor()) else {
            return Ok(());
        };
        let now_ms = now_epoch_ms();
        let mut policy_opt: Option<Config> = None;

        for entry in entries.flatten() {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let db_path = entry.path().join("companion.sqlite");
            let Ok(meta) = fs::symlink_metadata(&db_path) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            // Read-only pre-probe: zero writes and zero file mutations when no expired lease or stale claimed dispatch exists.
            let Ok(Some(ro)) = open_readonly_sqlite(&db_path) else {
                continue;
            };
            let expired_projects: Vec<String> = match ro.prepare(
                "SELECT DISTINCT project_id
                 FROM companion_work_items
                 WHERE status = 'leased'
                   AND lease_expires_at_ms IS NOT NULL
                   AND lease_expires_at_ms <= ?1",
            ) {
                Ok(mut stmt) => stmt
                    .query_map([now_ms], |r| r.get::<_, String>(0))
                    .ok()
                    .map(|rows| rows.flatten().collect())
                    .unwrap_or_default(),
                Err(_) => continue,
            };
            let cutoff_ms = now_ms.saturating_sub(CLAIMED_DISPATCH_TIMEOUT_MS);
            let stale_dispatch_projects: Vec<String> = match ro.prepare(
                "SELECT DISTINCT project_id
                 FROM companion_fleet_dispatches
                 WHERE status = 'claimed'
                   AND updated_at_ms <= ?1",
            ) {
                Ok(mut stmt) => stmt
                    .query_map([cutoff_ms], |r| r.get::<_, String>(0))
                    .ok()
                    .map(|rows| rows.flatten().collect())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            drop(ro);
            if expired_projects.is_empty() && stale_dispatch_projects.is_empty() {
                continue;
            }
            let policy = match &policy_opt {
                Some(p) => p.clone(),
                None => {
                    let p = lock(&self.service.config)?.policy()?;
                    policy_opt = Some(p.clone());
                    p
                }
            };
            let mut store = Store::open(&db_path, policy)?;
            for pid in expired_projects {
                let _ = work_bus::recover_expired_leases(&mut store, &pid, now_ms)?;
            }
            for pid in stale_dispatch_projects {
                let _ = store.recover_stale_claimed_dispatches(&pid, now_ms)?;
            }
        }
        Ok(())
    }
}

pub fn spawn(service: Arc<Service>, stop: Arc<AtomicBool>) -> io::Result<thread::JoinHandle<()>> {
    FleetWorker::spawn(service, stop)
}

impl Service {
    #[must_use]
    pub fn is_fleet_paused(&self) -> bool {
        self.fleet_paused.load(Ordering::Acquire)
    }

    pub fn set_fleet_paused(&self, paused: bool) {
        self.fleet_paused.store(paused, Ordering::Release);
    }

    #[must_use]
    pub fn fleet_auth_generation(&self) -> i64 {
        self.fleet_auth_generation.load(Ordering::Acquire).max(1)
    }

    pub(super) fn fleet_request(
        &self,
        action: &str,
        p: &Value,
        scope: &ScopeKey,
        cfg: &Settings,
    ) -> Result<Value> {
        if scope.environment_id != "local" || p["remote"] == true {
            if matches!(
                action,
                "companion:fleet:watched"
                    | "companion:fleet:resolveCard"
                    | "companion:fleet:setMode"
                    | "companion:fleet:evaluate"
                    | "companion:fleet:claimDispatch"
                    | "companion:fleet:reportDispatch"
                    | "companion:bus:enqueue"
                    | "companion:bus:claim"
                    | "companion:bus:complete"
            ) {
                return Ok(json!({
                    "ok": false,
                    "code": "REMOTE_READONLY",
                    "error": "Remote fleet is read-only"
                }));
            }
            if action == "companion:bus:list" {
                let snap = WorkBusSnapshot {
                    items: Vec::new(),
                    stats: WorkBusStats::default(),
                };
                return Ok(serde_json::to_value(snap)?);
            }
            let snap = FleetSnapshot {
                global_paused: self.is_fleet_paused(),
                needs_you_count: 0,
                cards: Vec::new(),
                threads: Vec::new(),
                stats: FleetStats::default(),
            };
            return Ok(serde_json::to_value(snap)?);
        }

        let canon = scope.canonical()?;
        let mut slot = None;
        let db = self.store(scope, cfg, &mut slot)?;
        let authoritative_paused = self.is_fleet_paused();
        let _ = db.sync_min_fleet_auth_generation(self.fleet_auth_generation())?;
        if action != "companion:fleet:setMode" {
            db.sync_fleet_global_paused(authoritative_paused)?;
        }

        match action {
            "companion:fleet:snapshot" => {
                let mut snap = db.fleet_snapshot(&scope.project_id)?;
                snap.global_paused = self.is_fleet_paused();
                Ok(serde_json::to_value(snap)?)
            }
            "companion:fleet:watched" => {
                let watched = p["watched"].as_bool().ok_or(Error::Invalid)?;
                let model_tier = p
                    .get("modelTier")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_str().ok_or(Error::Invalid))
                    .transpose()?;
                let row = db.set_fleet_watched(
                    &scope.project_id,
                    &canon,
                    &scope.thread_id,
                    watched,
                    model_tier,
                )?;
                Ok(json!({
                    "thread": row,
                    "watched": row.watched,
                    "modelTier": row.model_tier,
                }))
            }
            "companion:fleet:resolveCard" => {
                let card_id = string(p, "cardId")?;
                let resolve_action = string(p, "action")?;
                let option_id = match p.get("optionId") {
                    None | Some(Value::Null) => "",
                    Some(v) => v.as_str().ok_or(Error::Invalid)?,
                };
                let outcome = db.resolve_needs_you_card_with_effects(
                    &scope.project_id,
                    card_id,
                    option_id,
                    resolve_action,
                    Some(&self.hub),
                )?;
                Ok(json!({
                    "card": outcome.card,
                    "dispatchPermit": outcome.dispatch_permit,
                    "boundary": outcome.boundary,
                }))
            }
            "companion:fleet:setMode" => {
                let autopilot_mode = match (p.get("autopilotMode"), p.get("mode")) {
                    (Some(a), Some(b)) if !a.is_null() && !b.is_null() && a != b => {
                        return Err(Error::Invalid);
                    }
                    (Some(v), _) if !v.is_null() => Some(v.as_str().ok_or(Error::Invalid)?),
                    (_, Some(v)) if !v.is_null() => Some(v.as_str().ok_or(Error::Invalid)?),
                    _ => None,
                };
                let global_paused = p
                    .get("globalPaused")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_bool().ok_or(Error::Invalid))
                    .transpose()?;
                if autopilot_mode.is_none() && global_paused.is_none() {
                    return Err(Error::Invalid);
                }
                if let Some(mode) = autopilot_mode {
                    crate::store::fleet::validate_autopilot_mode(mode)?;
                }
                let (row, effective_paused) = if let Some(paused) = global_paused {
                    let _global_guard = lock(&self.fleet_global_lock)?;
                    let was_paused = self.is_fleet_paused();
                    db.sync_fleet_global_paused(was_paused)?;
                    let next_gen = if paused && !was_paused {
                        let bumped = self
                            .fleet_auth_generation()
                            .max(db.fleet_auth_generation()?)
                            .saturating_add(1);
                        self.fleet_auth_generation.store(bumped, Ordering::Release);
                        bumped
                    } else {
                        self.fleet_auth_generation()
                            .max(db.fleet_auth_generation()?)
                    };
                    persist_fleet_global_state(&self.hub, paused, next_gen, now_epoch_ms())?;
                    self.set_fleet_paused(paused);
                    let (row, _) = db.set_fleet_mode(
                        &scope.project_id,
                        &canon,
                        &scope.thread_id,
                        autopilot_mode,
                        Some(paused),
                    )?;
                    let synced_gen = db.sync_min_fleet_auth_generation(next_gen)?;
                    self.fleet_auth_generation
                        .fetch_max(synced_gen, Ordering::AcqRel);
                    (row, paused)
                } else {
                    let cur_paused = self.is_fleet_paused();
                    db.sync_fleet_global_paused(cur_paused)?;
                    let (row, _) = db.set_fleet_mode(
                        &scope.project_id,
                        &canon,
                        &scope.thread_id,
                        autopilot_mode,
                        None,
                    )?;
                    (row, cur_paused)
                };
                Ok(json!({
                    "thread": row,
                    "autopilotMode": row.autopilot_mode,
                    "globalPaused": effective_paused,
                    "authGeneration": db.fleet_auth_generation()?,
                }))
            }
            "companion:fleet:evaluate" => {
                let stored = db.fleet_thread(&canon)?;
                let watched = match p.get("watched") {
                    Some(v) if !v.is_null() => v.as_bool().ok_or(Error::Invalid)?,
                    _ => stored.as_ref().is_some_and(|r| r.watched),
                };
                let model_tier = match p.get("modelTier") {
                    Some(v) if !v.is_null() => v.as_str().ok_or(Error::Invalid)?.to_owned(),
                    _ => stored
                        .as_ref()
                        .map_or_else(|| "unknown".to_owned(), |r| r.model_tier.clone()),
                };
                let autopilot_mode = match (p.get("autopilotMode"), p.get("mode")) {
                    (Some(a), Some(b)) if !a.is_null() && !b.is_null() && a != b => {
                        return Err(Error::Invalid);
                    }
                    (Some(v), _) if !v.is_null() => v.as_str().ok_or(Error::Invalid)?.to_owned(),
                    (_, Some(v)) if !v.is_null() => v.as_str().ok_or(Error::Invalid)?.to_owned(),
                    _ => stored
                        .as_ref()
                        .map_or_else(|| "bounded".to_owned(), |r| r.autopilot_mode.clone()),
                };
                let seq = match p.get("seq") {
                    Some(v) if !v.is_null() => v.as_i64().ok_or(Error::Invalid)?,
                    _ => stored.as_ref().map_or(0, |r| r.last_seq),
                };
                let diff_hash = match p.get("diffHash") {
                    Some(v) if !v.is_null() => v.as_str().ok_or(Error::Invalid)?.to_owned(),
                    _ => String::new(),
                };
                let test_sig = match p.get("testSig") {
                    Some(v) if !v.is_null() => v.as_str().ok_or(Error::Invalid)?.to_owned(),
                    _ => String::new(),
                };
                let open_gaps_hash = match p.get("openGapsHash") {
                    Some(v) if !v.is_null() => v.as_str().ok_or(Error::Invalid)?.to_owned(),
                    _ => String::new(),
                };
                let plan_pending_steps = match p.get("planPendingSteps") {
                    Some(v) if !v.is_null() => usize::try_from(v.as_u64().ok_or(Error::Invalid)?)
                        .map_err(|_| Error::Invalid)?,
                    _ => 0,
                };
                let has_verified_test_pass = match p.get("hasVerifiedTestPass") {
                    Some(v) if !v.is_null() => v.as_bool().ok_or(Error::Invalid)?,
                    _ => false,
                };
                let quota_remaining_pct = match p.get("quotaRemainingPct") {
                    Some(v) if !v.is_null() => Some(v.as_f64().ok_or(Error::Invalid)?),
                    _ => None,
                };
                let candidate_prompt = match p.get("candidatePrompt") {
                    Some(v) if !v.is_null() => Some(v.as_str().ok_or(Error::Invalid)?.to_owned()),
                    _ => None,
                };
                let work_item_id = match p.get("workItemId") {
                    Some(v) if !v.is_null() => Some(v.as_str().ok_or(Error::Invalid)?.to_owned()),
                    _ => None,
                };
                let grill_commit_delta = match p.get("grillCommitDelta") {
                    Some(v) if !v.is_null() => Some(v.as_i64().ok_or(Error::Invalid)?),
                    _ => None,
                };
                let touches_sensitive_boundary = match p.get("touchesSensitiveBoundary") {
                    Some(v) if !v.is_null() => v.as_bool().ok_or(Error::Invalid)?,
                    _ => false,
                };
                let boost_rework_count = match p.get("boostReworkCount") {
                    Some(v) if !v.is_null() => Some(v.as_i64().ok_or(Error::Invalid)?),
                    _ => None,
                };
                let has_bloat_signal = match p.get("hasBloatSignal") {
                    Some(v) if !v.is_null() => v.as_bool().ok_or(Error::Invalid)?,
                    _ => false,
                };

                let eval_input = WhipEvalInput {
                    project_id: scope.project_id.clone(),
                    scope_key: canon.clone(),
                    thread_id: scope.thread_id.clone(),
                    watched,
                    model_tier,
                    autopilot_mode,
                    seq,
                    diff_hash,
                    test_sig,
                    open_gaps_hash,
                    plan_pending_steps,
                    has_verified_test_pass,
                    quota_remaining_pct,
                    candidate_prompt,
                    work_item_id,
                    grill_commit_delta,
                    touches_sensitive_boundary,
                    boost_rework_count,
                    has_bloat_signal,
                };
                let decision = whip_engine::evaluate_whip_step_with_pause(
                    db,
                    &eval_input,
                    Some(authoritative_paused),
                )?;

                let wants_periodic = p
                    .get("evaluatePeriodic")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || grill_commit_delta.is_some()
                    || touches_sensitive_boundary
                    || boost_rework_count.is_some()
                    || has_bloat_signal;
                let periodic = if wants_periodic {
                    let has_delta = !matches!(
                        decision,
                        whip_engine::WhipDecision::SkippedZeroDelta
                            | whip_engine::WhipDecision::SkippedPaused
                    );
                    let grill_options = match p.get("grillOptions") {
                        Some(v) if !v.is_null() => {
                            serde_json::from_value::<Vec<GrillOptionSpec>>(v.clone())?
                        }
                        _ => Vec::new(),
                    };
                    let open_boundary_gap_count = match p.get("openBoundaryGapCount") {
                        Some(v) if !v.is_null() => Some(
                            usize::try_from(v.as_u64().ok_or(Error::Invalid)?)
                                .map_err(|_| Error::Invalid)?,
                        ),
                        _ => None,
                    };
                    let grill_topic = p
                        .get("grillTopic")
                        .filter(|v| !v.is_null())
                        .map(|v| v.as_str().ok_or(Error::Invalid).map(str::to_owned))
                        .transpose()?;
                    let boost_target = p
                        .get("boostTarget")
                        .filter(|v| !v.is_null())
                        .map(|v| v.as_str().ok_or(Error::Invalid).map(str::to_owned))
                        .transpose()?;
                    let dedupe_tag = p
                        .get("dedupeTag")
                        .filter(|v| !v.is_null())
                        .map(|v| v.as_str().ok_or(Error::Invalid).map(str::to_owned))
                        .transpose()?;
                    Some(whip_engine::evaluate_periodic_skills_with_pause(
                        db,
                        &PeriodicSkillInput {
                            scope: scope.clone(),
                            has_delta,
                            grill_commit_delta: grill_commit_delta.unwrap_or(0),
                            touches_sensitive_boundary,
                            open_boundary_gap_count,
                            grill_topic,
                            grill_options,
                            boost_rework_count: boost_rework_count.unwrap_or(0),
                            has_bloat_signal,
                            boost_target,
                            dedupe_tag,
                        },
                        Some(authoritative_paused),
                    )?)
                } else {
                    None
                };

                let permit = decision.permit().cloned();
                let kind = decision.kind_str();
                let thread = db.fleet_thread(&canon)?;
                Ok(json!({
                    "kind": kind,
                    "decision": decision,
                    "permit": permit,
                    "thread": thread,
                    "periodic": periodic,
                }))
            }
            "companion:fleet:claimDispatch" => {
                let attempt_id = p
                    .get("attemptId")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_str().ok_or(Error::Invalid))
                    .transpose()?;
                let expected_auth_gen = p
                    .get("authGeneration")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_i64().ok_or(Error::Invalid))
                    .transpose()?;
                let project_wide = match p.get("projectWide") {
                    None | Some(Value::Null) => false,
                    Some(v) => v.as_bool().ok_or(Error::Invalid)?,
                };
                let claimed = db.claim_fleet_dispatch_with_options(
                    &scope.project_id,
                    &canon,
                    attempt_id,
                    expected_auth_gen,
                    Some(authoritative_paused),
                    project_wide,
                )?;
                let auth_gen = db.fleet_auth_generation()?;
                Ok(json!({
                    "claimed": claimed.is_some(),
                    "permit": claimed,
                    "authGeneration": auth_gen,
                }))
            }
            "companion:fleet:reportDispatch" => {
                let attempt_id = string(p, "attemptId")?;
                let status = string(p, "status")?;
                let ws_sequence = p
                    .get("wsSequence")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_i64().ok_or(Error::Invalid))
                    .transpose()?;
                let error_text = p
                    .get("errorText")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_str().ok_or(Error::Invalid))
                    .transpose()?;
                let permit = db.report_fleet_dispatch(
                    &scope.project_id,
                    &canon,
                    attempt_id,
                    status,
                    ws_sequence,
                    error_text,
                )?;
                let thread = db.fleet_thread(&permit.scope_key)?;
                Ok(json!({
                    "permit": permit,
                    "thread": thread,
                }))
            }
            "companion:bus:list" => {
                let limit = match p.get("limit") {
                    None | Some(Value::Null) => 100,
                    Some(v) => usize::try_from(v.as_u64().ok_or(Error::Invalid)?)
                        .map_err(|_| Error::Invalid)?,
                };
                let snap = work_bus::list_work_items(db, &scope.project_id, limit)?;
                Ok(serde_json::to_value(snap)?)
            }
            "companion:bus:enqueue" => {
                let kind = string(p, "kind")?.to_owned();
                let dedupe_key = string(p, "dedupeKey")?.to_owned();
                let priority = match p.get("priority") {
                    None | Some(Value::Null) => 50,
                    Some(v) => v.as_i64().ok_or(Error::Invalid)?,
                };
                let hop_depth = match p.get("hopDepth") {
                    None | Some(Value::Null) => 0,
                    Some(v) => v.as_i64().ok_or(Error::Invalid)?,
                };
                let payload = match p.get("payload") {
                    None | Some(Value::Null) => json!({}),
                    Some(v) if v.is_object() => v.clone(),
                    Some(_) => return Err(Error::Invalid),
                };
                let item = work_bus::enqueue_work_item(
                    db,
                    scope,
                    EnqueueWorkItemInput {
                        kind,
                        dedupe_key,
                        priority,
                        hop_depth,
                        payload,
                    },
                )?;
                Ok(json!({ "item": item }))
            }
            "companion:bus:claim" => {
                let lease_ms = p
                    .get("leaseMs")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_i64().ok_or(Error::Invalid))
                    .transpose()?;
                let kinds_vec: Option<Vec<String>> = match p.get("kinds") {
                    None | Some(Value::Null) => None,
                    Some(v) => {
                        let arr = v.as_array().ok_or(Error::Invalid)?;
                        let mut ks = Vec::with_capacity(arr.len());
                        for elem in arr {
                            ks.push(elem.as_str().ok_or(Error::Invalid)?.to_owned());
                        }
                        Some(ks)
                    }
                };
                let allow_self = match p.get("allowSelf") {
                    None | Some(Value::Null) => false,
                    Some(v) => v.as_bool().ok_or(Error::Invalid)?,
                };
                let queue_dispatch = match p.get("queueDispatch") {
                    None | Some(Value::Null) => true,
                    Some(v) => v.as_bool().ok_or(Error::Invalid)?,
                };
                let claimed = work_bus::claim_next_work_item_with_options(
                    db,
                    scope,
                    ClaimWorkItemOptions {
                        lease_ms,
                        kinds: kinds_vec.as_deref(),
                        allow_self,
                        queue_dispatch,
                        external_paused: authoritative_paused,
                        authoritative_paused: Some(authoritative_paused),
                    },
                )?;
                Ok(json!({
                    "claimed": claimed.is_some(),
                    "item": claimed.as_ref().map(|(item, _)| item),
                    "permit": claimed.as_ref().and_then(|(_, permit)| permit.as_ref()),
                }))
            }
            "companion:bus:complete" => {
                let work_item_id = match p.get("workItemId").or_else(|| p.get("id")) {
                    Some(v) => v.as_str().ok_or(Error::Invalid)?.to_owned(),
                    None => return Err(Error::Invalid),
                };
                let outcome = string(p, "outcome")?.to_owned();
                let result = match p.get("result") {
                    None | Some(Value::Null) => json!({}),
                    Some(v) if v.is_object() => v.clone(),
                    Some(_) => return Err(Error::Invalid),
                };
                let item = work_bus::complete_work_item(
                    db,
                    scope,
                    CompleteWorkItemInput {
                        work_item_id,
                        outcome,
                        result,
                    },
                )?;
                Ok(json!({ "item": item }))
            }
            _ => Err(Error::Invalid),
        }
    }
}
