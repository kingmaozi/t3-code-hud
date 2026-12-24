//! Zero-delta FleetScheduler, bounded concurrency semaphore, and short fleet RPCs.
use super::*;
use crate::{
    stall_detector::{StallInput, StallReport, detect_stall_with_raw_spinning},
    store::fleet::{
        AutoloopBudget, CLAIMED_DISPATCH_TIMEOUT_MS, FLEET_AUTH_GENERATION_KEY,
        FLEET_GLOBAL_PAUSED_KEY, FleetSnapshot, FleetStats, FleetThreadRow,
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
    pub stall_written: usize,
    pub codegraph_checked: bool,
}

struct FleetCandidate {
    scope: ScopeKey,
    canon: String,
    root: PathBuf,
    seq: i64,
    watched: bool,
}

/// Per-candidate stall/inspection inputs captured before the lifecycle
/// upsert consumes the existing thread row.
struct StallProbe<'a> {
    idle_stall_count: i64,
    diff_changed: bool,
    test_changed: bool,
    mode: Option<&'a str>,
}

fn parse_canon_scope(canon: &str) -> Option<ScopeKey> {
    let parts: Vec<String> = serde_json::from_str(canon).ok()?;
    if parts.len() != 4 {
        return None;
    }
    Some(ScopeKey {
        environment_id: parts[0].clone(),
        project_id: parts[1].clone(),
        worktree_id: parts[2].clone(),
        thread_id: parts[3].clone(),
    })
}

/// Sanitize a stall report's free-text field through the scope vault before
/// it is persisted, so secrets/custom words never reach `companion.sqlite`.
fn sanitize_stall_report(db: &mut Store, scope: &ScopeKey, report: &mut StallReport) {
    let raw = report.spinning_on.clone();
    report.spinning_on = match db.session(scope) {
        Ok(session) => sanitize_stall_text(session, &raw),
        Err(_) => stall_text_fallback(&raw),
    };
}

/// Outbound defense-in-depth: re-sanitize a thread row's `spinning_on`
/// through its own scope vault before any fleet RPC returns it, covering
/// legacy rows written before write-path sanitization existed.
fn sanitize_thread_row_spinning(db: &mut Store, row: &mut FleetThreadRow) {
    if row.spinning_on.is_empty() {
        return;
    }
    let raw = row.spinning_on.clone();
    row.spinning_on = match parse_canon_scope(&row.scope_key) {
        Some(scope) => match db.session(&scope) {
            Ok(session) => sanitize_stall_text(session, &raw),
            Err(_) => stall_text_fallback(&raw),
        },
        None => "[redacted]".to_owned(),
    };
}

/// Server-side dispatch permission for `companion:fleet:evaluate`. Derived
/// solely from the effective autopilot mode; any client-supplied
/// `allowDispatch` value is ignored, so `bounded` can never dispatch.
fn server_allow_dispatch(autopilot_mode: &str) -> bool {
    matches!(autopilot_mode, "red_hunter" | "blue_solver")
}

/// Vault directory resolution mirroring `memory::configured_vault`
/// (env override, else `<hub>/memory`); the file is never created here.
fn autoloop_vault_dir(hub: &Path) -> PathBuf {
    ["T3_MEMORY_VAULT_DIR", "T3_HUB_MEMORY_DIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| hub.join("memory"))
}

/// Read-only autoloop inspection for one project root. Returns
/// `(codegraph_cycles, open_blocker_defects)`; `None` means "unknown"
/// (unindexed graph, missing vault, or any read error) and must clear the
/// stored signal rather than masquerade as a healthy zero. Neither branch
/// writes: CodeGraph uses the offline read-only opener (never
/// `open_or_sync`), and the vault is opened strictly read-only only when its
/// `index.sqlite` already exists.
fn autoloop_inspection(hub: &Path, root: &Path) -> (Option<i64>, Option<i64>) {
    let identity = ProjectBinding::bind(root).and_then(|b| b.resolve_identity());
    let codegraph_cycles = identity.as_ref().ok().and_then(|identity| {
        let graph = t3_codegraph::CodeGraph::open_readonly_offline(hub, identity)
            .ok()
            .flatten()?;
        let status = graph.status().ok()?;
        i64::try_from(status.cycle_count).ok()
    });
    let open_blocker_defects = identity.as_ref().ok().and_then(|identity| {
        let vault_dir = autoloop_vault_dir(hub);
        let index = vault_dir.join("index.sqlite");
        if !index.is_file() || index.is_symlink() {
            return None;
        }
        let vault = t3_memory::MemoryVault::open_readonly_offline(&vault_dir).ok()?;
        let defects = vault.list_defects_with_identity(identity, false).ok()?;
        i64::try_from(defects.iter().filter(|d| d.release_blocker).count()).ok()
    });
    (codegraph_cycles, open_blocker_defects)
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

    /// Zero-LLM stall projection for one candidate: fetch live turn items
    /// through the lightweight per-scope reader (never the heavyweight
    /// git-aware `context()`), run the pure detector, and persist only the
    /// stall columns. Runs under the caller's semaphore permit + inflight
    /// scope guard, at most once per candidate per tick. Returns whether a
    /// thread row was updated.
    fn write_candidate_stall(
        &self,
        db: &mut Store,
        candidate: &FleetCandidate,
        projection_path: &Path,
        idle_stall_count: i64,
        diff_changed: bool,
        test_changed: bool,
    ) -> Result<bool> {
        let live = workspace::Workspace::local(
            &candidate.scope,
            &candidate.root,
            &self.service.hub,
            projection_path,
        )
        .and_then(|ws| ws.live_activity());
        let recent_items: &[crate::workspace::LiveTurnItem] = live
            .as_ref()
            .map_or(&[], |activity| activity.recent_items.as_slice());
        let (mut report, raw_spinning) = detect_stall_with_raw_spinning(&StallInput {
            scope_key: &candidate.canon,
            seq: candidate.seq,
            diff_changed,
            test_changed,
            idle_stall_count,
            recent_items,
        });
        // Sanitize the full untruncated label BEFORE 64-char truncation so
        // credentials or custom words straddling char 64 never evade SessionVault.
        report.spinning_on = raw_spinning;
        sanitize_stall_report(db, &candidate.scope, &mut report);
        db.write_stall_report(&candidate.canon, &report, now_epoch_ms())
    }

    /// Run the read-only CodeGraph/Vault inspection at most once per
    /// (project, root) per tick and persist the per-project signals.
    fn inspect_autoloop_once(
        &self,
        db: &mut Store,
        inspected: &mut HashSet<(String, PathBuf)>,
        project_id: &str,
        root: &Path,
    ) -> Result<bool> {
        if !inspected.insert((project_id.to_owned(), root.to_path_buf())) {
            return Ok(false);
        }
        let (codegraph_cycles, open_blocker_defects) = autoloop_inspection(&self.service.hub, root);
        db.record_autoloop_signals(
            project_id,
            codegraph_cycles,
            open_blocker_defects,
            now_epoch_ms(),
        )?;
        Ok(true)
    }

    /// Combined per-candidate projection: stall write plus the once-per-tick
    /// autoloop inspection for mode-enabled candidates.
    fn project_stall_and_inspect(
        &self,
        db: &mut Store,
        candidate: &FleetCandidate,
        projection_path: &Path,
        probe: StallProbe<'_>,
        inspected: &mut HashSet<(String, PathBuf)>,
        report: &mut FleetTickReport,
    ) -> Result<()> {
        if self.write_candidate_stall(
            db,
            candidate,
            projection_path,
            probe.idle_stall_count,
            probe.diff_changed,
            probe.test_changed,
        )? {
            report.stall_written += 1;
        }
        if probe.mode.is_some_and(|mode| mode != "off")
            && self.inspect_autoloop_once(
                db,
                inspected,
                &candidate.scope.project_id,
                &candidate.root,
            )?
        {
            report.codegraph_checked = true;
        }
        Ok(())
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
        let mut inspected_autoloop: HashSet<(String, PathBuf)> = HashSet::new();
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

            let mut slot = None;
            let db = self.service.store(&candidate.scope, &cfg, &mut slot)?;
            // Terminal rows (paused_circuit/held_quota/done) skip all git
            // diff and lifecycle projection, but still refresh the read-only
            // stall mirror and may trigger the project autoloop inspection.
            let preexisting = db.fleet_thread(&candidate.canon)?;
            if preexisting.as_ref().is_some_and(|r| {
                matches!(
                    r.fleet_state.as_str(),
                    "paused_circuit" | "held_quota" | "done"
                )
            }) {
                let probe = StallProbe {
                    idle_stall_count: preexisting.as_ref().map_or(0, |r| r.idle_stall_count),
                    diff_changed: false,
                    test_changed: false,
                    mode: preexisting.as_ref().map(|r| r.autopilot_mode.as_str()),
                };
                self.project_stall_and_inspect(
                    db,
                    &candidate,
                    path,
                    probe,
                    &mut inspected_autoloop,
                    &mut report,
                )?;
                continue;
            }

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

            // Tier 3: Compare (seq, diff_hash, test_sig) against project store.
            if db.fleet_fingerprint_matches(
                &candidate.canon,
                candidate.seq,
                &diff_hash,
                &test_sig,
            )? {
                report.skipped_zero_delta += 1;
                // Tier-3 unchanged: still refresh the read-only stall
                // projection (idle counter mirrored, never incremented).
                let existing = db.fleet_thread(&candidate.canon)?;
                let idle_stall_count = existing.as_ref().map_or(0, |r| r.idle_stall_count);
                let candidate_mode = existing.as_ref().map(|r| r.autopilot_mode.clone());
                self.project_stall_and_inspect(
                    db,
                    &candidate,
                    path,
                    StallProbe {
                        idle_stall_count,
                        diff_changed: false,
                        test_changed: false,
                        mode: candidate_mode.as_deref(),
                    },
                    &mut inspected_autoloop,
                    &mut report,
                )?;
                continue;
            }

            // Atomically project lifecycle delta inside a single BEGIN IMMEDIATE
            // transaction: if a concurrent evaluate/resolveCard moved this thread
            // into paused_circuit / held_quota / done while `fleet_diff_hash()`
            // was running, `project_worker_delta_if_non_terminal` returns `None`
            // without overwriting the terminal state, and we fall through to the
            // read-only stall mirror only.
            let projected = db.project_worker_delta_if_non_terminal(
                &candidate.scope.project_id,
                &candidate.canon,
                &candidate.scope.thread_id,
                candidate.seq,
                &diff_hash,
                &test_sig,
                now_epoch_ms(),
            )?;
            let (idle_stall_count, diff_changed, test_changed, candidate_mode) =
                if let Some((next, dc, tc)) = projected {
                    report.delta_candidates += 1;
                    (next.idle_stall_count, dc, tc, Some(next.autopilot_mode))
                } else {
                    let current = db.fleet_thread(&candidate.canon)?;
                    (
                        current.as_ref().map_or(0, |r| r.idle_stall_count),
                        false,
                        false,
                        current.map(|r| r.autopilot_mode),
                    )
                };
            // Stall projection after the lifecycle upsert so the full-row
            // write cannot clobber fresh stall columns with stale values.
            self.project_stall_and_inspect(
                db,
                &candidate,
                path,
                StallProbe {
                    idle_stall_count,
                    diff_changed,
                    test_changed,
                    mode: candidate_mode.as_deref(),
                },
                &mut inspected_autoloop,
                &mut report,
            )?;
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
                // Terminal rows stay candidates: the tick loop refreshes
                // their read-only stall projection (and may run the project
                // autoloop inspection) without git-diff/whip work.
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
            let hub_budget = self.autoloop_budget.snapshot();
            let snap = FleetSnapshot {
                global_paused: self.is_fleet_paused(),
                needs_you_count: 0,
                cards: Vec::new(),
                threads: Vec::new(),
                stats: FleetStats::default(),
                autoloop: AutoloopBudget {
                    global_dispatch_used: hub_budget.used,
                    global_dispatch_cap: hub_budget.cap,
                    window_start_ms: hub_budget.window_start_ms,
                    open_blocker_defects: None,
                    codegraph_cycles: None,
                },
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
                let hub_budget = self.autoloop_budget.snapshot();
                snap.autoloop.global_dispatch_used = hub_budget.used;
                snap.autoloop.global_dispatch_cap = hub_budget.cap;
                snap.autoloop.window_start_ms = hub_budget.window_start_ms;
                for thread in &mut snap.threads {
                    sanitize_thread_row_spinning(db, thread);
                }
                Ok(serde_json::to_value(snap)?)
            }
            "companion:fleet:watched" => {
                let watched = p["watched"].as_bool().ok_or(Error::Invalid)?;
                let model_tier = p
                    .get("modelTier")
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_str().ok_or(Error::Invalid))
                    .transpose()?;
                let mut row = db.set_fleet_watched(
                    &scope.project_id,
                    &canon,
                    &scope.thread_id,
                    watched,
                    model_tier,
                )?;
                sanitize_thread_row_spinning(db, &mut row);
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
                let (mut row, effective_paused) = if let Some(paused) = global_paused {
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
                sanitize_thread_row_spinning(db, &mut row);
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

                // Server-enforced dispatch permission: derived from the
                // effective mode only; a client-supplied `allowDispatch`
                // (even forged `true` in bounded mode) is never read.
                let allow_dispatch = server_allow_dispatch(&autopilot_mode);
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
                    allow_dispatch,
                };
                let decision = whip_engine::evaluate_whip_step_with_pause(
                    db,
                    &eval_input,
                    Some(authoritative_paused),
                    Some(self.autoloop_budget.as_ref()),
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
                let mut thread = db.fleet_thread(&canon)?;
                if let Some(thread_row) = thread.as_mut() {
                    sanitize_thread_row_spinning(db, thread_row);
                }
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
                let mut thread = db.fleet_thread(&permit.scope_key)?;
                if let Some(thread_row) = thread.as_mut() {
                    sanitize_thread_row_spinning(db, thread_row);
                }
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
                        autoloop_budget: Some(Arc::clone(&self.autoloop_budget)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn server_allow_dispatch_ignores_client_forgery_by_construction() {
        // The evaluate handler never reads `allowDispatch` from the payload;
        // permission derives only from the effective mode resolved there.
        assert!(!server_allow_dispatch("bounded"));
        assert!(!server_allow_dispatch("off"));
        assert!(!server_allow_dispatch(""));
        assert!(server_allow_dispatch("red_hunter"));
        assert!(server_allow_dispatch("blue_solver"));
    }

    #[test]
    fn tick_report_serializes_stall_fields_camel_case() {
        let report = FleetTickReport {
            scanned: 2,
            delta_candidates: 1,
            skipped_zero_delta: 1,
            paused: false,
            stall_written: 2,
            codegraph_checked: true,
        };
        let value = serde_json::to_value(report).unwrap_or(serde_json::Value::Null);
        assert_eq!(value["stallWritten"], 2);
        assert_eq!(value["codegraphChecked"], true);
        assert_eq!(value["skippedZeroDelta"], 1);
    }

    #[test]
    fn stall_write_path_sanitizes_spinning_on_before_persistence() -> Result<()> {
        use crate::redact::Word;
        let masked_term = "proj-internal-codename-7742";
        let cfg = Config {
            words: vec![Word {
                text: masked_term.to_owned(),
                any_case: false,
                whole_word: false,
            }],
            ..Config::default()
        };
        let scope = ScopeKey::new("local", "proj-a", "wt-1", "thread-1")?;
        let canon = scope.canonical()?;
        let mut db = Store::in_memory(cfg)?;
        db.upsert_fleet_thread(&FleetThreadRow::new("proj-a", &canon, "thread-1"))?;
        let mut report = StallReport {
            repeat_tool_count: 5,
            repeat_error_count: 0,
            zero_diff_turns: 0,
            spinning_on: format!("run {masked_term} retries"),
            severity: crate::StallSeverity::Stuck,
            suggested_action: "switch_approach".to_owned(),
        };
        sanitize_stall_report(&mut db, &scope, &mut report);
        assert!(
            !report.spinning_on.contains(masked_term),
            "{}",
            report.spinning_on
        );
        assert!(db.write_stall_report(&canon, &report, 7)?);
        let row = db.fleet_thread(&canon)?.ok_or(Error::Invalid)?;
        assert!(
            !row.spinning_on.contains(masked_term),
            "{}",
            row.spinning_on
        );
        // Outbound defense: even a legacy plaintext row is masked on read.
        let mut legacy = row;
        legacy.spinning_on = format!("run {masked_term} retries");
        sanitize_thread_row_spinning(&mut db, &mut legacy);
        assert!(
            !legacy.spinning_on.contains(masked_term),
            "{}",
            legacy.spinning_on
        );

        // Cross-64-char boundary: a label whose sensitive token straddles char 64
        // MUST be redacted BEFORE 64-char truncation so the leading fragment never leaks.
        let prefix = "x".repeat(56);
        let long_mask_label = format!("{prefix}{masked_term}_tail_extra");
        let items = vec![crate::workspace::LiveTurnItem {
            item_type: "command".to_owned(),
            status: "completed".to_owned(),
            label: long_mask_label,
        }];
        let (mut cross_report, raw_spinning) = detect_stall_with_raw_spinning(&StallInput {
            scope_key: &canon,
            seq: 1,
            diff_changed: false,
            test_changed: false,
            idle_stall_count: 0,
            recent_items: &items,
        });
        cross_report.spinning_on = raw_spinning;
        sanitize_stall_report(&mut db, &scope, &mut cross_report);
        assert!(
            !cross_report.spinning_on.contains("proj-internal"),
            "cross-64 masked fragment leaked: {}",
            cross_report.spinning_on
        );
        assert!(cross_report.spinning_on.chars().count() <= 64);

        // Same cross-64-char boundary with an Action::Block regex rule.
        let block_cfg = Config {
            rules: vec![crate::redact::Rule::Regex {
                pattern: "RESTRICTED_BOUNDARY_\\S+_END".to_owned(),
                action: crate::redact::Action::Block,
            }],
            ..Config::default()
        };
        let mut block_db = Store::in_memory(block_cfg)?;
        let long_block_label = format!("{prefix}RESTRICTED_BOUNDARY_9912_END");
        let block_items = vec![crate::workspace::LiveTurnItem {
            item_type: "command".to_owned(),
            status: "completed".to_owned(),
            label: long_block_label,
        }];
        let (mut block_report, block_raw) = detect_stall_with_raw_spinning(&StallInput {
            scope_key: &canon,
            seq: 2,
            diff_changed: false,
            test_changed: false,
            idle_stall_count: 0,
            recent_items: &block_items,
        });
        block_report.spinning_on = block_raw;
        sanitize_stall_report(&mut block_db, &scope, &mut block_report);
        assert_eq!(block_report.spinning_on, "[redacted]");
        Ok(())
    }

    #[test]
    fn inspection_is_unknown_none_without_index_or_vault_and_creates_nothing() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir().join(format!(
            "t3-phase2-inspect-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let hub = base.join("hub");
        let root = base.join("project");
        if let Err(e) = std::fs::create_dir_all(&root) {
            eprintln!("phase2 inspect test root {}: {e}", root.display());
        }
        if let Err(e) = std::fs::create_dir_all(&hub) {
            eprintln!("phase2 inspect test hub {}: {e}", hub.display());
        }
        let (cycles, defects) = autoloop_inspection(&hub, &root);
        assert_eq!(cycles, None);
        assert_eq!(defects, None);
        assert!(!hub.join("codegraph").exists());
        assert!(!hub.join("memory").exists());
        if let Err(e) = std::fs::remove_dir_all(&base)
            && e.kind() != io::ErrorKind::NotFound
        {
            eprintln!("phase2 inspect cleanup {}: {e}", base.display());
        }
    }
}
