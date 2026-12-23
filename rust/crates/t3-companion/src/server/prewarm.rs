//! Local projection inspection. Never hold a projection cursor or a service lock across inference.
use super::*;
use rusqlite::{Connection, OptionalExtension};
use std::{collections::VecDeque, fs, time::SystemTime};
use t3_core::ProjectBinding;
use t3_telemetry::store::open_readonly_sqlite;

impl Service {
    pub fn set_userdata_dir(&self, dir: &Path) {
        self.state_path.get_or_init(|| dir.join("statev2.sqlite"));
    }
    pub(super) fn projection_path(&self) -> Option<&Path> {
        if self.state_path.get().is_none() {
            let home = |key| {
                std::env::var_os(key)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            };
            if let Some(path) = [home("T3CODE_HOME"), home("HOME").map(|p| p.join(".t3"))]
                .into_iter()
                .flatten()
                .map(|p| p.join("userdata/statev2.sqlite"))
                .find(|p| p.is_file())
            {
                self.state_path.get_or_init(|| path);
            }
        }
        self.state_path.get().map(PathBuf::as_path)
    }
}
type Stamp = Option<(SystemTime, u64)>;
fn stamp(path: &Path) -> Stamp {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

// Match t3-daemon/context.rs validate_direct_dir, including its final-component link check.
pub(super) fn validate_direct_dir(raw: &str, home: &Path) -> Option<PathBuf> {
    let raw = raw.trim();
    let path = Path::new(raw);
    if raw.contains('\0')
        || !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    let canon = fs::canonicalize(path).ok()?;
    (canon != home && canon.parent().is_some()).then_some(canon)
}

struct Candidate {
    scope: ScopeKey,
    root: PathBuf,
    seq: i64,
}

pub struct Inspector {
    started_at_unix_secs: i64,
    stamps: Option<(Stamp, Stamp)>,
    // Zero attempts means completed. Three means initial attempt plus both retries exhausted.
    history: VecDeque<(String, i64, u8)>,
    pending: VecDeque<Candidate>,
    remote_pending: VecDeque<(ScopeKey, i64)>,
}
impl Default for Inspector {
    fn default() -> Self {
        Self {
            started_at_unix_secs: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()
                .and_then(|d| i64::try_from(d.as_secs()).ok())
                .unwrap_or_default(),
            stamps: None,
            history: VecDeque::new(),
            pending: VecDeque::new(),
            remote_pending: VecDeque::new(),
        }
    }
}
impl Inspector {
    fn attempts(&self, id: &str, seq: i64) -> Option<u8> {
        self.history
            .iter()
            .find(|(t, s, _)| t == id && *s == seq)
            .map(|x| x.2)
    }
    fn record(&mut self, id: &str, seq: i64, count: u8) {
        self.history.retain(|(t, _, _)| t != id);
        if self.history.len() >= 256 {
            self.history.pop_front();
        }
        self.history.push_back((id.into(), seq, count));
    }
    fn scan(
        &self,
        db: &Connection,
        muted: &[String],
        stop: &AtomicBool,
    ) -> Result<VecDeque<Candidate>> {
        let mut out = VecDeque::new();
        if sync::columns(db, "orchestration_v2_projection_threads")?.is_empty() {
            return Ok(out);
        }
        let columns = sync::columns(db, "projection_projects")?;
        let Some(home) = std::env::home_dir() else {
            return Ok(out);
        };
        let home = t3_core::normalize_project_root(&home);
        if columns.is_empty() {
            return Ok(out);
        }
        let mut lookup = db.prepare(if columns.iter().any(|c| c.eq_ignore_ascii_case("deleted_at")) {
            "SELECT project_id, workspace_root FROM projection_projects WHERE project_id = ?1 COLLATE NOCASE AND deleted_at IS NULL LIMIT 1"
        } else {
            "SELECT project_id, workspace_root FROM projection_projects WHERE project_id = ?1 COLLATE NOCASE LIMIT 1"
        })?;
        let mut stmt = db.prepare(
            "SELECT thread_id,project_id,CASE WHEN json_type(payload_json,'$.worktreePath') = 'text' THEN json_extract(payload_json,'$.worktreePath') END
 FROM orchestration_v2_projection_threads
 WHERE deleted_at IS NULL AND archived_at IS NULL
 AND updated_at >= strftime('%Y-%m-%dT%H:%M:%S.000Z',min(?1,unixepoch())-1800,'unixepoch')
 AND json_valid(payload_json)
 AND COALESCE(json_extract(payload_json,'$.lineage.relationshipToParent'),'') NOT IN ('subagent','sideChat')
 ORDER BY updated_at DESC LIMIT 64 OFFSET ?2",
        )?;
        let filter = sync::message_event_filter(&sync::columns(db, "orchestration_events")?);
        let mut latest = db.prepare(&format!("SELECT COALESCE(MAX(sequence),0) FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=? {filter}"))?;
        let mut offset = 0_i64;
        loop {
            let mut rows = stmt.query([self.started_at_unix_secs, offset])?;
            let mut count = 0;
            while let Some(row) = rows.next()? {
                if stop.load(Ordering::Acquire) {
                    return Ok(out);
                }
                count += 1;
                let id: String = row.get(0)?;
                if muted.contains(&id) {
                    continue;
                }
                let seq: i64 = latest.query_row([&id], |r| r.get(0))?;
                if seq <= 0 {
                    continue;
                }
                let done = db.query_row(
                    "SELECT role='assistant' AND streaming=0 FROM orchestration_v2_projection_messages WHERE thread_id=? ORDER BY created_at DESC,message_id DESC LIMIT 1",
                    [&id], |r| r.get::<_, Option<bool>>(0),
                ).optional()?.flatten();
                if done != Some(true)
                    || matches!(
                        sync::local_state(db, &id)?,
                        TurnLifecycleState::Running | TurnLifecycleState::WaitingUser
                    )
                {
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
                    .and_then(|raw| validate_direct_dir(raw, &home))
                    .or_else(|| validate_direct_dir(&workspace, &home))
                else {
                    continue;
                };
                let Ok(identity) = ProjectBinding::bind(&root).and_then(|b| b.resolve_identity())
                else {
                    continue;
                };
                if let Ok(scope) =
                    ScopeKey::new("local", &project, &identity.worktree().worktree_id, &id)
                    && let Ok(canon) = scope.canonical()
                    && !matches!(self.attempts(&canon, seq), Some(0 | 3..))
                {
                    out.push_back(Candidate { scope, root, seq });
                }
            }
            if count < 64 {
                break;
            }
            offset += count;
        }
        Ok(out)
    }
}
fn run_remote_once(service: &Service, w: &mut Inspector, stop: &AtomicBool) -> Result<()> {
    for (scope, seq) in service.drain_remote_prewarm() {
        let Ok(canon) = scope.canonical() else {
            continue;
        };
        if seq <= 0 {
            w.remote_pending.retain(|(s, _)| s != &scope);
            continue;
        }
        if service.is_tab_dismissed(&scope, seq) {
            w.remote_pending.retain(|(s, _)| s != &scope);
            w.record(&canon, seq, 0);
            continue;
        }
        if matches!(w.attempts(&canon, seq), Some(0 | 3..)) {
            w.remote_pending
                .retain(|(s, existing_seq)| !(s == &scope && *existing_seq <= seq));
            continue;
        }
        if let Some(existing) = w.remote_pending.iter_mut().find(|(s, _)| *s == scope) {
            existing.1 = seq;
        } else {
            while w.remote_pending.len() >= 64 {
                w.remote_pending.pop_front();
            }
            w.remote_pending.push_back((scope, seq));
        }
    }
    if w.remote_pending.is_empty() {
        return Ok(());
    }
    let muted = lock(&service.config)?.muted_threads.clone();
    let mut budget = 2usize;
    for _ in 0..w.remote_pending.len() {
        if budget == 0 || stop.load(Ordering::Acquire) {
            break;
        }
        let Some((scope, seq)) = w.remote_pending.pop_front() else {
            break;
        };
        let Ok(canon) = scope.canonical() else {
            continue;
        };
        if matches!(w.attempts(&canon, seq), Some(0 | 3..)) {
            continue;
        }
        if service.is_tab_dismissed(&scope, seq) {
            w.record(&canon, seq, 0);
            continue;
        }
        if muted.contains(&scope.thread_id) {
            continue;
        }
        let q = { lock(&service.queues)?.get(&scope).cloned() };
        let Some(q) = q else {
            continue;
        };
        if lock(&q.active)?.is_some() {
            w.remote_pending.push_back((scope, seq));
            continue;
        }
        let eligible = {
            let state = lock(&q.state)?;
            let report_seq = state.report["sequence"].as_i64().unwrap_or_default();
            let state_str = state.report["state"].as_str();
            let blocked = state.report["blocked"].as_u64().unwrap_or_default();
            if report_seq != seq
                || blocked > 0
                || matches!(state_str, Some("running" | "waiting_user"))
            {
                false
            } else if let Some(db) = state.store.as_ref() {
                db.db
                    .query_row(
                        "SELECT role='assistant' AND streaming_state=0 FROM companion_messages \
                         WHERE scope_key=? AND deleted=0 ORDER BY seq DESC LIMIT 1",
                        [&canon],
                        |r| r.get::<_, bool>(0),
                    )
                    .optional()?
                    == Some(true)
            } else {
                false
            }
        };
        if !eligible {
            continue;
        }
        let p = json!({
            "environmentId": scope.environment_id,
            "projectId": scope.project_id,
            "worktreeId": scope.worktree_id,
            "threadId": scope.thread_id,
        });
        let result = service.dispatch("companion:tab:predict", &p);
        let skipped = matches!(
            result["skipped"].as_str(),
            Some("muted" | "running" | "waiting_user")
        );
        let cached = result["cached"] == true;
        if !cached && !skipped && result["pending"] != true {
            budget -= 1;
        }
        if result["ok"] == true && result["pending"] != true && result["stale"] != true {
            w.record(&canon, seq, 0);
        } else if result["code"] == "REDACTION_BLOCKED" {
            w.record(&canon, seq, 3);
        } else {
            let attempts = w.attempts(&canon, seq).unwrap_or_default() + 1;
            w.record(&canon, seq, attempts);
            if attempts < 3 {
                w.remote_pending.push_back((scope, seq));
            }
        }
    }
    Ok(())
}

pub fn run_once(service: &Service, w: &mut Inspector, stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    run_remote_once(service, w, stop)?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let Some(path) = service.projection_path() else {
        return Ok(());
    };
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let stamps = (stamp(path), stamp(Path::new(&wal)));
    if stamps.0.is_none() {
        w.stamps = None;
        w.pending.clear();
        return Ok(());
    }
    if w.stamps != Some(stamps) {
        let Some(db) = open_readonly_sqlite(path)? else {
            return Ok(());
        };
        let muted = lock(&service.config)?.muted_threads.clone();
        let snapshot = db.unchecked_transaction()?;
        let fresh = w.scan(&snapshot, &muted, stop)?;
        snapshot.commit()?;
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        // Keep eligible queued threads in FIFO order even when newer work arrives.
        let mut by_id: std::collections::HashMap<_, _> = fresh
            .iter()
            .map(|c| (c.scope.thread_id.as_str(), c))
            .collect();
        w.pending.retain_mut(|queued| {
            let Some(latest) = by_id.remove(queued.scope.thread_id.as_str()) else {
                return false;
            };
            queued.seq = latest.seq;
            queued.scope.clone_from(&latest.scope);
            queued.root.clone_from(&latest.root);
            true
        });
        let new_ids: std::collections::HashSet<_> = by_id.into_keys().map(str::to_owned).collect();
        w.pending.extend(
            fresh
                .into_iter()
                .filter(|c| new_ids.contains(&c.scope.thread_id)),
        );
        w.stamps = Some(stamps);
    }
    let mut budget = 2;
    for _ in 0..w.pending.len() {
        if budget == 0 || stop.load(Ordering::Acquire) {
            break;
        }
        let Some(candidate) = w.pending.pop_front() else {
            break;
        };
        let Ok(canon) = candidate.scope.canonical() else {
            continue;
        };
        let scope = &candidate.scope;
        let seq = candidate.seq;
        // Reserve only a free slot. Keep a foreground slot free and never evict
        // remote in-memory sessions to make room for speculative local work.
        let reserved = {
            let mut queues = lock(&service.queues)?;
            match queues.get(scope) {
                Some(q) if lock(&q.active)?.is_none() => None,
                None if queues.len() < 63 => {
                    let queue = Arc::new(Queue::default());
                    queues.insert(scope.clone(), queue.clone());
                    Some(queue)
                }
                _ => {
                    w.pending.push_back(candidate);
                    continue;
                }
            }
        };
        let p = json!({
            "environmentId":"local","threadId":scope.thread_id,
            "projectId":scope.project_id,"worktreeId":scope.worktree_id,
            "projectRoot":candidate.root,"statePath":path
        });
        let result = service.dispatch("companion:tab:predict", &p);
        // The suggestion is durable. Release our temporary queue unless a
        // foreground request has taken it over or started supervision.
        if let Some(queue) = reserved {
            let mut queues = lock(&service.queues)?;
            if queues.get(scope).is_some_and(|q| Arc::ptr_eq(q, &queue))
                && Arc::strong_count(&queue) == 2
                && queue.state.try_lock().is_ok_and(|s| !s.supervising())
            {
                queues.remove(scope);
            }
        }
        let skipped = matches!(
            result["skipped"].as_str(),
            Some("muted" | "running" | "waiting_user")
        );
        let cached = result["cached"] == true;
        if !cached && !skipped && result["pending"] != true {
            budget -= 1
        }
        // dispatch encodes errors as ok=false. A successful null prediction is final.
        if result["ok"] == true && result["pending"] != true && result["stale"] != true {
            w.record(&canon, seq, 0);
        } else {
            let attempts = w.attempts(&canon, seq).unwrap_or_default() + 1;
            w.record(&canon, seq, attempts);
            if attempts < 3 {
                w.pending.push_back(candidate)
            }
        }
    }
    Ok(())
}
pub fn spawn(service: Arc<Service>, stop: Arc<AtomicBool>) -> Result<thread::JoinHandle<()>> {
    Ok(thread::Builder::new()
        .name("companion-prewarm".into())
        .spawn(move || {
            let mut inspector = Inspector::default();
            loop {
                for _ in 0..50 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    if service.wait_remote_prewarm(Duration::from_millis(100)) {
                        break;
                    }
                }
                if stop.load(Ordering::Acquire) {
                    return;
                }
                if let Err(e) = run_once(&service, &mut inspector, &stop) {
                    eprintln!("companion prewarm: {e}");
                }
            }
        })?)
}
