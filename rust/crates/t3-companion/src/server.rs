//! One bounded JSON line per connection. A scope has its own serial executor;
//! cancellation replaces the generation without acquiring the executor lock.
use crate::{
    config::{Settings, builtin_model_presets},
    protocol::{Analysis, AnalyzeMode},
    runner::{CompanionRunner, route},
    *,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use store::v3::{Session, card};
use t3_core::SafePathGuard;
mod analysis;
pub mod fleet;
mod handoff;
mod pass_b;
pub mod prewarm;
pub(crate) mod prompt_enrich;
mod socket;
pub(crate) mod tab_predict;
pub mod wiki_worker;
use handoff::ProjectState;
pub use prompt_enrich::prompt_enrich_schema;
use socket::{admit_peer, current_euid as socket_current_euid};
pub use socket::{bind, socket_dir};
pub use tab_predict::tab_schema;

pub(crate) fn current_euid() -> libc::uid_t {
    socket_current_euid()
}

fn lock<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    m.lock().map_err(|_| Error::Unavailable)
}
fn string<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p[k].as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or(Error::Invalid)
}
/// Deterministic stall projection for `companion:thread:state`: assembled
/// from the fleet thread row for this exact scope (never another scope's),
/// or `null` when no fleet row exists. Only the free-text `spinningOn`
/// field passes through the vault sanitizer; protocol enums (`severity`,
/// `suggestedAction`) are emitted verbatim so a custom block word can never
/// rewrite them or fail the whole state response with REDACTION_BLOCKED.
fn stall_value_for(db: &mut Store, scope: &ScopeKey) -> Result<Value> {
    let canon = scope.canonical()?;
    let Some(row) = db.fleet_thread(&canon)? else {
        return Ok(Value::Null);
    };
    let spinning_on = match db.session(scope) {
        Ok(session) => sanitize_stall_text(session, &row.spinning_on),
        Err(_) => stall_text_fallback(&row.spinning_on),
    };
    Ok(json!({
        "repeatToolCount": row.repeat_tool_count,
        "repeatErrorCount": row.repeat_error_count,
        "zeroDiffTurns": row.zero_diff_turns,
        "spinningOn": spinning_on,
        "severity": StallSeverity::from_stored(&row.stall_severity).as_str(),
        "suggestedAction": row.suggested_action,
    }))
}
const SUMMARY_CACHE_TTL: Duration = Duration::from_secs(3);
const MAX_IPC_LINE_BYTES: usize = 4 * 1024 * 1024;
const IPC_IO_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HISTORY_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_REMOTE_PREWARM_QUEUE: usize = 64;
const MAX_DISMISSED_TAB_ENTRIES: usize = 256;
const MAX_REMOTE_PREWARM_WAIT: Duration = Duration::from_millis(100);

fn restore_turn_field(turn: &mut Value, field: &str, vault: &SessionVault) -> bool {
    let next = turn[field]
        .as_str()
        .filter(|s| s.contains("{{"))
        .and_then(|s| {
            let restored = vault.restore_for_ui(s);
            (restored != s).then_some(restored)
        });
    if let Some(restored) = next {
        turn[field] = Value::String(restored);
        true
    } else {
        false
    }
}

struct CachedWorkspaceSummary {
    root: PathBuf,
    state_path: PathBuf,
    stamp: workspace::SummaryCacheStamp,
    cached_at: Instant,
    summary: Value,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum SupervisionLevel {
    #[default]
    Off = 0,
    L1 = 1,
    L2 = 2,
}

impl SupervisionLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::L1 => "l1",
            Self::L2 => "l2",
        }
    }
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::L1,
            2 => Self::L2,
            _ => Self::Off,
        }
    }
    fn parse_active(v: &Value) -> Result<Self> {
        match v.as_str() {
            Some("l1") => Ok(Self::L1),
            Some("l2") => Ok(Self::L2),
            _ => Err(Error::Invalid),
        }
    }
}

fn parse_supervise_params(p: &Value) -> Result<(Option<SupervisionLevel>, bool)> {
    let level = p
        .get("level")
        .map(SupervisionLevel::parse_active)
        .transpose()?;
    let auto = p
        .get("auto")
        .map(|v| v.as_bool().ok_or(Error::Invalid))
        .transpose()?
        .unwrap_or(false);
    Ok((level, auto))
}

#[derive(Default)]
struct ThreadState {
    store: Option<Store>,
    supervision_level: SupervisionLevel,
    report: Value,
    lifecycle: sync::Lifecycle,
    cached_summary: Option<CachedWorkspaceSummary>,
}

impl ThreadState {
    pub(super) fn supervising(&self) -> bool {
        self.supervision_level != SupervisionLevel::Off
    }
    pub(super) fn l2_authorized(&self) -> bool {
        self.supervision_level == SupervisionLevel::L2
    }
}

/// Defense-in-depth sanitizer for the free-text stall projection
/// (`spinning_on`): strip control characters, then run the scope vault.
/// Blocked (or any vault) errors degrade to `"[redacted]"` — this helper
/// never propagates an error and never leaks plaintext, so callers can use
/// it on both the write path and every outbound RPC path. Output is capped
/// at 64 characters on a char boundary.
fn sanitize_stall_text(session: &mut SessionVault, raw: &str) -> String {
    let stripped: String = raw.chars().filter(|c| !c.is_control()).collect();
    match session.clean(stripped.trim()) {
        Ok(clean) => clean.chars().take(64).collect(),
        Err(_) => "[redacted]".to_owned(),
    }
}

fn stall_text_fallback(raw: &str) -> String {
    let stripped: String = raw.chars().filter(|c| !c.is_control()).collect();
    if stripped.trim().is_empty() {
        String::new()
    } else {
        "[redacted]".to_owned()
    }
}

fn sanitize_text_field(vault: &mut SessionVault, raw: &str, restore_biz: bool) -> Result<String> {
    match vault.clean(raw) {
        Ok(cleaned) => Ok(if restore_biz {
            vault.restore_for_ui(&cleaned)
        } else {
            cleaned
        }),
        Err(Error::Blocked) => Ok("[redacted]".to_owned()),
        Err(e) => Err(e),
    }
}

fn sanitize_working_state(
    working: &Value,
    vault: &mut SessionVault,
    restore_biz: bool,
) -> Result<Value> {
    let mut out = serde_json::Map::new();
    for field in [
        "goal",
        "decisions",
        "constraints",
        "openQuestion",
        "nextStep",
    ] {
        let raw = working
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default();
        let cleaned = sanitize_text_field(vault, raw, restore_biz)?;
        out.insert(field.to_owned(), Value::String(cleaned));
    }
    Ok(Value::Object(out))
}

fn sanitize_locked_constraints(
    locked: &Value,
    vault: &mut SessionVault,
    restore_biz: bool,
) -> Result<Value> {
    let Some(items) = locked.as_array() else {
        return Ok(Value::Array(Vec::new()));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let mut next = obj.clone();
        if let Some(raw_text) = obj.get("text").and_then(Value::as_str) {
            let cleaned = sanitize_text_field(vault, raw_text, restore_biz)?;
            next.insert("text".to_owned(), Value::String(cleaned));
        }
        out.push(Value::Object(next));
    }
    Ok(Value::Array(out))
}
#[derive(Default)]
struct Queue {
    state: Mutex<ThreadState>,
    supervision_level: AtomicU8,
    generation: Mutex<Arc<AtomicBool>>,
    active: Mutex<Option<(Arc<AtomicBool>, bool)>>,
    tab_inflight: Mutex<Option<(i64, Arc<AtomicBool>)>>,
}
impl Queue {
    fn level(&self) -> SupervisionLevel {
        SupervisionLevel::from_u8(self.supervision_level.load(Ordering::Acquire))
    }
    fn sync_level(&self, state: &ThreadState) {
        self.supervision_level
            .store(state.supervision_level as u8, Ordering::Release);
    }
    fn set_level(&self, state: &mut ThreadState, level: SupervisionLevel) {
        state.supervision_level = level;
        self.sync_level(state);
    }
    fn begin(&self, automatic: bool) -> Result<Arc<AtomicBool>> {
        let mut active = lock(&self.active)?;
        if let Some((previous, auto)) = active.as_ref()
            && !previous.load(Ordering::Acquire)
        {
            if automatic || !auto {
                return Err(Error::Unavailable);
            }
            previous.store(true, Ordering::Release);
        }
        let token = Arc::new(AtomicBool::new(false));
        *active = Some((token.clone(), automatic));
        Ok(token)
    }
    fn cancel_active(&self, auto_only: bool) -> Result<()> {
        if let Some((token, auto)) = lock(&self.active)?.as_ref()
            && (!auto_only || *auto)
        {
            token.store(true, Ordering::Release);
        }
        Ok(())
    }
    fn cancel(&self) -> Result<()> {
        self.cancel_active(false)?;
        let mut generation = lock(&self.generation)?;
        generation.store(true, Ordering::Release);
        *generation = Arc::default();
        Ok(())
    }
    fn begin_tab(&self, seq: i64) -> Result<Option<Arc<AtomicBool>>> {
        let mut slot = lock(&self.tab_inflight)?;
        if let Some((existing_seq, existing_token)) = slot.as_ref()
            && !existing_token.load(Ordering::Acquire)
        {
            if *existing_seq >= seq {
                return Ok(None);
            }
            existing_token.store(true, Ordering::Release);
        }
        let token = Arc::new(AtomicBool::new(false));
        *slot = Some((seq, token.clone()));
        Ok(Some(token))
    }
    fn finish_tab(&self, token: &Arc<AtomicBool>) {
        if let Ok(mut slot) = self.tab_inflight.lock()
            && slot.as_ref().is_some_and(|(_, t)| Arc::ptr_eq(t, token))
        {
            *slot = None;
        }
    }
    fn cancel_tab(&self) -> Result<()> {
        if let Some((_, token)) = lock(&self.tab_inflight)?.take() {
            token.store(true, Ordering::Release);
        }
        Ok(())
    }
    fn cancel_tab_if_older(&self, seq: i64) -> Result<()> {
        let mut slot = lock(&self.tab_inflight)?;
        if slot
            .as_ref()
            .is_some_and(|(inflight_seq, _)| *inflight_seq < seq)
            && let Some((_, token)) = slot.take()
        {
            token.store(true, Ordering::Release);
        }
        Ok(())
    }
    fn cancel_tab_if_at_or_older(&self, seq: i64) -> Result<()> {
        let mut slot = lock(&self.tab_inflight)?;
        if slot
            .as_ref()
            .is_some_and(|(inflight_seq, _)| *inflight_seq <= seq)
            && let Some((_, token)) = slot.take()
        {
            token.store(true, Ordering::Release);
        }
        Ok(())
    }
}
pub struct Service {
    state_path: std::sync::OnceLock<PathBuf>,
    shutdown: Mutex<Arc<AtomicBool>>,
    wiki_inflight: Mutex<std::collections::HashSet<String>>,
    wiki_fail: Mutex<HashMap<(String, String), u8>>,
    hub: PathBuf,
    config: Mutex<Settings>,
    runner: Arc<dyn CompanionRunner>,
    queues: Mutex<HashMap<ScopeKey, Arc<Queue>>>,
    advisor: Arc<dyn advisor::AdvisorRunner>,
    pub(crate) scout_fetcher: Arc<dyn github_scout::ScoutFetcher>,
    projects: Mutex<HashMap<String, Arc<Mutex<ProjectState>>>>,
    advisor_status: Mutex<Option<(Instant, bool)>>,
    tab_policy_epoch: AtomicU64,
    remote_prewarm: (
        Mutex<std::collections::VecDeque<(ScopeKey, i64)>>,
        std::sync::Condvar,
    ),
    dismissed_tab: Mutex<HashMap<ScopeKey, i64>>,
    connect_mirror: Arc<connect_mirror::MirrorQueue>,
    fleet_paused: Arc<AtomicBool>,
    fleet_auth_generation: Arc<AtomicI64>,
    fleet_global_lock: Mutex<()>,
    autoloop_budget: Arc<HubAutoloopBudget>,
    passb_previews: Mutex<HashMap<String, pass_b::PassBPreview>>,
}
impl Service {
    pub fn new(hub: &Path, runner: Arc<dyn CompanionRunner>) -> Result<Self> {
        Self::with_advisor(hub, runner, Arc::new(advisor::GeminiCliAdvisor::default()))
    }
    pub fn with_advisor(
        hub: &Path,
        runner: Arc<dyn CompanionRunner>,
        advisor: Arc<dyn advisor::AdvisorRunner>,
    ) -> Result<Self> {
        Self::with_advisor_scout(
            hub,
            runner,
            advisor,
            Arc::new(github_scout::GhCliScoutFetcher),
        )
    }
    pub fn with_scout(
        hub: &Path,
        runner: Arc<dyn CompanionRunner>,
        scout: Arc<dyn github_scout::ScoutFetcher>,
    ) -> Result<Self> {
        Self::with_advisor_scout(
            hub,
            runner,
            Arc::new(advisor::GeminiCliAdvisor::default()),
            scout,
        )
    }
    pub fn with_advisor_scout(
        hub: &Path,
        runner: Arc<dyn CompanionRunner>,
        advisor: Arc<dyn advisor::AdvisorRunner>,
        scout: Arc<dyn github_scout::ScoutFetcher>,
    ) -> Result<Self> {
        let config = Settings::load(hub)?;
        if let Ok(policy) = config.policy() {
            let _ = SessionVault::new(policy);
        }
        if config.backend == config::Backend::ClaudeCode {
            let _ = route(&config);
        }
        let (initial_fleet_paused, initial_auth_generation) =
            fleet::load_initial_global_fleet_state(hub);
        Ok(Self {
            state_path: Default::default(),
            shutdown: Mutex::default(),
            wiki_inflight: Mutex::default(),
            wiki_fail: Mutex::default(),
            hub: hub.into(),
            config: Mutex::new(config),
            runner,
            advisor,
            scout_fetcher: scout,
            projects: Mutex::default(),
            advisor_status: Mutex::default(),
            queues: Mutex::default(),
            tab_policy_epoch: AtomicU64::new(0),
            remote_prewarm: Default::default(),
            dismissed_tab: Mutex::default(),
            connect_mirror: Default::default(),
            fleet_paused: Arc::new(AtomicBool::new(initial_fleet_paused)),
            fleet_auth_generation: Arc::new(AtomicI64::new(initial_auth_generation)),
            fleet_global_lock: Mutex::default(),
            autoloop_budget: Arc::new(HubAutoloopBudget::load(hub)),
            passb_previews: Mutex::default(),
        })
    }
    pub fn wait_for_connect_mirrors(&self) {
        self.connect_mirror.wait_idle();
    }
    pub(super) fn queue_connect_mirror_with_cfg(
        &self,
        scope: &ScopeKey,
        cfg: &Settings,
        root: Option<&Path>,
        state_path: Option<&Path>,
    ) {
        let _ = self.queue_connect_mirror_inner(scope, cfg, root, state_path, false);
    }
    fn queue_connect_mirror_inner(
        &self,
        scope: &ScopeKey,
        cfg: &Settings,
        root: Option<&Path>,
        state_path: Option<&Path>,
        sweep_project_threads: bool,
    ) -> Option<PathBuf> {
        if scope.environment_id != "local" {
            return None;
        }
        let shutdown = self.shutdown_token();
        if shutdown.load(Ordering::Acquire) {
            return None;
        }
        let mut effective_state = state_path
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| self.state_path.get().cloned());
        let resolved_root = if let Some(r) = root.filter(|p| !p.as_os_str().is_empty()) {
            if effective_state.is_none() {
                effective_state = self
                    .connect_mirror
                    .lookup_known_state_for_root(&scope.project_id, r)
                    .or_else(|| {
                        connect_mirror::persisted_lookup_state_for_root(
                            &self.hub,
                            &scope.project_id,
                            r,
                        )
                    });
            }
            Some(r.to_path_buf())
        } else if let Some((known_root, known_state)) = self.connect_mirror.lookup_known_root(scope)
        {
            if effective_state.is_none() {
                effective_state = known_state;
            }
            Some(known_root)
        } else if let Some((persisted_root, persisted_state)) =
            connect_mirror::persisted_lookup_root(&self.hub, scope)
        {
            if effective_state.is_none() {
                effective_state = persisted_state;
            }
            Some(persisted_root)
        } else {
            connect_mirror::resolve_root_from_state(scope, effective_state.as_deref())
        };
        let project_root = resolved_root?;
        let policy = cfg.policy().ok()?;
        self.connect_mirror.enqueue(
            project_root.clone(),
            scope.clone(),
            connect_mirror::MirrorJob {
                hub: self.hub.clone(),
                policy,
                state_path: effective_state,
                sweep_project_threads,
                shutdown,
            },
        );
        Some(project_root)
    }
    fn queue_connect_mirror_project_siblings(
        &self,
        scope: &ScopeKey,
        cfg: &Settings,
        already_swept_root: Option<&Path>,
    ) {
        if scope.environment_id != "local" {
            return;
        }
        let swept_key = already_swept_root
            .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.to_path_buf()));
        let mut by_root: HashMap<PathBuf, (ScopeKey, PathBuf, Option<PathBuf>)> = HashMap::new();
        for (sib_scope, sib_root, sib_state) in self
            .connect_mirror
            .known_project_siblings(&scope.project_id)
            .into_iter()
            .chain(connect_mirror::persisted_project_siblings(
                &self.hub,
                &scope.project_id,
            ))
        {
            let norm = std::fs::canonicalize(&sib_root).unwrap_or_else(|_| sib_root.clone());
            if swept_key.as_ref().is_some_and(|s| *s == norm) {
                continue;
            }
            match by_root.get_mut(&norm) {
                Some((_, _, existing_state)) if existing_state.is_none() => {
                    *existing_state = sib_state;
                }
                Some(_) => {}
                None => {
                    by_root.insert(norm, (sib_scope, sib_root, sib_state));
                }
            }
        }
        for (sib_scope, sib_root, sib_state) in by_root.into_values() {
            let _ = self.queue_connect_mirror_inner(
                &sib_scope,
                cfg,
                Some(&sib_root),
                sib_state.as_deref(),
                true,
            );
        }
    }
    fn queue_connect_mirror_all_known(&self, cfg: &Settings) {
        let mut by_proj_root: HashMap<(String, PathBuf), (ScopeKey, PathBuf, Option<PathBuf>)> =
            HashMap::new();
        for (known_scope, known_root, known_state) in self
            .connect_mirror
            .all_known_local()
            .into_iter()
            .chain(connect_mirror::persisted_all_local(&self.hub))
        {
            let norm = std::fs::canonicalize(&known_root).unwrap_or_else(|_| known_root.clone());
            let key = (known_scope.project_id.clone(), norm);
            match by_proj_root.get_mut(&key) {
                Some((_, _, existing_state)) if existing_state.is_none() => {
                    *existing_state = known_state;
                }
                Some(_) => {}
                None => {
                    by_proj_root.insert(key, (known_scope, known_root, known_state));
                }
            }
        }
        for (known_scope, known_root, known_state) in by_proj_root.into_values() {
            let _ = self.queue_connect_mirror_inner(
                &known_scope,
                cfg,
                Some(&known_root),
                known_state.as_deref(),
                true,
            );
        }
    }
    pub fn set_shutdown(&self, stop: Arc<AtomicBool>) {
        if let Ok(mut guard) = self.shutdown.lock() {
            *guard = stop;
        }
        self.remote_prewarm.1.notify_all();
    }
    pub(crate) fn shutdown_token(&self) -> Arc<AtomicBool> {
        self.shutdown
            .lock()
            .map(|g| Arc::clone(&g))
            .unwrap_or_default()
    }
    pub(super) fn enqueue_remote_prewarm(&self, scope: ScopeKey, seq: i64) {
        let (queue_lock, cv) = &self.remote_prewarm;
        if let Ok(mut q) = queue_lock.lock() {
            if let Some(entry) = q.iter_mut().find(|(s, _)| *s == scope) {
                entry.1 = seq;
            } else {
                while q.len() >= MAX_REMOTE_PREWARM_QUEUE {
                    q.pop_front();
                }
                q.push_back((scope, seq));
            }
            cv.notify_one();
        }
    }
    pub(super) fn remove_remote_prewarm(&self, scope: &ScopeKey) {
        if let Ok(mut q) = self.remote_prewarm.0.lock() {
            q.retain(|(s, _)| s != scope);
        }
    }
    pub(super) fn drain_remote_prewarm(&self) -> Vec<(ScopeKey, i64)> {
        if let Ok(mut q) = self.remote_prewarm.0.lock() {
            q.drain(..).collect()
        } else {
            Vec::new()
        }
    }
    pub(super) fn wait_remote_prewarm(&self, timeout: Duration) -> bool {
        let capped = timeout.min(MAX_REMOTE_PREWARM_WAIT);
        let (queue_lock, cv) = &self.remote_prewarm;
        let Ok(guard) = queue_lock.lock() else {
            return false;
        };
        if !guard.is_empty() {
            return true;
        }
        if self.shutdown_token().load(Ordering::Acquire) {
            return false;
        }
        cv.wait_timeout(guard, capped)
            .is_ok_and(|(g, _)| !g.is_empty())
    }
    fn record_tab_dismissed(&self, scope: ScopeKey, seq: i64) {
        if seq <= 0 {
            return;
        }
        if let Ok(mut map) = self.dismissed_tab.lock() {
            if !map.contains_key(&scope)
                && map.len() >= MAX_DISMISSED_TAB_ENTRIES
                && let Some(victim) = map.iter().min_by_key(|(_, s)| **s).map(|(k, _)| k.clone())
            {
                map.remove(&victim);
            }
            let slot = map.entry(scope).or_insert(seq);
            *slot = (*slot).max(seq);
        }
    }
    pub(super) fn is_tab_dismissed(&self, scope: &ScopeKey, seq: i64) -> bool {
        self.dismissed_tab
            .lock()
            .ok()
            .and_then(|map| map.get(scope).copied())
            .is_some_and(|dismissed_seq| dismissed_seq >= seq)
    }
    fn queue_for_scope(&self, scope: &ScopeKey) -> Result<Arc<Queue>> {
        let mut queues = lock(&self.queues)?;
        if queues.len() >= 64 && !queues.contains_key(scope) {
            if let Some(key) = queues
                .iter()
                .find(|(_, v)| {
                    Arc::strong_count(v) == 1 && v.state.try_lock().is_ok_and(|s| !s.supervising())
                })
                .map(|(k, _)| k.clone())
            {
                queues.remove(&key);
            } else {
                return Err(Error::Unavailable);
            }
        }
        Ok(queues.entry(scope.clone()).or_default().clone())
    }
    fn clear(&self) -> Result<()> {
        self.tab_policy_epoch.fetch_add(1, Ordering::SeqCst);
        let mut queues = lock(&self.queues)?;
        for q in queues.values() {
            q.cancel()?;
            q.cancel_tab()?;
        }
        for project in lock(&self.projects)?.values() {
            lock(project)?.cancel_advisor(None);
        }
        queues.clear();
        drop(queues);
        lock(&self.remote_prewarm.0)?.clear();
        self.remote_prewarm.1.notify_all();
        lock(&self.dismissed_tab)?.clear();
        lock(&self.passb_previews)?.clear();
        self.connect_mirror.clear_pending();
        Ok(())
    }
    pub fn dispatch(&self, action: &str, p: &Value) -> Value {
        match self.handle(action, p) {
            Ok(mut v) => {
                if v.get("ok").is_none() {
                    v["ok"] = true.into();
                }
                v
            }
            Err(e) => {
                json!({"ok":false,"code":match e{Error::Blocked=>"REDACTION_BLOCKED",Error::NotFound=>"NOT_FOUND",Error::AdvisorNeedsInteraction=>"ADVISOR_NEEDS_INTERACTION",Error::Deadline=>"DEADLINE_EXCEEDED",Error::ConstraintOverflow=>"SIZE_LIMIT_EXCEEDED",Error::CasConflict=>"REVISION_CONFLICT",Error::Invalid|Error::SocketPathTooLong{..}|Error::Rule|Error::Json(_)=>"INVALID_PARAMS",Error::CliNotFound(_)=>"CLI_NOT_FOUND",_=>"COMPANION_UNAVAILABLE"},"error":e.to_string()})
            }
        }
    }
    fn handle(&self, action: &str, p: &Value) -> Result<Value> {
        let mut settings = lock(&self.config)?;
        match action {
            "companion:advisor:status" => {
                let cfg = settings.advisor.clone();
                drop(settings);
                let status = self.advisor.status();
                *lock(&self.advisor_status)? = Some((Instant::now(), status.available));
                return Ok(
                    json!({"available":status.available,"enabled":cfg.enabled,"autoEscalate":cfg.auto_escalate,"reason":status.reason}),
                );
            }
            "companion:models:list" => return Ok(json!({"models":builtin_model_presets()})),
            "companion:status" => {
                let available_backends = crate::runner::detect_available_backends();
                return Ok(
                    json!({"protocolVersion":3,"schemaVersion":3,"botSkills":prompts_v3::bot_skills_catalog_json(),"features":{"privateWiki":true,"privateMemory":true,"grill":true,"executionPermit":true,"promptEnrich":true,"fleet":true,"whipEngine":true,"workBus":true,"wikiGraph":true},"pid":std::process::id(),"backend":settings.backend,"availableBackends":available_backends,"modelId":settings.model_id,"route":route(&settings)?,"memoryEnabled":p["memoryEnabled"]==true}),
                );
            }
            "companion:config:get" => return Ok(json!({"config":*settings})),
            "companion:config:set" => {
                let mut merged = serde_json::to_value(&*settings)?;
                for (key, value) in p["config"].as_object().ok_or(Error::Invalid)? {
                    if matches!(
                        key.as_str(),
                        "redaction" | "supervision" | "advisor" | "botSkills"
                    ) {
                        for (field, v) in value.as_object().ok_or(Error::Invalid)? {
                            merged[key][field] = v.clone();
                        }
                    } else {
                        merged[key] = value.clone();
                    }
                }
                let next: Settings = serde_json::from_value(merged)?;
                next.save(&self.hub)?;
                let policy = settings.redaction != next.redaction;
                let security = policy
                    || (!settings.block_api_key_fallback && next.block_api_key_fallback)
                    || (!settings.enforce_contributor_off && next.enforce_contributor_off);
                let l2_disabled = settings.supervision.l2_auto_send_experimental
                    && !next.supervision.l2_auto_send_experimental;
                let muted_changed = next.muted_threads != settings.muted_threads;
                if security || muted_changed {
                    self.tab_policy_epoch.fetch_add(1, Ordering::SeqCst);
                }
                for (scope, q) in lock(&self.queues)?.iter() {
                    let newly_muted = !settings.muted_threads.contains(&scope.thread_id)
                        && next.muted_threads.contains(&scope.thread_id);
                    if security {
                        q.cancel()?;
                        q.cancel_tab()?;
                    } else if l2_disabled
                        || next.supervision.max_rounds < settings.supervision.max_rounds
                        || newly_muted
                    {
                        q.cancel_active(true)?;
                        if muted_changed {
                            q.cancel_tab()?;
                        }
                    } else if muted_changed {
                        q.cancel_tab()?;
                    }
                    if policy || l2_disabled {
                        let mut guard = lock(&q.state)?;
                        if policy {
                            guard.cached_summary = None;
                            if let Some(db) = guard.store.as_mut() {
                                db.reconfigure(next.policy()?);
                            }
                        }
                        if l2_disabled && guard.supervision_level == SupervisionLevel::L2 {
                            let db = self.store(scope, &next, &mut guard.store)?;
                            db.advance_authorization(scope, next.supervision.max_rounds)?;
                            q.set_level(&mut guard, SupervisionLevel::L1);
                        }
                    }
                }
                if security
                    || (settings.advisor.enabled && !next.advisor.enabled)
                    || (settings.advisor.auto_escalate && !next.advisor.auto_escalate)
                {
                    for project in lock(&self.projects)?.values() {
                        lock(project)?.cancel_advisor(None);
                    }
                }
                if security {
                    lock(&self.passb_previews)?.clear();
                    if let Ok(mut q) = self.remote_prewarm.0.lock() {
                        q.clear();
                    }
                } else if muted_changed && let Ok(mut q) = self.remote_prewarm.0.lock() {
                    q.retain(|(s, _)| !next.muted_threads.contains(&s.thread_id));
                }
                *settings = next;
                let res = json!({"config":*settings});
                let refresh_cfg = policy.then(|| settings.clone());
                drop(settings);
                if let Some(ref cfg) = refresh_cfg {
                    self.queue_connect_mirror_all_known(cfg);
                }
                return Ok(res);
            }
            "companion:redaction:test" => {
                return Ok(
                    json!({"outcome":SessionVault::new(settings.policy()?)?.redact(string(p,"text")?)}),
                );
            }
            _ => {}
        }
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
        ) && p["remote"] == true
        {
            return Ok(json!({
                "ok": false,
                "code": "REMOTE_READONLY",
                "error": "Remote fleet is read-only"
            }));
        }
        let expanded;
        let p = if (action.starts_with("companion:wiki:")
            || action.starts_with("companion:dream:")
            || action.starts_with("companion:memory:")
            || action.starts_with("companion:fleet:")
            || action.starts_with("companion:bus:"))
            && p["scope"].is_object()
        {
            expanded = wiki::expand_scope(p)?;
            &expanded
        } else {
            p
        };
        let scope = ScopeKey::new(
            string(p, "environmentId")?,
            string(p, "projectId")?,
            string(p, "worktreeId")?,
            string(p, "threadId")?,
        )?;
        if scope.environment_id != "local"
            && (action.starts_with("companion:brief:") || action == "companion:advisor:run")
        {
            return Err(Error::Invalid);
        }
        if scope.environment_id == "local"
            && self.state_path.get().is_none()
            && let Some(path) = p["statePath"]
                .as_str()
                .map(Path::new)
                .filter(|p| p.is_file())
        {
            self.state_path.get_or_init(|| path.to_owned());
        }
        if matches!(
            action,
            "companion:fleet:snapshot"
                | "companion:fleet:watched"
                | "companion:fleet:resolveCard"
                | "companion:fleet:setMode"
                | "companion:fleet:evaluate"
                | "companion:fleet:claimDispatch"
                | "companion:fleet:reportDispatch"
                | "companion:bus:list"
                | "companion:bus:enqueue"
                | "companion:bus:claim"
                | "companion:bus:complete"
        ) {
            let cfg = settings.clone();
            drop(settings);
            return self.fleet_request(action, p, &scope, &cfg);
        }
        if matches!(
            action,
            "companion:dream:status"
                | "companion:dream:toggle"
                | "companion:dream:run"
                | "companion:dream:conflicts"
                | "companion:dream:resolve"
                | "companion:dream:passBPreview"
                | "companion:dream:passBApply"
                | "companion:memory:migrateCompanion"
                | "companion:memory:promoteRule"
                | "companion:memory:reconcile"
        ) {
            let pre_policy_epoch = self.tab_policy_epoch.load(Ordering::SeqCst);
            let preview_cancel = if action == "companion:dream:passBPreview" {
                let queue = self.queue_for_scope(&scope)?;
                let cancel = lock(&queue.generation)?.clone();
                if cancel.load(Ordering::Acquire) {
                    return Ok(json!({"ok":false,"code":"CANCELLED"}));
                }
                Some(cancel)
            } else {
                None
            };
            let cfg = settings.clone();
            drop(settings);
            return self.dream_request(action, p, &scope, &cfg, pre_policy_epoch, preview_cancel);
        }
        if matches!(
            action,
            "companion:wiki:get"
                | "companion:wiki:dismissAlert"
                | "companion:wiki:compile"
                | "companion:wiki:boundarySet"
        ) {
            let cfg = settings.clone();
            drop(settings);
            if action == "companion:wiki:compile" {
                let queue = self.queue_for_scope(&scope)?;
                let cancel = lock(&queue.generation)?.clone();
                if cancel.load(Ordering::Acquire) {
                    return Ok(json!({"ok":false,"code":"CANCELLED"}));
                }
                let res = self.wiki_request(action, p, &scope, &cfg, &cancel);
                return if cancel.load(Ordering::Acquire) {
                    Ok(json!({"ok":false,"code":"CANCELLED"}))
                } else {
                    res
                };
            }
            let idle_cancel = Arc::new(AtomicBool::new(false));
            return self.wiki_request(action, p, &scope, &cfg, &idle_cancel);
        }
        let queue = self.queue_for_scope(&scope)?;
        if action == "companion:supervise:stop" {
            let (stop_level, _) = parse_supervise_params(p)?;
            if !(stop_level == Some(SupervisionLevel::L1) && queue.level() == SupervisionLevel::L2)
            {
                queue.cancel_active(true)?;
                if let Some(project) = lock(&self.projects)?.get(&scope.project_id) {
                    lock(project)?.cancel_advisor(Some(&scope));
                }
            }
        } else if action == "companion:cancel" {
            queue.cancel()?;
            if let Some(project) = lock(&self.projects)?.get(&scope.project_id) {
                lock(project)?.cancel_advisor(Some(&scope));
            }
            return Ok(json!({"cancelled":true}));
        }
        let cfg = settings.clone();
        if action == "companion:tab:predict" {
            let start_policy_epoch = self.tab_policy_epoch.load(Ordering::SeqCst);
            drop(settings);
            return self.predict_tab(p, &scope, cfg, &queue, start_policy_epoch);
        }
        if action == "companion:advisor:run" {
            // Register before releasing settings so clear/cancel cannot miss a launch.
            let run = handoff::AdvisorRun::start(self.project(&scope)?, &scope)?;
            drop(settings);
            let response = run.advise(self, &queue, &scope, &cfg, p);
            return if run.cancelled() {
                Ok(json!({"ok":false,"code":"CANCELLED"}))
            } else {
                response
            };
        }
        if matches!(action, "companion:analyze" | "companion:rewrite") {
            let is_enrich = action == "companion:rewrite"
                && p.get("mode").and_then(Value::as_str) == Some("enrich");
            let auto = if is_enrich {
                false
            } else {
                p.get("automatic")
                    .map(|v| v.as_bool().ok_or(Error::Invalid))
                    .transpose()?
                    .unwrap_or(false)
            };
            let token = queue.begin(auto)?;
            drop(settings);
            let result = if is_enrich {
                prompt_enrich::run_prompt_enrich(self, p, &scope, cfg, &queue, &token)
            } else {
                self.analyze(action, p, &scope, cfg, &queue, &token)
            };
            let mut active = lock(&queue.active)?;
            if active.as_ref().is_some_and(|(t, _)| Arc::ptr_eq(t, &token)) {
                *active = None;
            }
            return if token.load(Ordering::Acquire) {
                Ok(json!({"ok":false,"code":"CANCELLED"}))
            } else {
                result
            };
        }
        if action == "companion:chat:clear" {
            self.remove_remote_prewarm(&scope);
            queue.cancel_active(false)?;
            queue.cancel_tab()?;
        }
        let cancel = lock(&queue.generation)?.clone();
        drop(settings);
        let mut state = lock(&queue.state)?;
        let cancelled = || Ok(json!({"ok":false,"code":"CANCELLED"}));
        if cancel.load(Ordering::Acquire) {
            return cancelled();
        }
        let mut response = self.scoped(action, p, &scope, &cfg, &mut state, &cancel);
        if let Some(seq) = state.report["sequence"].as_i64().filter(|&s| s > 0) {
            queue.cancel_tab_if_older(seq)?;
        }
        let current_seq = state.report["sequence"]
            .as_i64()
            .filter(|&s| s > 0)
            .or_else(|| {
                let db = state.store.as_ref()?;
                let key = scope.canonical().ok()?;
                db.db
                    .query_row(
                        "SELECT sequence FROM sync_cursors WHERE scope_key=?",
                        [key],
                        |r| r.get::<_, i64>(0),
                    )
                    .ok()
                    .filter(|&s| s > 0)
            });
        if action == "companion:chat:clear" && response.is_ok() {
            queue.cancel_tab()?;
            self.remove_remote_prewarm(&scope);
        } else if action == "companion:session:apply"
            && p["op"] == "dismissTabSuggestion"
            && response.is_ok()
        {
            queue.cancel_tab()?;
            self.remove_remote_prewarm(&scope);
            if let Some(seq) = current_seq {
                self.record_tab_dismissed(scope.clone(), seq);
            }
        }
        queue.sync_level(&state);
        drop(state);
        if action == "companion:chat:clear"
            && response.is_ok()
            && scope.environment_id == "local"
            && p["allThreads"] == true
        {
            for (s, q) in lock(&self.queues)?.iter() {
                if s.environment_id == "local" && s.project_id == scope.project_id {
                    q.cancel_tab()?;
                }
            }
        }
        if action == "companion:chat:history"
            && p["allThreads"] == true
            && scope.environment_id == "local"
            && let Ok(body) = response.as_mut()
        {
            self.restore_sibling_history_turns(&scope, &cfg, body)?;
        }
        if action == "companion:ledger:forget" && response.is_ok() {
            self.remove_remote_prewarm(&scope);
            if scope.environment_id != "local" {
                queue.cancel_tab()?;
            } else {
                let siblings: Vec<(ScopeKey, Arc<Queue>)> = {
                    let queues = lock(&self.queues)?;
                    queues
                        .iter()
                        .filter(|&(s, _)| {
                            s.environment_id == "local" && s.project_id == scope.project_id
                        })
                        .map(|(s, q)| (s.clone(), Arc::clone(q)))
                        .collect()
                };
                let raw_term = p["term"].as_str().filter(|s| !s.trim().is_empty());
                for (sibling_scope, sibling_queue) in siblings {
                    sibling_queue.cancel_tab()?;
                    if sibling_scope != scope
                        && let Some(term) = raw_term
                    {
                        let mut sibling_state = lock(&sibling_queue.state)?;
                        if let Some(sibling_db) = sibling_state.store.as_mut() {
                            sibling_db.add_forgotten_rule(&sibling_scope, term)?;
                        }
                    }
                }
                let scrubbed_boundary_ids = {
                    let mut slot = None;
                    let db = self.store(&scope, &cfg, &mut slot)?;
                    wiki::scrub_forgotten(db, &scope, &self.hub)?
                };
                if !scrubbed_boundary_ids.is_empty() {
                    let state_path = p["statePath"]
                        .as_str()
                        .map(Path::new)
                        .or_else(|| self.state_path.get().map(PathBuf::as_path));
                    if let Ok(Some(root)) = Self::resolve_root(p, &scope, state_path) {
                        for bid in &scrubbed_boundary_ids {
                            if let Err(e) =
                                crate::memory::retire_boss_boundary_in_vault(&root, &self.hub, bid)
                            {
                                eprintln!(
                                    "companion forget vault boundary retire failed ({bid}): {e}"
                                );
                            }
                        }
                    }
                }
            }
        }
        if scope.environment_id == "local"
            && response.is_ok()
            && matches!(
                action,
                "companion:thread:state"
                    | "companion:chat:clear"
                    | "companion:session:apply"
                    | "companion:ledger:confirm"
                    | "companion:ledger:forget"
                    | "companion:strategy:apply"
                    | "companion:grill:apply"
            )
        {
            let req_root = p["projectRoot"].as_str().map(Path::new);
            let req_state = p["statePath"].as_str().map(Path::new);
            let sweep = action == "companion:ledger:forget"
                || action == "companion:strategy:apply"
                || (action == "companion:chat:clear" && p["allThreads"] == true);
            let enqueued_root =
                self.queue_connect_mirror_inner(&scope, &cfg, req_root, req_state, sweep);
            if sweep {
                self.queue_connect_mirror_project_siblings(&scope, &cfg, enqueued_root.as_deref());
            }
        }
        if cancel.load(Ordering::Acquire) {
            return cancelled();
        }
        response
    }
    fn restore_sibling_history_turns(
        &self,
        scope: &ScopeKey,
        cfg: &Settings,
        body: &mut Value,
    ) -> Result<()> {
        if scope.environment_id != "local"
            || !body["turns"]
                .as_array()
                .is_some_and(|turns| !turns.is_empty())
        {
            return Ok(());
        }
        let siblings: Vec<(ScopeKey, Arc<Queue>)> = {
            let queues = lock(&self.queues)?;
            queues
                .iter()
                .filter(|&(s, _)| {
                    s.environment_id == "local" && s.project_id == scope.project_id && s != scope
                })
                .map(|(s, q)| (s.clone(), Arc::clone(q)))
                .collect()
        };
        let mut slot = None;
        let db = self.store(scope, cfg, &mut slot)?;
        let mut restored_any = false;
        let mut checked_indices = std::collections::HashSet::new();
        let mut drop_indices = std::collections::HashSet::new();
        if let Some(turns) = body.get_mut("turns").and_then(Value::as_array_mut) {
            for (sibling_scope, sibling_queue) in siblings {
                let Ok(sibling_key) = sibling_scope.canonical() else {
                    continue;
                };
                let has_candidate = turns.iter().any(|turn| {
                    turn["threadId"].as_str() == Some(sibling_scope.thread_id.as_str())
                });
                if !has_candidate {
                    continue;
                }
                let sibling_state = lock(&sibling_queue.state)?;
                if let Some(vault) = sibling_state
                    .store
                    .as_ref()
                    .and_then(|s_db| s_db.sessions.get(&sibling_key))
                {
                    let vaults = [vault];
                    for (idx, turn) in turns.iter_mut().enumerate() {
                        if turn["threadId"].as_str() != Some(sibling_scope.thread_id.as_str()) {
                            continue;
                        }
                        checked_indices.insert(idx);
                        if restore_turn_field(turn, "text", vault) {
                            restored_any = true;
                        }
                        if restore_turn_field(turn, "draftPrompt", vault) {
                            restored_any = true;
                        }
                        if let Some(t) = turn["text"].as_str()
                            && store::v3::is_forgotten_in_project_with_vaults(
                                &db.db, scope, t, &vaults,
                            )?
                        {
                            drop_indices.insert(idx);
                            continue;
                        }
                        if let Some(d) = turn["draftPrompt"].as_str()
                            && store::v3::is_forgotten_in_project_with_vaults(
                                &db.db, scope, d, &vaults,
                            )?
                        {
                            turn["draftPrompt"] = Value::Null;
                        }
                    }
                }
            }
            for (idx, turn) in turns.iter_mut().enumerate() {
                if drop_indices.contains(&idx)
                    || checked_indices.contains(&idx)
                    || turn["threadId"].as_str() == Some(scope.thread_id.as_str())
                {
                    continue;
                }
                if let Some(t) = turn["text"].as_str()
                    && store::v3::is_forgotten_in_project(&db.db, scope, t)?
                {
                    drop_indices.insert(idx);
                    continue;
                }
                if let Some(d) = turn["draftPrompt"].as_str()
                    && store::v3::is_forgotten_in_project(&db.db, scope, d)?
                {
                    turn["draftPrompt"] = Value::Null;
                }
            }
            if !drop_indices.is_empty() {
                let mut i = 0usize;
                turns.retain(|_| {
                    let keep = !drop_indices.contains(&i);
                    i += 1;
                    keep
                });
                if let Some(total) = body["total"].as_u64() {
                    body["total"] = json!(total.saturating_sub(drop_indices.len() as u64));
                }
            }
        }
        if restored_any {
            let extra_ok = if body.get("ok").is_none() {
                br#""ok":true,"#.len()
            } else {
                0
            };
            while serde_json::to_vec(body)?.len() + extra_ok > MAX_HISTORY_RESPONSE_BYTES {
                let Some(turns) = body.get_mut("turns").and_then(Value::as_array_mut) else {
                    break;
                };
                if turns.is_empty() {
                    break;
                }
                turns.remove(0);
            }
        }
        Ok(())
    }
    fn store<'a>(
        &self,
        scope: &ScopeKey,
        cfg: &Settings,
        slot: &'a mut Option<Store>,
    ) -> Result<&'a mut Store> {
        if scope.environment_id != "local" && slot.is_none() {
            *slot = Some(Store::in_memory(cfg.policy()?)?);
        }
        if slot.is_none() {
            let key = brief::project_brief_key(&scope.project_id)?;
            let dir =
                SafePathGuard::open_or_create_dir_no_follow(&self.hub.join("companion").join(key))?;
            *slot = Some(Store::open(
                &dir.anchor().join("companion.sqlite"),
                cfg.policy()?,
            )?);
        }
        slot.as_mut().ok_or(Error::Unavailable)
    }
    fn scoped(
        &self,
        action: &str,
        p: &Value,
        scope: &ScopeKey,
        cfg: &Settings,
        state: &mut ThreadState,
        cancel: &AtomicBool,
    ) -> Result<Value> {
        if action == "companion:probe" {
            let start = Instant::now();
            let output=self.runner.run(cfg,&format!("Synthetic connectivity probe. Return a schema_version 3 Final, verdict complete, text ok, all optional fields null, arrays empty. Schema={}",protocol::schema()),cancel)?;
            let v: Value = serde_json::from_str(&output.text)?;
            if v["type"] != "Final"
                || v["text"] != "ok"
                || v["schema_version"] != 3
                || !v["execution_intent"].is_null()
            {
                return Err(Error::Invalid);
            }
            return Ok(
                json!({"elapsedMs":start.elapsed().as_millis(),"usage":output.usage,"route":route(cfg)?}),
            );
        }
        let local = scope.environment_id == "local";
        if action == "companion:brief:get" {
            let key = brief::project_brief_key(&scope.project_id)?;
            return Ok(handoff::result(&brief::load_brief(&self.hub, &key)?));
        }
        if action.starts_with("companion:brief:") {
            return Ok(json!({"ok":false,"code":"PROTOCOL_RETIRED"}));
        }
        let l2_authorized = state.l2_authorized();
        let db = self.store(scope, cfg, &mut state.store)?;
        match action {
            "companion:strategy:get" => return card(&db.db, scope),
            "companion:strategy:apply" => return db.apply_card(scope, p),
            "companion:grill:apply" => return grill::apply_request(db, scope, p),
            "companion:session:apply" => {
                return db.change_session(scope, p, false, cfg, l2_authorized);
            }
            _ => {}
        }
        let report = if action == "companion:thread:reportRemoteProjection" {
            if local || p["projection"]["sequence"].as_i64().is_none_or(|n| n <= 0) {
                return Err(Error::Invalid);
            }
            Some(db.ingest_remote_projection(scope, &p["projection"])?)
        } else if local
            && matches!(
                action,
                "companion:thread:state" | "companion:analyze" | "companion:rewrite"
            )
        {
            Some(db.sync_local(scope, Path::new(string(p, "statePath")?))?)
        } else {
            None
        };
        let report_changed = report.as_ref().is_some_and(|r| r.changed > 0);
        if report_changed {
            state.cached_summary = None;
        }
        if let Some(report) = report {
            // Both sync paths return only after the mirror and cursor commit.
            // Pending streams already keep report.state out of CandidateDone.
            let synced_through = report.sequence;
            state.report = serde_json::to_value(&report)?;
            state.report["state"] = json!(state.lifecycle.observe(scope, &report, synced_through));
        }
        let workspace = || {
            if !local {
                return None;
            }
            workspace::Workspace::local(
                scope,
                Path::new(p["projectRoot"].as_str()?),
                &self.hub,
                Path::new(p["statePath"].as_str()?),
            )
        };
        match action {
            "companion:thread:state" | "companion:thread:reportRemoteProjection" => {
                let ws = workspace();
                let summary = match ws.as_ref() {
                    Some(ws) => {
                        let state_path = Path::new(p["statePath"].as_str().unwrap_or_default());
                        let stamp = ws.summary_cache_stamp();
                        if !report_changed
                            && let Some(ref stamp) = stamp
                            && let Some(ref cached) = state.cached_summary
                            && cached.cached_at.elapsed() < SUMMARY_CACHE_TTL
                            && cached.root == ws.root()
                            && cached.state_path == state_path
                            && cached.stamp == *stamp
                        {
                            Some(cached.summary.clone())
                        } else {
                            let raw = if report_changed {
                                ws.summary_fresh()
                            } else {
                                ws.summary()
                            };
                            let cleaned = workspace::clean_value(db.session(scope)?, &raw)?;
                            if let Some(stamp) = stamp {
                                state.cached_summary = Some(CachedWorkspaceSummary {
                                    root: ws.root().to_path_buf(),
                                    state_path: state_path.to_path_buf(),
                                    stamp,
                                    cached_at: Instant::now(),
                                    summary: cleaned.clone(),
                                });
                            } else {
                                state.cached_summary = None;
                            }
                            Some(cleaned)
                        }
                    }
                    None => {
                        state.cached_summary = None;
                        None
                    }
                };

                let last_message_at_ms: Option<i64> = db.db.query_row(
                    "SELECT MAX(created_at_ms) FROM companion_messages
                     WHERE scope_key=? AND deleted=0 AND streaming_state=0",
                    [scope.canonical()?],
                    |r| r.get(0),
                )?;
                let hint = handoff::hint();
                let session = Session::read(&db.db, scope)?;
                let grill_state = grill::normalize_value(&session.grill)?;
                let c = card(&db.db, scope)?;
                let observations = store::v3::list_observations(&db.db, scope, 50)?;
                let tab_suggestion_raw = match (
                    state.report["sequence"].as_i64().filter(|&s| s > 0),
                    state.report["state"].as_str(),
                ) {
                    (Some(sync_seq), state_str)
                        if !matches!(state_str, Some("running" | "waiting_user")) =>
                    {
                        match store::v3::read_tab_suggestion_full(&db.db, scope)? {
                            Some((seq, raw_text, raw_dirs))
                                if seq == sync_seq
                                    && !store::v3::is_forgotten_in_project_with_store(
                                        db, scope, &raw_text,
                                    )? =>
                            {
                                Some((seq, raw_text, raw_dirs))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let (working_state, locked_constraints) = {
                    let vault = db.session(scope)?;
                    let working_state = sanitize_working_state(&session.working, vault, local)?;
                    let locked_constraints =
                        sanitize_locked_constraints(&session.locked, vault, local)?;
                    (working_state, locked_constraints)
                };
                let tab_suggestion = match tab_suggestion_raw {
                    Some((seq, raw_text, raw_dirs)) => {
                        let cleaned_opt = {
                            let vault = db.session(scope)?;
                            match vault.clean(&raw_text) {
                                Ok(cleaned) if !cleaned.trim().is_empty() => Some(cleaned),
                                Ok(_) | Err(Error::Blocked) => None,
                                Err(e) => return Err(e),
                            }
                        };
                        match cleaned_opt {
                            Some(cleaned)
                                if !store::v3::is_forgotten_in_project_with_store(
                                    db, scope, &cleaned,
                                )? =>
                            {
                                let clean_dirs = tab_predict::sanitize_tab_directions_for_store(
                                    db, scope, raw_dirs,
                                )?;
                                json!({
                                    "sequence": seq,
                                    "text": cleaned,
                                    "directions": clean_dirs,
                                })
                            }
                            _ => Value::Null,
                        }
                    }
                    None => Value::Null,
                };
                if action == "companion:thread:reportRemoteProjection" && !local {
                    use rusqlite::OptionalExtension;
                    let state_str = state.report["state"].as_str();
                    let sync_seq = state.report["sequence"].as_i64().filter(|&s| s > 0);
                    let blocked_count = state.report["blocked"].as_u64().unwrap_or_default();
                    if matches!(state_str, Some("running" | "waiting_user")) {
                        self.remove_remote_prewarm(scope);
                    } else if tab_suggestion.is_null()
                        && let Some(seq) = sync_seq
                        && blocked_count == 0
                        && !cfg.muted_threads.contains(&scope.thread_id)
                        && !self.is_tab_dismissed(scope, seq)
                        && !wiki::has_blocked_messages(&db.db, scope)?
                    {
                        let latest_assistant_done = db
                            .db
                            .query_row(
                                "SELECT role='assistant' AND streaming_state=0 FROM companion_messages \
                                 WHERE scope_key=? AND deleted=0 ORDER BY seq DESC LIMIT 1",
                                [scope.canonical()?],
                                |r| r.get::<_, bool>(0),
                            )
                            .optional()?;
                        if latest_assistant_done == Some(true) {
                            self.enqueue_remote_prewarm(scope.clone(), seq);
                        } else {
                            self.remove_remote_prewarm(scope);
                        }
                    } else {
                        self.remove_remote_prewarm(scope);
                    }
                }
                let stall = stall_value_for(db, scope)?;
                Ok(
                    json!({"protocolVersion":3,"riskAlert":wiki::alert(db,scope)?,"sessionRevision":session.revision,"generation":session.generation,"modelOverride":session.model,"workingState":working_state,"lockedConstraints":locked_constraints,"tabSuggestion":tab_suggestion,"grill":grill_state,"pendingL2":session.l2["pendingAttempt"],"authGeneration":session.l2["authGeneration"],"strategySummary":{"mode":c["mode"],"revision":c["revision"],"count":c["items"].as_array().map(Vec::len),"ephemeral":!local},"ctoMode":local.then(||if c["mode"]=="active"{"explore"}else{"milestone"}),"lastMessageAtMs":last_message_at_ms,"advisorHint":hint,"observations":observations,"workspaceSummary":summary,"sync":state.report,"analyzedThrough":session.analyzed,"revision":db.revision(scope)?,"supervising":state.supervising(),"supervisionLevel":state.supervision_level.as_str(),"manualStopped":session.manual_stopped(),"rounds":session.rounds(),"muted":cfg.muted_threads.contains(&scope.thread_id),"stall":stall}),
                )
            }
            "companion:chat:history" => {
                let limit = match p.get("limit") {
                    None => 40,
                    Some(n) if n.is_u64() => n.as_u64().ok_or(Error::Invalid)?.min(100) as usize,
                    Some(n) if n.is_i64() => 1,
                    _ => return Err(Error::Invalid),
                };
                let all_threads = p
                    .get("allThreads")
                    .map(|v| v.as_bool().ok_or(Error::Invalid))
                    .transpose()?
                    .unwrap_or(false);
                if all_threads && !local {
                    return Err(Error::Invalid);
                }
                let (turns, total) = db.list_chat_turns(scope, limit, all_threads)?;
                Ok(json!({"turns":turns,"total":total}))
            }
            "companion:chat:clear" => {
                let all_threads = p
                    .get("allThreads")
                    .map(|v| v.as_bool().ok_or(Error::Invalid))
                    .transpose()?
                    .unwrap_or(false);
                if all_threads && !local {
                    return Err(Error::Invalid);
                }
                Ok(json!({"cleared":db.clear_chat_turns(scope, all_threads)?}))
            }
            "companion:ledger:list" => {
                Ok(json!({"revision":db.revision(scope)?,"claims":db.claims(scope)?}))
            }
            "companion:ledger:confirm" | "companion:ledger:forget" => {
                let revision = if action.ends_with(":confirm") {
                    db.confirm_claim_cas(
                        scope,
                        p["baseRevision"].as_i64().ok_or(Error::Invalid)?,
                        string(p, "id")?,
                    )?
                } else {
                    match (&p["id"], &p["term"]) {
                        (Value::String(id), Value::Null) => db.revoke_claim(scope, id)?,
                        (Value::Null, Value::String(term)) => {
                            db.add_forgotten_rule(scope, term)?;
                            db.revision(scope)?
                        }
                        _ => return Err(Error::Invalid),
                    }
                };
                Ok(json!({"revision":revision}))
            }
            "companion:evidence:read" => {
                let node_id = p["nodeId"].as_str();
                let rows = if let Some(id) = node_id {
                    db.expand_node(scope, id)?
                } else {
                    db.read_message_around(
                        scope,
                        string(p, "messageId")?,
                        p["around"].as_u64().unwrap_or(0).min(5) as usize,
                        p["offset"].as_u64().unwrap_or_default() as usize,
                        16384,
                    )?
                };
                let mut messages = vec![];
                let mut truncated = node_id.is_none()
                    && rows.iter().map(|m| m.redacted_text.len()).sum::<usize>() >= 16381;
                let mut bytes = 2; // JSON array brackets
                for m in rows {
                    bytes += usize::from(!messages.is_empty()) + serde_json::to_vec(&m)?.len();
                    if bytes > 32768 {
                        truncated = true;
                        break;
                    }
                    messages.push(m);
                }
                Ok(json!({"messages":messages,"truncated":truncated}))
            }
            "companion:redaction:stats" => {
                let (messages,blocked):(i64,i64)=db.db.query_row("SELECT (SELECT count(*) FROM companion_messages WHERE scope_key=?1 AND deleted=0),(SELECT count(*) FROM blocked_messages WHERE scope_key=?1)",[scope.canonical()?],|r|Ok((r.get(0)?,r.get(1)?)))?;
                Ok(json!({"messages":messages,"blocked":blocked}))
            }
            "companion:supervise:start" => {
                let (requested_opt, auto) = parse_supervise_params(p)?;
                let requested = requested_opt.unwrap_or(SupervisionLevel::L1);
                if requested == SupervisionLevel::L2
                    && (auto || !cfg.supervision.l2_auto_send_experimental)
                {
                    return Err(Error::Invalid);
                }
                let current_session = Session::read(&db.db, scope)?;
                let session = if (auto && current_session.manual_stopped())
                    || (auto
                        && requested == SupervisionLevel::L1
                        && state.supervision_level == SupervisionLevel::L2)
                {
                    current_session
                } else {
                    let level_changed = state.supervision_level != requested;
                    let manual_stopped = if auto { None } else { Some(false) };
                    let updated = db.update_supervision_session(
                        scope,
                        cfg.supervision.max_rounds,
                        level_changed,
                        manual_stopped,
                    )?;
                    state.supervision_level = requested;
                    updated
                };
                Ok(json!({
                    "supervising": state.supervising(),
                    "supervisionLevel": state.supervision_level.as_str(),
                    "manualStopped": session.manual_stopped(),
                    "sessionRevision": session.revision,
                    "authGeneration": session.l2["authGeneration"],
                    "maxRounds": cfg.supervision.max_rounds,
                    "l2AutoSendExperimental": cfg.supervision.l2_auto_send_experimental,
                }))
            }
            "companion:supervise:stop" => {
                let (stop_level, auto) = parse_supervise_params(p)?;
                let session = if stop_level == Some(SupervisionLevel::L1)
                    && state.supervision_level == SupervisionLevel::L2
                {
                    Session::read(&db.db, scope)?
                } else {
                    let level_changed = state.supervision_level != SupervisionLevel::Off;
                    let manual_stopped = if auto { None } else { Some(true) };
                    let updated = db.update_supervision_session(
                        scope,
                        cfg.supervision.max_rounds,
                        level_changed,
                        manual_stopped,
                    )?;
                    state.supervision_level = SupervisionLevel::Off;
                    updated
                };
                Ok(json!({
                    "supervising": state.supervising(),
                    "supervisionLevel": state.supervision_level.as_str(),
                    "manualStopped": session.manual_stopped(),
                    "sessionRevision": session.revision,
                    "authGeneration": session.l2["authGeneration"],
                    "maxRounds": cfg.supervision.max_rounds,
                    "l2AutoSendExperimental": cfg.supervision.l2_auto_send_experimental,
                }))
            }
            "companion:analyze" | "companion:rewrite" => Ok(json!({})),
            _ => Err(Error::Invalid),
        }
    }
}
fn connection(mut stream: UnixStream, service: &Service) -> Result<()> {
    // On macOS/BSD, accept() inherits O_NONBLOCK from the non-blocking UnixListener;
    // clear it so >8 KiB AF_UNIX reads and writes block instead of aborting with WouldBlock.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IPC_IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IPC_IO_TIMEOUT))?;
    let mut bytes = vec![];
    BufReader::new(&stream)
        .take((MAX_IPC_LINE_BYTES + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > MAX_IPC_LINE_BYTES || bytes.last() != Some(&b'\n') {
        return Err(Error::Invalid);
    }
    let req: Value = serde_json::from_slice(&bytes)?;
    let result = service.dispatch(string(&req, "action")?, &req["payload"]);
    let response = if let Some(id) = req.get("id") {
        json!({"id":id,"result":result})
    } else {
        result
    };
    let mut out = serde_json::to_vec(&response)?;
    out.push(b'\n');
    stream.write_all(&out)?;
    stream.flush()?;
    Ok(())
}
pub fn serve(
    listener: UnixListener,
    service: Arc<Service>,
    stop: Arc<AtomicBool>,
    watch_pid: Option<i32>,
) -> Result<()> {
    let mut workers: Vec<thread::JoinHandle<()>> = vec![];
    while !stop.load(Ordering::Acquire) {
        if let Some(pid) = watch_pid {
            // SAFETY: a positive PID and signal zero perform a liveness check only.
            if pid <= 0 || unsafe { libc::kill(pid, 0) } != 0 {
                break;
            }
        }
        workers.retain(|h| !h.is_finished());
        match listener.accept() {
            Ok((stream, _)) => {
                let Ok(stream) = admit_peer(stream, current_euid()) else {
                    continue;
                };
                if workers.len() >= 32 {
                    continue;
                }
                let service = service.clone();
                workers.push(thread::Builder::new().spawn(move || {
                    let _ = connection(stream, &service);
                })?);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15))
            }
            Err(e) => return Err(e.into()),
        }
    }
    stop.store(true, Ordering::Release);
    service.clear()?;
    let until = Instant::now() + Duration::from_millis(500);
    while workers.iter().any(|t| !t.is_finished()) && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::CliRunner;

    #[test]
    fn node_truncation_uses_serialized_budget() -> Result<()> {
        let scope = ScopeKey::new("remote", "p", "w", "t")?;
        let mut db = Store::in_memory(Config::default())?;
        for n in 1..=32 {
            let text = if n <= 16 {
                "样本。".repeat(120)
            } else {
                "样本。".repeat(240)
            };
            db.upsert_redacted_message(&scope, &Incoming::human(&format!("m{n}"), n, &text))?;
        }
        let mut nodes = db.pending_summaries(&scope, 0)?;
        for node in &mut nodes {
            node.summary_text = "sample".into();
            db.insert_summary_node(node)?;
        }
        let service = Service {
            state_path: Default::default(),
            shutdown: Mutex::default(),
            wiki_inflight: Mutex::default(),
            wiki_fail: Mutex::default(),
            hub: PathBuf::new(),
            config: Mutex::default(),
            runner: Arc::new(CliRunner),
            advisor: Arc::new(advisor::GeminiCliAdvisor::default()),
            scout_fetcher: Arc::new(github_scout::GhCliScoutFetcher),
            projects: Mutex::default(),
            advisor_status: Mutex::default(),
            queues: Mutex::default(),
            tab_policy_epoch: AtomicU64::new(0),
            remote_prewarm: Default::default(),
            dismissed_tab: Mutex::default(),
            connect_mirror: Default::default(),
            fleet_paused: Default::default(),
            fleet_auth_generation: Arc::new(AtomicI64::new(1)),
            autoloop_budget: Arc::new(HubAutoloopBudget::in_memory(20)),
            passb_previews: Mutex::default(),
            fleet_global_lock: Mutex::default(),
        };
        let mut state = ThreadState {
            store: Some(db),
            ..Default::default()
        };
        assert_eq!(nodes.len(), 2);
        for (node, truncated) in nodes.iter().zip([false, true]) {
            let out = service.scoped(
                "companion:evidence:read",
                &json!({"nodeId":node.node_id}),
                &scope,
                &Settings::default(),
                &mut state,
                &AtomicBool::new(false),
            )?;
            let bytes = serde_json::to_vec(&out["messages"])?.len();
            assert!((16381..=32768).contains(&bytes), "{bytes}");
            let rows = out["messages"].as_array().ok_or(Error::Invalid)?;
            assert_eq!(rows.len() < 16, truncated);
            assert_eq!(out["truncated"], truncated);
        }
        Ok(())
    }

    #[test]
    fn thread_state_stall_value_mirrors_scope_row_or_null() -> Result<()> {
        let scope = ScopeKey::new("local", "proj-a", "wt-1", "thread-1")?;
        let other = ScopeKey::new("local", "proj-a", "wt-1", "thread-2")?;
        let mut db = Store::in_memory(Config::default())?;
        // No fleet row for this scope: stall projects as null.
        assert_eq!(stall_value_for(&mut db, &scope)?, Value::Null);

        let canon = scope.canonical()?;
        db.upsert_fleet_thread(&FleetThreadRow::new("proj-a", &canon, "thread-1"))?;
        let report = StallReport {
            repeat_tool_count: 4,
            repeat_error_count: 2,
            zero_diff_turns: 2,
            spinning_on: "cargo test".to_owned(),
            severity: StallSeverity::Warn,
            suggested_action: "surface_needs_you".to_owned(),
        };
        assert!(db.write_stall_report(&canon, &report, 1234)?);
        let value = stall_value_for(&mut db, &scope)?;
        assert_eq!(value["repeatToolCount"], 4);
        assert_eq!(value["repeatErrorCount"], 2);
        assert_eq!(value["zeroDiffTurns"], 2);
        assert_eq!(value["spinningOn"], "cargo test");
        assert_eq!(value["severity"], "warn");
        assert_eq!(value["suggestedAction"], "surface_needs_you");
        // A different scope never inherits this scope's stall projection.
        assert_eq!(stall_value_for(&mut db, &other)?, Value::Null);
        Ok(())
    }

    #[test]
    fn sanitize_stall_text_masks_blocks_and_truncates_without_error() -> Result<()> {
        use crate::redact::{Action, Rule, Word};
        let masked_term = "proj-internal-codename-7742";
        let cfg = Config {
            words: vec![Word {
                text: masked_term.to_owned(),
                any_case: false,
                whole_word: false,
            }],
            rules: vec![Rule::Regex {
                pattern: "FORBIDDEN_TAG_\\S+".to_owned(),
                action: Action::Block,
            }],
            ..Config::default()
        };
        let mut vault = SessionVault::new(cfg)?;
        // Masked custom word never survives in plaintext.
        let masked = sanitize_stall_text(&mut vault, &format!("cmd {masked_term} end"));
        assert!(!masked.contains(masked_term), "{masked}");
        // Blocked content degrades to the safe placeholder, never an error.
        let blocked = sanitize_stall_text(&mut vault, "FORBIDDEN_TAG_9901_alpha");
        assert_eq!(blocked, "[redacted]");
        // Control characters are stripped before cleaning.
        assert_eq!(sanitize_stall_text(&mut vault, "a\u{0007}b\tc"), "abc");
        // Truncation is by chars, not bytes.
        let long = sanitize_stall_text(&mut vault, &"界".repeat(100));
        assert_eq!(long.chars().count(), 64);
        Ok(())
    }

    #[test]
    fn stall_value_preserves_protocol_enums_when_block_word_matches() -> Result<()> {
        use crate::redact::{Action, Rule};
        let cfg = Config {
            rules: vec![Rule::Regex {
                pattern: "watch".to_owned(),
                action: Action::Block,
            }],
            ..Config::default()
        };
        let scope = ScopeKey::new("local", "proj-a", "wt-1", "thread-1")?;
        let mut db = Store::in_memory(cfg)?;
        let canon = scope.canonical()?;
        db.upsert_fleet_thread(&FleetThreadRow::new("proj-a", &canon, "thread-1"))?;
        let report = StallReport {
            repeat_tool_count: 3,
            repeat_error_count: 0,
            zero_diff_turns: 0,
            spinning_on: "watch cargo test".to_owned(),
            severity: StallSeverity::Warn,
            suggested_action: "watch".to_owned(),
        };
        assert!(db.write_stall_report(&canon, &report, 5)?);
        // Must succeed (no REDACTION_BLOCKED propagation) and keep enums raw,
        // even though the custom block word matches both spinning text and
        // the suggested action literal.
        let value = stall_value_for(&mut db, &scope)?;
        assert_eq!(value["severity"], "warn");
        assert_eq!(value["suggestedAction"], "watch");
        assert_eq!(value["spinningOn"], "[redacted]");
        Ok(())
    }
}
