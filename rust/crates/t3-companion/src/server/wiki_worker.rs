//! Low-frequency local projection scan. No model calls or queue locks.
use super::*;
use t3_telemetry::store::open_readonly_sqlite;

impl Service {
    pub(super) fn wiki_request(
        &self,
        action: &str,
        p: &Value,
        s: &ScopeKey,
        cfg: &Settings,
    ) -> Result<Value> {
        if s.environment_id != "local" || p["remote"] == true {
            if action.ends_with(":dismissAlert") {
                return Ok(json!({"ok":false,"code":"REMOTE_READONLY"}));
            }
            // Remote projections are ephemeral. Never resolve a local project shard for them.
            return Ok(
                json!({"projectKey":t3_core::sha256_hex(s.canonical()?.as_bytes()),"isolated":true,"wikiDir":null,"docs":[],"hubMemory":{"available":false,"readonly":true,"boundaryCount":0,"boundaries":[]},"riskAlert":null}),
            );
        }
        let mut slot = None;
        let db = self.store(s, cfg, &mut slot)?;
        if action.ends_with(":dismissAlert") {
            return wiki::dismiss(db, s, p);
        }
        let state = p["statePath"]
            .as_str()
            .map(Path::new)
            .or_else(|| self.state_path.get().map(PathBuf::as_path));
        if let Some(path) = state {
            db.sync_local(s, path)?;
        }
        let mut root = p["projectRoot"].as_str().map(PathBuf::from);
        if root.is_none()
            && let Some(path) = state
            && let Some(source) = open_readonly_sqlite(path)?
        {
            use rusqlite::OptionalExtension;
            root=source.query_row("SELECT coalesce(nullif(json_extract(t.payload_json,'$.worktreePath'),''),p.workspace_root)
                FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
                WHERE t.thread_id=? AND p.project_id=?",[&s.thread_id,&s.project_id],|r|r.get::<_,Option<String>>(0)).optional()?.flatten().map(PathBuf::from);
        }
        wiki::refresh(db, s, &self.hub, root.as_deref(), state)
    }
}
pub fn run_once(service: &Service, stop: &AtomicBool) -> Result<()> {
    let Some(path) = service.state_path.get() else {
        return Ok(());
    };
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let cfg = lock(&service.config)?.clone();
    let Some(source) = open_readonly_sqlite(path)? else {
        return Ok(());
    };
    let filter = sync::message_event_filter(&sync::columns(&source, "orchestration_events")?);
    let deleted = if sync::columns(&source, "projection_projects")?.contains("deleted_at") {
        "AND p.deleted_at IS NULL"
    } else {
        ""
    };
    let rows=source.prepare(&format!("SELECT t.thread_id,p.project_id,coalesce(nullif(json_extract(t.payload_json,'$.worktreePath'),''),p.workspace_root),
 (SELECT max(sequence) FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=t.thread_id {filter})
 FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
 WHERE t.deleted_at IS NULL AND t.archived_at IS NULL {deleted} AND json_valid(t.payload_json)
 AND coalesce(json_extract(t.payload_json,'$.lineage.relationshipToParent'),'') NOT IN ('subagent','sideChat')
 AND t.updated_at>=strftime('%Y-%m-%dT%H:%M:%S.000Z','now','-30 minutes')
 AND (SELECT role='assistant' AND streaming=0 FROM orchestration_v2_projection_messages WHERE thread_id=t.thread_id ORDER BY created_at DESC,message_id DESC LIMIT 1)
 ORDER BY t.updated_at DESC LIMIT 64"))?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<i64>>(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    // Process older completions first so the latest thread owns the project snapshot.
    let mut recent = std::collections::HashSet::new();
    for (id, pid, root, seq) in rows.into_iter().rev() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let (Some(root), Some(seq)) = (root, seq) else {
            continue;
        };
        if seq <= 0
            || cfg.muted_threads.contains(&id)
            || matches!(
                sync::local_state(&source, &id)?,
                TurnLifecycleState::Running | TurnLifecycleState::WaitingUser
            )
        {
            continue;
        }
        let root = Path::new(&root);
        if !root.is_absolute()
            || root.parent().is_none()
            || SafePathGuard::open_existing_dir_no_follow(root).is_err()
        {
            continue;
        }
        let Ok(identity) = t3_core::ProjectBinding::bind(root).and_then(|b| b.resolve_identity())
        else {
            continue;
        };
        let scope = ScopeKey::new("local", &pid, &identity.worktree().worktree_id, &id)?;
        recent.insert(scope.clone());
        if lock(&service.wiki_seen)?
            .get(&scope)
            .is_some_and(|v| *v >= seq)
        {
            continue;
        }
        let update = || -> Result<()> {
            let mut slot = None;
            let db = service.store(&scope, &cfg, &mut slot)?;
            let current:bool=db.db.query_row(
              "SELECT EXISTS(SELECT 1 FROM companion_wiki_cursor WHERE project_key=? AND last_thread_id=? AND last_sequence>=?)",
              rusqlite::params![wiki::key(&scope)?,id,seq],|r|r.get(0))?;
            if !current {
                db.sync_local(&scope, path)?;
                wiki::refresh(db, &scope, &service.hub, Some(root), Some(path))?;
            }
            Ok(())
        };
        match update() {
            Ok(()) => {
                lock(&service.wiki_seen)?.insert(scope, seq);
            }
            Err(e) => eprintln!("companion wiki project: {e}"),
        }
    }
    lock(&service.wiki_seen)?.retain(|s, _| recent.contains(s));
    Ok(())
}
pub fn spawn(service: Arc<Service>, stop: Arc<AtomicBool>) -> Result<thread::JoinHandle<()>> {
    Ok(thread::Builder::new()
        .name("companion-wiki".into())
        .spawn(move || {
            loop {
                for _ in 0..150 {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                if let Err(e) = run_once(&service, &stop) {
                    eprintln!("companion wiki: {e}")
                }
            }
        })?)
}
