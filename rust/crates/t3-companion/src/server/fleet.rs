//! Zero-delta FleetScheduler, bounded concurrency semaphore, and short fleet RPCs.
use super::*;
use crate::store::fleet::{FLEET_GLOBAL_PAUSED_KEY, FleetSnapshot, FleetStats, FleetThreadRow};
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
    updated_at_ms: i64,
}

fn persist_fleet_global_paused(hub: &Path, paused: bool, now_ms: i64) -> Result<()> {
    let payload = FleetGlobalState {
        global_paused: paused,
        updated_at_ms: now_ms,
    };
    let bytes = serde_json::to_vec(&payload)?;
    SafePathGuard::open_or_create_dir_no_follow(&hub.join("companion"))?
        .atomic_write_0600(FLEET_GLOBAL_FILE, &bytes)?;
    Ok(())
}

pub(super) fn load_initial_global_paused(hub: &Path) -> bool {
    let comp_dir = hub.join("companion");
    let Ok(comp_guard) = SafePathGuard::open_existing_dir_no_follow(&comp_dir) else {
        return false;
    };
    match comp_guard.read_regular_limited(FLEET_GLOBAL_FILE, MAX_FLEET_GLOBAL_BYTES) {
        Ok(bytes) => {
            if let Ok(val) = serde_json::from_slice::<Value>(&bytes)
                && let Some(paused) = val.get("globalPaused").and_then(Value::as_bool)
            {
                return paused;
            }
        }
        Err(t3_core::T3Error::Io(ref e)) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    let Ok(entries) = fs::read_dir(comp_guard.anchor()) else {
        return false;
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
    }
    latest.is_some_and(|(_, paused)| paused)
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
            if existing
                .as_ref()
                .is_some_and(|r| matches!(r.fleet_state.as_str(), "paused_circuit" | "held_quota"))
            {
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
                    matches!(r.fleet_state.as_str(), "paused_circuit" | "held_quota")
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
            ) {
                return Ok(json!({
                    "ok": false,
                    "code": "REMOTE_READONLY",
                    "error": "Remote fleet is read-only"
                }));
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
                let card = db.resolve_needs_you_card(
                    &scope.project_id,
                    card_id,
                    option_id,
                    resolve_action,
                )?;
                Ok(json!({ "card": card }))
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
                    persist_fleet_global_paused(&self.hub, paused, now_epoch_ms())?;
                    self.set_fleet_paused(paused);
                    let (row, _) = db.set_fleet_mode(
                        &scope.project_id,
                        &canon,
                        &scope.thread_id,
                        autopilot_mode,
                        Some(paused),
                    )?;
                    (row, paused)
                } else {
                    let (row, _) = db.set_fleet_mode(
                        &scope.project_id,
                        &canon,
                        &scope.thread_id,
                        autopilot_mode,
                        None,
                    )?;
                    (row, self.is_fleet_paused())
                };
                Ok(json!({
                    "thread": row,
                    "autopilotMode": row.autopilot_mode,
                    "globalPaused": effective_paused,
                }))
            }
            _ => Err(Error::Invalid),
        }
    }
}
