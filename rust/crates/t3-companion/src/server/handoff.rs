//! The project lock serializes read-modify-write across threads.
//! It is never held while running the advisor or collecting Git data.
//! Automatic advisor radar is retired in V3 Wave 4A; explicit manual advisor runs remain active.
use super::*;
use crate::{
    brief::{AdvisorNote, ProjectBrief, render_brief_markdown},
    workspace::{Workspace, clean_value},
};

use t3_memory::time::now_epoch_ms;
fn baseline(db: &Store) -> Result<usize> {
    let n=db.db.query_row("SELECT coalesce(max(last_sequence),0) FROM companion_observations WHERE kind='advisor_baseline'",[],|r|r.get::<_,i64>(0))?;
    usize::try_from(n).map_err(|_| Error::Invalid)
}

#[derive(Default)]
pub(super) struct ProjectState {
    advisor_running: bool,
    advisor_owner: Option<ScopeKey>,
    advisor_cancel: Arc<AtomicBool>,
}
impl ProjectState {
    pub(super) fn cancel_advisor(&self, owner: Option<&ScopeKey>) {
        if self.advisor_running && (owner.is_none() || owner == self.advisor_owner.as_ref()) {
            self.advisor_cancel.store(true, Ordering::Release);
        }
    }
}

pub(super) struct AdvisorRun {
    project: Arc<Mutex<ProjectState>>,
    cancel: Arc<AtomicBool>,
}
impl AdvisorRun {
    pub(super) fn start(project: Arc<Mutex<ProjectState>>, scope: &ScopeKey) -> Result<Self> {
        let mut state = lock(&project)?;
        if state.advisor_running {
            return Err(Error::Unavailable);
        }
        state.advisor_running = true;
        state.advisor_owner = Some(scope.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        state.advisor_cancel = cancel.clone();
        drop(state);
        Ok(Self { project, cancel })
    }
    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}
impl Drop for AdvisorRun {
    fn drop(&mut self) {
        let mut state = self.project.lock().unwrap_or_else(|e| e.into_inner());
        state.advisor_running = false;
        state.advisor_owner = None;
    }
}

impl Service {
    pub(super) fn project(&self, scope: &ScopeKey) -> Result<Arc<Mutex<ProjectState>>> {
        Ok(lock(&self.projects)?
            .entry(scope.project_id.to_owned())
            .or_default()
            .clone())
    }
}
pub(super) fn result(brief: &ProjectBrief) -> Value {
    json!({"brief":brief,"markdown":render_brief_markdown(brief,None)})
}
fn optional<'a>(p: &'a Value, k: &str) -> Result<Option<&'a str>> {
    p.get(k)
        .filter(|v| !v.is_null())
        .map(|_| string(p, k))
        .transpose()
}

/// Old automatic advisor radar is retired: `thread:state.advisorHint` is always `null`.
pub(super) fn hint() -> Value {
    Value::Null
}

/// Automatic advisor escalation is permanently retired in V3 Wave 4A.
pub(super) fn auto_allowed(_cfg: &Settings, _scope: &ScopeKey) -> bool {
    false
}

fn session_evidence(db: &mut Store, scope: &ScopeKey) -> Result<String> {
    let key = scope.canonical()?;
    let blocked: bool = db.db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_cursors WHERE scope_key=? AND blocked_count>0)",
        [&key],
        |r| r.get(0),
    )?;
    if blocked {
        return Err(Error::Blocked);
    }
    let recent = db.db.prepare(
        "SELECT actor,redacted_text FROM companion_messages
         WHERE scope_key=? AND deleted=0 AND streaming_state=0 AND actor IN ('Human','MainAssistant')
         ORDER BY seq DESC LIMIT 6"
    )?.query_map([&key], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let pending = db
        .db
        .prepare(
            "SELECT json_extract(claim_json,'$.text') FROM claims
         WHERE scope_key=? AND status='anchored' AND json_extract(claim_json,'$.actor')='human'
           AND coalesce(json_extract(claim_json,'$.expiresAtMs')>?,1)
         ORDER BY revision DESC,id LIMIT 10",
        )?
        .query_map(rusqlite::params![key, now_epoch_ms()], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let vault = db.session(scope)?;
    let mut out = String::from("recent\n");
    for (actor, text) in recent.into_iter().rev() {
        let clean = vault.clean(&text)?;
        out.push_str(&format!(
            "{actor}: {}\n",
            &clean[..clean.floor_char_boundary(384)]
        ));
    }
    out.push_str("anchored（仅待确认，不代表已批准）\n");
    for text in pending {
        let clean = vault.clean(&text)?;
        out.push_str(&clean[..clean.floor_char_boundary(160)]);
        out.push('\n');
    }
    debug_assert!(out.len() <= 4096);
    Ok(out)
}

impl AdvisorRun {
    pub(super) fn advise(
        &self,
        service: &Service,
        queue: &Queue,
        scope: &ScopeKey,
        settings: &Settings,
        p: &Value,
    ) -> Result<Value> {
        let auto = p
            .get("automatic")
            .filter(|v| !v.is_null())
            .map(|v| v.as_bool().ok_or(Error::Invalid))
            .transpose()?
            .unwrap_or(false);
        if auto || (auto && !auto_allowed(settings, scope)) {
            return Ok(json!({
                "ok": false,
                "code": "PROTOCOL_RETIRED",
                "retired": true,
                "skipped": true,
                "reason": "auto_advisor_retired"
            }));
        }
        let cfg = &settings.advisor;
        if !cfg.enabled {
            return Err(Error::Invalid);
        }
        let question = optional(p, "question")?.unwrap_or("请检查偏航、漏项和记忆整理需求");
        let requested = optional(p, "trigger")?;
        if question.len() > 16384 || requested.is_some_and(|v| v.len() > 128) {
            return Err(Error::Invalid);
        }
        let hub = &service.hub;
        let source = Path::new(string(p, "statePath")?);
        let ws = Workspace::local(scope, Path::new(string(p, "projectRoot")?), hub, source)
            .ok_or(Error::Invalid)?;

        let mut context = ProjectBrief::default();
        {
            let mut state = lock(&queue.state)?;
            let db = service.store(scope, settings, &mut state.store)?;
            context.last_advisor_project_turns = baseline(db)?;
        }
        let activity = ws.project_activity();
        let reason = "manual";

        // Raw project evidence never takes the session lock. A dedicated policy
        // vault masks complete strings before clipping and remembers repeats.
        let mut vault = SessionVault::new(settings.policy()?)?;
        let (snapshot, status) = ws.brief_snapshot()?;
        context.workspace_snapshot = Some(snapshot);
        context.clean(&mut vault)?;
        let oversized = clean_value(&mut vault, ws.oversized_dirty_files(&status))?;
        let docs = ws.advisor_docs(&mut vault)?;
        let project_prompt = vault.clean(&format!(
            "{}summary 和 nextSuggestion 是面向老板的正文。仅做只读诊断，不猜测或展开占位符。用中文返回 JSON，字段 summary、driftDetected、memoryHygieneNeeded、nextSuggestion、draftPrompt。draftPrompt 的要求如下。{}结合 oversized_dirty_files（超过 500 行的改动文件）检查职责膨胀和过度设计，不凭行数判定。对照文档、会话和已确认要求，指出冲突和过时记忆。\n触发原因：{reason}\n问题：{question}\n{}\noversized_dirty_files={oversized}\n{docs}",
            protocol::CTO_SPEAK_RULE, protocol::DRAFT_FORMAT,render_brief_markdown(&context,None)
        ))?;
        let prompt = {
            let mut state = lock(&queue.state)?;
            if self.cancelled() {
                return Err(Error::Unavailable);
            }
            let db = service.store(scope, settings, &mut state.store)?;
            // Manual handoff also works before a host creates its projection.
            if source.try_exists()? {
                db.sync_local(scope, source)?;
            }
            let evidence = session_evidence(db, scope)?;
            // SessionVault is intentionally non-Clone. Apply its existing
            // bare-secret mappings to the bounded outgoing prompt in place.
            db.session(scope)?
                .clean(&format!("{project_prompt}\n{evidence}"))?
        };
        let prompt = vault.clean(&prompt)?;
        if self.cancelled()
            || !service.advisor.status_with_cancel(&self.cancel).available
            || self.cancelled()
        {
            return Err(Error::Unavailable);
        }
        let advice =
            service
                .advisor
                .advise(ws.root(), &prompt, Duration::from_secs(1800), &self.cancel)?;
        if self.cancelled() {
            return Err(Error::Unavailable);
        }
        let advice = clean_value(&mut vault, advice)?;
        let advice: advisor::AdvisorResult = {
            let mut state = lock(&queue.state)?;
            let db = state.store.as_mut().ok_or(Error::Unavailable)?;
            serde_json::from_value(clean_value(db.session(scope)?, advice)?)?
        };
        if self.cancelled() {
            return Err(Error::Unavailable);
        }
        // Legacy response only. No public handoff is written.
        let mut brief = ProjectBrief::default();
        let now = now_epoch_ms();
        let id = t3_core::sha256_hex(&serde_json::to_vec(&(scope, now, &advice.summary))?);
        brief.advisor_notes.insert(
            0,
            AdvisorNote {
                id,
                trigger: reason.into(),
                summary: advice.summary.to_owned(),
                drift_detected: advice.drift_detected,
                memory_hygiene_needed: advice.memory_hygiene_needed,
                next_suggestion: advice.next_suggestion.clone(),
                draft_prompt: advice.draft_prompt.clone(),
                created_at_ms: now,
            },
        );
        brief.last_advisor_project_turns = brief
            .last_advisor_project_turns
            .max(activity.total_human_turns)
            .max(1);
        brief.last_advisor_project_sessions = brief
            .last_advisor_project_sessions
            .max(activity.active_sessions);
        brief.updated_at_ms = now;
        brief.clean(&mut vault)?;
        let mut q = lock(&queue.state)?;
        let db = q.store.as_mut().ok_or(Error::Unavailable)?;
        if self.cancelled() {
            return Err(Error::Unavailable);
        }
        let tx = db
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO companion_observations VALUES(?,'advisor_baseline','turns',1,0,?,'[]',0,0,'internal') ON CONFLICT(scope_key,kind,fingerprint) DO UPDATE SET last_sequence=max(last_sequence,excluded.last_sequence)",rusqlite::params![scope.canonical()?,brief.last_advisor_project_turns as i64])?;
        tx.commit()?;
        let mut response = result(&brief);
        response["advice"] = json!(advice);
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn auto_radar_is_permanently_disabled() -> Result<()> {
        let cfg = Settings::default();
        let scope = ScopeKey::new("local", "p", "w", "t")?;
        assert!(!auto_allowed(&cfg, &scope));
        assert_eq!(hint(), Value::Null);
        Ok(())
    }
}
