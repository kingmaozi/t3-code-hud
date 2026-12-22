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
    let mut start_l2 = p.clone();
    start_l2["level"] = json!("l2");
    call_ok(&f.service, "companion:supervise:start", &start_l2);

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
        let mut start_l2 = base.clone();
        start_l2["level"] = json!("l2");
        call_ok(&f.service, "companion:supervise:start", &start_l2);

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
    let mut start_l2 = p.clone();
    start_l2["level"] = json!("l2");
    call_ok(&f.service, "companion:supervise:start", &start_l2);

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
    let mut start_l2_2 = p2.clone();
    start_l2_2["level"] = json!("l2");
    call_ok(&f2.service, "companion:supervise:start", &start_l2_2);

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
    call_ok(&reopened, "companion:supervise:start", &start_l2_2);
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
    let mut start_l2 = base.clone();
    start_l2["level"] = json!("l2");
    call_ok(&f.service, "companion:supervise:start", &start_l2);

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
    let mut stop_start_l2 = stop_base.clone();
    stop_start_l2["level"] = json!("l2");
    call_ok(&f.service, "companion:supervise:start", &stop_start_l2);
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
    let mut start_l2 = base.clone();
    start_l2["level"] = json!("l2");
    call_ok(&f.service, "companion:supervise:start", &start_l2);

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
    let mut start_l2 = base.clone();
    start_l2["level"] = json!("l2");
    call_ok(&f.service, "companion:supervise:start", &start_l2);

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

#[test]
fn opt_a1_thread_state_returns_redacted_working_state_and_locked_constraints() -> Result<()> {
    let f = Fixture::new("opt-a1-l2-memory")?;
    let fake_key = ["sk", "-", "proj-", "9988776655443322"].concat();
    let fake_email = ["owner", "@", "acme.example"].concat();
    let fake_pass = ["SuperSecret", "Pass42"].concat();
    let fake_pem = ["-----BEGIN ", "PRIVATE KEY-----"].concat();

    f.init_projection(
        1,
        &[(
            "m-boss-1",
            "user",
            &format!("严格禁止改接口，联系 {fake_email} 令牌 {fake_key}"),
            1000,
        )],
    )?;
    let p = f.local_params();
    let st0 = call_ok(&f.service, "companion:thread:state", &p);

    // Lock the human constraint.
    let mut lock_req = p.clone();
    lock_req["op"] = json!("addLockedConstraint");
    lock_req["baseRevision"] = st0["sessionRevision"].clone();
    lock_req["messageId"] = json!("m-boss-1");
    call_ok(&f.service, "companion:session:apply", &lock_req);

    // Populate workingState via manual ask returning working_delta.
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "已同步工作态。",
        "refs": ["m-boss-1"],
        "working_delta": {
            "goal": format!("守住契约并通知 {fake_email}"),
            "decisions": format!("采用最小改动方案，绝不使用 {fake_key}"),
            "constraints": format!("password={fake_pass}"),
            "openQuestion": "是否需要补充边界测试？",
            "nextStep": "先补复现单测再落地实现"
        }
    }));
    let mut ask = p.clone();
    ask["mode"] = json!("ask");
    ask["text"] = json!("同步一下当前目标与约束");
    ask["requestId"] = json!("opt-a1-ask-1");
    call_ok(&f.service, "companion:analyze", &ask);

    // Verify thread:state exposes workingState and lockedConstraints with secrets/PII redacted
    // and technical fields (message_id / version / content_hash) untouched.
    let st = call_ok(&f.service, "companion:thread:state", &p);
    let working = st["workingState"]
        .as_object()
        .ok_or_else(|| Error::Invalid)?;
    assert_eq!(working["openQuestion"], "是否需要补充边界测试？");
    assert_eq!(working["nextStep"], "先补复现单测再落地实现");
    let working_dump = st["workingState"].to_string();
    for leaked in [&fake_key, &fake_email, &fake_pass] {
        assert!(
            !working_dump.contains(leaked.as_str()),
            "workingState leaked secret/PII ({leaked}): {working_dump}"
        );
    }

    let locked = st["lockedConstraints"]
        .as_array()
        .ok_or_else(|| Error::Invalid)?;
    assert_eq!(locked.len(), 1, "expected 1 locked constraint: {st}");
    assert_eq!(locked[0]["message_id"], "m-boss-1");
    assert_eq!(locked[0]["version"], 1);
    let orig_hash = locked[0]["content_hash"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    assert_eq!(orig_hash.len(), 64);
    let locked_text = locked[0]["text"].as_str().ok_or(Error::Invalid)?;
    assert!(locked_text.contains("严格禁止改接口"));
    assert!(!locked_text.contains(&fake_key));
    assert!(!locked_text.contains(&fake_email));

    // Also verify field-level redaction when raw secret/PII/PEM exists directly in SQLite
    // (e.g. legacy row or after redaction rule update): technical fields stay untouched,
    // secrets/PII are masked, and blocked PEM does not leak or crash thread:state.
    let proj_key = t3_companion::brief::project_brief_key("proj-l2")?;
    let db_path = f
        .root
        .join("companion")
        .join(proj_key)
        .join("companion.sqlite");
    let raw_db = rusqlite::Connection::open(&db_path)?;
    let raw_working = json!({
        "goal": format!("直接落库 {fake_key} {fake_email}"),
        "decisions": format!("含阻断密钥 {fake_pem}"),
        "constraints": "不改公开字段",
        "openQuestion": "",
        "nextStep": "验收"
    })
    .to_string();
    let raw_locked = json!([{
        "message_id": "m-boss-1",
        "version": 1,
        "content_hash": orig_hash,
        "text": format!("锁定原话 {fake_key} {fake_email}")
    }])
    .to_string();
    raw_db.execute(
        "UPDATE companion_session SET working_state_json=?1, locked_constraints_json=?2",
        rusqlite::params![raw_working, raw_locked],
    )?;
    drop(raw_db);

    let reopened = Service::with_advisor(&f.root, f.runner.clone(), f.advisor.clone())?;
    let st_reopened = call_ok(&reopened, "companion:thread:state", &p);
    let dump2 = json!({
        "w": &st_reopened["workingState"],
        "l": &st_reopened["lockedConstraints"]
    })
    .to_string();
    for leaked in [&fake_key, &fake_email, &fake_pem] {
        assert!(
            !dump2.contains(leaked.as_str()),
            "reopened thread:state leaked raw secret/PII ({leaked}): {dump2}"
        );
    }
    assert_eq!(
        st_reopened["lockedConstraints"][0]["message_id"],
        "m-boss-1"
    );
    assert_eq!(st_reopened["lockedConstraints"][0]["version"], 1);
    assert_eq!(
        st_reopened["lockedConstraints"][0]["content_hash"],
        orig_hash
    );
    Ok(())
}

#[test]
fn opt_a2_tab_suggestion_persists_for_same_sequence_and_expires_on_advance_or_dismiss() -> Result<()>
{
    let f = Fixture::new("opt-a2-tab-persist")?;
    f.init_projection(1, &[("m1", "user", "帮我把支付回调的幂等校验补齐", 1000)])?;
    let p = f.local_params();

    // Start supervision in L1 (l2AutoSendExperimental remains false => Purpose::Supervision).
    call_ok(&f.service, "companion:supervise:start", &p);
    call_ok(&f.service, "companion:thread:state", &p);

    let suggestion_seq1 = "既然支付回调幂等校验已经落地，请补充一轮重复回调与并发重入的回归测试，确认不会重复入账后再给出四行白话验收结果。";
    assert!(suggestion_seq1.chars().count() >= 40);

    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "decision_kind": "ready_to_close",
        "text": "主会话已完成当前改动，建议顺手确认幂等重入回归。",
        "suggested_reply": suggestion_seq1,
        "refs": ["m1"]
    }));

    let mut auto_req = p.clone();
    auto_req["automatic"] = json!(true);
    auto_req["mode"] = json!("director");
    auto_req["text"] = json!("");
    call_ok(&f.service, "companion:analyze", &auto_req);

    // Verify supervision prompt includes the mandatory Tab prediction rule even on complete/ready_to_close.
    {
        let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
        let last_prompt = calls.last().ok_or(Error::Invalid)?;
        assert!(
            last_prompt.contains("waiting_user") && last_prompt.contains("ready_to_close"),
            "supervision prompt must enforce non-null suggested_reply even on complete/ready_to_close"
        );
    }

    // Immediate state must return tabSuggestion for seq=1 and keep observations empty.
    let st1 = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st1["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion_seq1, "directions": []}),
        "expected persisted tabSuggestion: {st1}"
    );
    assert_eq!(st1["observations"].as_array().map(Vec::len), Some(0));

    // Close and reopen Service (simulating companiond hot-reload restart).
    let reopened = Service::with_advisor(&f.root, f.runner.clone(), f.advisor.clone())?;
    let st_reopened = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(
        st_reopened["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion_seq1, "directions": []}),
        "tabSuggestion must survive Service restart for same sequence: {st_reopened}"
    );
    assert_eq!(
        st_reopened["observations"].as_array().map(Vec::len),
        Some(0),
        "internal tab_suggestion must never pollute layer-3 observations"
    );

    // When main thread enters running state => tabSuggestion immediately becomes null.
    let proj_db = rusqlite::Connection::open(f.root.join("projection.sqlite"))?;
    proj_db.execute(
        "INSERT INTO orchestration_v2_projection_runs VALUES('thread-1','running')",
        [],
    )?;
    let st_running = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(st_running["sync"]["state"], "running");
    assert_eq!(st_running["tabSuggestion"], Value::Null);

    // When main thread enters waiting_user state => tabSuggestion immediately becomes null.
    proj_db.execute("DELETE FROM orchestration_v2_projection_runs", [])?;
    proj_db.execute(
        "INSERT INTO orchestration_v2_projection_runtime_requests VALUES('thread-1','pending')",
        [],
    )?;
    let st_waiting = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(st_waiting["sync"]["state"], "waiting_user");
    assert_eq!(st_waiting["tabSuggestion"], Value::Null);

    // Clear waiting_user => seq is still 1, tabSuggestion returns again; then advance seq to 2 => immediately null!
    proj_db.execute(
        "DELETE FROM orchestration_v2_projection_runtime_requests",
        [],
    )?;
    let st_back = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(
        st_back["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion_seq1, "directions": []})
    );
    drop(proj_db);

    f.init_projection(2, &[("m2", "user", "继续推进下一步验证", 2000)])?;
    let st_seq2 = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(st_seq2["sync"]["sequence"], 2);
    assert_eq!(
        st_seq2["tabSuggestion"],
        Value::Null,
        "advancing sequence must immediately expire old-turn tabSuggestion"
    );

    // Produce a new suggestion via manual predict_next at seq=2, then dismiss via session:apply.
    let suggestion_seq2 =
        "请直接核对新增索引在查询计划中的命中情况，并补跑核心包全量测试确认没有破坏既有行为。";
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "下一步建议已生成。",
        "suggested_reply": suggestion_seq2,
        "refs": ["m2"]
    }));
    let mut pred_req = p.clone();
    pred_req["mode"] = json!("predict_next");
    pred_req["text"] = json!("");
    pred_req["requestId"] = json!("opt-a2-pred-2");
    call_ok(&reopened, "companion:analyze", &pred_req);

    let st_before_dismiss = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(
        st_before_dismiss["tabSuggestion"],
        json!({"sequence": 2, "text": suggestion_seq2, "directions": []})
    );

    // Dismiss via companion:session:apply { op: "dismissTabSuggestion" } with CAS baseRevision.
    let mut dismiss_req = p.clone();
    dismiss_req["op"] = json!("dismissTabSuggestion");
    dismiss_req["baseRevision"] = st_before_dismiss["sessionRevision"].clone();
    call_ok(&reopened, "companion:session:apply", &dismiss_req);

    let st_after_dismiss = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(st_after_dismiss["tabSuggestion"], Value::Null);

    // Reopen Service again => dismissed tabSuggestion must NOT resurrect!
    let reopened2 = Service::with_advisor(&f.root, f.runner.clone(), f.advisor.clone())?;
    let st_reopened2 = call_ok(&reopened2, "companion:thread:state", &p);
    assert_eq!(st_reopened2["tabSuggestion"], Value::Null);

    // Also verify chat:clear clears any persisted tabSuggestion.
    let mut pred_req3 = p.clone();
    pred_req3["mode"] = json!("predict_next");
    pred_req3["text"] = json!("");
    pred_req3["requestId"] = json!("opt-a2-pred-3");
    call_ok(&reopened2, "companion:analyze", &pred_req3);
    let st_before_clear = call_ok(&reopened2, "companion:thread:state", &p);
    assert_eq!(
        st_before_clear["tabSuggestion"],
        json!({"sequence": 2, "text": suggestion_seq2, "directions": []})
    );
    call_ok(&reopened2, "companion:chat:clear", &p);
    let st_after_clear = call_ok(&reopened2, "companion:thread:state", &p);
    assert_eq!(st_after_clear["tabSuggestion"], Value::Null);

    // Also verify waiting_user verdict from predict_next clears persisted tabSuggestion,
    // and Purpose::Execution (L2) never receives tabSuggestion in its prompt.
    let mut pred_req4 = p.clone();
    pred_req4["mode"] = json!("predict_next");
    pred_req4["text"] = json!("");
    pred_req4["requestId"] = json!("opt-a2-pred-4");
    call_ok(&reopened2, "companion:analyze", &pred_req4);
    assert_eq!(
        call_ok(&reopened2, "companion:thread:state", &p)["tabSuggestion"],
        json!({"sequence": 2, "text": suggestion_seq2, "directions": []})
    );

    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "waiting_user",
        "text": "主会话正在等待老板确认。",
        "suggested_reply": suggestion_seq2,
        "refs": ["m2"]
    }));
    let mut pred_wait = p.clone();
    pred_wait["mode"] = json!("predict_next");
    pred_wait["text"] = json!("");
    pred_wait["requestId"] = json!("opt-a2-pred-wait");
    call_ok(&reopened2, "companion:analyze", &pred_wait);
    assert_eq!(
        call_ok(&reopened2, "companion:thread:state", &p)["tabSuggestion"],
        Value::Null,
        "waiting_user verdict must clear persisted tabSuggestion"
    );

    // Re-seed suggestion_seq2, then run Purpose::Execution (L2) and ensure prompt never contains it.
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "重新生成建议。",
        "suggested_reply": suggestion_seq2,
        "refs": ["m2"]
    }));
    let mut pred_req5 = p.clone();
    pred_req5["mode"] = json!("predict_next");
    pred_req5["text"] = json!("");
    pred_req5["requestId"] = json!("opt-a2-pred-5");
    call_ok(&reopened2, "companion:analyze", &pred_req5);

    call_ok(
        &reopened2,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":3}}}),
    );
    let mut start_l2 = p.clone();
    start_l2["level"] = json!("l2");
    call_ok(&reopened2, "companion:supervise:start", &start_l2);
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "公开现场核验完毕。",
        "refs": ["m2"]
    }));
    let mut l2_req = p;
    l2_req["automatic"] = json!(true);
    l2_req["mode"] = json!("director");
    l2_req["text"] = json!("");
    call_ok(&reopened2, "companion:analyze", &l2_req);
    let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
    let l2_prompt = calls.last().ok_or(Error::Invalid)?;
    assert!(
        !l2_prompt.contains(suggestion_seq2) && !l2_prompt.contains("tabSuggestion"),
        "tabSuggestion must never be injected into Purpose::Execution / L2"
    );
    Ok(())
}

#[test]
fn opt_a3_git_cache_and_created_at_index_exist() -> Result<()> {
    let f = Fixture::new("opt-a3-perf")?;
    // 1) Verify Store::open creates idx_companion_messages_scope_created in sqlite_master.
    let db_path = f.root.join("perf-store.sqlite");
    let _store = Store::open(&db_path, Config::default())?;
    let conn = rusqlite::Connection::open(&db_path)?;
    let idx_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_companion_messages_scope_created')",
        [],
        |r| r.get(0),
    )?;
    assert!(
        idx_exists,
        "idx_companion_messages_scope_created must exist in sqlite_master"
    );
    let plan: String = conn.query_row(
        "EXPLAIN QUERY PLAN SELECT MAX(created_at_ms) FROM companion_messages WHERE scope_key=? AND deleted=0 AND streaming_state=0",
        ["[\"local\",\"p\",\"w\",\"t\"]"],
        |r| r.get(3),
    )?;
    assert!(
        plan.contains("idx_companion_messages_scope_created"),
        "MAX(created_at_ms) must use covering index, got plan: {plan}"
    );

    // 2) Verify Workspace::summary() consecutive calls and immediate invalidation on .git/index update.
    let project = f.root.join("project");
    fs::write(project.join("a.txt"), "hello\n")?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test User"][..],
        &["add", "a.txt"][..],
        &["commit", "-q", "-m", "initial"][..],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&project)
            .status()?;
        assert!(status.success(), "git {args:?} failed");
    }
    let scope = ScopeKey::new("local", "proj-l2", "wt-1", "thread-1")?;
    let state_path = f.root.join("projection.sqlite");
    let ws = t3_companion::workspace::Workspace::local(&scope, &project, &f.root, &state_path)
        .ok_or(Error::Invalid)?;

    let s1 = ws.summary();
    let s2 = ws.summary();
    assert_eq!(s1.branch.as_deref(), Some("main"));
    assert_eq!(s1.dirty_files, 0);
    assert_eq!(s2.branch, s1.branch);
    assert_eq!(s2.head_short, s1.head_short);
    assert_eq!(s2.dirty_files, 0);

    // Stage a new file (updates .git/index) => summary() must immediately reflect dirty_files == 1!
    fs::write(project.join("b.txt"), "second\n")?;
    let status = std::process::Command::new("git")
        .args(["add", "b.txt"])
        .current_dir(&project)
        .status()?;
    assert!(status.success());
    let s3 = ws.summary();
    assert_eq!(
        s3.dirty_files, 1,
        "updating .git/index must invalidate git summary cache immediately"
    );

    // Commit b.txt (updates .git/HEAD / refs / .git/index) => summary() must immediately reflect clean tree & new head!
    let status = std::process::Command::new("git")
        .args(["commit", "-q", "-m", "add b"])
        .current_dir(&project)
        .status()?;
    assert!(status.success());
    let s4 = ws.summary();
    assert_eq!(s4.dirty_files, 0);
    assert_ne!(
        s4.head_short, s1.head_short,
        "head_short must update immediately after commit"
    );
    Ok(())
}

#[test]
fn opt_a_r2_constraint_overflow_clears_stale_tab_suggestion() -> Result<()> {
    let f = Fixture::new("opt-a-r2-ovf-clear")?;
    f.init_projection(1, &[("m1", "user", "请补齐退款幂等与并发测试", 1000)])?;
    let p = f.local_params();
    call_ok(&f.service, "companion:thread:state", &p);

    let suggestion =
        "请先补充退款回调重复投递的回归用例，再核对库存扣减与状态机原子更新的边界测试结果。";
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "已生成当前序号的下一步建议。",
        "suggested_reply": suggestion,
        "refs": ["m1"]
    }));

    let mut pred1 = p.clone();
    pred1["mode"] = json!("predict_next");
    pred1["text"] = json!("");
    pred1["requestId"] = json!("r2-ovf-pred-1");
    call_ok(&f.service, "companion:analyze", &pred1);

    let st_before = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_before["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []}),
        "expected persisted tabSuggestion before overflow: {st_before}"
    );

    // At the SAME sequence 1, insert an oversized Prohibition claim (>8000 chars) to trigger ConstraintOverflow.
    let proj_key = t3_companion::brief::project_brief_key("proj-l2")?;
    let db_path = f
        .root
        .join("companion")
        .join(proj_key)
        .join("companion.sqlite");
    let scope_obj = ScopeKey::new("local", "proj-l2", "wt-1", "thread-1")?;
    let scope_key = scope_obj.canonical()?;
    let claim = Claim {
        id: "c-r2-overflow".into(),
        scope_key: scope_obj,
        kind: Kind::Prohibition,
        polarity: Polarity::Forbid,
        text: "禁止".repeat(4500),
        source_message_id: "m1".into(),
        source_version: 1,
        source_span: (0, 0),
        source_hash: "h".into(),
        actor: Actor::Human,
        status: ClaimStatus::Anchored,
        supersedes_id: None,
        expires_at_ms: None,
        evidence_ids: vec![],
        revision: 1,
    };
    rusqlite::Connection::open(&db_path)?.execute(
        "INSERT INTO claims(scope_key,id,source_message_id,revision,status,claim_json)
         VALUES(?,?,?,?,?,?)",
        rusqlite::params![
            scope_key,
            claim.id,
            claim.source_message_id,
            claim.revision,
            "anchored",
            serde_json::to_string(&claim)?
        ],
    )?;

    let mut pred2 = p.clone();
    pred2["mode"] = json!("predict_next");
    pred2["text"] = json!("");
    pred2["requestId"] = json!("r2-ovf-pred-2");
    let ovf_res = call_ok(&f.service, "companion:analyze", &pred2);
    assert_eq!(
        ovf_res["analysis"]["verdict"], "insufficient_evidence",
        "ConstraintOverflow must degrade to insufficient_evidence: {ovf_res}"
    );

    let st_after = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_after["tabSuggestion"],
        Value::Null,
        "ConstraintOverflow on predict_next must atomically clear stale tabSuggestion: {st_after}"
    );
    Ok(())
}

#[test]
fn opt_a_r2_chat_clear_and_updated_redaction_rules_apply_to_tab_suggestion() -> Result<()> {
    let f = Fixture::new("opt-a-r2-redact-clear")?;
    f.init_projection(1, &[("m1", "user", "推进当前发布计划的回归验收", 1000)])?;
    let p = f.local_params();
    call_ok(&f.service, "companion:thread:state", &p);

    let codename = "ApolloReleasePlan";
    let suggestion = format!(
        "请按 {codename} 的灰度和回滚清单逐项核对核心指标，确认所有自动化测试通过后再汇报四行验收单。"
    );
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "已产出下一步建议。",
        "suggested_reply": suggestion,
        "refs": ["m1"]
    }));

    let mut pred1 = p.clone();
    pred1["mode"] = json!("predict_next");
    pred1["text"] = json!("");
    pred1["requestId"] = json!("r2-redact-pred-1");
    call_ok(&f.service, "companion:analyze", &pred1);

    let st_initial = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_initial["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );

    // 1) Add customRules(Block) matching codename => thread:state must return tabSuggestion: null.
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [Rule::Regex {
                        pattern: codename.into(),
                        action: Action::Block,
                    }]
                }
            }
        }),
    );
    let st_blocked = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_blocked["tabSuggestion"],
        Value::Null,
        "Block customRule must suppress persisted tabSuggestion on read: {st_blocked}"
    );

    // 2) Switch to customRules(Mask) matching codename => masked text without plaintext codename.
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [Rule::Regex {
                        pattern: codename.into(),
                        action: Action::Mask,
                    }]
                }
            }
        }),
    );
    let st_masked = call_ok(&f.service, "companion:thread:state", &p);
    let masked_text = st_masked["tabSuggestion"]["text"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert_eq!(st_masked["tabSuggestion"]["sequence"], 1);
    assert!(
        !masked_text.contains(codename),
        "Mask customRule must redact codename on read: {masked_text}"
    );
    assert!(
        masked_text.contains("{{CUSTOM_"),
        "Mask customRule should emit placeholder token: {masked_text}"
    );

    // 3) Switch to customWords matching codename => must also redact on read without restoring plaintext.
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [],
                    "customWords": [codename]
                }
            }
        }),
    );
    let st_word_masked = call_ok(&f.service, "companion:thread:state", &p);
    let word_masked_text = st_word_masked["tabSuggestion"]["text"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert_eq!(st_word_masked["tabSuggestion"]["sequence"], 1);
    assert!(
        !word_masked_text.contains(codename),
        "newly added customWords must redact persisted tabSuggestion on read: {word_masked_text}"
    );

    // 4) Clear redaction rules, re-persist tabSuggestion, then companion:chat:clear => tabSuggestion: null.
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [],
                    "customWords": []
                }
            }
        }),
    );
    let mut pred2 = p.clone();
    pred2["mode"] = json!("predict_next");
    pred2["text"] = json!("");
    pred2["requestId"] = json!("r2-redact-pred-2");
    call_ok(&f.service, "companion:analyze", &pred2);
    assert_eq!(
        call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );

    call_ok(&f.service, "companion:chat:clear", &p);
    let st_cleared = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_cleared["tabSuggestion"],
        Value::Null,
        "companion:chat:clear must clear tabSuggestion inside the transaction: {st_cleared}"
    );
    Ok(())
}

#[test]
fn opt_a_r2_sibling_count_caps_at_8_and_dismiss_returns_null() -> Result<()> {
    let f = Fixture::new("opt-a-r2-sib-dismiss")?;
    let project = f.root.join("project");
    fs::create_dir_all(project.join("sub"))?;
    fs::write(project.join("sub/tracked.txt"), "v1\n")?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test User"][..],
        &["add", "sub/tracked.txt"][..],
        &["commit", "-q", "-m", "initial"][..],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&project)
            .status()?;
        assert!(status.success(), "git {args:?} failed");
    }

    let db = rusqlite::Connection::open(f.root.join("projection.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
         CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,title TEXT,project_id TEXT,updated_at TEXT,deleted_at TEXT,archived_at TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER) STRICT;
         CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;",
    )?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES('thread-1','main','proj-l2','2026-01-01T00:00:00Z',NULL,NULL)",
        [],
    )?;
    for idx in 1..=9 {
        db.execute(
            "INSERT INTO orchestration_v2_projection_threads VALUES(?1,?2,'proj-l2','2026-01-01T00:00:00Z',NULL,NULL)",
            rusqlite::params![format!("sib-{idx}"), format!("sibling {idx}")],
        )?;
    }
    db.execute(
        "INSERT INTO orchestration_events VALUES('thread','thread-1',1)",
        [],
    )?;
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('thread-1','m1','user',?,1000)",
        [json!({"text": "验证兄弟线程上限与清除返回"}).to_string()],
    )?;
    drop(db);

    let p = f.local_params();
    let st1 = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st1["workspaceSummary"]["siblingThreads"], 8,
        "9 active sibling threads must cap sibling_threads at 8: {st1}"
    );
    assert_eq!(st1["workspaceSummary"]["dirtyFiles"], 0);

    // Modifying a tracked file inside a subdirectory does not change git_stamp,
    // so sync_local reporting report.changed > 0 must pierce workspaceSummary cache.
    fs::write(project.join("sub/tracked.txt"), "v2-dirty\n")?;
    {
        let db = rusqlite::Connection::open(f.root.join("projection.sqlite"))?;
        db.execute(
            "INSERT INTO orchestration_events VALUES('thread','thread-1',2)",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('thread-1','m2','assistant',?,2000)",
            [json!({"text": "已修改子目录跟踪文件"}).to_string()],
        )?;
    }
    let st2 = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st2["workspaceSummary"]["dirtyFiles"], 1,
        "report.changed > 0 must pierce workspaceSummary and git summary caches: {st2}"
    );

    // Persist a tabSuggestion and dismiss it => dismissTabSuggestion response must explicitly contain "tabSuggestion": null.
    let suggestion =
        "请把本次变更相关的边界单测全部跑通，并核对没有遗漏任何契约字段后再进入下一步。";
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "已生成建议。",
        "suggested_reply": suggestion,
        "refs": ["m2"]
    }));
    let mut pred = p.clone();
    pred["mode"] = json!("predict_next");
    pred["text"] = json!("");
    pred["requestId"] = json!("r2-dismiss-pred-1");
    call_ok(&f.service, "companion:analyze", &pred);

    let st_before = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_before["tabSuggestion"],
        json!({"sequence": 2, "text": suggestion, "directions": []})
    );

    let mut dismiss = p;
    dismiss["op"] = json!("dismissTabSuggestion");
    dismiss["baseRevision"] = st_before["sessionRevision"].clone();
    let dismiss_resp = call_ok(&f.service, "companion:session:apply", &dismiss);
    assert_eq!(
        dismiss_resp.get("tabSuggestion"),
        Some(&Value::Null),
        "dismissTabSuggestion response must explicitly include \"tabSuggestion\": null: {dismiss_resp}"
    );

    // Prompt consistency check: both SUPERVISION_TAB_REQUIRED_RULE and final assembled director prompt
    // must explicitly exempt insufficient_evidence alongside waiting_user (matching protocol.rs:856).
    assert!(
        prompts_v3::SUPERVISION_TAB_REQUIRED_RULE.contains("insufficient_evidence")
            && prompts_v3::SUPERVISION_TAB_REQUIRED_RULE.contains("waiting_user"),
        "SUPERVISION_TAB_REQUIRED_RULE must explicitly exempt insufficient_evidence alongside waiting_user"
    );
    let last_prompt = f
        .runner
        .calls
        .lock()
        .map_err(|_| Error::Unavailable)?
        .last()
        .cloned()
        .unwrap_or_default();
    assert!(
        last_prompt.contains("非 insufficient_evidence")
            && last_prompt.contains("insufficient_evidence 保持 suggested_reply 为 null"),
        "final assembled prompt must also exempt insufficient_evidence: {last_prompt}"
    );
    Ok(())
}

#[test]
fn r4_supervise_level_fail_closed_and_l1_blocks_l2() -> Result<()> {
    let f = Fixture::new("r4-level-fail-closed")?;
    let p = f.remote_params();
    let mut proj = p.clone();
    proj["projection"] = json!({
        "threadId": "thread-1",
        "sequence": 1,
        "messages": [{"messageId": "m1", "role": "user", "createdAt": 1, "text": "完成全部公开验收"}]
    });
    call_ok(&f.service, "companion:thread:reportRemoteProjection", &proj);

    // Invalid level / auto parameters must be rejected.
    for bad in [
        json!({"level": "off"}),
        json!({"level": "l3"}),
        json!({"level": 1}),
        json!({"level": null}),
        json!({"auto": "true"}),
        json!({"auto": 1}),
        json!({"auto": null}),
    ] {
        let mut req = p.clone();
        if let Some(obj) = bad.as_object() {
            for (k, v) in obj {
                req[k] = v.clone();
            }
        }
        assert_eq!(
            f.service.dispatch("companion:supervise:start", &req)["code"],
            "INVALID_PARAMS",
            "expected INVALID_PARAMS for start {bad}"
        );
        assert_eq!(
            f.service.dispatch("companion:supervise:stop", &req)["code"],
            "INVALID_PARAMS",
            "expected INVALID_PARAMS for stop {bad}"
        );
    }

    // Requesting L2 while global l2AutoSendExperimental is false must fail closed.
    let mut start_l2 = p.clone();
    start_l2["level"] = json!("l2");
    assert_eq!(
        f.service.dispatch("companion:supervise:start", &start_l2)["code"],
        "INVALID_PARAMS"
    );

    // Enable global L2=true, then start supervision WITHOUT specifying level => MUST default to "l1"!
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":3}}}),
    );
    let started_default = call_ok(&f.service, "companion:supervise:start", &p);
    assert_eq!(started_default["supervising"], true);
    assert_eq!(started_default["supervisionLevel"], "l1");
    assert_eq!(started_default["manualStopped"], false);

    // Explicit level:"l1" is idempotent and keeps supervisionLevel=="l1".
    let mut start_l1 = p.clone();
    start_l1["level"] = json!("l1");
    let started_l1 = call_ok(&f.service, "companion:supervise:start", &start_l1);
    assert_eq!(started_l1["supervisionLevel"], "l1");
    assert_eq!(
        started_l1["sessionRevision"],
        started_default["sessionRevision"]
    );
    assert_eq!(
        started_l1["authGeneration"],
        started_default["authGeneration"]
    );

    let st_l1 = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(st_l1["supervising"], true);
    assert_eq!(st_l1["supervisionLevel"], "l1");
    assert_eq!(st_l1["manualStopped"], false);

    // Even with global L2=true, an L1 slot runs Purpose::Supervision (executionDraft == null).
    *f.runner.reply.lock().map_err(|_| Error::Unavailable)? = Some(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "missing_items",
        "text": "缺少验证结论",
        "refs": ["m1"],
        "execution_intent": "recheck_public_acceptance"
    }));
    let mut analyze = p.clone();
    analyze["automatic"] = json!(true);
    analyze["mode"] = json!("director");
    analyze["text"] = json!("");
    let l1_analysis = call_ok(&f.service, "companion:analyze", &analyze);
    assert!(
        l1_analysis["executionDraft"].is_null(),
        "L1 slot must never emit executionDraft: {l1_analysis}"
    );
    assert!(
        l1_analysis["analysis"]["execution_intent"].is_null(),
        "L1 slot must not run Purpose::Execution: {l1_analysis}"
    );
    assert!(
        l1_analysis["supervision"].is_object(),
        "L1 slot must run Purpose::Supervision adjudication: {l1_analysis}"
    );

    // claimL2Attempt must reject an L1 slot with INVALID_PARAMS even when global L2=true.
    let draft = render_execution_draft(ExecutionIntent::RecheckPublicAcceptance);
    let digest = t3_core::sha256_hex(draft.as_bytes());
    let st_before_claim = call_ok(&f.service, "companion:thread:state", &p);
    let mut claim = p.clone();
    claim["op"] = json!("claimL2Attempt");
    claim["baseRevision"] = st_before_claim["sessionRevision"].clone();
    claim["authGeneration"] = st_before_claim["authGeneration"].clone();
    claim["sourceSequence"] = json!(1);
    claim["attemptId"] = json!("r4-l1-blocked");
    claim["draftDigest"] = json!(digest);
    assert_eq!(
        f.service.dispatch("companion:session:apply", &claim)["code"],
        "INVALID_PARAMS",
        "L1 slot must reject claimL2Attempt even when global l2=true"
    );

    // Upgrading L1 -> L2 advances sessionRevision & authGeneration (+1 each) and unlocks Execution & claimL2Attempt.
    let rev_before = st_before_claim["sessionRevision"]
        .as_u64()
        .ok_or(Error::Invalid)?;
    let auth_before = st_before_claim["authGeneration"]
        .as_u64()
        .ok_or(Error::Invalid)?;
    let upgraded = call_ok(&f.service, "companion:supervise:start", &start_l2);
    assert_eq!(upgraded["supervising"], true);
    assert_eq!(upgraded["supervisionLevel"], "l2");
    assert_eq!(upgraded["manualStopped"], false);
    assert_eq!(upgraded["sessionRevision"], rev_before + 1);
    assert_eq!(upgraded["authGeneration"], auth_before + 1);

    // Duplicate L2 start is idempotent.
    let upgraded_again = call_ok(&f.service, "companion:supervise:start", &start_l2);
    assert_eq!(upgraded_again["sessionRevision"], rev_before + 1);
    assert_eq!(upgraded_again["authGeneration"], auth_before + 1);

    let l2_analysis = call_ok(&f.service, "companion:analyze", &analyze);
    assert_eq!(
        l2_analysis["analysis"]["execution_intent"],
        "recheck_public_acceptance"
    );
    assert_eq!(l2_analysis["executionDraft"], draft);
    assert!(l2_analysis["supervision"].is_null());

    let st_l2 = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(st_l2["supervisionLevel"], "l2");
    claim["baseRevision"] = st_l2["sessionRevision"].clone();
    claim["authGeneration"] = st_l2["authGeneration"].clone();
    claim["attemptId"] = json!("r4-l2-allowed");
    let claimed = call_ok(&f.service, "companion:session:apply", &claim);
    assert_eq!(claimed["pendingL2"]["state"], "claimed");
    Ok(())
}

#[test]
fn r4_manual_stop_blocks_auto_start_and_l1_stop_preserves_l2() -> Result<()> {
    struct BlockingRunner {
        started: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }
    impl CompanionRunner for BlockingRunner {
        fn run(&self, _: &Settings, _: &str, cancel: &AtomicBool) -> Result<Output> {
            self.started.store(true, Ordering::Release);
            while !self.release.load(Ordering::Acquire) {
                if cancel.load(Ordering::Acquire) {
                    return Err(Error::Unavailable);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(Output {
                text: json!({
                    "type": "Final",
                    "schema_version": 3,
                    "verdict": "missing_items",
                    "text": "请复核验收",
                    "refs": ["m1"],
                    "execution_intent": "recheck_public_acceptance"
                })
                .to_string(),
                usage: Usage::default(),
            })
        }
    }

    let f = Fixture::new("r4-manual-stop-l1-noop")?;
    f.init_projection(1, &[("m1", "user", "执行回归验证", 1000)])?;
    let p = f.local_params();

    // Auto start L1 -> auto stop L1 does NOT set manualStopped -> auto start L1 works again.
    let mut auto_start_l1 = p.clone();
    auto_start_l1["level"] = json!("l1");
    auto_start_l1["auto"] = json!(true);
    let s1 = call_ok(&f.service, "companion:supervise:start", &auto_start_l1);
    assert_eq!(s1["supervisionLevel"], "l1");
    assert_eq!(s1["manualStopped"], false);

    let mut auto_stop_l1 = p.clone();
    auto_stop_l1["level"] = json!("l1");
    auto_stop_l1["auto"] = json!(true);
    let stopped_auto = call_ok(&f.service, "companion:supervise:stop", &auto_stop_l1);
    assert_eq!(stopped_auto["supervising"], false);
    assert_eq!(stopped_auto["supervisionLevel"], "off");
    assert_eq!(stopped_auto["manualStopped"], false);

    let s2 = call_ok(&f.service, "companion:supervise:start", &auto_start_l1);
    assert_eq!(s2["supervising"], true);
    assert_eq!(s2["supervisionLevel"], "l1");

    // Manual stop persists manualStopped=true across Service reopen and blocks auto start without advancing versions.
    let stopped_manual = call_ok(&f.service, "companion:supervise:stop", &p);
    assert_eq!(stopped_manual["supervising"], false);
    assert_eq!(stopped_manual["supervisionLevel"], "off");
    assert_eq!(stopped_manual["manualStopped"], true);
    let rev_stopped = stopped_manual["sessionRevision"]
        .as_u64()
        .ok_or(Error::Invalid)?;
    let auth_stopped = stopped_manual["authGeneration"]
        .as_u64()
        .ok_or(Error::Invalid)?;

    // Duplicate manual stop is idempotent.
    let stopped_dup = call_ok(&f.service, "companion:supervise:stop", &p);
    assert_eq!(stopped_dup["sessionRevision"], rev_stopped);
    assert_eq!(stopped_dup["authGeneration"], auth_stopped);

    // Reopen Service with blocking runner to test both persistence and non-cancellation on late L1 stop.
    let started_flag = Arc::new(AtomicBool::new(false));
    let release_flag = Arc::new(AtomicBool::new(false));
    let blocking_runner = Arc::new(BlockingRunner {
        started: started_flag.clone(),
        release: release_flag.clone(),
    });
    let reopened = Arc::new(Service::with_advisor(
        &f.root,
        blocking_runner,
        f.advisor.clone(),
    )?);

    let st_reopened = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(st_reopened["supervising"], false);
    assert_eq!(st_reopened["supervisionLevel"], "off");
    assert_eq!(st_reopened["manualStopped"], true);

    let refused = call_ok(&reopened, "companion:supervise:start", &auto_start_l1);
    assert_eq!(refused["supervising"], false);
    assert_eq!(refused["supervisionLevel"], "off");
    assert_eq!(refused["manualStopped"], true);
    assert_eq!(refused["sessionRevision"], rev_stopped);
    assert_eq!(refused["authGeneration"], auth_stopped);

    // Enable global L2 and explicitly start L2 => clears manualStopped=false in the same transaction (+1 rev, +1 auth).
    call_ok(
        &reopened,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":3}}}),
    );
    let mut start_l2 = p.clone();
    start_l2["level"] = json!("l2");
    let l2_started = call_ok(&reopened, "companion:supervise:start", &start_l2);
    assert_eq!(l2_started["supervising"], true);
    assert_eq!(l2_started["supervisionLevel"], "l2");
    assert_eq!(l2_started["manualStopped"], false);
    assert_eq!(l2_started["sessionRevision"], rev_stopped + 1);
    assert_eq!(l2_started["authGeneration"], auth_stopped + 1);

    // Launch an in-flight automatic L2 analysis, then send a late stop { level:"l1", auto:true }.
    // The lock-free AtomicU8 check must skip cancel_active so the in-flight L2 analysis completes uncancelled.
    let svc_bg = reopened.clone();
    let mut analyze = p.clone();
    analyze["automatic"] = json!(true);
    analyze["mode"] = json!("director");
    analyze["text"] = json!("");
    let analyze_bg = analyze.clone();
    let handle = std::thread::spawn(move || svc_bg.dispatch("companion:analyze", &analyze_bg));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !started_flag.load(Ordering::Acquire) {
        assert!(std::time::Instant::now() < deadline, "runner did not start");
        std::thread::sleep(Duration::from_millis(2));
    }

    let noop_stop = call_ok(&reopened, "companion:supervise:stop", &auto_stop_l1);
    assert_eq!(noop_stop["supervising"], true);
    assert_eq!(noop_stop["supervisionLevel"], "l2");
    assert_eq!(noop_stop["manualStopped"], false);
    assert_eq!(noop_stop["sessionRevision"], rev_stopped + 1);
    assert_eq!(noop_stop["authGeneration"], auth_stopped + 1);

    release_flag.store(true, Ordering::Release);
    let bg_out = handle.join().map_err(|_| Error::Unavailable)?;
    assert_eq!(
        bg_out["ok"], true,
        "late L1 stop must not cancel in-flight L2 analysis: {bg_out}"
    );
    assert_eq!(
        bg_out["executionDraft"],
        render_execution_draft(ExecutionIntent::RecheckPublicAcceptance)
    );

    // Global l2: true -> false -> true must downgrade in-memory L2 -> L1, advance authorization, and never resurrect L2.
    let st_before_disable = call_ok(&reopened, "companion:thread:state", &p);
    let rev_before_disable = st_before_disable["sessionRevision"]
        .as_u64()
        .ok_or(Error::Invalid)?;
    let auth_before_disable = st_before_disable["authGeneration"]
        .as_u64()
        .ok_or(Error::Invalid)?;

    call_ok(
        &reopened,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":false,"maxRounds":3}}}),
    );
    let st_disabled = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(st_disabled["supervising"], true);
    assert_eq!(st_disabled["supervisionLevel"], "l1");
    assert_eq!(st_disabled["sessionRevision"], rev_before_disable + 1);
    assert_eq!(st_disabled["authGeneration"], auth_before_disable + 1);

    // Re-enabling global l2=true MUST NOT resurrect old L2 authorization!
    call_ok(
        &reopened,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":3}}}),
    );
    let st_reenabled = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(st_reenabled["supervising"], true);
    assert_eq!(st_reenabled["supervisionLevel"], "l1");

    let after_reenable = call_ok(&reopened, "companion:analyze", &analyze);
    assert!(
        after_reenable["executionDraft"].is_null(),
        "re-enabling global l2 must never resurrect old L2: {after_reenable}"
    );
    let st_after_analyze = call_ok(&reopened, "companion:thread:state", &p);
    let draft = render_execution_draft(ExecutionIntent::RecheckPublicAcceptance);
    let mut claim = p;
    claim["op"] = json!("claimL2Attempt");
    claim["baseRevision"] = st_after_analyze["sessionRevision"].clone();
    claim["authGeneration"] = st_after_analyze["authGeneration"].clone();
    claim["sourceSequence"] = json!(1);
    claim["attemptId"] = json!("r4-resurrect-blocked");
    claim["draftDigest"] = json!(t3_core::sha256_hex(draft.as_bytes()));
    assert_eq!(
        reopened.dispatch("companion:session:apply", &claim)["code"],
        "INVALID_PARAMS",
        "downgraded L1 slot must reject claimL2Attempt after global l2 true->false->true"
    );
    Ok(())
}

#[test]
fn r4_patch_auto_rearm_never_resurrects_l2_or_clears_manual_stop() -> Result<()> {
    let f = Fixture::new("r4-patch-auto-rearm")?;
    f.init_projection(1, &[("m1", "user", "双窗口设置保存防越权", 1000)])?;
    let p = f.local_params();

    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":3}}}),
    );

    // (a) Protocol-level hard rejection: auto:true + level:"l2" must return INVALID_PARAMS even when global l2=true.
    let mut auto_l2 = p.clone();
    auto_l2["level"] = json!("l2");
    auto_l2["auto"] = json!(true);
    assert_eq!(
        f.service.dispatch("companion:supervise:start", &auto_l2)["code"],
        "INVALID_PARAMS",
        "auto:true must never authorize level:l2"
    );

    // (b) Under active L2, receiving {level:"l1", auto:true} preserves L2 and does not bump versions.
    let mut start_l2 = p.clone();
    start_l2["level"] = json!("l2");
    let l2_on = call_ok(&f.service, "companion:supervise:start", &start_l2);
    assert_eq!(l2_on["supervising"], true);
    assert_eq!(l2_on["supervisionLevel"], "l2");
    let rev_l2 = l2_on["sessionRevision"].as_u64().ok_or(Error::Invalid)?;
    let auth_l2 = l2_on["authGeneration"].as_u64().ok_or(Error::Invalid)?;

    let mut auto_l1 = p.clone();
    auto_l1["level"] = json!("l1");
    auto_l1["auto"] = json!(true);
    let keep_l2 = call_ok(&f.service, "companion:supervise:start", &auto_l1);
    assert_eq!(keep_l2["supervising"], true);
    assert_eq!(keep_l2["supervisionLevel"], "l2");
    assert_eq!(keep_l2["manualStopped"], false);
    assert_eq!(keep_l2["sessionRevision"], rev_l2);
    assert_eq!(keep_l2["authGeneration"], auth_l2);

    // (c) After manual stop (e.g. Window B), receiving {level:"l1", auto:true} stays off + manualStopped=true.
    let stopped = call_ok(&f.service, "companion:supervise:stop", &p);
    assert_eq!(stopped["supervising"], false);
    assert_eq!(stopped["supervisionLevel"], "off");
    assert_eq!(stopped["manualStopped"], true);
    let rev_stop = stopped["sessionRevision"].as_u64().ok_or(Error::Invalid)?;
    let auth_stop = stopped["authGeneration"].as_u64().ok_or(Error::Invalid)?;

    let after_stop = call_ok(&f.service, "companion:supervise:start", &auto_l1);
    assert_eq!(after_stop["supervising"], false);
    assert_eq!(after_stop["supervisionLevel"], "off");
    assert_eq!(after_stop["manualStopped"], true);
    assert_eq!(after_stop["sessionRevision"], rev_stop);
    assert_eq!(after_stop["authGeneration"], auth_stop);

    // (d) Re-arm L2 explicitly, flip global l2 true->false->true (downgrading L2->L1), then {level:"l1", auto:true} stays L1 and never resurrects L2.
    let l2_again = call_ok(&f.service, "companion:supervise:start", &start_l2);
    assert_eq!(l2_again["supervisionLevel"], "l2");
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":false,"maxRounds":3}}}),
    );
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({"config":{"supervision":{"l2AutoSendExperimental":true,"maxRounds":3}}}),
    );
    let after_downgrade = call_ok(&f.service, "companion:supervise:start", &auto_l1);
    assert_eq!(after_downgrade["supervising"], true);
    assert_eq!(after_downgrade["supervisionLevel"], "l1");
    assert_eq!(after_downgrade["manualStopped"], false);

    let draft = render_execution_draft(ExecutionIntent::RecheckPublicAcceptance);
    let mut claim = p;
    claim["op"] = json!("claimL2Attempt");
    claim["baseRevision"] = after_downgrade["sessionRevision"].clone();
    claim["authGeneration"] = after_downgrade["authGeneration"].clone();
    claim["sourceSequence"] = json!(1);
    claim["attemptId"] = json!("r4-patch-no-resurrect");
    claim["draftDigest"] = json!(t3_core::sha256_hex(draft.as_bytes()));
    assert_eq!(
        f.service.dispatch("companion:session:apply", &claim)["code"],
        "INVALID_PARAMS",
        "auto rearm after global l2 flip must keep L1 and reject claimL2Attempt"
    );
    Ok(())
}
