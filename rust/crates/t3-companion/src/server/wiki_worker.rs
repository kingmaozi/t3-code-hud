//! Low-frequency four-source-gated LLM Wiki compiler worker.
//! Holds zero Mutex or SQLite locks across model invocations.
use super::*;
use crate::wiki_compiler::CompileMode;
use rusqlite::OptionalExtension;
use std::collections::HashSet;
use t3_telemetry::store::open_readonly_sqlite;

const MAX_WORKER_COMPILE_FAILURES: u8 = 3;

/// RAII cancellation combiner that propagates either an RPC-scoped cancel token
/// or a daemon-wide shutdown token into a unified [`AtomicBool`] within `<= 25ms`,
/// unparking and joining its watcher thread immediately on drop.
pub struct CombinedCancel {
    flag: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    watcher: Option<thread::JoinHandle<()>>,
}

impl CombinedCancel {
    #[must_use]
    pub fn new(a: Arc<AtomicBool>, b: Arc<AtomicBool>) -> Self {
        let initial = a.load(Ordering::Acquire) || b.load(Ordering::Acquire);
        let flag = Arc::new(AtomicBool::new(initial));
        let done = Arc::new(AtomicBool::new(initial));
        let watcher = if initial {
            None
        } else {
            let flag_w = Arc::clone(&flag);
            let done_w = Arc::clone(&done);
            thread::Builder::new()
                .name("companion-wiki-cancel".into())
                .spawn(move || {
                    while !done_w.load(Ordering::Acquire) {
                        if a.load(Ordering::Acquire) || b.load(Ordering::Acquire) {
                            flag_w.store(true, Ordering::Release);
                            break;
                        }
                        thread::park_timeout(Duration::from_millis(25));
                    }
                })
                .ok()
        };
        Self {
            flag,
            done,
            watcher,
        }
    }

    #[must_use]
    pub fn token(&self) -> &AtomicBool {
        &self.flag
    }
}

impl Drop for CombinedCancel {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(handle) = self.watcher.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

struct InflightGuard<'a> {
    service: &'a Service,
    project_key: String,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut inflight) = self.service.wiki_inflight.lock() {
            inflight.remove(&self.project_key);
        }
    }
}

impl Service {
    fn try_begin_wiki_compile(&self, project_key: &str) -> Result<Option<InflightGuard<'_>>> {
        let mut inflight = lock(&self.wiki_inflight)?;
        if !inflight.insert(project_key.to_owned()) {
            return Ok(None);
        }
        Ok(Some(InflightGuard {
            service: self,
            project_key: project_key.to_owned(),
        }))
    }

    fn clear_wiki_failures(&self, project_key: &str) {
        if let Ok(mut failures) = self.wiki_fail.lock() {
            failures.retain(|(k, _), _| k != project_key);
        }
    }

    fn record_wiki_failure(&self, project_key: &str, source_hash: &str) -> u8 {
        if let Ok(mut failures) = self.wiki_fail.lock() {
            let entry = failures
                .entry((project_key.to_owned(), source_hash.to_owned()))
                .or_insert(0);
            *entry = entry.saturating_add(1);
            return *entry;
        }
        MAX_WORKER_COMPILE_FAILURES
    }

    fn wiki_failure_count(&self, project_key: &str, source_hash: &str) -> u8 {
        self.wiki_fail
            .lock()
            .ok()
            .and_then(|f| {
                f.get(&(project_key.to_owned(), source_hash.to_owned()))
                    .copied()
            })
            .unwrap_or(0)
    }

    pub(super) fn resolve_root(
        p: &Value,
        s: &ScopeKey,
        state: Option<&Path>,
    ) -> Result<Option<PathBuf>> {
        let mut root = p["projectRoot"].as_str().map(PathBuf::from);
        if root.is_none()
            && let Some(path) = state
            && let Some(source) = open_readonly_sqlite(path)?
        {
            root = source
                .query_row(
                    "SELECT coalesce(nullif(json_extract(t.payload_json,'$.worktreePath'),''),p.workspace_root)
                     FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
                     WHERE t.thread_id=? AND p.project_id=?",
                    [&s.thread_id, &s.project_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .map(PathBuf::from);
        }
        Ok(root)
    }

    fn compile_manual(
        &self,
        p: &Value,
        s: &ScopeKey,
        cfg: &Settings,
        root: Option<&Path>,
        state: Option<&Path>,
        rpc_cancel: &Arc<AtomicBool>,
    ) -> Result<Value> {
        let mode_raw = match p.get("mode") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_str().ok_or(Error::Invalid)?),
        };
        let mode = CompileMode::parse(mode_raw)?;
        let project_key = wiki::key(s)?;
        let Some(_inflight) = self.try_begin_wiki_compile(&project_key)? else {
            return Err(Error::Unavailable);
        };

        // Stage 1: sync local chat (if provided), enforce redaction circuit breaker,
        // snapshot evidence + forgotten digest, and release DB/lock.
        let mut slot = None;
        let db = self.store(s, cfg, &mut slot)?;
        let report_blocked = if let Some(path) = state {
            db.sync_local(s, path)?.blocked > 0
        } else {
            false
        };
        if report_blocked || wiki::has_blocked_messages(&db.db, s)? {
            drop(slot);
            self.queue_connect_mirror_with_cfg(s, cfg, root, state);
            return Err(Error::Blocked);
        }
        let start_forgotten_digest = wiki_compiler::forgotten_digest(&db.db, s)?;
        let source_hash = wiki_compiler::source_hash(db, s, root, &self.hub, state, None)?;
        let evidence = wiki_compiler::collect_evidence(db, s, root, &self.hub, state, mode, None)?;
        let seq = evidence.seq;
        let prompt = wiki_compiler::build_prompt(&evidence);
        let schema = wiki_compiler::wiki_compile_schema();
        let mut compile_cfg = cfg.clone();
        Session::read(&db.db, s)?.apply_model(&mut compile_cfg)?;
        drop(slot);

        // Stage 2: lock-free LLM invocation (single attempt within 55s / 65s RPC budget),
        // combining RPC-scoped cancel and process shutdown signals.
        let shutdown = self.shutdown_token();
        let combined = CombinedCancel::new(Arc::clone(rpc_cancel), Arc::clone(&shutdown));
        let output = wiki_compiler::invoke_runner(
            self.runner.as_ref(),
            &compile_cfg,
            &prompt,
            &schema,
            combined.token(),
            1,
        )?;
        drop(combined);
        if rpc_cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }

        // Stage 3: re-open DB, post-verify, and atomically verify blocked_count == 0
        // and forgotten_digest stability inside BEGIN IMMEDIATE before committing.
        let mut slot = None;
        let db = self.store(s, cfg, &mut slot)?;
        let compiled =
            wiki_compiler::verify_and_finalize(db, s, mode, &evidence, &output.text, seq)?;
        let res = wiki::commit_compiled(
            db,
            s,
            wiki::CommitCompiled {
                hub: &self.hub,
                root,
                state,
                compiled: &compiled,
                source_hash: &source_hash,
                expected_forgotten_digest: &start_forgotten_digest,
                seq,
            },
        )?;
        drop(slot);
        self.clear_wiki_failures(&project_key);
        self.queue_connect_mirror_with_cfg(s, cfg, root, state);
        Ok(res)
    }

    pub(super) fn wiki_request(
        &self,
        action: &str,
        p: &Value,
        s: &ScopeKey,
        cfg: &Settings,
        rpc_cancel: &Arc<AtomicBool>,
    ) -> Result<Value> {
        if s.environment_id != "local" || p["remote"] == true {
            if action.ends_with(":dismissAlert")
                || action.ends_with(":compile")
                || action.ends_with(":boundarySet")
            {
                return Ok(json!({"ok":false,"code":"REMOTE_READONLY"}));
            }
            // Remote projections are ephemeral. Never resolve a local project shard for them.
            return Ok(json!({
                "projectKey": t3_core::sha256_hex(s.canonical()?.as_bytes()),
                "isolated": true,
                "wikiDir": null,
                "compiledByLlm": false,
                "lastMode": "baseline",
                "docs": [],
                "hubMemory": {
                    "available": false,
                    "readonly": true,
                    "boundaryCount": 0,
                    "boundaries": []
                },
                "riskAlert": null,
                "projectScan": null,
                "boundaries": [],
                "architectureGraph": null,
                "handoffBrief": null,
            }));
        }
        let state = p["statePath"]
            .as_str()
            .map(Path::new)
            .or_else(|| self.state_path.get().map(PathBuf::as_path));
        if action.ends_with(":boundarySet") {
            let root = Self::resolve_root(p, s, state)?;
            let mut res = {
                let mut slot = None;
                let db = self.store(s, cfg, &mut slot)?;
                wiki::boundary_set(db, s, &self.hub, p)?
            };
            let mut vault_mirror_error: Option<String> = None;
            // Vault-A-First SSOT mirror: persist boss-confirmed/custom boundaries directly
            // into Vault A, and retire them when obsoleted so Vault A never resurrects them.
            if let Some(project_root) = root.as_deref()
                && let Some(boundary) = res.get("boundary")
            {
                let boundary_id = boundary["boundaryId"].as_str().unwrap_or("");
                match p["op"].as_str() {
                    Some("customAdd" | "confirm") => {
                        if let Some(plain) = boundary["plainText"].as_str()
                            && !plain.trim().is_empty()
                        {
                            let trigger = boundary["triggerText"].as_str().unwrap_or("");
                            let level = boundary["level"].as_str().unwrap_or("red");
                            let content = if trigger.trim().is_empty() {
                                plain.trim().to_owned()
                            } else {
                                format!("{} → {}", trigger.trim(), plain.trim())
                            };
                            let title: String = plain.trim().chars().take(60).collect();
                            let mirror_result = t3_core::ProjectBinding::bind(project_root)
                                .and_then(|b| b.resolve_identity())
                                .map_err(Error::Core)
                                .and_then(|id| {
                                    // Anchor sanitizer key to the project-level shared repo path
                                    // so main checkout and linked worktrees produce identical
                                    // deterministic placeholders for shared Vault A mirrors.
                                    let canonical = id.canonical_project_path().to_string_lossy();
                                    let mut guard = super::pass_b::boundary_vault_sanitizer(
                                        cfg.policy()?,
                                        &canonical,
                                    )?;
                                    let clean_title = guard.clean(&title)?;
                                    let clean_content = guard.clean(&content)?;
                                    crate::memory::write_boss_boundary_to_vault(
                                        project_root,
                                        &self.hub,
                                        boundary_id,
                                        clean_title.trim(),
                                        clean_content.trim(),
                                        level,
                                    )
                                });
                            if let Err(e) = mirror_result {
                                eprintln!(
                                    "companion boundary vault mirror failed ({boundary_id}): {e}"
                                );
                                vault_mirror_error = Some(e.to_string());
                            }
                        }
                    }
                    Some("obsolete") => {
                        if let Err(e) = crate::memory::retire_boss_boundary_in_vault(
                            project_root,
                            &self.hub,
                            boundary_id,
                        ) {
                            eprintln!(
                                "companion boundary vault mirror retire failed ({boundary_id}): {e}"
                            );
                            vault_mirror_error = Some(e.to_string());
                        }
                    }
                    _ => {}
                }
            }
            self.queue_connect_mirror_with_cfg(s, cfg, root.as_deref(), state);
            if let Some(error) = vault_mirror_error {
                res["vaultMirrorError"] = json!(error);
            }
            return Ok(res);
        }
        if action.ends_with(":compile") {
            let root = Self::resolve_root(p, s, state)?;
            return self.compile_manual(p, s, cfg, root.as_deref(), state, rpc_cancel);
        }
        let root = Self::resolve_root(p, s, state)?;
        let mut slot = None;
        let db = self.store(s, cfg, &mut slot)?;
        if action.ends_with(":dismissAlert") {
            let res = wiki::dismiss(db, s, p)?;
            drop(slot);
            self.queue_connect_mirror_with_cfg(s, cfg, root.as_deref(), state);
            return Ok(res);
        }
        if let Some(path) = state {
            db.sync_local(s, path)?;
        }
        let res = wiki::refresh(db, s, &self.hub, root.as_deref(), state)?;
        drop(slot);
        self.queue_connect_mirror_with_cfg(s, cfg, root.as_deref(), state);
        Ok(res)
    }

    /// Single-source Vault A Dreaming & Boss Conflict Queue RPC handlers.
    pub(super) fn dream_request(
        &self,
        action: &str,
        p: &Value,
        s: &ScopeKey,
        cfg: &Settings,
        pre_policy_epoch: u64,
        preview_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Value> {
        // Defense in depth: the daemon gates Vault A access on the memory
        // plugin and stamps `memoryEnabled`; never touch Vault A without it.
        if p.get("memoryEnabled").and_then(Value::as_bool) == Some(false) {
            return Ok(json!({
                "ok": false,
                "code": "PLUGIN_DISABLED",
                "error": "Memory plugin is disabled"
            }));
        }
        if s.environment_id != "local" || p["remote"] == true {
            return Ok(json!({"ok": false, "code": "REMOTE_READONLY"}));
        }
        let state = p["statePath"]
            .as_str()
            .map(Path::new)
            .or_else(|| self.state_path.get().map(PathBuf::as_path));
        let Some(root) = Self::resolve_root(p, s, state)? else {
            return Err(Error::Invalid);
        };
        let identity = t3_core::ProjectBinding::bind(&root).and_then(|b| b.resolve_identity())?;
        let vault_dir =
            crate::memory::configured_vault().unwrap_or_else(|| self.hub.join("memory"));

        match action {
            "companion:dream:status" => {
                if !vault_dir.join("index.sqlite").is_file() {
                    return Ok(json!({
                        "ok": true,
                        "available": false,
                        "autoEnabled": true,
                        "cooldownSecs": t3_memory::DEFAULT_DREAM_COOLDOWN_SECS,
                        "openConflictCount": 0,
                    }));
                }
                let vault = t3_memory::MemoryVault::open_readonly_offline(&vault_dir)?;
                let st = vault.dream_status_with_identity(&identity)?;
                Ok(json!({"ok": true, "available": true, "state": st}))
            }
            "companion:dream:toggle" => {
                let auto_enabled = p.get("autoEnabled").and_then(Value::as_bool);
                let cooldown_secs = p.get("cooldownSecs").and_then(Value::as_u64);
                let vault = t3_memory::MemoryVault::open_offline(&vault_dir)?;
                let st =
                    vault.set_dream_config_with_identity(&identity, auto_enabled, cooldown_secs)?;
                Ok(json!({"ok": true, "state": st}))
            }
            "companion:dream:run" => {
                let force = p.get("force").and_then(Value::as_bool).unwrap_or(false);
                let vault = t3_memory::MemoryVault::open_offline(&vault_dir)?;
                let res = vault.run_dream_pass_a_with_identity(
                    &identity,
                    t3_memory::DreamRunOptions {
                        force,
                        now_ms: None,
                        extra_source_hash: None,
                    },
                )?;
                Ok(serde_json::to_value(res)?)
            }
            "companion:dream:conflicts" => {
                if !vault_dir.join("index.sqlite").is_file() {
                    return Ok(json!({"ok": true, "conflicts": []}));
                }
                let open_only = p.get("openOnly").and_then(Value::as_bool).unwrap_or(true);
                let vault = t3_memory::MemoryVault::open_readonly_offline(&vault_dir)?;
                let conflicts = vault.list_conflicts_with_identity(&identity, open_only)?;
                Ok(json!({"ok": true, "conflicts": conflicts}))
            }
            "companion:dream:resolve" => {
                let cid = string(p, "conflictId")?;
                let res_str = string(p, "resolution")?;
                let resolution = match res_str {
                    "keep_old" | "resolved_keep_old" => {
                        t3_protocol::memory::ConflictStatus::ResolvedKeepOld
                    }
                    "accept_new" | "resolved_accept_new" => {
                        t3_protocol::memory::ConflictStatus::ResolvedAcceptNew
                    }
                    "merge" | "resolved_merged" => {
                        t3_protocol::memory::ConflictStatus::ResolvedMerged
                    }
                    "dismiss" | "dismissed" => t3_protocol::memory::ConflictStatus::Dismissed,
                    _ => return Err(Error::Invalid),
                };
                let merged = p.get("mergedContent").and_then(Value::as_str);
                let vault = t3_memory::MemoryVault::open_offline(&vault_dir)?;
                let entry =
                    vault.resolve_conflict_with_identity(&identity, cid, resolution, merged)?;
                Ok(json!({"ok": true, "conflict": entry}))
            }
            "companion:dream:passBPreview" => {
                let cancel = preview_cancel.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
                self.pass_b_preview(
                    p,
                    s,
                    cfg,
                    &root,
                    &identity,
                    &vault_dir,
                    pre_policy_epoch,
                    &cancel,
                )
            }
            "companion:dream:passBApply" => {
                self.pass_b_apply(p, s, cfg, &root, &identity, &vault_dir)
            }
            "companion:memory:reconcile" => {
                self.memory_reconcile(p, s, cfg, &root, &identity, &vault_dir)
            }
            "companion:memory:promoteRule" => {
                // Private strategy rule -> Vault A Candidate quarantine. The
                // payload may carry explicit {title, content, module}, or a
                // `ruleId` resolving to a `companion_strategy` item whose
                // text fills any missing fields. Validation, redaction, and
                // the candidate-tier write live in `crate::memory`.
                let module = p
                    .get("module")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("constraints")
                    .to_owned();
                let mut title = p
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let mut content = p
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let rule_id = p
                    .get("ruleId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let mut evidence_ref = rule_id
                    .as_ref()
                    .map(|id| format!("companion-strategy:{id}"));
                if (title.is_none() || content.is_none())
                    && let Some(rule_id) = rule_id.as_deref()
                {
                    let mut slot = None;
                    let db = self.store(s, cfg, &mut slot)?;
                    let project_key = crate::brief::project_brief_key(&s.project_id)?;
                    let items_json: Option<String> = db
                        .db
                        .query_row(
                            "SELECT items_json FROM companion_strategy WHERE project_key = ?1",
                            [&project_key],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let items: Value = items_json
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()?
                        .unwrap_or(Value::Null);
                    let item = items
                        .as_array()
                        .and_then(|arr| arr.iter().find(|i| i["id"] == rule_id))
                        .ok_or(Error::Invalid)?;
                    let text = item["text"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or(Error::Invalid)?
                        .to_owned();
                    if content.is_none() {
                        content = Some(text.clone());
                    }
                    if title.is_none() {
                        title = Some(text.chars().take(60).collect());
                    }
                }
                let title = title.ok_or(Error::Invalid)?;
                let content = content.ok_or(Error::Invalid)?;
                if evidence_ref.is_none() {
                    evidence_ref = p
                        .get("evidenceRef")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
                // Redact under the operator's configured policy — never a
                // hardcoded default. Block hits reject the write entirely.
                let policy = cfg.policy()?;
                let promoted = match crate::memory::promote_private_rule_to_vault(
                    &root,
                    &self.hub,
                    policy,
                    &title,
                    &content,
                    &module,
                    evidence_ref.as_deref(),
                ) {
                    Ok(promoted) => promoted,
                    Err(Error::Blocked) => {
                        return Ok(json!({
                            "ok": false,
                            "code": "REDACTED_BLOCKED",
                            "error": "Rule blocked by redaction policy"
                        }));
                    }
                    Err(err) => return Err(err),
                };
                Ok(json!({
                    "ok": true,
                    "recordId": promoted.record_id,
                    "vaultTier": "candidate",
                    "title": promoted.title,
                    "module": promoted.module,
                }))
            }
            "companion:memory:migrateCompanion" => {
                let mut slot = None;
                let db = self.store(s, cfg, &mut slot)?;
                let imported =
                    crate::memory::import_companion_boundaries_to_vault(db, s, &root, &self.hub)?;
                Ok(json!({"ok": true, "importedCount": imported}))
            }
            _ => Err(Error::Invalid),
        }
    }
}

fn process_candidate(
    service: &Service,
    cfg: &Settings,
    path: &Path,
    scope: &ScopeKey,
    root: &Path,
    seq: i64,
    stop: &AtomicBool,
) -> Result<()> {
    let project_key = wiki::key(scope)?;

    // Read-only five-source fingerprint gate (zero DB writes, zero Runner calls on hit).
    let mut slot = None;
    let db = service.store(scope, cfg, &mut slot)?;
    if wiki::has_blocked_messages(&db.db, scope)? {
        return Ok(());
    }
    let start_cursor = wiki::read_cursor_hash(db, &project_key)?;
    let source_hash =
        wiki_compiler::source_hash(db, scope, Some(root), &service.hub, Some(path), Some(seq))?;
    if wiki::cursor_matches_llm(&start_cursor, &source_hash) {
        return Ok(());
    }
    drop(slot);

    if service.wiki_failure_count(&project_key, &source_hash) >= MAX_WORKER_COMPILE_FAILURES {
        let mut slot = None;
        let db = service.store(scope, cfg, &mut slot)?;
        if db.sync_local(scope, path)?.blocked > 0 || wiki::has_blocked_messages(&db.db, scope)? {
            drop(slot);
            service.queue_connect_mirror_with_cfg(scope, cfg, Some(root), Some(path));
            return Ok(());
        }
        wiki::refresh(db, scope, &service.hub, Some(root), Some(path))?;
        drop(slot);
        service.queue_connect_mirror_with_cfg(scope, cfg, Some(root), Some(path));
        return Ok(());
    }

    let Some(_inflight) = service.try_begin_wiki_compile(&project_key)? else {
        return Ok(());
    };

    // Sync only if the local mirror trails `seq`, enforce redaction circuit breaker,
    // and snapshot sanitized evidence + forgotten digest.
    let mut slot = None;
    let db = service.store(scope, cfg, &mut slot)?;
    let synced_seq: i64 = db
        .db
        .query_row(
            "SELECT sequence FROM sync_cursors WHERE scope_key=?",
            [scope.canonical()?],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let report_blocked = if synced_seq < seq {
        db.sync_local(scope, path)?.blocked > 0
    } else {
        false
    };
    if report_blocked || wiki::has_blocked_messages(&db.db, scope)? {
        drop(slot);
        service.queue_connect_mirror_with_cfg(scope, cfg, Some(root), Some(path));
        return Ok(());
    }
    let start_forgotten_digest = wiki_compiler::forgotten_digest(&db.db, scope)?;
    let evidence = wiki_compiler::collect_evidence(
        db,
        scope,
        Some(root),
        &service.hub,
        Some(path),
        CompileMode::Compile,
        Some(seq),
    )?;
    let prompt = wiki_compiler::build_prompt(&evidence);
    let schema = wiki_compiler::wiki_compile_schema();
    let mut compile_cfg = cfg.clone();
    Session::read(&db.db, scope)?.apply_model(&mut compile_cfg)?;
    drop(slot);

    // Lock-free compilation with up to 3 bounded backoff retries.
    match wiki_compiler::invoke_runner(
        service.runner.as_ref(),
        &compile_cfg,
        &prompt,
        &schema,
        stop,
        MAX_WORKER_COMPILE_FAILURES as usize,
    ) {
        Ok(output) => {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let mut slot = None;
            let db = service.store(scope, cfg, &mut slot)?;
            let compiled = wiki_compiler::verify_and_finalize(
                db,
                scope,
                CompileMode::Compile,
                &evidence,
                &output.text,
                seq,
            )?;
            let commit_res = wiki::commit_compiled(
                db,
                scope,
                wiki::CommitCompiled {
                    hub: &service.hub,
                    root: Some(root),
                    state: Some(path),
                    compiled: &compiled,
                    source_hash: &source_hash,
                    expected_forgotten_digest: &start_forgotten_digest,
                    seq,
                },
            );
            drop(slot);
            match commit_res {
                Ok(_) => {
                    service.clear_wiki_failures(&project_key);
                    service.queue_connect_mirror_with_cfg(scope, cfg, Some(root), Some(path));
                }
                Err(Error::Blocked) => {
                    service.queue_connect_mirror_with_cfg(scope, cfg, Some(root), Some(path));
                    return Ok(());
                }
                Err(Error::CasConflict) => return Ok(()),
                Err(err) => return Err(err),
            }
        }
        Err(err) => {
            service.record_wiki_failure(&project_key, &source_hash);
            let mut slot = None;
            let db = service.store(scope, cfg, &mut slot)?;
            wiki::refresh(db, scope, &service.hub, Some(root), Some(path))?;
            drop(slot);
            service.queue_connect_mirror_with_cfg(scope, cfg, Some(root), Some(path));
            return Err(err);
        }
    }
    Ok(())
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
    let rows = source
        .prepare(&format!(
            "SELECT t.thread_id,p.project_id,coalesce(nullif(json_extract(t.payload_json,'$.worktreePath'),''),p.workspace_root),
             (SELECT max(sequence) FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=t.thread_id {filter})
             FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
             WHERE t.deleted_at IS NULL AND t.archived_at IS NULL {deleted} AND json_valid(t.payload_json)
             AND coalesce(json_extract(t.payload_json,'$.lineage.relationshipToParent'),'') NOT IN ('subagent','sideChat')
             AND t.updated_at>=strftime('%Y-%m-%dT%H:%M:%S.000Z','now','-30 minutes')
             AND (SELECT role='assistant' AND streaming=0 FROM orchestration_v2_projection_messages WHERE thread_id=t.thread_id ORDER BY created_at DESC,message_id DESC LIMIT 1)
             ORDER BY t.updated_at DESC, t.thread_id DESC LIMIT 64"
        ))?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Process newest completions first and deduplicate per project_key so each
    // (environment_id, project_id, worktree_id) drives at most one latest main
    // thread per worker cycle without cursor ping-pong.
    let mut seen_projects = HashSet::new();
    for (id, pid, root, seq) in rows {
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
        let project_key = wiki::key(&scope)?;
        if !seen_projects.insert(project_key) {
            continue;
        }
        if let Err(e) = process_candidate(service, &cfg, path, &scope, root, seq, stop) {
            eprintln!("companion wiki project: {e}");
        }
    }
    Ok(())
}

/// Single-Source Dreaming Pass A background tick across recently active local projects.
///
/// Pre-checks Vault A via `open_readonly_offline` first so disabled / cooldown /
/// no-delta ticks perform zero writable opens or WAL mutations. When due, opens
/// Vault A and runs deterministic Pass A (0 LLM tokens, never auto-overwrites conflicts).
pub fn run_dream_once(service: &Service, stop: &AtomicBool) -> Result<()> {
    let Some(path) = service.state_path.get() else {
        return Ok(());
    };
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let vault_dir = ["T3_MEMORY_VAULT_DIR", "T3_HUB_MEMORY_DIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| service.hub.join("memory"));
    if !vault_dir.join("index.sqlite").is_file() {
        return Ok(());
    }
    let Some(source) = open_readonly_sqlite(path)? else {
        return Ok(());
    };
    let deleted = if sync::columns(&source, "projection_projects")?.contains("deleted_at") {
        "AND p.deleted_at IS NULL"
    } else {
        ""
    };
    let rows = source
        .prepare(&format!(
            "SELECT DISTINCT coalesce(nullif(json_extract(t.payload_json,'$.worktreePath'),''),p.workspace_root)
             FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
             WHERE t.deleted_at IS NULL AND t.archived_at IS NULL {deleted} AND json_valid(t.payload_json)
             AND t.updated_at>=strftime('%Y-%m-%dT%H:%M:%S.000Z','now','-30 minutes')
             LIMIT 32"
        ))?
        .query_map([], |r| r.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let mut seen_scopes = HashSet::new();
    for root_opt in rows {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Some(root_str) = root_opt else {
            continue;
        };
        let root = Path::new(&root_str);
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
        let scope_dedup = format!(
            "{}::{}",
            identity.canonical_root().display(),
            identity.worktree().worktree_id
        );
        if !seen_scopes.insert(scope_dedup) {
            continue;
        }
        // Fast strictly-readonly pre-check before taking any RW handle.
        let due = match t3_memory::MemoryVault::open_readonly_offline(&vault_dir)
            .and_then(|v| v.dream_status_with_identity(&identity))
        {
            Ok(st) => {
                if !st.auto_enabled {
                    false
                } else {
                    let cooldown_ms = st.cooldown_secs.saturating_mul(1000) as i64;
                    let cooldown_ok = st.last_run_at_ms <= 0
                        || now_ms.saturating_sub(st.last_run_at_ms) >= cooldown_ms;
                    let delta_ok =
                        st.last_run_at_ms <= 0 || st.current_record_gen != st.last_record_gen;
                    cooldown_ok && delta_ok
                }
            }
            Err(_) => false,
        };
        if !due {
            continue;
        }
        if let Ok(vault) = t3_memory::MemoryVault::open_offline(&vault_dir) {
            let _ = vault
                .run_dream_pass_a_with_identity(&identity, t3_memory::DreamRunOptions::default());
        }
    }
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
                if let Err(e) = run_dream_once(&service, &stop) {
                    eprintln!("companion dream: {e}")
                }
                if let Err(e) = run_once(&service, &stop) {
                    eprintln!("companion wiki: {e}")
                }
            }
        })?)
}
