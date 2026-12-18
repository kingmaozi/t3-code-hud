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
    borrow::Cow,
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use t3_core::SafePathGuard;
mod handoff;
mod socket;
use handoff::{Handoff, ProjectState};
use socket::{admit_peer, current_euid};
pub use socket::{bind, socket_dir};

fn lock<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    m.lock().map_err(|_| Error::Unavailable)
}
fn string<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p[k].as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or(Error::Invalid)
}
fn parse_history(p: &Value) -> Result<Vec<(String, String)>> {
    let Some(raw) = p.get("history").filter(|v| !v.is_null()) else {
        return Ok(vec![]);
    };
    let items = raw.as_array().ok_or(Error::Invalid)?;
    let skip = items.len().saturating_sub(6);
    let mut out = Vec::with_capacity(items.len().min(6));
    for (idx, item) in items.iter().enumerate() {
        let obj = item.as_object().ok_or(Error::Invalid)?;
        let role = obj
            .get("role")
            .and_then(Value::as_str)
            .filter(|r| matches!(*r, "user" | "assistant"))
            .ok_or(Error::Invalid)?;
        let text = obj
            .get("text")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
            .ok_or(Error::Invalid)?;
        if idx >= skip {
            out.push((role.to_owned(), text.to_owned()));
        }
    }
    Ok(out)
}
#[derive(Default)]
struct ThreadState {
    store: Option<Store>,
    supervising: bool,
    rounds: u8,
    report: Value,
    lifecycle: sync::Lifecycle,
    analyzed_through: i64,
}
#[derive(Default)]
struct Queue {
    state: Mutex<ThreadState>,
    generation: Mutex<Arc<AtomicBool>>,
}
impl Queue {
    fn cancel(&self) -> Result<()> {
        let mut generation = lock(&self.generation)?;
        generation.store(true, Ordering::Release);
        *generation = Arc::default();
        Ok(())
    }
}
pub struct Service {
    hub: PathBuf,
    config: Mutex<Settings>,
    runner: Arc<dyn CompanionRunner>,
    queues: Mutex<HashMap<ScopeKey, Arc<Queue>>>,
    advisor: Arc<dyn advisor::AdvisorRunner>,
    projects: Mutex<HashMap<String, Arc<Mutex<ProjectState>>>>,
    advisor_status: Mutex<Option<(Instant, bool)>>,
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
        let config = Settings::load(hub)?;
        if config.backend == config::Backend::ClaudeCode {
            let _ = route(&config);
        }
        Ok(Self {
            hub: hub.into(),
            config: Mutex::new(config),
            runner,
            advisor,
            projects: Mutex::default(),
            advisor_status: Mutex::default(),
            queues: Mutex::default(),
        })
    }
    fn clear(&self) -> Result<()> {
        let mut queues = lock(&self.queues)?;
        for q in queues.values() {
            q.cancel()?
        }
        for project in lock(&self.projects)?.values() {
            lock(project)?.cancel_advisor(None);
        }
        queues.clear();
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
                json!({"ok":false,"code":match e{Error::Blocked=>"REDACTION_BLOCKED",Error::AdvisorNeedsInteraction=>"ADVISOR_NEEDS_INTERACTION",Error::Deadline=>"DEADLINE_EXCEEDED",Error::CasConflict=>"REVISION_CONFLICT",Error::Invalid|Error::Rule|Error::Json(_)=>"INVALID_PARAMS",_=>"COMPANION_UNAVAILABLE"},"error":e.to_string()})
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
                return Ok(
                    json!({"pid":std::process::id(),"backend":settings.backend,"modelId":settings.model_id,"route":route(&settings)?,"memoryEnabled":p["memoryEnabled"]==true}),
                );
            }
            "companion:config:get" => return Ok(json!({"config":*settings})),
            "companion:config:set" => {
                let mut merged = serde_json::to_value(&*settings)?;
                for (key, value) in p["config"].as_object().ok_or(Error::Invalid)? {
                    if matches!(key.as_str(), "redaction" | "supervision" | "advisor") {
                        for (field, v) in value.as_object().ok_or(Error::Invalid)? {
                            merged[key][field] = v.clone();
                        }
                    } else {
                        merged[key] = value.clone();
                    }
                }
                let next: Settings = serde_json::from_value(merged)?;
                next.save(&self.hub)?;
                self.clear()?;
                *settings = next;
                return Ok(json!({"config":*settings}));
            }
            "companion:redaction:test" => {
                return Ok(
                    json!({"outcome":SessionVault::new(settings.policy()?)?.redact(string(p,"text")?)}),
                );
            }
            _ => {}
        }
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
        let queue = {
            let mut queues = lock(&self.queues)?;
            if queues.len() >= 64 && !queues.contains_key(&scope) {
                if let Some(key) = queues
                    .iter()
                    .find(|(_, v)| {
                        Arc::strong_count(v) == 1
                            && v.state.try_lock().is_ok_and(|s| !s.supervising)
                    })
                    .map(|(k, _)| k.clone())
                {
                    queues.remove(&key);
                } else {
                    return Err(Error::Unavailable);
                }
            }
            queues.entry(scope.clone()).or_default().clone()
        };
        if matches!(action, "companion:cancel" | "companion:supervise:stop") {
            queue.cancel()?;
            if let Some(project) = lock(&self.projects)?.get(&scope.project_id) {
                lock(project)?.cancel_advisor(Some(&scope));
            }
            if action == "companion:cancel" {
                return Ok(json!({"cancelled":true}));
            }
        }
        let cfg = settings.clone();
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
        let cancel = lock(&queue.generation)?.clone();
        drop(settings);
        let mut state = lock(&queue.state)?;
        let cancelled = || Ok(json!({"ok":false,"code":"CANCELLED"}));
        if cancel.load(Ordering::Acquire) {
            return cancelled();
        }
        let response = self.scoped(action, p, &scope, &cfg, &mut state, &cancel);
        if cancel.load(Ordering::Acquire) {
            return cancelled();
        }
        response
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
            let output=self.runner.run(cfg,r#"Synthetic connectivity probe. Return only {"type":"Final","verdict":"complete","text":"ok"}"#,cancel)?;
            let v: Value = serde_json::from_str(&output.text)?;
            if v["type"] != "Final" || v["text"] != "ok" {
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
        let db = self.store(scope, cfg, &mut state.store)?;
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
        if let Some(report) = report {
            // Both sync paths return only after the mirror and cursor commit.
            // Pending streams already keep report.state out of CandidateDone.
            let synced_through = report.sequence;
            state.report = serde_json::to_value(&report)?;
            state.report["state"] = json!(state.lifecycle.observe(scope, &report, synced_through));
        }
        let project_brief = || {
            local
                .then(|| {
                    brief::load_brief(&self.hub, &brief::project_brief_key(&scope.project_id)?)
                })
                .transpose()
        };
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
        let mut handoff = Handoff {
            service: self,
            scope,
            cfg,
            db,
            supervising: state.supervising,
        };
        if action.starts_with("companion:brief:") {
            return handoff.dispatch(action, p, workspace());
        }
        match action {
            "companion:thread:state" | "companion:thread:reportRemoteProjection" => {
                let ws = workspace();
                let raw = ws.as_ref().map(workspace::Workspace::summary);
                let summary = raw
                    .as_ref()
                    .map(|s| workspace::clean_value(handoff.db.session(scope)?, s))
                    .transpose()?;
                let brief = project_brief()?;
                let last_message_at_ms: Option<i64> = handoff.db.db.query_row(
                    "SELECT MAX(created_at_ms) FROM companion_messages
                     WHERE scope_key=? AND deleted=0 AND streaming_state=0",
                    [scope.canonical()?],
                    |r| r.get(0),
                )?;
                let hint = if let Some(disk) = &brief {
                    let activity = ws
                        .as_ref()
                        .map(|w| w.project_activity())
                        .unwrap_or_default();
                    handoff.hint(raw.as_ref(), activity, disk)?
                } else {
                    Value::Null
                };
                Ok(
                    json!({"ctoMode":brief.map(|b|b.cto_mode),"lastMessageAtMs":last_message_at_ms,"advisorHint":hint,"workspaceSummary":summary,"sync":state.report,"analyzedThrough":state.analyzed_through,"revision":db.revision(scope)?,"supervising":state.supervising,"rounds":state.rounds,"muted":cfg.muted_threads.contains(&scope.thread_id)}),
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
            "companion:chat:clear" => Ok(json!({"cleared":db.clear_chat_turns(scope)?})),
            "companion:ledger:list" => {
                Ok(json!({"revision":db.revision(scope)?,"claims":db.claims(scope)?}))
            }
            "companion:ledger:confirm" | "companion:ledger:forget" => {
                let revision = if action.ends_with(":confirm") {
                    handoff.db.confirm_claim_cas(
                        scope,
                        p["baseRevision"].as_i64().ok_or(Error::Invalid)?,
                        string(p, "id")?,
                    )?
                } else {
                    match (&p["id"], &p["term"]) {
                        (Value::String(id), Value::Null) => handoff.db.revoke_claim(scope, id)?,
                        (Value::Null, Value::String(term)) => {
                            handoff.db.add_forgotten_rule(scope, term)?;
                            handoff.db.revision(scope)?
                        }
                        _ => return Err(Error::Invalid),
                    }
                };
                let mut response = if local {
                    handoff.refresh_brief_for_thread(None)?
                } else {
                    json!({})
                };
                response["revision"] = json!(revision);
                Ok(response)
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
            "companion:supervise:start" | "companion:supervise:stop" => {
                state.supervising = action.ends_with(":start");
                state.rounds = 0;
                Ok(
                    json!({"supervising":state.supervising,"maxRounds":cfg.supervision.max_rounds,"l2AutoSendExperimental":cfg.supervision.l2_auto_send_experimental}),
                )
            }
            "companion:analyze" | "companion:rewrite" => {
                let mode = if action.ends_with(":rewrite") {
                    AnalyzeMode::RewritePrompt
                } else {
                    p.get("mode")
                        .map(|v| serde_json::from_value(v.clone()))
                        .transpose()?
                        .unwrap_or(AnalyzeMode::Verdict)
                };
                let text = p["text"].as_str().unwrap_or_default();
                if mode == AnalyzeMode::Ask && text.trim().is_empty() {
                    return Err(Error::Invalid);
                }
                let mut history = parse_history(p)?;
                if !local
                    && state.report.is_null()
                    && !matches!(mode, AnalyzeMode::RewritePrompt | AnalyzeMode::Ask)
                    && (!matches!(mode, AnalyzeMode::PredictNext | AnalyzeMode::Director)
                        || text.trim().is_empty())
                {
                    return Err(Error::Unavailable);
                }
                let blocked:bool=db.db.query_row("SELECT EXISTS(SELECT 1 FROM sync_cursors WHERE scope_key=? AND blocked_count>0)",[scope.canonical()?],|r|r.get(0))?;
                if blocked {
                    return Err(Error::Blocked);
                }
                let automatic = p["automatic"] == true;
                let autopilot_on = cfg.supervision.l2_auto_send_experimental;
                if automatic
                    && (!state.supervising
                        || cfg.muted_threads.contains(&scope.thread_id)
                        || (autopilot_on && state.rounds >= cfg.supervision.max_rounds))
                {
                    return Err(Error::Invalid);
                }
                let workspace = workspace();
                let project_root = workspace.as_ref().map(workspace::Workspace::root);
                let memory_enabled = local && p["memoryEnabled"] == true;
                if memory_enabled
                    && (!Path::new(string(p, "vaultDir")?).is_absolute() || project_root.is_none())
                {
                    return Err(Error::Invalid);
                }
                let memory = ProjectMemory {
                    memory_enabled,
                    vault_dir: Path::new(p["vaultDir"].as_str().unwrap_or("")),
                    project_root: project_root.unwrap_or(Path::new("")),
                };
                let context = workspace
                    .as_ref()
                    .map(workspace::Workspace::context)
                    .transpose()?;
                let brief = project_brief()?;
                if !automatic && history.is_empty() {
                    history = db.recent_chat_history(scope, 6)?;
                }
                let mut analysis = Analysis {
                    brief: brief.as_ref(),
                    project_root,
                    workspace: context.as_ref(),
                    store: db,
                    scope,
                    memory,
                    diffs: &p["diffs"],
                };
                let result = analysis.run_with_history(
                    self.runner.as_ref(),
                    cfg,
                    mode,
                    text,
                    &history,
                    cancel,
                )?;
                if automatic && autopilot_on {
                    state.rounds += 1;
                } else if !automatic && !cancel.load(Ordering::Acquire) {
                    // History can restore a draft into the composer. A translation is read-only.
                    let mut turn = Cow::Borrowed(&result);
                    if mode == AnalyzeMode::TranslateQuestion {
                        turn.to_mut()["primary_action"] = Value::Null;
                    }
                    db.append_chat_turn(scope, text, &turn, cancel)?;
                }
                if (mode == AnalyzeMode::Verdict
                    || (mode == AnalyzeMode::Director && text.trim().is_empty()))
                    && result["verdict"] != "insufficient_evidence"
                {
                    state.analyzed_through = state.report["sequence"].as_i64().unwrap_or_default();
                }
                Ok(json!({"analysis":result,"revision":db.revision(scope)?,"rounds":state.rounds}))
            }
            _ => Err(Error::Invalid),
        }
    }
}
fn connection(mut stream: UnixStream, service: &Service) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    stream.set_write_timeout(Some(Duration::from_secs(4)))?;
    let mut bytes = vec![];
    BufReader::new(&stream)
        .take(1_048_577)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > 1_048_576 || bytes.last() != Some(&b'\n') {
        return Err(Error::Invalid);
    }
    let req: Value = serde_json::from_slice(&bytes)?;
    let result = service.dispatch(string(&req, "action")?, &req["payload"]);
    let response = if let Some(id) = req.get("id") {
        json!({"id":id,"result":result})
    } else {
        result
    };
    writeln!(stream, "{response}")?;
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
            hub: PathBuf::new(),
            config: Mutex::default(),
            runner: Arc::new(CliRunner),
            advisor: Arc::new(advisor::GeminiCliAdvisor::default()),
            projects: Mutex::default(),
            advisor_status: Mutex::default(),
            queues: Mutex::default(),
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
}
