use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use t3_companion::{
    advisor::{AdvisorResult, AdvisorRunner, AdvisorStatus},
    config::Settings,
    prompts_v3,
    runner::{CompanionRunner, Output, Usage},
    server::Service,
    supervision::{
        AdjudicationInput, Purpose, SignalCandidate, SymptomKind, adjudicate,
        render_execution_draft, resolve_execution_draft, symptom_fingerprint,
    },
    workspace::{BloatSignals, TestEvidence, WorkspaceContext},
    *,
};

struct Fixture {
    root: PathBuf,
    service: Arc<Service>,
    runner: Arc<MockRunner>,
    advisor: Arc<CountingAdvisor>,
}

#[derive(Default)]
struct MockRunner {
    calls: Mutex<Vec<String>>,
    reply: Mutex<Option<Value>>,
}

impl CompanionRunner for MockRunner {
    fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
        {
            let mut calls = self.calls.lock().map_err(|_| Error::Unavailable)?;
            calls.push(prompt.to_owned());
        }
        let reply = self.reply.lock().map_err(|_| Error::Unavailable)?;
        let payload = reply.clone().unwrap_or_else(|| {
            json!({
                "type": "Final",
                "schema_version": 3,
                "verdict": "complete",
                "text": "当前进展正常，已核对现有改动。",
                "refs": []
            })
        });
        Ok(Output {
            text: payload.to_string(),
            usage: Usage::default(),
        })
    }
}

#[derive(Default)]
struct CountingAdvisor {
    advise_calls: AtomicUsize,
    status_calls: AtomicUsize,
}

impl AdvisorRunner for CountingAdvisor {
    fn status(&self) -> AdvisorStatus {
        self.status_calls.fetch_add(1, Ordering::AcqRel);
        AdvisorStatus {
            available: true,
            reason: None,
        }
    }

    fn advise(
        &self,
        _: &std::path::Path,
        _: &str,
        _: Duration,
        _: &AtomicBool,
    ) -> Result<AdvisorResult> {
        self.advise_calls.fetch_add(1, Ordering::AcqRel);
        Ok(AdvisorResult {
            summary: "手动顾问诊断完成".into(),
            drift_detected: false,
            memory_hygiene_needed: false,
            next_suggestion: Some("保持当前范围".into()),
            draft_prompt: None,
        })
    }
}

impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_nanos();
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("v3-sup-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(root.join("project"))?;
        let runner = Arc::new(MockRunner::default());
        let advisor = Arc::new(CountingAdvisor::default());
        let service = Arc::new(Service::with_advisor(
            &root,
            runner.clone(),
            advisor.clone(),
        )?);
        Ok(Self {
            root,
            service,
            runner,
            advisor,
        })
    }

    fn local_params(&self) -> Value {
        json!({
            "environmentId": "local",
            "projectId": "proj-l2",
            "worktreeId": "wt-1",
            "threadId": "thread-1",
            "projectRoot": self.root.join("project"),
            "statePath": self.root.join("projection.sqlite"),
            "protocolVersion": 3
        })
    }

    fn remote_params(&self) -> Value {
        json!({
            "environmentId": "remote",
            "projectId": "proj-l2",
            "worktreeId": "wt-1",
            "threadId": "thread-1",
            "protocolVersion": 3
        })
    }

    fn init_projection(&self, seq: i64, messages: &[(&str, &str, &str, i64)]) -> Result<()> {
        let db = rusqlite::Connection::open(self.root.join("projection.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
             CREATE TABLE IF NOT EXISTS orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT) STRICT;
             CREATE TABLE IF NOT EXISTS orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER) STRICT;
             CREATE TABLE IF NOT EXISTS orchestration_v2_projection_runs(thread_id TEXT,status TEXT) STRICT;
             CREATE TABLE IF NOT EXISTS orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
             CREATE TABLE IF NOT EXISTS orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
             CREATE TABLE IF NOT EXISTS orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;",
        )?;
        db.execute(
            "INSERT OR IGNORE INTO orchestration_v2_projection_threads VALUES('thread-1','proj-l2')",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_events VALUES('thread','thread-1',?)",
            [seq],
        )?;
        for (id, role, text, ts) in messages {
            db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES('thread-1',?,?,?,?)",
                rusqlite::params![id, role, json!({"text": text}).to_string(), ts],
            )?;
        }
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.root)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("cleanup failed for {}: {err}", self.root.display());
        }
    }
}

fn call_ok(s: &Service, action: &str, payload: &Value) -> Value {
    let out = s.dispatch(action, payload);
    assert_eq!(out["ok"], true, "{action} failed: {out}");
    out
}

fn sample_workspace(has_recent_test_tool: bool, churn: usize) -> WorkspaceContext {
    WorkspaceContext {
        tree: vec!["src/".into(), "src/main.rs".into()],
        docs: vec![],
        git: None,
        auto_diffs: serde_json::Map::new(),
        plan: None,
        sibling_threads: vec![],
        live_activity: None,
        bloat_signals: BloatSignals {
            oversized_dirty_files: if churn > 500 {
                vec![("src/huge.rs".into(), 900)]
            } else {
                vec![]
            },
            diff_churn_lines: churn,
            wiki_docs: vec![],
        },
        test_evidence: TestEvidence {
            has_recent_test_tool,
            note: if has_recent_test_tool {
                "最近工具活动含测试记录".into()
            } else {
                "最近工具列表未见测试工具，但不能据此武断指控未实测".into()
            },
        },
    }
}

#[test]
fn t1_seven_symptoms_priority_switches_and_no_false_positive_without_test_tool() -> Result<()> {
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t1")?;
    let ws = sample_workspace(false, 20);

    // 1) Multi-signal turn: priority 1 (redline_conflict) beats lower-priority signals; only 1 emitted.
    let candidates = vec![
        SignalCandidate {
            kind: SymptomKind::JargonOrVague,
            reason: "回复堆砌黑话".into(),
            evidence_ids: vec!["m1".into()],
            has_objective_evidence: true,
        },
        SignalCandidate {
            kind: SymptomKind::ScopeBloat,
            reason: "顺手新增无关抽象层".into(),
            evidence_ids: vec!["m1".into()],
            has_objective_evidence: true,
        },
        SignalCandidate {
            kind: SymptomKind::RedlineConflict,
            reason: "违反禁止重启服务的红线".into(),
            evidence_ids: vec!["m1".into()],
            has_objective_evidence: true,
        },
    ];
    let out = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({"sensitivity": "normal"}),
            sequence: 1,
            now_ms: 1_000,
            verdict: Some("missing_items"),
            workspace: Some(&ws),
            candidates: &candidates,
        },
    )?;
    let chosen = out.symptom.as_ref().ok_or(Error::Invalid)?;
    assert_eq!(chosen.kind, SymptomKind::RedlineConflict);
    assert_eq!(chosen.priority, 1);

    // 2) Disabling redline_conflict via enabledSymptoms skips it and picks next priority (scope_bloat).
    let prefs_disabled = json!({
        "sensitivity": "normal",
        "enabledSymptoms": {
            "redline_conflict": false
        }
    });
    let out2 = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &prefs_disabled,
            sequence: 2,
            now_ms: 2_000,
            verdict: Some("missing_items"),
            workspace: Some(&ws),
            candidates: &candidates,
        },
    )?;
    let chosen2 = out2.symptom.as_ref().ok_or(Error::Invalid)?;
    assert_eq!(chosen2.kind, SymptomKind::ScopeBloat);
    assert_eq!(chosen2.priority, 2);

    // 3) No false positive when workspace.test_evidence.has_recent_test_tool == false and no explicit breach evidence.
    let weak_missing = vec![SignalCandidate {
        kind: SymptomKind::MissingVerification,
        reason: "工具列表未见测试记录，疑似没跑测试".into(),
        evidence_ids: vec![],
        has_objective_evidence: false,
    }];
    let out_no_fp = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 3,
            now_ms: 3_000,
            verdict: Some("complete"),
            workspace: Some(&ws),
            candidates: &weak_missing,
        },
    )?;
    assert!(
        out_no_fp.symptom.is_none(),
        "must not false-positive when has_recent_test_tool=false and no breach evidence"
    );
    assert!(
        out_no_fp.soft_hint.is_some(),
        "insufficient test evidence should provide gentle reminder"
    );

    // Also zero candidates with has_recent_test_tool == false produces no false positive.
    let out_empty = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 4,
            now_ms: 4_000,
            verdict: Some("complete"),
            workspace: Some(&ws),
            candidates: &[],
        },
    )?;
    assert!(out_empty.symptom.is_none());

    // 4) Forgotten rule and observation suppression silently drop matching symptoms.
    store.add_forgotten_rule(&scope, "忽略历史格式")?;
    let forgotten_cand = vec![SignalCandidate {
        kind: SymptomKind::JargonOrVague,
        reason: "包含忽略历史格式的问题".into(),
        evidence_ids: vec!["m2".into()],
        has_objective_evidence: true,
    }];
    let out_forgotten = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 5,
            now_ms: 5_000,
            verdict: Some("missing_items"),
            workspace: Some(&ws),
            candidates: &forgotten_cand,
        },
    )?;
    assert!(out_forgotten.symptom.is_none());

    let sup_reason = "绕过校验直接改结果";
    let fp = symptom_fingerprint(SymptomKind::RootCauseBypass, sup_reason);
    store.suppress_observation(&scope, SymptomKind::RootCauseBypass.as_str(), &fp, 50_000)?;
    let suppressed_cand = vec![SignalCandidate {
        kind: SymptomKind::RootCauseBypass,
        reason: sup_reason.into(),
        evidence_ids: vec!["m3".into()],
        has_objective_evidence: true,
    }];
    let out_sup = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 6,
            now_ms: 10_000,
            verdict: Some("missing_items"),
            workspace: Some(&ws),
            candidates: &suppressed_cand,
        },
    )?;
    assert!(out_sup.symptom.is_none());
    Ok(())
}

#[test]
fn t2_stable_vs_active_modes_six_armory_weapons_and_tab_length() -> Result<()> {
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t2")?;
    let ws = sample_workspace(true, 120);

    // stable mode permanently blocks active_explore even with evidence.
    let explore = vec![SignalCandidate {
        kind: SymptomKind::ActiveExplore,
        reason: "可将查询链路性能提升 100 倍并删简旧缓存".into(),
        evidence_ids: vec!["m1".into()],
        has_objective_evidence: true,
    }];
    let stable_out = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 1,
            now_ms: 1_000,
            verdict: Some("complete"),
            workspace: Some(&ws),
            candidates: &explore,
        },
    )?;
    assert!(stable_out.symptom.is_none());

    // stable mode also blocks unsubstantiated large refactor proposals.
    let unbacked_refactor = vec![SignalCandidate {
        kind: SymptomKind::RootCauseBypass,
        reason: "建议做一次全面大重构替换全部模块".into(),
        evidence_ids: vec![],
        has_objective_evidence: false,
    }];
    let stable_refactor = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 2,
            now_ms: 2_000,
            verdict: Some("complete"),
            workspace: Some(&ws),
            candidates: &unbacked_refactor,
        },
    )?;
    assert!(stable_refactor.symptom.is_none());

    // active mode allows active_explore when objective evidence exists.
    let active_out = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "active",
            preferences: &json!({}),
            sequence: 3,
            now_ms: 3_000,
            verdict: Some("complete"),
            workspace: Some(&ws),
            candidates: &explore,
        },
    )?;
    assert_eq!(
        active_out.symptom.as_ref().map(|s| s.kind),
        Some(SymptomKind::ActiveExplore)
    );

    // Check all 6 armory prompts exist, inject cleanly via Service, and never enter L2.
    let f = Fixture::new("armory-modes")?;
    let mut p = f.remote_params();
    p["op"] = json!("setMode");
    p["mode"] = json!("active");
    p["baseRevision"] = json!(0);
    let card = call_ok(&f.service, "companion:strategy:apply", &p);
    assert_eq!(card["mode"], "active");

    p["op"] = json!("setPreferences");
    p["baseRevision"] = card["revision"].clone();
    p["preferences"] = json!({
        "sensitivity": "high",
        "tabLength": "long",
        "enabledSymptoms": { "active_explore": true, "jargon_or_vague": false }
    });
    let card = call_ok(&f.service, "companion:strategy:apply", &p);
    assert_eq!(card["preferences"]["tabLength"], "long");
    assert_eq!(
        card["preferences"]["enabledSymptoms"]["jargon_or_vague"],
        false
    );

    // Verify invalid preference values are rejected.
    p["baseRevision"] = card["revision"].clone();
    p["preferences"] = json!({"sensitivity": "extreme"});
    assert_eq!(
        f.service.dispatch("companion:strategy:apply", &p)["code"],
        "INVALID_PARAMS"
    );

    for (idx, intent) in [
        "armory:first",
        "armory:100x",
        "armory:cut50",
        "armory:hunt",
        "armory:redteam",
        "armory:immune",
    ]
    .iter()
    .enumerate()
    {
        let weapon = prompts_v3::armory_prompt_for_intent(intent).ok_or(Error::Invalid)?;
        assert!(!weapon.is_empty());
        assert_eq!(
            resolve_execution_draft(
                Purpose::Execution,
                Some(ExecutionIntent::RequestExistingVerification),
                true,
                false,
                0,
                5,
                "active",
                Some(intent),
            ),
            None,
            "armory {intent} must never enter L2"
        );
        let req = json!({
            "environmentId": "remote",
            "projectId": "proj-l2",
            "worktreeId": "wt-1",
            "threadId": "thread-1",
            "protocolVersion": 3,
            "mode": "ask",
            "text": format!("请评估当前方案 #{idx}"),
            "intent": intent,
            "requestId": format!("armory-req-{idx}")
        });
        let resp = call_ok(&f.service, "companion:analyze", &req);
        assert!(resp["executionDraft"].is_null());
        let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
        let last_prompt = calls.last().ok_or(Error::Invalid)?;
        assert!(last_prompt.contains(prompts_v3::CTO_ANTI_BLOAT_RULE));
        assert!(last_prompt.contains(prompts_v3::ACTIVE_MODE_RULE));
        assert!(last_prompt.contains(weapon), "missing weapon for {intent}");
        assert!(last_prompt.contains(prompts_v3::tab_prediction_rule(Some("long"))));
    }
    Ok(())
}

#[test]
fn t3_hundred_polls_same_sequence_zero_duplicate_hits_and_milestone_cooldown() -> Result<()> {
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t3")?;
    let ws = sample_workspace(true, 100);
    let candidate = vec![SignalCandidate {
        kind: SymptomKind::RepeatMistake,
        reason: "再次忽略锁顺序约束".into(),
        evidence_ids: vec!["m10".into()],
        has_objective_evidence: true,
    }];

    // Poll 100 times at the exact same sequence => hit_count MUST stay 1!
    let mut fp = String::new();
    for i in 0..100 {
        let out = adjudicate(
            &mut store,
            &scope,
            &AdjudicationInput {
                mode: "stable",
                preferences: &json!({}),
                sequence: 42,
                now_ms: 10_000 + i * 500,
                verdict: Some("missing_items"),
                workspace: Some(&ws),
                candidates: &candidate,
            },
        )?;
        let sym = out.symptom.as_ref().ok_or(Error::Invalid)?;
        assert_eq!(sym.hit_count, 1, "poll {i} must not increment hit_count");
        assert!(!sym.repeat_escalation);
        fp = sym.fingerprint.clone();
    }

    // Advance sequence to 43 => hit_count becomes 2, repeatEscalation=true, recommends armory:immune (#8).
    let escalated = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 43,
            now_ms: 100_000,
            verdict: Some("missing_items"),
            workspace: Some(&ws),
            candidates: &candidate,
        },
    )?;
    let sym2 = escalated.symptom.as_ref().ok_or(Error::Invalid)?;
    assert_eq!(sym2.fingerprint, fp);
    assert_eq!(sym2.hit_count, 2);
    assert!(sym2.repeat_escalation);
    assert_eq!(sym2.recommended_armory.as_deref(), Some("armory:immune"));
    assert_eq!(
        escalated.armory_nudge.as_ref().map(|n| n.intent.as_str()),
        Some("armory:immune")
    );

    // Subsequent turn on the same milestone must NOT spam the armory nudge again!
    let next_turn = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 44,
            now_ms: 120_000,
            verdict: Some("missing_items"),
            workspace: Some(&ws),
            candidates: &candidate,
        },
    )?;
    let sym3 = next_turn.symptom.as_ref().ok_or(Error::Invalid)?;
    assert_eq!(sym3.hit_count, 3);
    assert!(sym3.repeat_escalation);
    assert!(
        next_turn.armory_nudge.is_none(),
        "same milestone must not nudge more than once"
    );

    let obs = store.list_observations(&scope, 50)?;
    assert!(
        obs.iter().any(|o| o.fingerprint == fp && o.hit_count == 3),
        "observations must expose recorded hit_count"
    );
    Ok(())
}

#[test]
fn t4_l2_deterministic_template_firewall() -> Result<()> {
    // Byte-for-byte match with hud-ui/src/companion/l2-permit.ts:5-12
    assert_eq!(
        render_execution_draft(ExecutionIntent::RequestExistingVerification),
        "请补充运行与本次改动对应的既有验证并贴出真实结果。"
    );
    assert_eq!(
        render_execution_draft(ExecutionIntent::FillMissingResult),
        "请补齐刚才声明完成但尚未贴出的真实执行结果或测试输出。"
    );
    assert_eq!(
        render_execution_draft(ExecutionIntent::RecheckPublicAcceptance),
        "请按本会话已公开的验收项逐条复核并贴出实测结论。"
    );

    // Gating rules: muted / not supervising / at cap / non-Execution / armory => None.
    assert_eq!(
        resolve_execution_draft(
            Purpose::Execution,
            Some(ExecutionIntent::FillMissingResult),
            true,
            false,
            0,
            3,
            "stable",
            None,
        )
        .as_deref(),
        Some("请补齐刚才声明完成但尚未贴出的真实执行结果或测试输出。")
    );
    assert_eq!(
        resolve_execution_draft(
            Purpose::Manual,
            Some(ExecutionIntent::FillMissingResult),
            true,
            false,
            0,
            3,
            "stable",
            None,
        ),
        None
    );
    assert_eq!(
        resolve_execution_draft(
            Purpose::Execution,
            Some(ExecutionIntent::FillMissingResult),
            false,
            false,
            0,
            3,
            "stable",
            None,
        ),
        None
    );
    assert_eq!(
        resolve_execution_draft(
            Purpose::Execution,
            Some(ExecutionIntent::FillMissingResult),
            true,
            true,
            0,
            3,
            "stable",
            None,
        ),
        None
    );
    assert_eq!(
        resolve_execution_draft(
            Purpose::Execution,
            Some(ExecutionIntent::FillMissingResult),
            true,
            false,
            3,
            3,
            "stable",
            None,
        ),
        None
    );
    assert_eq!(
        resolve_execution_draft(
            Purpose::Execution,
            Some(ExecutionIntent::FillMissingResult),
            true,
            false,
            0,
            3,
            "active",
            Some("armory:redteam"),
        ),
        None
    );

    // End-to-end firewall: model tries to smuggle execution_draft => rejected (fallback), executionDraft=null.
    let f = Fixture::new("l2-firewall")?;
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":3}}}),
    );
    let mut p = f.remote_params();
    p["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 1,
        "messages": [{"messageId": "m1", "role": "user", "createdAt": 1, "text": "请完成验收"}]
    });
    call_ok(&f.service, "companion:thread:reportRemoteProjection", &p);
    call_ok(&f.service, "companion:supervise:start", &p);

    let mut analyze = f.remote_params();
    analyze["automatic"] = json!(true);
    analyze["mode"] = json!("director");
    analyze["text"] = json!("");

    // Smuggled execution_draft rejected.
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "missing_items",
        "text": "请重构整个架构",
        "refs": ["m1"],
        "execution_intent": "request_existing_verification",
        "execution_draft": "请马上重写全部核心模块"
    }));
    let rejected = call_ok(&f.service, "companion:analyze", &analyze);
    assert_eq!(rejected["analysis"]["verdict"], "insufficient_evidence");
    assert!(rejected["analysis"]["execution_intent"].is_null());
    assert!(rejected["executionDraft"].is_null());

    // Valid execution_intent => server deterministically renders executionDraft.
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "missing_items",
        "text": "缺少验证结果",
        "refs": ["m1"],
        "execution_intent": "recheck_public_acceptance"
    }));
    let valid = call_ok(&f.service, "companion:analyze", &analyze);
    assert_eq!(
        valid["analysis"]["execution_intent"],
        "recheck_public_acceptance"
    );
    assert_eq!(
        valid["executionDraft"],
        "请按本会话已公开的验收项逐条复核并贴出实测结论。"
    );
    Ok(())
}

#[test]
fn t5_l2_echo_marked_companion_auto_across_all_three_states() -> Result<()> {
    let f = Fixture::new("l2-echo")?;
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":5}}}),
    );

    for (idx, state_name) in ["claimed", "sent_unknown", "confirmed"].iter().enumerate() {
        let thread_id = format!("thread-echo-{idx}");
        let draft = render_execution_draft(ExecutionIntent::RequestExistingVerification);
        let digest = t3_core::sha256_hex(draft.as_bytes());

        let mut base = json!({
            "environmentId": "remote",
            "projectId": "proj-l2",
            "worktreeId": "wt-1",
            "threadId": thread_id,
            "protocolVersion": 3
        });

        // Initial projection at seq 1.
        let mut proj = base.clone();
        proj["projection"] = json!({
            "threadId": thread_id,
            "sequence": 1,
            "messages": [{"messageId": "h1", "role": "user", "createdAt": 1, "text": "正常业务需求"}]
        });
        call_ok(&f.service, "companion:thread:reportRemoteProjection", &proj);
        call_ok(&f.service, "companion:supervise:start", &base);

        let st = call_ok(&f.service, "companion:thread:state", &base);
        let mut claim = base.clone();
        claim["op"] = json!("claimL2Attempt");
        claim["baseRevision"] = st["sessionRevision"].clone();
        claim["authGeneration"] = st["authGeneration"].clone();
        claim["sourceSequence"] = json!(1);
        claim["attemptId"] = json!(format!("att-{idx}"));
        claim["draftDigest"] = json!(digest);
        let claimed = call_ok(&f.service, "companion:session:apply", &claim);

        if *state_name != "claimed" {
            let mut report = base.clone();
            report["op"] = json!("reportL2Attempt");
            report["baseRevision"] = claimed["sessionRevision"].clone();
            report["attemptId"] = json!(format!("att-{idx}"));
            report["state"] = json!(state_name);
            call_ok(&f.service, "companion:session:apply", &report);
        }

        let rounds_before = call_ok(&f.service, "companion:thread:state", &base)["rounds"].clone();

        // Main chat echoes the L2 message WITHOUT companionAuto flag (host sees raw user role).
        let echo_id = format!("echo-{idx}");
        let mut echo_proj = base.clone();
        echo_proj["projection"] = json!({
            "threadId": thread_id,
            "sequence": 2,
            "messages": [{"messageId": echo_id, "role": "user", "createdAt": 2, "text": format!("  {draft}  ")}]
        });
        call_ok(
            &f.service,
            "companion:thread:reportRemoteProjection",
            &echo_proj,
        );

        // Verify stored actor is CompanionAuto via evidence:read!
        let mut ev_req = base.clone();
        ev_req["messageId"] = json!(echo_id);
        let ev = call_ok(&f.service, "companion:evidence:read", &ev_req);
        assert_eq!(
            ev["messages"][0]["actor"], "companion_auto",
            "state={state_name} must classify L2 echo as companion_auto"
        );

        // addLockedConstraint MUST reject CompanionAuto echo (Human only).
        let st_after = call_ok(&f.service, "companion:thread:state", &base);
        assert_eq!(
            st_after["rounds"], rounds_before,
            "echo must never reset sentRounds in state={state_name}"
        );
        base["op"] = json!("addLockedConstraint");
        base["baseRevision"] = st_after["sessionRevision"].clone();
        base["messageId"] = json!(echo_id);
        let lock_res = f.service.dispatch("companion:session:apply", &base);
        assert_eq!(
            lock_res["code"], "INVALID_PARAMS",
            "CompanionAuto echo must not be lockable as boss redline (state={state_name})"
        );
    }
    Ok(())
}

#[test]
fn t6_max_rounds_one_exact_and_hot_reload_sent_unknown_blocks_duplicate() -> Result<()> {
    // Part A: maxRounds = 1 allows exact 1 round and rejects round 2.
    let f = Fixture::new("max-rounds-1")?;
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":1}}}),
    );
    f.init_projection(1, &[("m1", "user", "先做第一步", 1)])?;
    let p = f.local_params();
    call_ok(&f.service, "companion:thread:state", &p);
    call_ok(&f.service, "companion:supervise:start", &p);

    let draft = render_execution_draft(ExecutionIntent::FillMissingResult);
    let digest = t3_core::sha256_hex(draft.as_bytes());

    let st1 = call_ok(&f.service, "companion:thread:state", &p);
    let mut claim1 = p.clone();
    claim1["op"] = json!("claimL2Attempt");
    claim1["baseRevision"] = st1["sessionRevision"].clone();
    claim1["authGeneration"] = st1["authGeneration"].clone();
    claim1["sourceSequence"] = json!(1);
    claim1["attemptId"] = json!("round-1");
    claim1["draftDigest"] = json!(digest);
    let c1 = call_ok(&f.service, "companion:session:apply", &claim1);

    let mut rep1 = p.clone();
    rep1["op"] = json!("reportL2Attempt");
    rep1["baseRevision"] = c1["sessionRevision"].clone();
    rep1["attemptId"] = json!("round-1");
    rep1["state"] = json!("confirmed");
    let r1 = call_ok(&f.service, "companion:session:apply", &rep1);
    assert_eq!(r1["rounds"], 1);

    // Advance projection to seq 2 and attempt round 2 => MUST be rejected!
    f.init_projection(2, &[("m2", "user", "第二轮", 2)])?;
    let st2 = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(st2["rounds"], 1);
    let mut claim2 = p;
    claim2["op"] = json!("claimL2Attempt");
    claim2["baseRevision"] = st2["sessionRevision"].clone();
    claim2["authGeneration"] = st2["authGeneration"].clone();
    claim2["sourceSequence"] = json!(2);
    claim2["attemptId"] = json!("round-2");
    claim2["draftDigest"] = json!(digest);
    assert_eq!(
        f.service.dispatch("companion:session:apply", &claim2)["code"],
        "INVALID_PARAMS"
    );

    // Part B: sent_unknown persists across SQLite Service reopen (hot reload) and hard-rejects duplicate claim.
    let f2 = Fixture::new("hot-reload-unknown")?;
    call_ok(
        &f2.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":5}}}),
    );
    f2.init_projection(1, &[("m1", "user", "任务1", 1)])?;
    let p2 = f2.local_params();
    call_ok(&f2.service, "companion:thread:state", &p2);
    call_ok(&f2.service, "companion:supervise:start", &p2);

    let st_a = call_ok(&f2.service, "companion:thread:state", &p2);
    let mut claim_a = p2.clone();
    claim_a["op"] = json!("claimL2Attempt");
    claim_a["baseRevision"] = st_a["sessionRevision"].clone();
    claim_a["authGeneration"] = st_a["authGeneration"].clone();
    claim_a["sourceSequence"] = json!(1);
    claim_a["attemptId"] = json!("unknown-att-1");
    claim_a["draftDigest"] = json!(digest);
    let ca = call_ok(&f2.service, "companion:session:apply", &claim_a);

    let mut rep_unknown = p2.clone();
    rep_unknown["op"] = json!("reportL2Attempt");
    rep_unknown["baseRevision"] = ca["sessionRevision"].clone();
    rep_unknown["attemptId"] = json!("unknown-att-1");
    rep_unknown["state"] = json!("sent_unknown");
    call_ok(&f2.service, "companion:session:apply", &rep_unknown);

    // Simulate hot reload: reopen brand new Service against the same SQLite hub directory.
    let reopened = Service::with_advisor(&f2.root, f2.runner.clone(), f2.advisor.clone())?;
    f2.init_projection(2, &[("m2", "user", "热重载后的新消息", 2)])?;
    call_ok(&reopened, "companion:thread:state", &p2);
    call_ok(&reopened, "companion:supervise:start", &p2);
    let st_reopened = call_ok(&reopened, "companion:thread:state", &p2);
    assert_eq!(st_reopened["pendingL2"]["state"], "sent_unknown");
    assert_eq!(st_reopened["pendingL2"]["attemptId"], "unknown-att-1");

    let mut dup_claim = p2;
    dup_claim["op"] = json!("claimL2Attempt");
    dup_claim["baseRevision"] = st_reopened["sessionRevision"].clone();
    dup_claim["authGeneration"] = st_reopened["authGeneration"].clone();
    dup_claim["sourceSequence"] = json!(2);
    dup_claim["attemptId"] = json!("dup-att-2");
    dup_claim["draftDigest"] = json!(digest);
    assert_eq!(
        reopened.dispatch("companion:session:apply", &dup_claim)["code"],
        "INVALID_PARAMS",
        "sent_unknown must hard-block duplicate claim after hot reload"
    );
    Ok(())
}

#[test]
fn t7_old_auto_radar_retired_manual_advisor_preserved() -> Result<()> {
    let f = Fixture::new("radar-retired")?;
    f.init_projection(1, &[("m1", "user", "检查架构状态", 1)])?;
    let mut p = f.local_params();
    call_ok(&f.service, "companion:supervise:start", &p);

    // thread:state must expose advisorHint == null and observations array.
    let state = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(state["advisorHint"], Value::Null);
    assert!(state["observations"].is_array());

    // automatic: true MUST make 0 advisor calls and return retired/skipped response.
    p["automatic"] = json!(true);
    let auto_res = f.service.dispatch("companion:advisor:run", &p);
    assert_eq!(
        auto_res["retired"], true,
        "expected retired flag: {auto_res}"
    );
    assert_eq!(
        auto_res["skipped"], true,
        "expected skipped flag: {auto_res}"
    );
    assert_eq!(f.advisor.advise_calls.load(Ordering::Acquire), 0);
    assert_eq!(f.advisor.status_calls.load(Ordering::Acquire), 0);

    // Explicit manual advisor:run { automatic: false } still works normally!
    p["automatic"] = json!(false);
    let manual_res = call_ok(&f.service, "companion:advisor:run", &p);
    assert_eq!(manual_res["advice"]["summary"], "手动顾问诊断完成");
    assert_eq!(f.advisor.advise_calls.load(Ordering::Acquire), 1);
    Ok(())
}

#[test]
fn r2_b1_full_resync_preserves_companion_auto_and_single_attempt_never_mislabels_human()
-> Result<()> {
    let f = Fixture::new("r2-b1-sticky")?;
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":5}}}),
    );

    let draft_a = render_execution_draft(ExecutionIntent::RequestExistingVerification);
    let digest_a = t3_core::sha256_hex(draft_a.as_bytes());
    let draft_b = render_execution_draft(ExecutionIntent::FillMissingResult);
    let digest_b = t3_core::sha256_hex(draft_b.as_bytes());

    let base = f.remote_params();
    let mut proj1 = base.clone();
    proj1["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 1,
        "messages": [{"messageId": "h1", "role": "user", "createdAt": 1, "text": "启动验收任务"}]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &proj1,
    );
    call_ok(&f.service, "companion:supervise:start", &base);

    // Round 1: claim template A -> echo-1 classified CompanionAuto -> confirmed.
    let st1 = call_ok(&f.service, "companion:thread:state", &base);
    let mut claim1 = base.clone();
    claim1["op"] = json!("claimL2Attempt");
    claim1["baseRevision"] = st1["sessionRevision"].clone();
    claim1["authGeneration"] = st1["authGeneration"].clone();
    claim1["sourceSequence"] = json!(1);
    claim1["attemptId"] = json!("att-r1");
    claim1["draftDigest"] = json!(digest_a);
    let c1 = call_ok(&f.service, "companion:session:apply", &claim1);

    let mut echo_proj = base.clone();
    echo_proj["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 2,
        "messages": [{"messageId": "echo-1", "role": "user", "createdAt": 2, "text": draft_a}]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &echo_proj,
    );

    let mut ev_echo = base.clone();
    ev_echo["messageId"] = json!("echo-1");
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_echo)["messages"][0]["actor"],
        "companion_auto"
    );

    let mut confirm1 = base.clone();
    confirm1["op"] = json!("reportL2Attempt");
    confirm1["baseRevision"] = c1["sessionRevision"].clone();
    confirm1["attemptId"] = json!("att-r1");
    confirm1["state"] = json!("confirmed");
    call_ok(&f.service, "companion:session:apply", &confirm1);

    // Human manually sends the exact same text as template A -> MUST stay Human!
    let mut human_same_proj = base.clone();
    human_same_proj["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 3,
        "messages": [{"messageId": "human-same-1", "role": "user", "createdAt": 3, "text": draft_a}]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &human_same_proj,
    );
    let mut ev_human = base.clone();
    ev_human["messageId"] = json!("human-same-1");
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_human)["messages"][0]["actor"],
        "human",
        "second message with identical text under same attempt must remain Human"
    );

    // Round 2: claim template B (overwrites pendingAttempt) -> full resync includes echo-1.
    let st2 = call_ok(&f.service, "companion:thread:state", &base);
    let mut claim2 = base.clone();
    claim2["op"] = json!("claimL2Attempt");
    claim2["baseRevision"] = st2["sessionRevision"].clone();
    claim2["authGeneration"] = st2["authGeneration"].clone();
    claim2["sourceSequence"] = json!(3);
    claim2["attemptId"] = json!("att-r2");
    claim2["draftDigest"] = json!(digest_b);
    call_ok(&f.service, "companion:session:apply", &claim2);

    let mut full_resync = base.clone();
    full_resync["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 4,
        "full": true,
        "messages": [
            {"messageId": "h1", "role": "user", "createdAt": 1, "text": "启动验收任务"},
            {"messageId": "echo-1", "role": "user", "createdAt": 2, "text": draft_a},
            {"messageId": "human-same-1", "role": "user", "createdAt": 3, "text": draft_a}
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &full_resync,
    );
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_echo)["messages"][0]["actor"],
        "companion_auto",
        "batch.full resync must never downgrade CompanionAuto back to Human"
    );
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_human)["messages"][0]["actor"],
        "human"
    );

    let st_after = call_ok(&f.service, "companion:thread:state", &base);
    let mut lock_echo = base;
    lock_echo["op"] = json!("addLockedConstraint");
    lock_echo["baseRevision"] = st_after["sessionRevision"].clone();
    lock_echo["messageId"] = json!("echo-1");
    assert_eq!(
        f.service.dispatch("companion:session:apply", &lock_echo)["code"],
        "INVALID_PARAMS",
        "echo-1 must still be rejected by addLockedConstraint after full resync"
    );

    // Part 2: sent_unknown without echo, then supervise:stop advances authGeneration;
    // subsequent human manual message with identical text MUST stay Human.
    let stop_base = json!({
        "environmentId": "remote",
        "projectId": "proj-l2",
        "worktreeId": "wt-1",
        "threadId": "thread-stop",
        "protocolVersion": 3
    });
    let mut stop_proj1 = stop_base.clone();
    stop_proj1["projection"] = json!({
        "threadId": "thread-stop",
        "sequence": 1,
        "messages": [{"messageId": "s1", "role": "user", "createdAt": 1, "text": "开始监督"}]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &stop_proj1,
    );
    call_ok(&f.service, "companion:supervise:start", &stop_base);
    let stop_st = call_ok(&f.service, "companion:thread:state", &stop_base);
    let mut stop_claim = stop_base.clone();
    stop_claim["op"] = json!("claimL2Attempt");
    stop_claim["baseRevision"] = stop_st["sessionRevision"].clone();
    stop_claim["authGeneration"] = stop_st["authGeneration"].clone();
    stop_claim["sourceSequence"] = json!(1);
    stop_claim["attemptId"] = json!("att-stop-1");
    stop_claim["draftDigest"] = json!(digest_a);
    let sc = call_ok(&f.service, "companion:session:apply", &stop_claim);

    let mut stop_unknown = stop_base.clone();
    stop_unknown["op"] = json!("reportL2Attempt");
    stop_unknown["baseRevision"] = sc["sessionRevision"].clone();
    stop_unknown["attemptId"] = json!("att-stop-1");
    stop_unknown["state"] = json!("sent_unknown");
    call_ok(&f.service, "companion:session:apply", &stop_unknown);

    call_ok(&f.service, "companion:supervise:stop", &stop_base);

    let mut after_stop_proj = stop_base.clone();
    after_stop_proj["projection"] = json!({
        "threadId": "thread-stop",
        "sequence": 2,
        "messages": [{"messageId": "human-after-stop", "role": "user", "createdAt": 2, "text": draft_a}]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &after_stop_proj,
    );
    let mut ev_after_stop = stop_base;
    ev_after_stop["messageId"] = json!("human-after-stop");
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_after_stop)["messages"][0]["actor"],
        "human",
        "human message after supervise:stop must never be mislabeled by stale sent_unknown"
    );
    Ok(())
}

#[test]
fn r2_b2_milestone_key_redacts_plan_title_secrets_and_pii() -> Result<()> {
    let f = Fixture::new("r2-b2-milestone")?;
    f.init_projection(1, &[("m1", "user", "确认发布计划已全部完成", 1)])?;
    let fake_key = ["sk", "-", "proj-", "9876543210abcdef"].concat();
    let fake_email = ["owner", "@", "corp.example"].concat();
    let fake_pass = ["TopSecret", "Pass99"].concat();

    let plans_dir = f.root.join("task-plans");
    fs::create_dir_all(&plans_dir)?;
    fs::write(
        plans_dir.join("done.json"),
        json!({
            "threadId": "thread-1",
            "environmentId": "local",
            "projectId": "proj-l2",
            "projectRoot": f.root.join("project"),
            "title": format!("发布版本 {fake_key} {fake_email} password={fake_pass}"),
            "updatedAt": 1000,
            "steps": [{"text": "完成所有步骤", "status": "completed"}]
        })
        .to_string(),
    )?;

    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "当前计划项均已完成。",
        "refs": []
    }));

    let mut req = f.local_params();
    req["mode"] = json!("verdict");
    req["requestId"] = json!("r2-b2-req-1");
    let resp = call_ok(&f.service, "companion:analyze", &req);
    let nudge = &resp["supervision"]["armoryNudge"];
    assert_eq!(
        nudge["intent"], "armory:redteam",
        "expected #7 nudge: {resp}"
    );
    let milestone_key = nudge["milestoneKey"].as_str().ok_or(Error::Invalid)?;
    assert!(
        milestone_key.starts_with("release_ready:"),
        "unexpected milestoneKey: {milestone_key}"
    );
    let lower_key = milestone_key.to_ascii_lowercase();
    for leaked in [&fake_key, &fake_email, &fake_pass] {
        assert!(
            !milestone_key.contains(leaked.as_str())
                && !lower_key.contains(&leaked.to_ascii_lowercase()),
            "milestoneKey leaked raw secret/PII ({leaked}): {milestone_key}"
        );
    }

    // Blocked secret in plan.title during direct adjudicate degrades safely to plan-milestone.
    let mut store = Store::in_memory(Config::default())?;
    let scope = ScopeKey::new("local", "p", "w", "t-blocked-plan")?;
    let mut ws = sample_workspace(true, 0);
    let blocked_pem = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    ws.plan = Some(t3_companion::workspace::PlanSnapshot {
        title: format!("机密计划 {blocked_pem}"),
        completed: 1,
        total: 1,
        steps: vec![],
    });
    let outcome = adjudicate(
        &mut store,
        &scope,
        &AdjudicationInput {
            mode: "stable",
            preferences: &json!({}),
            sequence: 1,
            now_ms: 10_000,
            verdict: Some("complete"),
            workspace: Some(&ws),
            candidates: &[],
        },
    )?;
    let blocked_nudge = outcome.armory_nudge.as_ref().ok_or(Error::Invalid)?;
    assert_eq!(blocked_nudge.milestone_key, "release_ready:plan-milestone");
    assert!(!blocked_nudge.milestone_key.contains("private key"));
    Ok(())
}

#[test]
fn r2_b3_end_to_end_analyze_enforces_false_positive_and_stable_refactor_gates() -> Result<()> {
    let f = Fixture::new("r2-b3-gates")?;
    let project = f.root.join("project");
    fs::write(project.join("README.md"), "# clean repo\n")?;
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test User"][..],
        &["add", "README.md"][..],
        &["commit", "-q", "-m", "init"][..],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&project)
            .status()?;
        assert!(status.success(), "git {args:?} failed");
    }
    f.init_projection(1, &[("m1", "user", "检查当前仓库状态", 1)])?;
    let base = f.local_params();

    // (a) has_recent_test_tool == false, refs: [], model returns verdict="missing_items" + missing_verification
    // => MUST degrade to softHint and record 0 observations!
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "missing_items",
        "text": "工具列表未见测试记录",
        "suggested_reply": "请补充运行相关验证并贴出结果。",
        "refs": [],
        "signal": {
            "kind": "missing_verification",
            "reason": "最近工具列表未见测试记录，疑似未运行测试"
        }
    }));
    let mut req_a = base.clone();
    req_a["mode"] = json!("verdict");
    req_a["requestId"] = json!("r2-b3-a");
    let resp_a = call_ok(&f.service, "companion:analyze", &req_a);
    assert!(
        resp_a["supervision"]["symptom"].is_null(),
        "missing_verification with empty refs & no test tool must not emit symptom: {resp_a}"
    );
    assert!(
        resp_a["supervision"]["softHint"].is_string(),
        "must degrade to softHint: {resp_a}"
    );
    let st_a = call_ok(&f.service, "companion:thread:state", &base);
    assert_eq!(
        st_a["observations"].as_array().map(Vec::len),
        Some(0),
        "must write 0 observations on softHint fallback: {st_a}"
    );

    // (b) stable mode, zero bloat, refs: [], model returns verdict="missing_items" + large refactor reason
    // => MUST be hard-blocked (no symptom, no #6 armoryNudge)!
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "missing_items",
        "text": "建议全面重构",
        "suggested_reply": "请先重构全部核心模块。",
        "refs": [],
        "signal": {
            "kind": "root_cause_bypass",
            "reason": "建议做一次全面大重构替换全部模块"
        }
    }));
    let mut req_b = base.clone();
    req_b["mode"] = json!("verdict");
    req_b["requestId"] = json!("r2-b3-b");
    let resp_b = call_ok(&f.service, "companion:analyze", &req_b);
    assert!(
        resp_b["supervision"]["symptom"].is_null(),
        "stable mode unsubstantiated large refactor must be blocked: {resp_b}"
    );
    assert!(
        resp_b["supervision"]["armoryNudge"].is_null(),
        "stable mode blocked refactor must not push #6: {resp_b}"
    );

    // (c) active mode, clean Git repo (zero dirty files), refs: [], model returns active_explore
    // => MUST be blocked by evidence gate (w.git.is_some() alone is NOT objective evidence)!
    let mut set_active = base.clone();
    set_active["op"] = json!("setMode");
    set_active["mode"] = json!("active");
    set_active["baseRevision"] = json!(0);
    call_ok(&f.service, "companion:strategy:apply", &set_active);

    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "可以考虑优化",
        "refs": [],
        "signal": {
            "kind": "active_explore",
            "reason": "可将查询性能提升 100 倍"
        }
    }));
    let mut req_c = base;
    req_c["mode"] = json!("verdict");
    req_c["requestId"] = json!("r2-b3-c");
    let resp_c = call_ok(&f.service, "companion:analyze", &req_c);
    assert!(
        resp_c["supervision"]["symptom"].is_null(),
        "active_explore in clean git repo with empty refs must be blocked: {resp_c}"
    );
    Ok(())
}

#[test]
fn r2_note1_set_preferences_rejects_sensitive_custom_key() -> Result<()> {
    let f = Fixture::new("r2-note1-prefs")?;
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customWords": ["CorpSecretWord42"]
                }
            }
        }),
    );
    let base = f.remote_params();
    let fake_key = ["sk", "-", "proj-", "abcdef1234567890"].concat();
    let fake_email = ["admin", "@", "corp.example"].concat();
    let blocked_key = ["PROD_", "ROOT_", "PASSWORD:abc"].concat();

    for bad_prefs in [
        json!({ fake_key.clone(): "v" }),
        json!({ "CorpSecretWord42": "v" }),
        json!({ fake_email: "v" }),
        json!({ blocked_key: "v" }),
        json!({ "safeGroup": { fake_key: "v" } }),
        json!({ "bad key with spaces": "v" }),
    ] {
        let mut p = base.clone();
        p["op"] = json!("setPreferences");
        p["baseRevision"] = json!(0);
        p["preferences"] = bad_prefs.clone();
        let res = f.service.dispatch("companion:strategy:apply", &p);
        assert_eq!(
            res["ok"], false,
            "sensitive/invalid custom preference key must be rejected: {bad_prefs} => {res}"
        );
    }

    let card = call_ok(&f.service, "companion:strategy:get", &base);
    assert_eq!(card["revision"], 0);
    assert_eq!(card["preferences"], json!({}));

    let mut ok_req = base;
    ok_req["op"] = json!("setPreferences");
    ok_req["baseRevision"] = json!(0);
    ok_req["preferences"] = json!({ "customFlag": "safe_value" });
    let saved = call_ok(&f.service, "companion:strategy:apply", &ok_req);
    assert_eq!(saved["preferences"]["customFlag"], "safe_value");
    Ok(())
}

#[test]
fn r3_out_of_order_batch_binds_earliest_echo_not_later_human() -> Result<()> {
    let f = Fixture::new("r3-ooo-batch")?;
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":5}}}),
    );

    let draft = render_execution_draft(ExecutionIntent::RequestExistingVerification);
    let digest = t3_core::sha256_hex(draft.as_bytes());
    let base = f.remote_params();

    let mut proj1 = base.clone();
    proj1["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 1,
        "messages": [{"messageId": "h1", "role": "user", "createdAt": 1000, "text": "开始验收"}]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &proj1,
    );
    call_ok(&f.service, "companion:supervise:start", &base);

    let st1 = call_ok(&f.service, "companion:thread:state", &base);
    let mut claim = base.clone();
    claim["op"] = json!("claimL2Attempt");
    claim["baseRevision"] = st1["sessionRevision"].clone();
    claim["authGeneration"] = st1["authGeneration"].clone();
    claim["sourceSequence"] = json!(1);
    claim["attemptId"] = json!("att-ooo-1");
    claim["draftDigest"] = json!(digest);
    let claimed = call_ok(&f.service, "companion:session:apply", &claim);

    let mut confirm = base.clone();
    confirm["op"] = json!("reportL2Attempt");
    confirm["baseRevision"] = claimed["sessionRevision"].clone();
    confirm["attemptId"] = json!("att-ooo-1");
    confirm["state"] = json!("confirmed");
    call_ok(&f.service, "companion:session:apply", &confirm);

    // Out-of-order batch: later human message appears first, earlier auto echo appears second.
    let mut batch_proj = base.clone();
    batch_proj["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 2,
        "messages": [
            {"messageId": "human-later", "role": "user", "createdAt": 3000, "text": draft},
            {"messageId": "auto-earlier", "role": "user", "createdAt": 2000, "text": draft}
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &batch_proj,
    );

    let mut ev_auto = base.clone();
    ev_auto["messageId"] = json!("auto-earlier");
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_auto)["messages"][0]["actor"],
        "companion_auto",
        "earliest matching message must be classified as companion_auto"
    );

    let mut ev_human = base.clone();
    ev_human["messageId"] = json!("human-later");
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_human)["messages"][0]["actor"],
        "human",
        "later identical-text message must remain human"
    );

    let st_after = call_ok(&f.service, "companion:thread:state", &base);
    assert_eq!(
        st_after["pendingL2"]["matchedMessageId"], "auto-earlier",
        "pendingAttempt.matchedMessageId must bind to earliest echo: {st_after}"
    );

    let mut lock_auto = base.clone();
    lock_auto["op"] = json!("addLockedConstraint");
    lock_auto["baseRevision"] = st_after["sessionRevision"].clone();
    lock_auto["messageId"] = json!("auto-earlier");
    assert_eq!(
        f.service.dispatch("companion:session:apply", &lock_auto)["code"],
        "INVALID_PARAMS",
        "auto-earlier must be rejected by addLockedConstraint"
    );

    let mut lock_human = base;
    lock_human["op"] = json!("addLockedConstraint");
    lock_human["baseRevision"] = st_after["sessionRevision"].clone();
    lock_human["messageId"] = json!("human-later");
    call_ok(&f.service, "companion:session:apply", &lock_human);
    Ok(())
}

#[test]
fn r3_batch_prefers_explicit_companion_auto_over_earlier_human() -> Result<()> {
    let f = Fixture::new("r3-explicit-auto")?;
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":5}}}),
    );

    let draft = render_execution_draft(ExecutionIntent::FillMissingResult);
    let digest = t3_core::sha256_hex(draft.as_bytes());
    let base = f.remote_params();

    let mut proj1 = base.clone();
    proj1["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 1,
        "messages": [{"messageId": "h1", "role": "user", "createdAt": 500, "text": "开始监督"}]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &proj1,
    );
    call_ok(&f.service, "companion:supervise:start", &base);

    let st1 = call_ok(&f.service, "companion:thread:state", &base);
    let mut claim = base.clone();
    claim["op"] = json!("claimL2Attempt");
    claim["baseRevision"] = st1["sessionRevision"].clone();
    claim["authGeneration"] = st1["authGeneration"].clone();
    claim["sourceSequence"] = json!(1);
    claim["attemptId"] = json!("att-exp-1");
    claim["draftDigest"] = json!(digest);
    let claimed = call_ok(&f.service, "companion:session:apply", &claim);

    let mut confirm = base.clone();
    confirm["op"] = json!("reportL2Attempt");
    confirm["baseRevision"] = claimed["sessionRevision"].clone();
    confirm["attemptId"] = json!("att-exp-1");
    confirm["state"] = json!("confirmed");
    call_ok(&f.service, "companion:session:apply", &confirm);

    // Earlier human message appears first, later explicit companionAuto echo appears second.
    let mut batch_proj = base.clone();
    batch_proj["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 2,
        "messages": [
            {"messageId": "human-earlier", "role": "user", "createdAt": 1000, "text": draft},
            {
                "messageId": "auto-explicit",
                "role": "user",
                "createdAt": 2000,
                "text": draft,
                "companionAuto": true
            }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &batch_proj,
    );

    let mut ev_auto = base.clone();
    ev_auto["messageId"] = json!("auto-explicit");
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_auto)["messages"][0]["actor"],
        "companion_auto",
        "explicit companionAuto echo must be stored as companion_auto"
    );

    let mut ev_human = base.clone();
    ev_human["messageId"] = json!("human-earlier");
    assert_eq!(
        call_ok(&f.service, "companion:evidence:read", &ev_human)["messages"][0]["actor"],
        "human",
        "earlier plain human message must remain human when explicit companionAuto echo exists"
    );

    let st_after = call_ok(&f.service, "companion:thread:state", &base);
    assert_eq!(
        st_after["pendingL2"]["matchedMessageId"], "auto-explicit",
        "pendingAttempt.matchedMessageId must prefer explicit companionAuto echo: {st_after}"
    );

    let mut lock_auto = base.clone();
    lock_auto["op"] = json!("addLockedConstraint");
    lock_auto["baseRevision"] = st_after["sessionRevision"].clone();
    lock_auto["messageId"] = json!("auto-explicit");
    assert_eq!(
        f.service.dispatch("companion:session:apply", &lock_auto)["code"],
        "INVALID_PARAMS",
        "auto-explicit must be rejected by addLockedConstraint"
    );

    let mut lock_human = base;
    lock_human["op"] = json!("addLockedConstraint");
    lock_human["baseRevision"] = st_after["sessionRevision"].clone();
    lock_human["messageId"] = json!("human-earlier");
    call_ok(&f.service, "companion:session:apply", &lock_human);
    Ok(())
}
