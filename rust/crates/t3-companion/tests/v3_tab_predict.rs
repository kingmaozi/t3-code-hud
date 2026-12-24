use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use t3_companion::{
    config::Settings,
    runner::{CompanionRunner, Output, Usage},
    server::Service,
    *,
};

struct RecordedCall {
    effort: String,
    timeout_secs: u64,
    model_id: String,
    prompt: String,
    schema: Option<Value>,
}

struct Gate {
    entered: Mutex<bool>,
    entered_cv: Condvar,
    released: Mutex<bool>,
    released_cv: Condvar,
    saw_cancel: AtomicBool,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: Mutex::new(false),
            entered_cv: Condvar::new(),
            released: Mutex::new(false),
            released_cv: Condvar::new(),
            saw_cancel: AtomicBool::new(false),
        })
    }

    fn wait_entered(&self, timeout: Duration) -> bool {
        let Ok(mut guard) = self.entered.lock() else {
            return false;
        };
        let deadline = Instant::now() + timeout;
        while !*guard {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            match self.entered_cv.wait_timeout(guard, remaining) {
                Ok((next, _)) => guard = next,
                Err(_) => return false,
            }
        }
        true
    }

    fn release(&self) {
        if let Ok(mut guard) = self.released.lock() {
            *guard = true;
            self.released_cv.notify_all();
        }
    }

    fn block_until_released_or_cancelled(&self, cancel: &AtomicBool, timeout: Duration) {
        if let Ok(mut guard) = self.entered.lock() {
            *guard = true;
            self.entered_cv.notify_all();
        }
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.load(Ordering::Acquire) {
                self.saw_cancel.store(true, Ordering::Release);
                return;
            }
            if let Ok(guard) = self.released.lock() {
                if *guard {
                    return;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return;
                }
                let step = remaining.min(Duration::from_millis(10));
                if self.released_cv.wait_timeout(guard, step).is_err() {
                    return;
                }
            } else {
                return;
            }
        }
    }
}

#[derive(Default)]
struct FastTabMockRunner {
    calls: Mutex<Vec<RecordedCall>>,
    tab_reply: Mutex<Option<Value>>,
    analyze_reply: Mutex<Option<Value>>,
    gate: Mutex<Option<Arc<Gate>>>,
    schema_calls: AtomicUsize,
}

impl FastTabMockRunner {
    fn set_tab_reply(&self, value: Value) -> Result<()> {
        *self.tab_reply.lock().map_err(|_| Error::Unavailable)? = Some(value);
        Ok(())
    }

    fn set_analyze_reply(&self, value: Value) -> Result<()> {
        *self.analyze_reply.lock().map_err(|_| Error::Unavailable)? = Some(value);
        Ok(())
    }

    fn set_gate(&self, gate: Option<Arc<Gate>>) -> Result<()> {
        *self.gate.lock().map_err(|_| Error::Unavailable)? = gate;
        Ok(())
    }

    fn call_count(&self) -> Result<usize> {
        Ok(self.calls.lock().map_err(|_| Error::Unavailable)?.len())
    }
}

impl CompanionRunner for FastTabMockRunner {
    fn run(&self, settings: &Settings, prompt: &str, cancel: &AtomicBool) -> Result<Output> {
        {
            let mut calls = self.calls.lock().map_err(|_| Error::Unavailable)?;
            calls.push(RecordedCall {
                effort: settings.effort.clone(),
                timeout_secs: settings.timeout_secs,
                model_id: settings.model_id.clone(),
                prompt: prompt.to_owned(),
                schema: None,
            });
        }
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        let reply = self
            .analyze_reply
            .lock()
            .map_err(|_| Error::Unavailable)?
            .clone()
            .unwrap_or_else(|| {
                json!({
                    "type": "Final",
                    "schema_version": 3,
                    "verdict": "complete",
                    "text": "主会话已完成当前改动。",
                    "refs": []
                })
            });
        Ok(Output {
            text: reply.to_string(),
            usage: Usage::default(),
        })
    }

    fn run_with_schema(
        &self,
        settings: &Settings,
        prompt: &str,
        schema: &Value,
        cancel: &AtomicBool,
    ) -> Result<Output> {
        self.schema_calls.fetch_add(1, Ordering::AcqRel);
        {
            let mut calls = self.calls.lock().map_err(|_| Error::Unavailable)?;
            calls.push(RecordedCall {
                effort: settings.effort.clone(),
                timeout_secs: settings.timeout_secs,
                model_id: settings.model_id.clone(),
                prompt: prompt.to_owned(),
                schema: Some(schema.clone()),
            });
        }
        let active_gate = self.gate.lock().map_err(|_| Error::Unavailable)?.clone();
        if let Some(gate) = active_gate {
            gate.block_until_released_or_cancelled(cancel, Duration::from_secs(5));
        }
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        let reply = self
            .tab_reply
            .lock()
            .map_err(|_| Error::Unavailable)?
            .clone()
            .unwrap_or_else(|| {
                json!({
                    "suggested_reply": "请把新增的极速预测接口跑完单元和集成测试，确认切会话不中断且返回结构完全对齐后再汇报结果。"
                })
            });
        Ok(Output {
            text: reply.to_string(),
            usage: Usage::default(),
        })
    }
}

struct Fixture {
    root: PathBuf,
    service: Arc<Service>,
    runner: Arc<FastTabMockRunner>,
}

impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_nanos();
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("v3-tab-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(root.join("project"))?;
        let runner = Arc::new(FastTabMockRunner::default());
        let service = Arc::new(Service::new(&root, runner.clone())?);
        Ok(Self {
            root,
            service,
            runner,
        })
    }

    fn local_params(&self) -> Value {
        json!({
            "environmentId": "local",
            "projectId": "proj-tab",
            "worktreeId": "wt-tab",
            "threadId": "thread-tab",
            "projectRoot": self.root.join("project"),
            "statePath": self.root.join("projection.sqlite"),
            "protocolVersion": 3
        })
    }

    fn remote_params(&self) -> Value {
        json!({
            "environmentId": "remote",
            "projectId": "proj-tab",
            "worktreeId": "wt-tab",
            "threadId": "thread-tab",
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
            "INSERT OR IGNORE INTO orchestration_v2_projection_threads VALUES('thread-tab','proj-tab')",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_events VALUES('thread','thread-tab',?)",
            [seq],
        )?;
        for (id, role, text, ts) in messages {
            db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES('thread-tab',?,?,?,?)",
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

fn call_ok(service: &Service, action: &str, payload: &Value) -> Value {
    let out = service.dispatch(action, payload);
    assert_eq!(out["ok"], true, "{action} failed: {out}");
    out
}

#[test]
fn fast_path_uses_minimal_effort_custom_schema_no_supervising_and_persists() -> Result<()> {
    let f = Fixture::new("fast-path")?;
    f.init_projection(
        1,
        &[
            (
                "m1",
                "user",
                "帮我把订单导出补上时间筛选并验证边界情况",
                1000,
            ),
            (
                "m2",
                "assistant",
                "已经补好时间范围筛选并跑通了基础导出校验。",
                2000,
            ),
        ],
    )?;
    let p = f.local_params();

    // Supervising is off by default (and even manualStopped=true must not block tab:predict).
    call_ok(&f.service, "companion:supervise:stop", &p);
    let st_before = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(st_before["supervising"], false);
    assert_eq!(st_before["manualStopped"], true);
    assert_eq!(st_before["analyzedThrough"], 0);

    let suggestion = "请顺手补测跨月和空区间导出场景，确认不会漏单或报错后直接给我最终验收结论。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": suggestion }))?;

    let out = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(out["cached"], false);
    assert_eq!(
        out["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );
    assert!(out.get("executionDraft").is_none());

    // Verify fast-track runner settings & minimal backward-compatible schema.
    assert_eq!(f.runner.schema_calls.load(Ordering::Acquire), 1);
    {
        let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.effort, "minimal");
        assert!(call.timeout_secs <= 38);
        assert_eq!(call.model_id, "muse-ember-1.1");
        let schema = call.schema.as_ref().ok_or(Error::Invalid)?;
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["suggested_reply", "directions"]));
        assert_eq!(
            schema["properties"]["suggested_reply"],
            json!({"anyOf": [{"type": "string"}, {"type": "null"}]})
        );
        assert_eq!(schema["properties"]["directions"]["type"], "array");
        assert!(schema["properties"]["directions"].get("maxItems").is_none());
        assert!(call.prompt.contains("订单导出"));
    }

    // Persisted in SQLite, readable at 0ms by thread:state and after Service reopen,
    // without touching analyzedThrough or observations.
    let st_after = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_after["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );
    assert_eq!(st_after["analyzedThrough"], 0);
    assert_eq!(st_after["observations"].as_array().map(Vec::len), Some(0));

    let reopened = Service::new(&f.root, f.runner.clone())?;
    let st_reopened = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(
        st_reopened["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );

    // Remote without projection returns COMPANION_UNAVAILABLE.
    let remote = f.remote_params();
    let remote_err = f.service.dispatch("companion:tab:predict", &remote);
    assert_eq!(remote_err["ok"], false);
    assert_eq!(remote_err["code"], "COMPANION_UNAVAILABLE");

    // Second same-sequence call hits SQLite cache with 0 LLM calls.
    let cached = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(cached["cached"], true);
    assert_eq!(
        cached["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );
    assert_eq!(f.runner.call_count()?, 1);
    Ok(())
}

#[test]
fn concurrent_same_sequence_single_flight_returns_pending_and_invokes_model_once() -> Result<()> {
    let f = Fixture::new("single-flight")?;
    f.init_projection(1, &[("m1", "user", "帮我梳理今天的发布检查项", 1000)])?;
    let p = f.local_params();

    let gate = Gate::new();
    f.runner.set_gate(Some(gate.clone()))?;
    let suggestion = "请把高风险改动逐条核对一遍并给出能否直接发版的明确判断。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": suggestion }))?;

    let svc1 = f.service.clone();
    let p1 = p.clone();
    let handle = thread::spawn(move || svc1.dispatch("companion:tab:predict", &p1));

    assert!(
        gate.wait_entered(Duration::from_secs(3)),
        "first predict_tab did not reach runner"
    );

    // Concurrent second request at the same sequence must deduplicate with pending=true.
    let second = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(second["pending"], true);
    assert_eq!(second["tabSuggestion"], Value::Null);
    assert_eq!(f.runner.call_count()?, 1);

    gate.release();
    let first = handle.join().map_err(|_| Error::Unavailable)?;
    assert_eq!(first["ok"], true, "first call failed: {first}");
    assert_eq!(first["cached"], false);
    assert_eq!(
        first["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );
    assert_eq!(f.runner.call_count()?, 1);

    // Follow-up request hits persisted cache with 0 additional LLM calls.
    let third = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(third["cached"], true);
    assert_eq!(
        third["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );
    assert_eq!(f.runner.call_count()?, 1);
    Ok(())
}

#[test]
fn cancel_and_supervise_stop_do_not_abort_inflight_tab_predict() -> Result<()> {
    let f = Fixture::new("no-cancel-on-switch")?;
    f.init_projection(1, &[("m1", "user", "把账单导出速度优化一下", 1000)])?;
    let p = f.local_params();

    call_ok(&f.service, "companion:supervise:start", &p);

    let gate = Gate::new();
    f.runner.set_gate(Some(gate.clone()))?;
    let suggestion = "请顺手对比优化前后的导出耗时并确认结果字段完全一致，再给我简要结论。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": suggestion }))?;

    let svc = f.service.clone();
    let p_bg = p.clone();
    let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));

    assert!(gate.wait_entered(Duration::from_secs(3)));

    // Simulate switching threads: both companion:cancel and companion:supervise:stop run.
    let cancelled = call_ok(&f.service, "companion:cancel", &p);
    assert_eq!(cancelled["cancelled"], true);
    let stopped = call_ok(&f.service, "companion:supervise:stop", &p);
    assert_eq!(stopped["supervising"], false);

    assert!(
        !gate.saw_cancel.load(Ordering::Acquire),
        "cancel/supervise:stop must never cancel inflight tab:predict"
    );

    gate.release();
    let res = handle.join().map_err(|_| Error::Unavailable)?;
    assert_eq!(res["ok"], true, "tab:predict should succeed: {res}");
    assert_eq!(res["cached"], false);
    assert_eq!(
        res["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );

    // Returning to the thread recovers the persisted suggestion at 0ms via thread:state.
    let st = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion, "directions": []})
    );
    Ok(())
}

#[test]
fn safety_events_cancel_or_block_tab_predict() -> Result<()> {
    // 1) chat:clear cancels inflight tab:predict and prevents persistence.
    {
        let f = Fixture::new("cancel-chat-clear")?;
        f.init_projection(1, &[("m1", "user", "检查当前库存扣减逻辑", 1000)])?;
        let p = f.local_params();
        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        call_ok(&f.service, "companion:chat:clear", &p);
        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true);
        assert_eq!(res["stale"], true);
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert!(gate.saw_cancel.load(Ordering::Acquire));
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            Value::Null
        );
    }

    // 2) dismissTabSuggestion cancels inflight tab:predict and prevents resurrection.
    {
        let f = Fixture::new("cancel-dismiss")?;
        f.init_projection(1, &[("m1", "user", "核对对账单定时任务", 1000)])?;
        let p = f.local_params();
        let st0 = call_ok(&f.service, "companion:thread:state", &p);
        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        let mut dismiss = p.clone();
        dismiss["op"] = json!("dismissTabSuggestion");
        dismiss["baseRevision"] = st0["sessionRevision"].clone();
        call_ok(&f.service, "companion:session:apply", &dismiss);

        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true);
        assert_eq!(res["stale"], true);
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert!(gate.saw_cancel.load(Ordering::Acquire));
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            Value::Null
        );
    }

    // 3) muted thread skips with 0 LLM, and muting mid-flight cancels without persisting.
    {
        let f = Fixture::new("muted")?;
        f.init_projection(1, &[("m1", "user", "整理发布清单", 1000)])?;
        let p = f.local_params();
        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        call_ok(
            &f.service,
            "companion:config:set",
            &json!({"config": {"mutedThreads": ["thread-tab"]}}),
        );
        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true);
        assert_eq!(res["stale"], true);
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert!(gate.saw_cancel.load(Ordering::Acquire));

        f.runner.set_gate(None)?;
        let before_calls = f.runner.call_count()?;
        let skipped = call_ok(&f.service, "companion:tab:predict", &p);
        assert_eq!(skipped["skipped"], "muted");
        assert_eq!(skipped["tabSuggestion"], Value::Null);
        assert_eq!(f.runner.call_count()?, before_calls);
    }

    // 4) blocked_count > 0 returns REDACTION_BLOCKED with 0 LLM; redaction Block on reply drops suggestion;
    //    running / waiting_user skip with 0 LLM.
    {
        let f = Fixture::new("blocked-and-states")?;
        f.init_projection(1, &[("m1", "user", "核对会员积分规则", 1000)])?;
        let p = f.local_params();

        // running -> skipped: running (0 LLM)
        let proj_db = rusqlite::Connection::open(f.root.join("projection.sqlite"))?;
        proj_db.execute(
            "INSERT INTO orchestration_v2_projection_runs VALUES('thread-tab','running')",
            [],
        )?;
        let running = call_ok(&f.service, "companion:tab:predict", &p);
        assert_eq!(running["skipped"], "running");
        assert_eq!(running["tabSuggestion"], Value::Null);
        assert_eq!(f.runner.call_count()?, 0);

        // waiting_user -> skipped: waiting_user (0 LLM)
        proj_db.execute("DELETE FROM orchestration_v2_projection_runs", [])?;
        proj_db.execute(
            "INSERT INTO orchestration_v2_projection_runtime_requests VALUES('thread-tab','pending')",
            [],
        )?;
        let waiting = call_ok(&f.service, "companion:tab:predict", &p);
        assert_eq!(waiting["skipped"], "waiting_user");
        assert_eq!(waiting["tabSuggestion"], Value::Null);
        assert_eq!(f.runner.call_count()?, 0);
        proj_db.execute(
            "DELETE FROM orchestration_v2_projection_runtime_requests",
            [],
        )?;
        drop(proj_db);

        // Redaction Block on model output -> returns tabSuggestion: null and does NOT persist.
        call_ok(
            &f.service,
            "companion:config:set",
            &json!({
                "config": {
                    "redaction": {
                        "customRules": [Rule::Regex {
                            pattern: "TOPSECRET_999".into(),
                            action: Action::Block,
                        }]
                    }
                }
            }),
        );
        f.runner.set_tab_reply(json!({
            "suggested_reply": "请把 TOPSECRET_999 同步写入下一次核对清单里。"
        }))?;
        let blocked_out = call_ok(&f.service, "companion:tab:predict", &p);
        assert_eq!(blocked_out["tabSuggestion"], Value::Null);
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            Value::Null
        );

        // Projection containing a blocked message sets blocked_count > 0 => REDACTION_BLOCKED (0 LLM).
        let calls_before = f.runner.call_count()?;
        f.init_projection(
            2,
            &[("m2", "user", "包含敏感词 TOPSECRET_999 的消息", 2000)],
        )?;
        let blocked_sync = f.service.dispatch("companion:tab:predict", &p);
        assert_eq!(blocked_sync["ok"], false);
        assert_eq!(blocked_sync["code"], "REDACTION_BLOCKED");
        assert_eq!(f.runner.call_count()?, calls_before);
    }

    // 5) Newer sequence arriving mid-flight cancels the older tab:predict without writing stale data.
    {
        let f = Fixture::new("newer-seq-cancels")?;
        f.init_projection(1, &[("m1", "user", "第一轮任务完成", 1000)])?;
        let p = f.local_params();
        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        f.init_projection(2, &[("m2", "user", "第二轮新任务到来", 2000)])?;
        call_ok(&f.service, "companion:thread:state", &p);

        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true);
        assert_eq!(res["stale"], true);
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert!(gate.saw_cancel.load(Ordering::Acquire));
    }

    Ok(())
}

#[test]
fn director_null_reply_preserves_fast_tab_cache_while_waiting_user_clears_it() -> Result<()> {
    let f = Fixture::new("director-preserve")?;
    f.init_projection(
        1,
        &[
            ("m1", "user", "把对账脚本跑完并确认没有差异", 1000),
            ("m2", "assistant", "对账脚本已经跑通，全部账目一致。", 2000),
        ],
    )?;
    let p = f.local_params();

    let fast_suggestion =
        "既然账目全部一致，请顺手把异常重试场景再验证一遍并确认不会产生重复记录。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": fast_suggestion }))?;

    let fast = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(
        fast["tabSuggestion"],
        json!({"sequence": 1, "text": fast_suggestion, "directions": []})
    );

    // Enable L1 supervision and run slow-track director returning complete + suggested_reply: null.
    call_ok(&f.service, "companion:supervise:start", &p);
    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "decision_kind": "ready_to_close",
        "text": "主会话已完成对账核验。",
        "suggested_reply": null,
        "refs": ["m1"]
    }))?;
    let mut director_req = p.clone();
    director_req["automatic"] = json!(true);
    director_req["mode"] = json!("director");
    director_req["text"] = json!("");
    call_ok(&f.service, "companion:analyze", &director_req);

    // Fast-track tabSuggestion MUST be preserved (Keep)!
    let st_after_complete = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_after_complete["tabSuggestion"],
        json!({"sequence": 1, "text": fast_suggestion, "directions": []}),
        "director complete with suggested_reply=null must NOT wipe fast tabSuggestion"
    );

    // When director returns verdict=waiting_user => MUST clear tabSuggestion!
    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "waiting_user",
        "decision_kind": "ask_decision",
        "text": "主会话正在等待老板二选一拍板。",
        "suggested_reply": null,
        "refs": ["m1"]
    }))?;
    call_ok(&f.service, "companion:analyze", &director_req);
    assert_eq!(
        call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
        Value::Null,
        "director waiting_user must clear persisted tabSuggestion"
    );

    // Re-seed via fast tab:predict, then verify director insufficient_evidence also clears it.
    let reseeded = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(
        reseeded["tabSuggestion"],
        json!({"sequence": 1, "text": fast_suggestion, "directions": []})
    );
    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "insufficient_evidence",
        "decision_kind": "verify_risk",
        "text": "当前证据不足以确认结论。",
        "suggested_reply": null,
        "refs": ["m1"]
    }))?;
    call_ok(&f.service, "companion:analyze", &director_req);
    assert_eq!(
        call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
        Value::Null,
        "director insufficient_evidence must clear persisted tabSuggestion"
    );
    Ok(())
}

fn find_companion_sqlite(hub_root: &std::path::Path) -> Result<PathBuf> {
    let companion_dir = hub_root.join("companion");
    for entry in fs::read_dir(&companion_dir)? {
        let candidate = entry?.path().join("companion.sqlite");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(Error::Unavailable)
}

#[test]
fn p1_1_forgotten_rules_filter_all_prompt_evidence_sources() -> Result<()> {
    let f = Fixture::new("p1-1-forgotten-all")?;
    f.init_projection(
        1,
        &[
            (
                "m1",
                "user",
                "锁定要求：保留 LOCKED_FORGET_TOKEN 兼容层",
                1000,
            ),
            (
                "m2",
                "user",
                "锁定要求：必须保留 KEEP_LOCKED_SAFE 逻辑",
                1500,
            ),
            (
                "m3",
                "user",
                "严禁删除 KEEP_PROHIB_SAFE 备份文件，并继续检查发布清单",
                2000,
            ),
            (
                "m4",
                "assistant",
                "已完成当前模块调整，准备进行下一步校验。",
                2500,
            ),
        ],
    )?;
    let p = f.local_params();

    // 1) Sync and lock two user constraints (one to forget, one to keep).
    let st0 = call_ok(&f.service, "companion:thread:state", &p);
    let mut lock1 = p.clone();
    lock1["op"] = json!("addLockedConstraint");
    lock1["messageId"] = json!("m1");
    lock1["baseRevision"] = st0["sessionRevision"].clone();
    let st1 = call_ok(&f.service, "companion:session:apply", &lock1);

    let mut lock2 = p.clone();
    lock2["op"] = json!("addLockedConstraint");
    lock2["messageId"] = json!("m2");
    lock2["baseRevision"] = st1["sessionRevision"].clone();
    call_ok(&f.service, "companion:session:apply", &lock2);

    // 2) Add strategy items (one redline with forgotten token, one goal to keep).
    let strat0 = call_ok(&f.service, "companion:strategy:get", &p);
    let mut strat_add1 = p.clone();
    strat_add1["op"] = json!("add");
    strat_add1["baseRevision"] = strat0["revision"].clone();
    strat_add1["item"] = json!({
        "kind": "redline",
        "text": "禁止触碰 STRATEGY_FORGET_TOKEN 渠道",
        "source": "manual"
    });
    let strat1 = call_ok(&f.service, "companion:strategy:apply", &strat_add1);

    let mut strat_add2 = p.clone();
    strat_add2["op"] = json!("add");
    strat_add2["baseRevision"] = strat1["revision"].clone();
    strat_add2["item"] = json!({
        "kind": "goal",
        "text": "保留 KEEP_STRATEGY_SAFE 发布目标",
        "source": "manual"
    });
    call_ok(&f.service, "companion:strategy:apply", &strat_add2);

    // 3) Populate all 5 workingState fields via manual analyze working_delta.
    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "已整理工作状态。",
        "refs": ["m3"],
        "working_delta": {
            "goal": "推进 WORK_GOAL_FORGET_TOKEN 阶段目标",
            "decisions": "已拍板 WORK_DEC_FORGET_TOKEN 方案",
            "constraints": "必须满足 WORK_CON_FORGET_TOKEN 约束",
            "openQuestion": "待确认 WORK_OPEN_FORGET_TOKEN 问题",
            "nextStep": "下一步执行 WORK_NEXT_FORGET_TOKEN 检查"
        }
    }))?;
    let mut manual_req = p.clone();
    manual_req["automatic"] = json!(false);
    manual_req["mode"] = json!("ask");
    manual_req["text"] = json!("记录工作态");
    call_ok(&f.service, "companion:analyze", &manual_req);

    // 4) Seed prohibitions in SQLite: one active prohibition with forgotten token (linked to m3
    //    so forgetting PROHIB_FORGET_TOKEN does not cascade-delete m3) and one kept prohibition.
    let scope = ScopeKey::new("local", "proj-tab", "wt-tab", "thread-tab")?;
    let sqlite_path = find_companion_sqlite(&f.root)?;
    {
        let mut store = Store::open(&sqlite_path, Config::default())?;
        let m3 = store.message(&scope, "m3")?.ok_or(Error::Unavailable)?;
        let keep_claim = Claim::anchor(
            &scope,
            &m3,
            "prohib-keep",
            Kind::Prohibition,
            Polarity::Forbid,
            "严禁删除 KEEP_PROHIB_SAFE 备份文件",
        )?;
        let rev = store.revision(&scope)?;
        store.append_ledger_delta_cas(&scope, rev, &[keep_claim])?;
    }
    {
        let conn = rusqlite::Connection::open(&sqlite_path)?;
        let forget_claim = Claim {
            id: "prohib-forget".into(),
            scope_key: scope.clone(),
            kind: Kind::Prohibition,
            polarity: Polarity::Forbid,
            text: "绝对禁止改动 PROHIB_FORGET_TOKEN 结算表".into(),
            source_message_id: "m3".into(),
            source_version: 0,
            source_span: (0, 0),
            source_hash: String::new(),
            actor: Actor::Human,
            status: ClaimStatus::Confirmed,
            supersedes_id: None,
            expires_at_ms: None,
            evidence_ids: vec![],
            revision: 99,
        };
        conn.execute(
            "INSERT INTO claims(scope_key,id,source_message_id,revision,status,claim_json) VALUES(?1,?2,?3,?4,?5,?6)",
            rusqlite::params![
                scope.canonical()?,
                forget_claim.id,
                forget_claim.source_message_id,
                forget_claim.revision,
                "confirmed",
                serde_json::to_string(&forget_claim)?,
            ],
        )?;
    }

    // 5) Forget all target tokens across prohibitions, lockedConstraints, strategyItems, workingState.
    for term in [
        "PROHIB_FORGET_TOKEN",
        "LOCKED_FORGET_TOKEN",
        "STRATEGY_FORGET_TOKEN",
        "WORK_GOAL_FORGET_TOKEN",
        "WORK_DEC_FORGET_TOKEN",
        "WORK_CON_FORGET_TOKEN",
        "WORK_OPEN_FORGET_TOKEN",
        "WORK_NEXT_FORGET_TOKEN",
    ] {
        let mut forget = p.clone();
        forget["term"] = json!(term);
        call_ok(&f.service, "companion:ledger:forget", &forget);
    }

    // 6) Invoke tab:predict and inspect the exact prompt sent to the runner.
    let out = call_ok(&f.service, "companion:tab:predict", &p);
    assert!(out["tabSuggestion"].is_object());

    let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
    let tab_call = calls
        .iter()
        .rev()
        .find(|c| c.schema.is_some())
        .ok_or(Error::Unavailable)?;

    for leaked in [
        "PROHIB_FORGET_TOKEN",
        "LOCKED_FORGET_TOKEN",
        "STRATEGY_FORGET_TOKEN",
        "WORK_GOAL_FORGET_TOKEN",
        "WORK_DEC_FORGET_TOKEN",
        "WORK_CON_FORGET_TOKEN",
        "WORK_OPEN_FORGET_TOKEN",
        "WORK_NEXT_FORGET_TOKEN",
    ] {
        assert!(
            !tab_call.prompt.contains(leaked),
            "forgotten token {leaked} leaked into tab prompt: {}",
            tab_call.prompt
        );
    }
    // Non-forgotten items from each category must remain intact.
    assert!(tab_call.prompt.contains("KEEP_PROHIB_SAFE"));
    assert!(tab_call.prompt.contains("KEEP_LOCKED_SAFE"));
    assert!(tab_call.prompt.contains("KEEP_STRATEGY_SAFE"));
    Ok(())
}

#[test]
fn p1_2_config_set_mute_and_block_during_sync_lock_stop_runner_and_persist() -> Result<()> {
    // Subcase A: Concurrent mute via config:set while predict_tab is blocked on SQLite BEGIN IMMEDIATE.
    {
        let f = Fixture::new("p1-2-mute-sync-race")?;
        f.init_projection(1, &[("m1", "user", "初始化上下文", 1000)])?;
        let p = f.local_params();
        call_ok(&f.service, "companion:thread:state", &p);

        f.init_projection(2, &[("m2", "user", "继续检查账单同步状态", 2000)])?;
        let sqlite_path = find_companion_sqlite(&f.root)?;
        let blocker = rusqlite::Connection::open(&sqlite_path)?;
        blocker.execute_batch("BEGIN IMMEDIATE;")?;

        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));

        // Let predict_tab clone old cfg, drop self.config, acquire queue.state, and block in sync_local.
        thread::sleep(Duration::from_millis(120));

        // Mute the thread while tab_inflight is NOT registered yet.
        call_ok(
            &f.service,
            "companion:config:set",
            &json!({"config": {"mutedThreads": ["thread-tab"]}}),
        );

        blocker.execute_batch("ROLLBACK;")?;
        drop(blocker);

        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true, "predict_tab failed: {res}");
        assert_eq!(res["stale"], true, "expected stale=true, got: {res}");
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert_eq!(
            f.runner.call_count()?,
            0,
            "runner must NOT be invoked after concurrent mute"
        );
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            Value::Null
        );
    }

    // Subcase B: Concurrent Block redaction rule via config:set while predict_tab is blocked in sync_local.
    {
        let f = Fixture::new("p1-2-block-sync-race")?;
        f.init_projection(1, &[("m1", "user", "初始化上下文", 1000)])?;
        let p = f.local_params();
        call_ok(&f.service, "companion:thread:state", &p);

        f.init_projection(
            2,
            &[("m2", "user", "请核对 SECRET_RACE_999 客户账单", 2000)],
        )?;
        let sqlite_path = find_companion_sqlite(&f.root)?;
        let blocker = rusqlite::Connection::open(&sqlite_path)?;
        blocker.execute_batch("BEGIN IMMEDIATE;")?;

        let svc1 = f.service.clone();
        let p_bg = p.clone();
        let predict_handle = thread::spawn(move || svc1.dispatch("companion:tab:predict", &p_bg));

        thread::sleep(Duration::from_millis(120));

        // config:set with policy=true saves config.json, bumps tab_policy_epoch, cancels tab, then waits on q.state.
        let svc2 = f.service.clone();
        let cfg_handle = thread::spawn(move || {
            svc2.dispatch(
                "companion:config:set",
                &json!({
                    "config": {
                        "redaction": {
                            "customRules": [Rule::Regex {
                                pattern: "SECRET_RACE_999".into(),
                                action: Action::Block,
                            }]
                        }
                    }
                }),
            )
        });

        let config_path = f.root.join("companion").join("config.json");
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(content) = fs::read_to_string(&config_path)
                && content.contains("SECRET_RACE_999")
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        // Allow config:set to finish bumping tab_policy_epoch and calling cancel_tab.
        thread::sleep(Duration::from_millis(30));

        blocker.execute_batch("ROLLBACK;")?;
        drop(blocker);

        let pred_res = predict_handle.join().map_err(|_| Error::Unavailable)?;
        let cfg_res = cfg_handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(cfg_res["ok"], true, "config:set failed: {cfg_res}");
        assert_eq!(pred_res["ok"], true, "predict_tab failed: {pred_res}");
        assert_eq!(
            pred_res["stale"], true,
            "expected stale=true after concurrent Block rule, got: {pred_res}"
        );
        assert_eq!(pred_res["tabSuggestion"], Value::Null);
        assert_eq!(
            f.runner.call_count()?,
            0,
            "runner must NOT be invoked with stale redaction policy"
        );
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            Value::Null
        );
    }

    // Subcase C: Cached suggestion exists at seq=1, predict_tab pauses in sync_local while
    // config:set adds a Block rule matching the cached text -> must NOT serve stale cache.
    {
        let f = Fixture::new("p1-2-cache-hit-block-race")?;
        f.init_projection(1, &[("m1", "user", "检查当前任务收尾", 1000)])?;
        let p = f.local_params();
        f.runner.set_tab_reply(json!({
            "suggested_reply": "请顺手检查 SECRET_CACHE_777 导出项是否已经核验完毕并汇报结论。"
        }))?;
        let seeded = call_ok(&f.service, "companion:tab:predict", &p);
        assert_eq!(seeded["cached"], false);
        assert_eq!(f.runner.call_count()?, 1);

        let sqlite_path = find_companion_sqlite(&f.root)?;
        let blocker = rusqlite::Connection::open(&sqlite_path)?;
        blocker.execute_batch(
            "UPDATE sync_cursors SET pending_finalize='[\"m1\"]'; BEGIN IMMEDIATE;",
        )?;

        let svc1 = f.service.clone();
        let predict_handle = thread::spawn(move || svc1.dispatch("companion:tab:predict", &p));

        thread::sleep(Duration::from_millis(120));

        let svc2 = f.service.clone();
        let cfg_handle = thread::spawn(move || {
            svc2.dispatch(
                "companion:config:set",
                &json!({
                    "config": {
                        "redaction": {
                            "customRules": [Rule::Regex {
                                pattern: "SECRET_CACHE_777".into(),
                                action: Action::Block,
                            }]
                        }
                    }
                }),
            )
        });

        let config_path = f.root.join("companion").join("config.json");
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(content) = fs::read_to_string(&config_path)
                && content.contains("SECRET_CACHE_777")
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(30));

        blocker.execute_batch("ROLLBACK;")?;
        drop(blocker);

        let pred_res = predict_handle.join().map_err(|_| Error::Unavailable)?;
        let cfg_res = cfg_handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(cfg_res["ok"], true, "config:set failed: {cfg_res}");
        assert_eq!(pred_res["ok"], true, "predict_tab failed: {pred_res}");
        assert_eq!(
            pred_res["stale"], true,
            "cached hit under stale policy epoch must return stale=true, got: {pred_res}"
        );
        assert_eq!(pred_res["tabSuggestion"], Value::Null);
        assert_eq!(f.runner.call_count()?, 1);
    }

    Ok(())
}

#[test]
fn p1_6_slow_track_clear_and_set_invalidate_inflight_fast_tab_while_keep_persists() -> Result<()> {
    // 1) Slow-track waiting_user clears & cancels inflight fast-tab.
    for verdict in ["waiting_user", "insufficient_evidence"] {
        let f = Fixture::new(&format!("p1-6-{verdict}"))?;
        f.init_projection(
            1,
            &[
                ("m1", "user", "核对对账结果并给出下一步动作", 1000),
                ("m2", "assistant", "对账完成，发现两个备选方案。", 2000),
            ],
        )?;
        let p = f.local_params();
        call_ok(&f.service, "companion:supervise:start", &p);

        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        f.runner.set_tab_reply(json!({
            "suggested_reply": "迟到的快轨建议，绝不应在慢轨明确清除后重新写回数据库。"
        }))?;

        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        f.runner.set_analyze_reply(json!({
            "type": "Final",
            "schema_version": 3,
            "verdict": verdict,
            "decision_kind": "ask_decision",
            "text": "慢轨裁决清除建议。",
            "suggested_reply": null,
            "refs": ["m1"]
        }))?;
        let mut director_req = p.clone();
        director_req["automatic"] = json!(true);
        director_req["mode"] = json!("director");
        director_req["text"] = json!("");
        call_ok(&f.service, "companion:analyze", &director_req);

        gate.release();
        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true, "{verdict} fast-tab error: {res}");
        assert_eq!(
            res["stale"], true,
            "inflight fast-tab must be invalidated by slow-track {verdict}, got: {res}"
        );
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            Value::Null,
            "tabSuggestion must remain null after slow-track {verdict}"
        );
    }

    // 2) Slow-track ConstraintOverflow clears & cancels inflight fast-tab.
    {
        let f = Fixture::new("p1-6-constraint-overflow")?;
        let lines: Vec<String> = (0..5)
            .map(|idx| format!("硬红线{idx}：{}", "禁止越权写入".repeat(320)))
            .collect();
        let combined = lines.join("\n");
        f.init_projection(
            1,
            &[
                ("m1", "user", &combined, 1000),
                ("m2", "assistant", "已确认全部硬红线并准备继续。", 2000),
            ],
        )?;
        let p = f.local_params();
        call_ok(&f.service, "companion:thread:state", &p);

        let scope = ScopeKey::new("local", "proj-tab", "wt-tab", "thread-tab")?;
        let sqlite_path = find_companion_sqlite(&f.root)?;
        {
            let mut store = Store::open(&sqlite_path, Config::default())?;
            let m1 = store.message(&scope, "m1")?.ok_or(Error::Unavailable)?;
            let mut claims = Vec::new();
            for (idx, line) in lines.iter().enumerate() {
                claims.push(Claim::anchor(
                    &scope,
                    &m1,
                    &format!("overflow-prohib-{idx}"),
                    Kind::Prohibition,
                    Polarity::Forbid,
                    line,
                )?);
            }
            let rev = store.revision(&scope)?;
            store.append_ledger_delta_cas(&scope, rev, &claims)?;
        }

        call_ok(&f.service, "companion:supervise:start", &p);
        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        f.runner.set_tab_reply(json!({
            "suggested_reply": "迟到的快轨建议，不应在约束溢出清理后复活落盘。"
        }))?;

        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        let mut director_req = p.clone();
        director_req["automatic"] = json!(true);
        director_req["mode"] = json!("director");
        director_req["text"] = json!("");
        call_ok(&f.service, "companion:analyze", &director_req);

        gate.release();
        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true);
        assert_eq!(
            res["stale"], true,
            "inflight fast-tab must be invalidated on ConstraintOverflow, got: {res}"
        );
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            Value::Null
        );
    }

    // 3) Slow-track explicit Set invalidates inflight fast-tab so slow-track text is not overwritten.
    {
        let f = Fixture::new("p1-6-slow-set")?;
        f.init_projection(
            1,
            &[
                ("m1", "user", "完成结算改造后检查回归结果", 1000),
                ("m2", "assistant", "结算改造已完成，等待下一步指令。", 2000),
            ],
        )?;
        let p = f.local_params();
        call_ok(&f.service, "companion:supervise:start", &p);

        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        f.runner.set_tab_reply(json!({
            "suggested_reply": "快轨旧建议，不能覆盖慢轨已经落盘的新建议。"
        }))?;

        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        let slow_suggestion = "慢轨明确给出的新建议，用于覆盖在途快轨并保持最终一致性。";
        f.runner.set_analyze_reply(json!({
            "type": "Final",
            "schema_version": 3,
            "verdict": "complete",
            "decision_kind": "ready_to_close",
            "text": "慢轨给出了明确建议。",
            "suggested_reply": slow_suggestion,
            "refs": ["m1"]
        }))?;
        let mut director_req = p.clone();
        director_req["automatic"] = json!(true);
        director_req["mode"] = json!("director");
        director_req["text"] = json!("");
        call_ok(&f.service, "companion:analyze", &director_req);

        gate.release();
        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true);
        assert_eq!(res["stale"], true);
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            json!({"sequence": 1, "text": slow_suggestion, "directions": []})
        );
    }

    // 4) Slow-track complete + suggested_reply:null (Keep) MUST NOT cancel inflight fast-tab!
    {
        let f = Fixture::new("p1-6-slow-keep")?;
        f.init_projection(
            1,
            &[
                ("m1", "user", "完成导出功能并准备补测边界", 1000),
                ("m2", "assistant", "基础导出功能已经完成并通过校验。", 2000),
            ],
        )?;
        let p = f.local_params();
        call_ok(&f.service, "companion:supervise:start", &p);

        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        let fast_suggestion =
            "慢轨未产出替代建议时，快轨独立推理完成的建议应当正常落盘供一键采用。";
        f.runner
            .set_tab_reply(json!({ "suggested_reply": fast_suggestion }))?;

        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        f.runner.set_analyze_reply(json!({
            "type": "Final",
            "schema_version": 3,
            "verdict": "complete",
            "decision_kind": "ready_to_close",
            "text": "主会话已完成导出改动。",
            "suggested_reply": null,
            "refs": ["m1"]
        }))?;
        let mut director_req = p.clone();
        director_req["automatic"] = json!(true);
        director_req["mode"] = json!("director");
        director_req["text"] = json!("");
        call_ok(&f.service, "companion:analyze", &director_req);

        assert!(
            !gate.saw_cancel.load(Ordering::Acquire),
            "slow-track Keep must NOT cancel inflight fast-tab"
        );
        gate.release();
        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true, "fast-tab should persist on Keep: {res}");
        assert_eq!(res["cached"], false);
        assert_eq!(
            res["tabSuggestion"],
            json!({"sequence": 1, "text": fast_suggestion, "directions": []})
        );
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            json!({"sequence": 1, "text": fast_suggestion, "directions": []})
        );
    }

    Ok(())
}

#[test]
fn p1_6_dual_connection_stale_sequence_upsert_rejected_by_sync_cursors() -> Result<()> {
    // Subcase A: Second Service instance advances sync_cursors.sequence from 1 to 2 while first is in Stage 2.
    {
        let f = Fixture::new("p1-6-dual-conn")?;
        f.init_projection(1, &[("m1", "user", "第一轮任务完成", 1000)])?;
        let p = f.local_params();

        let runner_b = Arc::new(FastTabMockRunner::default());
        let service_b = Arc::new(Service::new(&f.root, runner_b.clone())?);

        let gate_a = Gate::new();
        f.runner.set_gate(Some(gate_a.clone()))?;
        f.runner.set_tab_reply(json!({
            "suggested_reply": "第一轮旧序号迟到建议，绝对不能覆盖第二轮结果。"
        }))?;

        let svc_a = f.service.clone();
        let p_a = p.clone();
        let handle_a = thread::spawn(move || svc_a.dispatch("companion:tab:predict", &p_a));
        assert!(gate_a.wait_entered(Duration::from_secs(3)));

        // Advance projection to seq=2 and run Service B to advance sync_cursors.sequence=2 and persist seq=2 suggestion.
        f.init_projection(2, &[("m2", "user", "第二轮新任务完成", 2000)])?;
        let seq2_suggestion = "第二轮最新序号建议，必须被完整保留而不被旧连接覆盖。";
        runner_b.set_tab_reply(json!({ "suggested_reply": seq2_suggestion }))?;
        let res_b = call_ok(&service_b, "companion:tab:predict", &p);
        assert_eq!(
            res_b["tabSuggestion"],
            json!({"sequence": 2, "text": seq2_suggestion, "directions": []})
        );

        // Release Service A (its in-memory report.sequence is still 1, tab_token is false, generation is 0).
        gate_a.release();
        let res_a = handle_a.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res_a["ok"], true);
        assert_eq!(
            res_a["stale"], true,
            "stale sequence upsert must be rejected by sync_cursors check, got: {res_a}"
        );
        assert_eq!(res_a["tabSuggestion"], Value::Null);

        assert_eq!(
            call_ok(&service_b, "companion:thread:state", &p)["tabSuggestion"],
            json!({"sequence": 2, "text": seq2_suggestion, "directions": []}),
            "seq=2 suggestion must not be overwritten by stale seq=1 connection"
        );
    }

    // Subcase B: Missing sync_cursors row causes upsert_tab_suggestion_checked to return false.
    {
        let f = Fixture::new("p1-6-missing-cursor")?;
        f.init_projection(1, &[("m1", "user", "单轮任务完成", 1000)])?;
        let p = f.local_params();

        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        f.runner.set_tab_reply(json!({
            "suggested_reply": "当 sync_cursors 行缺失时不应写入任何建议。"
        }))?;

        let svc = f.service.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        let sqlite_path = find_companion_sqlite(&f.root)?;
        let conn = rusqlite::Connection::open(&sqlite_path)?;
        conn.execute("DELETE FROM sync_cursors", [])?;
        drop(conn);

        gate.release();
        let res = handle.join().map_err(|_| Error::Unavailable)?;
        assert_eq!(res["ok"], true);
        assert_eq!(
            res["stale"], true,
            "missing sync_cursors row must reject upsert as stale, got: {res}"
        );
        assert_eq!(res["tabSuggestion"], Value::Null);
    }

    Ok(())
}

fn tab_suggestion_rows(f: &Fixture) -> Result<i64> {
    let conn = rusqlite::Connection::open(find_companion_sqlite(&f.root)?)?;
    Ok(conn.query_row(
        "SELECT count(*) FROM companion_observations WHERE kind='tab_suggestion'",
        [],
        |r| r.get(0),
    )?)
}

#[test]
fn p1_2_stage3_write_lock_wait_rejects_concurrent_mute_and_block_policy() -> Result<()> {
    for block_rule in [false, true] {
        let f = Fixture::new(&format!("p1-2-stage3-{block_rule}"))?;
        f.init_projection(1, &[("m1", "user", "初始化上下文", 1000)])?;
        let p = f.local_params();
        call_ok(&f.service, "companion:thread:state", &p);
        let rows_before = tab_suggestion_rows(&f)?;

        let gate = Gate::new();
        f.runner.set_gate(Some(gate.clone()))?;
        f.runner.set_tab_reply(json!({
            "suggested_reply": "请顺手核对 SECRET_STAGE3_555 对账导出项是否已经完成核验并汇报结论。"
        }))?;
        let svc = f.service.clone();
        let p_bg = p.clone();
        let handle = thread::spawn(move || svc.dispatch("companion:tab:predict", &p_bg));
        assert!(gate.wait_entered(Duration::from_secs(3)));

        // Inference done; another connection holds the write lock so Stage 3 blocks in BEGIN IMMEDIATE.
        let blocker = rusqlite::Connection::open(find_companion_sqlite(&f.root)?)?;
        blocker.execute_batch("BEGIN IMMEDIATE;")?;
        gate.release();
        thread::sleep(Duration::from_millis(200));

        let cfg_handle = if block_rule {
            let svc2 = f.service.clone();
            let handle = thread::spawn(move || {
                svc2.dispatch(
                    "companion:config:set",
                    &json!({"config": {"redaction": {"customRules": [Rule::Regex {
                        pattern: "SECRET_STAGE3_555".into(),
                        action: Action::Block,
                    }]}}}),
                )
            });
            let config_path = f.root.join("companion").join("config.json");
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if fs::read_to_string(&config_path).is_ok_and(|c| c.contains("SECRET_STAGE3_555")) {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(30));
            Some(handle)
        } else {
            call_ok(
                &f.service,
                "companion:config:set",
                &json!({"config": {"mutedThreads": ["thread-tab"]}}),
            );
            None
        };

        blocker.execute_batch("ROLLBACK;")?;
        drop(blocker);

        let res = handle.join().map_err(|_| Error::Unavailable)?;
        if let Some(h) = cfg_handle {
            let cfg_res = h.join().map_err(|_| Error::Unavailable)?;
            assert_eq!(cfg_res["ok"], true, "config:set failed: {cfg_res}");
        }
        assert_eq!(res["ok"], true, "predict_tab failed: {res}");
        assert_eq!(
            res["stale"], true,
            "policy change during Stage 3 write-lock wait must be stale (block={block_rule}): {res}"
        );
        assert_eq!(res["tabSuggestion"], Value::Null);
        assert_eq!(
            tab_suggestion_rows(&f)?,
            rows_before,
            "no row may be persisted (block={block_rule})"
        );
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            Value::Null
        );
    }
    Ok(())
}

#[test]
fn tab_prompt_picks_recommended_direction_instead_of_null_on_followup_choices() -> Result<()> {
    let f = Fixture::new("tab-prompt-followup-choices")?;
    f.init_projection(
        2,
        &[
            ("m1", "user", "帮我评估两个池子的方案", 1000),
            (
                "m2",
                "assistant",
                "最稳下一步是先挂纯只读影子盘跑满周期，不动线上实盘。如果你希望，我可以先落地影子盘方案或先查历史收益差距，你看看先看哪一块？",
                2000,
            ),
        ],
    )?;
    f.runner.set_tab_reply(json!({
        "suggested_reply": "按最稳方案推进，先落地纯只读影子盘跑满观测周期，暂不动线上实盘，同时顺便查清历史收益差距原因。"
    }))?;
    let res = call_ok(&f.service, "companion:tab:predict", &f.local_params());
    assert!(res["tabSuggestion"]["text"].as_str().is_some());
    let prompt = f
        .runner
        .calls
        .lock()
        .map_err(|_| Error::Unavailable)?
        .last()
        .map(|c| c.prompt.clone())
        .unwrap_or_default();
    assert!(
        !prompt.contains("仅当主 AI 正在提出开放选择题等待老板拍板"),
        "fast tab prompt must not instruct null on ordinary follow-up choices"
    );
    assert!(
        prompt.contains("不要留 null") && prompt.contains("最稳妥或 AI 推荐"),
        "fast tab prompt should instruct picking the safest/recommended direction: {prompt}"
    );
    Ok(())
}

fn connect_remote_params(thread_id: &str) -> Value {
    json!({
        "environmentId": "env-remote",
        "projectId": "proj-connect",
        "worktreeId": "wt-connect",
        "threadId": thread_id,
        "protocolVersion": 3
    })
}

#[test]
fn remote_connect_prewarm_predicts_without_local_sqlite_and_caches_at_zero_ms() -> Result<()> {
    use t3_companion::server::prewarm;

    let f = Fixture::new("remote-connect-e2e")?;
    f.service.set_userdata_dir(&f.root);
    assert!(!f.root.join("projection.sqlite").exists());
    assert!(!f.root.join("statev2.sqlite").exists());

    let suggestion =
        "请把远端跨设备同步后的边界用例一并补齐验证，确认无回归后直接汇总最终验收结果。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": suggestion }))?;

    let scope_params = connect_remote_params("thread-connect-1");
    let mut report_req = scope_params.clone();
    report_req["projection"] = json!({
        "threadId": "thread-connect-1",
        "sequence": 1,
        "running": false,
        "messages": [
            {
                "messageId": "m1",
                "role": "user",
                "createdAt": 1000,
                "text": "帮我检查跨设备远端会话的同步与回归情况"
            },
            {
                "messageId": "m2",
                "role": "assistant",
                "createdAt": 2000,
                "streaming": false,
                "text": "已完成远端会话状态核对，各项核心同步指标均正常。"
            }
        ]
    });

    let initial = call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &report_req,
    );
    assert_eq!(initial["tabSuggestion"], Value::Null);
    assert_eq!(f.runner.call_count()?, 0);

    let mut inspector = prewarm::Inspector::default();
    let stop = AtomicBool::new(false);
    prewarm::run_once(&f.service, &mut inspector, &stop)?;
    assert_eq!(f.runner.call_count()?, 1);

    let st = call_ok(&f.service, "companion:thread:state", &scope_params);
    assert_eq!(
        st["tabSuggestion"],
        json!({ "sequence": 1, "text": suggestion, "directions": [] })
    );

    // Repeating run_once and reportRemoteProjection at the same sequence must not re-invoke LLM.
    prewarm::run_once(&f.service, &mut inspector, &stop)?;
    let repeat_report = call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &report_req,
    );
    assert_eq!(
        repeat_report["tabSuggestion"],
        json!({ "sequence": 1, "text": suggestion, "directions": [] })
    );
    prewarm::run_once(&f.service, &mut inspector, &stop)?;
    assert_eq!(f.runner.call_count()?, 1);
    Ok(())
}

#[test]
fn remote_connect_dismiss_prevents_same_seq_resurrection_and_predicts_next_seq() -> Result<()> {
    use t3_companion::server::prewarm;

    let f = Fixture::new("remote-connect-dismiss")?;
    f.service.set_userdata_dir(&f.root);
    let s1 = "第一轮远端建议：请先跑完跨设备会话回归并确认状态一致。";
    let s2 = "第二轮远端建议：请继续核对新增增量消息后的极速预测缓存表现。";
    f.runner.set_tab_reply(json!({ "suggested_reply": s1 }))?;

    let scope_params = connect_remote_params("thread-connect-dismiss");
    let mut report1 = scope_params.clone();
    report1["projection"] = json!({
        "threadId": "thread-connect-dismiss",
        "sequence": 1,
        "running": false,
        "messages": [
            { "messageId": "m1", "role": "user", "createdAt": 1000, "text": "推进第一轮远端改造" },
            { "messageId": "m2", "role": "assistant", "createdAt": 2000, "streaming": false, "text": "第一轮远端改造已经就绪。" }
        ]
    });

    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &report1,
    );
    let mut inspector = prewarm::Inspector::default();
    let stop = AtomicBool::new(false);
    prewarm::run_once(&f.service, &mut inspector, &stop)?;
    assert_eq!(f.runner.call_count()?, 1);

    let st1 = call_ok(&f.service, "companion:thread:state", &scope_params);
    assert_eq!(
        st1["tabSuggestion"],
        json!({ "sequence": 1, "text": s1, "directions": [] })
    );

    let mut dismiss = scope_params.clone();
    dismiss["op"] = json!("dismissTabSuggestion");
    dismiss["baseRevision"] = st1["sessionRevision"].clone();
    let dismiss_out = call_ok(&f.service, "companion:session:apply", &dismiss);
    assert_eq!(dismiss_out["tabSuggestion"], Value::Null);
    assert_eq!(
        call_ok(&f.service, "companion:thread:state", &scope_params)["tabSuggestion"],
        Value::Null
    );

    // Same sequence report + prewarm (even with a fresh Inspector) must never resurrect dismissed suggestion.
    let after_dismiss_report = call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &report1,
    );
    assert_eq!(after_dismiss_report["tabSuggestion"], Value::Null);
    prewarm::run_once(&f.service, &mut inspector, &stop)?;
    prewarm::run_once(&f.service, &mut prewarm::Inspector::default(), &stop)?;
    assert_eq!(f.runner.call_count()?, 1);
    assert_eq!(
        call_ok(&f.service, "companion:thread:state", &scope_params)["tabSuggestion"],
        Value::Null
    );

    // Advancing to sequence 2 with a new completed assistant reply predicts immediately.
    f.runner.set_tab_reply(json!({ "suggested_reply": s2 }))?;
    let mut report2 = scope_params.clone();
    report2["projection"] = json!({
        "threadId": "thread-connect-dismiss",
        "sequence": 2,
        "running": false,
        "messages": [
            { "messageId": "m3", "role": "user", "createdAt": 3000, "text": "继续推进第二轮远端改造" },
            { "messageId": "m4", "role": "assistant", "createdAt": 4000, "streaming": false, "text": "第二轮远端改造与测试均已完成。" }
        ]
    });
    let r2 = call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &report2,
    );
    assert_eq!(r2["tabSuggestion"], Value::Null);
    prewarm::run_once(&f.service, &mut inspector, &stop)?;
    assert_eq!(f.runner.call_count()?, 2);
    assert_eq!(
        call_ok(&f.service, "companion:thread:state", &scope_params)["tabSuggestion"],
        json!({ "sequence": 2, "text": s2, "directions": [] })
    );
    Ok(())
}

#[test]
fn remote_connect_negative_cases_never_trigger_prewarm_llm() -> Result<()> {
    use t3_companion::server::prewarm;

    let f = Fixture::new("remote-connect-negatives")?;
    f.service.set_userdata_dir(&f.root);
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "mutedThreads": ["thread-neg-muted"],
                "redaction": {
                    "customRules": [
                        Rule::Regex {
                            pattern: "REMOTE_BLOCK_TOKEN_777".into(),
                            action: Action::Block,
                        }
                    ]
                }
            }
        }),
    );

    // 1) Last message is user
    let mut p_user = connect_remote_params("thread-neg-user");
    p_user["projection"] = json!({
        "threadId": "thread-neg-user",
        "sequence": 1,
        "running": false,
        "messages": [
            { "messageId": "m1", "role": "assistant", "createdAt": 1000, "streaming": false, "text": "上一轮回复" },
            { "messageId": "m2", "role": "user", "createdAt": 2000, "text": "老板刚发出的新指令" }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &p_user,
    );

    // 2) Last assistant message is streaming: true
    let mut p_stream = connect_remote_params("thread-neg-stream");
    p_stream["projection"] = json!({
        "threadId": "thread-neg-stream",
        "sequence": 1,
        "running": false,
        "messages": [
            { "messageId": "m1", "role": "assistant", "createdAt": 1000, "streaming": true, "text": "正在输出半截内容" }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &p_stream,
    );

    // 3) running: true (also verifies an earlier pending prewarm for the same scope is cleared when running=true lands)
    let mut p_run_seed = connect_remote_params("thread-neg-running");
    p_run_seed["projection"] = json!({
        "threadId": "thread-neg-running",
        "sequence": 1,
        "running": false,
        "messages": [
            { "messageId": "m1", "role": "assistant", "createdAt": 1000, "streaming": false, "text": "曾经完成过一轮" }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &p_run_seed,
    );
    let mut p_running = connect_remote_params("thread-neg-running");
    p_running["projection"] = json!({
        "threadId": "thread-neg-running",
        "sequence": 2,
        "running": true,
        "messages": [
            { "messageId": "m2", "role": "assistant", "createdAt": 2000, "streaming": false, "text": "新一轮仍在执行工具调用" }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &p_running,
    );

    // 4) waitingUser: true
    let mut p_waiting = connect_remote_params("thread-neg-waiting");
    p_waiting["projection"] = json!({
        "threadId": "thread-neg-waiting",
        "sequence": 1,
        "waitingUser": true,
        "messages": [
            { "messageId": "m1", "role": "assistant", "createdAt": 1000, "streaming": false, "text": "请确认权限弹窗" }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &p_waiting,
    );

    // 5) muted thread
    let mut p_muted = connect_remote_params("thread-neg-muted");
    p_muted["projection"] = json!({
        "threadId": "thread-neg-muted",
        "sequence": 1,
        "running": false,
        "messages": [
            { "messageId": "m1", "role": "assistant", "createdAt": 1000, "streaming": false, "text": "静音线程已完成回复" }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &p_muted,
    );

    // 6) message blocked by redaction Block rule
    let mut p_blocked = connect_remote_params("thread-neg-blocked");
    p_blocked["projection"] = json!({
        "threadId": "thread-neg-blocked",
        "sequence": 1,
        "running": false,
        "messages": [
            { "messageId": "m1", "role": "user", "createdAt": 1000, "text": "包含敏感词 REMOTE_BLOCK_TOKEN_777 的输入" },
            { "messageId": "m2", "role": "assistant", "createdAt": 2000, "streaming": false, "text": "已完成处理。" }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &p_blocked,
    );

    let mut inspector = prewarm::Inspector::default();
    let stop = AtomicBool::new(false);
    prewarm::run_once(&f.service, &mut inspector, &stop)?;
    assert_eq!(f.runner.call_count()?, 0);
    Ok(())
}

#[test]
fn remote_connect_prewarm_spawn_wakes_immediately_without_5s_sleep() -> Result<()> {
    use t3_companion::server::prewarm;

    let f = Fixture::new("remote-connect-wakeup")?;
    f.service.set_userdata_dir(&f.root);
    let suggestion = "请确认后台预热线程已被条件变量即时唤醒并把预测结果写入内存库。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": suggestion }))?;

    let stop = Arc::new(AtomicBool::new(false));
    f.service.set_shutdown(stop.clone());
    let worker = prewarm::spawn(f.service.clone(), stop.clone())?;
    // Give worker a brief moment to enter its wait loop.
    thread::sleep(Duration::from_millis(25));

    let scope_params = connect_remote_params("thread-connect-wakeup");
    let mut report_req = scope_params.clone();
    report_req["projection"] = json!({
        "threadId": "thread-connect-wakeup",
        "sequence": 1,
        "running": false,
        "messages": [
            { "messageId": "m1", "role": "user", "createdAt": 1000, "text": "验证即时唤醒" },
            { "messageId": "m2", "role": "assistant", "createdAt": 2000, "streaming": false, "text": "远端主助手回复已完成。" }
        ]
    });

    let started = Instant::now();
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &report_req,
    );

    let mut got = Value::Null;
    while started.elapsed() < Duration::from_millis(1500) {
        let mut st = call_ok(&f.service, "companion:thread:state", &scope_params);
        if !st["tabSuggestion"].is_null() {
            got = st["tabSuggestion"].take();
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let wake_elapsed = started.elapsed();

    stop.store(true, Ordering::Release);
    f.service.set_shutdown(stop);
    worker.join().map_err(|_| Error::Unavailable)?;

    assert_eq!(
        got,
        json!({ "sequence": 1, "text": suggestion, "directions": [] }),
        "expected Condvar wake-up well under 5s interval (elapsed={wake_elapsed:?})"
    );
    assert_eq!(f.runner.call_count()?, 1);
    Ok(())
}

fn run_git_test(cwd: &std::path::Path, home: &std::path::Path, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", home)
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(Error::Invalid);
    }
    String::from_utf8(out.stdout).map_err(|_| Error::Invalid)
}

fn init_git_repo_for_mirror(project: &std::path::Path, home: &std::path::Path) -> Result<()> {
    fs::create_dir_all(project)?;
    run_git_test(project, home, &["init", "-q"])?;
    run_git_test(project, home, &["config", "user.email", "mirror@t3.local"])?;
    run_git_test(project, home, &["config", "user.name", "T3MirrorTest"])?;
    fs::write(project.join("README.md"), "# Mirror Fixture\n")?;
    run_git_test(project, home, &["add", "README.md"])?;
    run_git_test(project, home, &["commit", "-qm", "init"])?;
    Ok(())
}

fn init_streaming_projection(
    state_path: &std::path::Path,
    project_id: &str,
    thread_id: &str,
    seq: i64,
    messages: &[(&str, &str, &str, i64, i64)],
) -> Result<()> {
    let db = rusqlite::Connection::open(state_path)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
         CREATE TABLE IF NOT EXISTS orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT) STRICT;
         CREATE TABLE IF NOT EXISTS orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER,streaming INTEGER) STRICT;
         CREATE TABLE IF NOT EXISTS orchestration_v2_projection_runs(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE IF NOT EXISTS orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE IF NOT EXISTS orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
         CREATE TABLE IF NOT EXISTS orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;",
    )?;
    db.execute(
        "INSERT OR IGNORE INTO orchestration_v2_projection_threads VALUES(?1,?2)",
        rusqlite::params![thread_id, project_id],
    )?;
    db.execute(
        "INSERT INTO orchestration_events VALUES('thread',?1,?2)",
        rusqlite::params![thread_id, seq],
    )?;
    for (id, role, text, ts, streaming) in messages {
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?1,?2,?3,?4,?5,?6)",
            rusqlite::params![
                thread_id,
                id,
                role,
                json!({ "text": text }).to_string(),
                ts,
                streaming
            ],
        )?;
    }
    Ok(())
}

#[test]
fn connect_mirror_end_to_end_generation_0600_and_zero_git_pollution() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new("connect-mirror-e2e")?;
    let project = f.root.join("project");
    init_git_repo_for_mirror(&project, &f.root)?;
    let state_path = f.root.join("projection.sqlite");
    init_streaming_projection(
        &state_path,
        "proj-tab",
        "thread:project:bdd43d:e9e45c",
        1,
        &[
            (
                "msg-user-1",
                "user",
                "请帮我把跨设备伴随小人镜像同步落地并核对零 Git 污染",
                1000,
                0,
            ),
            (
                "msg-asst-2",
                "assistant",
                "已完成宿主侧伴随小人镜像构建与排除策略校验。",
                2000,
                0,
            ),
        ],
    )?;

    let mut p = f.local_params();
    p["threadId"] = json!("thread:project:bdd43d:e9e45c");

    let mut strat = p.clone();
    strat["op"] = json!("add");
    strat["baseRevision"] = json!(0);
    strat["item"] = json!({
        "kind": "goal",
        "text": "跨设备零端口直读小人全部状态"
    });
    call_ok(&f.service, "companion:strategy:apply", &strat);

    let suggestion = "请继续补齐跨设备镜像的权限校验与遗忘词即时擦除集成测试，确认全部绿灯后汇报。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": suggestion }))?;
    call_ok(&f.service, "companion:tab:predict", &p);

    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "decision_kind": "verify_risk",
        "text": "侧聊巡检结论：镜像结构与字段已对齐前端解析契约。",
        "suggested_reply": "请顺手核对远端读取缺省文件时的容错行为。",
        "refs": []
    }))?;
    let mut ask = p.clone();
    ask["mode"] = json!("ask");
    ask["text"] = json!("现在跨设备小人镜像还需要注意什么？");
    call_ok(&f.service, "companion:analyze", &ask);

    call_ok(&f.service, "companion:wiki:get", &p);
    f.service.wait_for_connect_mirrors();

    let proj_file = project.join(".t3-hub/companion/project.json");
    let thread_file =
        project.join(".t3-hub/companion/threads/2aab7518-a7f2-5a7f-969e-0400ea25b5a2.json");
    assert!(
        proj_file.is_file(),
        "missing project mirror: {}",
        proj_file.display()
    );
    assert!(
        thread_file.is_file(),
        "missing thread mirror: {}",
        thread_file.display()
    );

    assert_eq!(
        fs::symlink_metadata(&proj_file)?.permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::symlink_metadata(&thread_file)?.permissions().mode() & 0o777,
        0o600
    );

    let porcelain = run_git_test(&project, &f.root, &["status", "--porcelain"])?;
    assert_eq!(
        porcelain.trim(),
        "",
        "git status --porcelain must stay completely empty, got: {porcelain}"
    );
    let exclude_body = fs::read_to_string(project.join(".git/info/exclude"))?;
    assert!(
        exclude_body.lines().any(|l| l == "/.t3-hub/companion/"),
        "expected /.t3-hub/companion/ in .git/info/exclude, got: {exclude_body}"
    );

    let proj_raw = fs::read_to_string(&proj_file)?;
    let thr_raw = fs::read_to_string(&thread_file)?;
    let root_str = f.root.to_string_lossy();
    assert!(
        !proj_raw.contains(root_str.as_ref()),
        "project.json leaked host filesystem path: {proj_raw}"
    );
    assert!(
        !thr_raw.contains(root_str.as_ref()),
        "thread mirror leaked host filesystem path: {thr_raw}"
    );

    let proj: Value = serde_json::from_str(&proj_raw)?;
    assert_eq!(proj["schemaVersion"], 1);
    assert_eq!(proj["projectId"], "proj-tab");
    assert_eq!(proj["contentHash"].as_str().map(str::len), Some(64));
    assert!(proj["updatedAtMs"].as_i64().is_some_and(|ts| ts > 0));
    assert!(
        proj.get("chatTurns").is_none(),
        "project.json must not carry chatTurns: {proj}"
    );
    assert_eq!(
        proj["strategyCard"]["items"][0]["text"],
        "跨设备零端口直读小人全部状态"
    );
    assert!(proj["wiki"].is_object());
    assert_eq!(proj["wiki"]["isolated"], true);
    assert_eq!(proj["wiki"]["wikiDir"], Value::Null);
    assert_eq!(proj["wiki"]["riskAlert"], Value::Null);
    assert_eq!(proj["wiki"]["docs"].as_array().map(Vec::len), Some(6));

    let thr: Value = serde_json::from_str(&thr_raw)?;
    assert_eq!(thr["schemaVersion"], 1);
    assert_eq!(thr["projectId"], "proj-tab");
    assert_eq!(thr["threadId"], "thread:project:bdd43d:e9e45c");
    assert_eq!(thr["blocked"], false);
    assert_eq!(
        thr["tabSuggestion"],
        json!({ "sequence": 1, "text": suggestion, "directions": [] })
    );
    assert_eq!(
        thr["anchorMessageIdHash"],
        json!(t3_core::sha256_hex(b"msg-asst-2"))
    );
    assert!(thr["claims"].is_array());
    let turns = thr["chatTurns"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(
        turns.len(),
        2,
        "expected thread-scoped user + assistant chatTurns: {thr}"
    );
    assert_eq!(turns[0]["role"], "user");
    assert_eq!(turns[0]["text"], "现在跨设备小人镜像还需要注意什么？");
    assert_eq!(turns[1]["role"], "assistant");
    assert_eq!(
        turns[1]["text"],
        "侧聊巡检结论：镜像结构与字段已对齐前端解析契约。"
    );
    assert_eq!(
        turns[1]["draftPrompt"],
        "请顺手核对远端读取缺省文件时的容错行为。"
    );
    assert_eq!(turns[1]["threadId"], "thread:project:bdd43d:e9e45c");
    assert_eq!(turns[1]["mode"], "verify_risk");
    Ok(())
}

#[test]
fn connect_mirror_rejects_git_tracked_dir_and_symlink_escape() -> Result<()> {
    let f = Fixture::new("connect-mirror-sec")?;
    let state_path = f.root.join("projection.sqlite");

    // (a) .t3-hub/companion already tracked by git add -> refuse to write mirror files.
    let proj_tracked = f.root.join("project-tracked");
    init_git_repo_for_mirror(&proj_tracked, &f.root)?;
    fs::create_dir_all(proj_tracked.join(".t3-hub/companion"))?;
    fs::write(
        proj_tracked.join(".t3-hub/companion/tracked.txt"),
        "tracked\n",
    )?;
    run_git_test(
        &proj_tracked,
        &f.root,
        &["add", "-f", ".t3-hub/companion/tracked.txt"],
    )?;

    init_streaming_projection(
        &state_path,
        "proj-tracked",
        "thread-tracked",
        1,
        &[("m-a1", "assistant", "已完成追踪目录拦截前置准备。", 1000, 0)],
    )?;
    let p_tracked = json!({
        "environmentId": "local",
        "projectId": "proj-tracked",
        "worktreeId": "wt-tracked",
        "threadId": "thread-tracked",
        "projectRoot": proj_tracked,
        "statePath": state_path,
        "protocolVersion": 3
    });
    call_ok(&f.service, "companion:tab:predict", &p_tracked);
    call_ok(&f.service, "companion:wiki:get", &p_tracked);
    f.service.wait_for_connect_mirrors();
    assert!(
        !proj_tracked.join(".t3-hub/companion/project.json").exists(),
        "must refuse writing project.json when .t3-hub/companion is tracked"
    );
    assert!(
        !proj_tracked.join(".t3-hub/companion/threads").exists(),
        "must refuse writing threads/ when .t3-hub/companion is tracked"
    );

    // (b) .t3-hub is a symlink pointing to an external directory -> refuse to write.
    let proj_symlink = f.root.join("project-symlink");
    init_git_repo_for_mirror(&proj_symlink, &f.root)?;
    let outside = f.root.join("outside-escape");
    fs::create_dir_all(&outside)?;
    std::os::unix::fs::symlink(&outside, proj_symlink.join(".t3-hub"))?;

    init_streaming_projection(
        &state_path,
        "proj-symlink",
        "thread-symlink",
        1,
        &[(
            "m-b1",
            "assistant",
            "已完成符号链接逃逸拦截前置准备。",
            1000,
            0,
        )],
    )?;
    let p_symlink = json!({
        "environmentId": "local",
        "projectId": "proj-symlink",
        "worktreeId": "wt-symlink",
        "threadId": "thread-symlink",
        "projectRoot": proj_symlink,
        "statePath": state_path,
        "protocolVersion": 3
    });
    call_ok(&f.service, "companion:tab:predict", &p_symlink);
    call_ok(&f.service, "companion:wiki:get", &p_symlink);
    f.service.wait_for_connect_mirrors();
    assert!(
        !outside.join("companion").exists(),
        "must refuse writing through symlinked .t3-hub"
    );
    assert!(
        fs::read_dir(&outside)?.next().is_none(),
        "external target directory must remain completely empty"
    );

    // Control check: a clean Git repo in the same fixture writes project.json normally.
    let proj_clean = f.root.join("project-clean");
    init_git_repo_for_mirror(&proj_clean, &f.root)?;
    init_streaming_projection(
        &state_path,
        "proj-clean",
        "thread-clean",
        1,
        &[("m-c1", "assistant", "正常仓库对照写入成功。", 1000, 0)],
    )?;
    let p_clean = json!({
        "environmentId": "local",
        "projectId": "proj-clean",
        "worktreeId": "wt-clean",
        "threadId": "thread-clean",
        "projectRoot": proj_clean,
        "statePath": state_path,
        "protocolVersion": 3
    });
    call_ok(&f.service, "companion:tab:predict", &p_clean);
    f.service.wait_for_connect_mirrors();
    assert!(proj_clean.join(".t3-hub/companion/project.json").is_file());
    Ok(())
}

#[test]
fn connect_mirror_clears_immediately_on_dismiss_forget_and_block_rule() -> Result<()> {
    let f = Fixture::new("connect-mirror-scrub")?;
    let project = f.root.join("project");
    init_git_repo_for_mirror(&project, &f.root)?;
    let state_path = f.root.join("projection.sqlite");
    let tid = "thread:project:bdd43d:e9e45c";
    init_streaming_projection(
        &state_path,
        "proj-tab",
        tid,
        1,
        &[
            ("m0", "user", "守住常规质量底线", 900, 0),
            ("m1", "user", "推进玄武绝密词条模块改造", 1000, 0),
            (
                "m2",
                "assistant",
                "已完成玄武绝密词条与常规质量检查首轮验证。",
                2000,
                0,
            ),
        ],
    )?;
    let mut p = f.local_params();
    p["threadId"] = json!(tid);

    // Seed strategy card with one normal item and one item containing the term to be forgotten.
    for (rev, text) in [(0, "守住常规质量底线"), (1, "严控玄武绝密词条导出范围")]
    {
        let mut sreq = p.clone();
        sreq["op"] = json!("add");
        sreq["baseRevision"] = json!(rev);
        sreq["item"] = json!({ "kind": "redline", "text": text });
        call_ok(&f.service, "companion:strategy:apply", &sreq);
    }

    // Sync messages and anchor two claims (one normal on m0, one containing forgotten term on m1).
    call_ok(&f.service, "companion:thread:state", &p);
    let scope = ScopeKey::new("local", "proj-tab", "wt-tab", tid)?;
    let shard = brief::project_brief_key("proj-tab")?;
    let sqlite_path = f
        .root
        .join("companion")
        .join(shard)
        .join("companion.sqlite");
    let ledger_rev = {
        let mut store = Store::open(&sqlite_path, Config::default())?;
        let m0 = store.message(&scope, "m0")?.ok_or(Error::Unavailable)?;
        let m1 = store.message(&scope, "m1")?.ok_or(Error::Unavailable)?;
        let c_keep = Claim::anchor(
            &scope,
            &m0,
            "claim-keep",
            Kind::Goal,
            Polarity::Require,
            "守住常规质量底线",
        )?;
        let c_forget = Claim::anchor(
            &scope,
            &m1,
            "claim-forget",
            Kind::Goal,
            Polarity::Require,
            "推进玄武绝密词条模块改造",
        )?;
        let r0 = store.revision(&scope)?;
        store.append_ledger_delta_cas(&scope, r0, &[c_keep, c_forget])?
    };
    let mut confirm = p.clone();
    confirm["baseRevision"] = json!(ledger_rev);
    confirm["id"] = json!("claim-keep");
    call_ok(&f.service, "companion:ledger:confirm", &confirm);

    // Seed two side-chat exchanges (one containing forgotten term, one clean).
    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "关于玄武绝密词条的侧聊分析结论。",
        "suggested_reply": "请复核玄武绝密词条边界。",
        "refs": []
    }))?;
    let mut ask1 = p.clone();
    ask1["mode"] = json!("ask");
    ask1["text"] = json!("帮我看下玄武绝密词条进度");
    call_ok(&f.service, "companion:analyze", &ask1);

    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "常规模块结构清晰且测试完备。",
        "suggested_reply": "请保持常规模块单测覆盖。",
        "refs": []
    }))?;
    let mut ask2 = p.clone();
    ask2["mode"] = json!("ask");
    ask2["text"] = json!("常规模块状态如何？");
    call_ok(&f.service, "companion:analyze", &ask2);

    let s1 = "请把常规模块与当前改动一起跑完回归测试，确认没有遗漏后再做收尾。";
    f.runner.set_tab_reply(json!({ "suggested_reply": s1 }))?;
    call_ok(&f.service, "companion:tab:predict", &p);

    // Seed sibling thread `thread-sibling` in the same project to verify strict per-thread chatTurns isolation.
    let sibling_tid = "11111111-2222-4333-8444-555555555555";
    init_streaming_projection(
        &state_path,
        "proj-tab",
        sibling_tid,
        1,
        &[(
            "sib-m1",
            "assistant",
            "兄弟线程独立主会话回复已完成。",
            2100,
            0,
        )],
    )?;
    let mut p_sibling = p.clone();
    p_sibling["threadId"] = json!(sibling_tid);
    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "兄弟线程专属侧聊结论，绝不能串入其他线程镜像。",
        "suggested_reply": "请继续推进兄弟线程。",
        "refs": []
    }))?;
    let mut ask_sib = p_sibling.clone();
    ask_sib["mode"] = json!("ask");
    ask_sib["text"] = json!("兄弟线程进展如何？");
    call_ok(&f.service, "companion:analyze", &ask_sib);

    call_ok(&f.service, "companion:wiki:get", &p);
    f.service.wait_for_connect_mirrors();

    let proj_file = project.join(".t3-hub/companion/project.json");
    let thread_file =
        project.join(".t3-hub/companion/threads/2aab7518-a7f2-5a7f-969e-0400ea25b5a2.json");
    let sibling_file = project.join(format!(".t3-hub/companion/threads/{sibling_tid}.json"));
    let thr_initial_raw = fs::read_to_string(&thread_file)?;
    let sib_initial_raw = fs::read_to_string(&sibling_file)?;
    assert!(
        !thr_initial_raw.contains("兄弟线程专属侧聊结论"),
        "main thread mirror leaked sibling chatTurns: {thr_initial_raw}"
    );
    assert!(
        !sib_initial_raw.contains("常规模块结构清晰且测试完备"),
        "sibling thread mirror leaked main thread chatTurns: {sib_initial_raw}"
    );
    let thr_initial: Value = serde_json::from_str(&thr_initial_raw)?;
    assert_eq!(
        thr_initial["tabSuggestion"],
        json!({ "sequence": 1, "text": s1, "directions": [] })
    );
    assert_eq!(thr_initial["claims"].as_array().map(Vec::len), Some(2));
    assert_eq!(thr_initial["chatTurns"].as_array().map(Vec::len), Some(4));
    let sib_initial: Value = serde_json::from_str(&sib_initial_raw)?;
    assert_eq!(sib_initial["chatTurns"].as_array().map(Vec::len), Some(2));
    assert!(
        sib_initial["chatTurns"]
            .as_array()
            .ok_or(Error::Invalid)?
            .iter()
            .all(|t| t["threadId"] == sibling_tid)
    );
    assert!(fs::read_to_string(&proj_file)?.contains("玄武绝密词条"));

    // (a) dismissTabSuggestion -> wait_for_connect_mirrors() -> tabSuggestion becomes null.
    let st_now = call_ok(&f.service, "companion:thread:state", &p);
    let mut dismiss = p.clone();
    dismiss["op"] = json!("dismissTabSuggestion");
    dismiss["baseRevision"] = st_now["sessionRevision"].clone();
    call_ok(&f.service, "companion:session:apply", &dismiss);
    f.service.wait_for_connect_mirrors();

    let thr_after_dismiss: Value = serde_json::from_str(&fs::read_to_string(&thread_file)?)?;
    assert_eq!(thr_after_dismiss["tabSuggestion"], Value::Null);
    assert_eq!(thr_after_dismiss["blocked"], false);

    // Advance to seq=2 with a tabSuggestion mentioning the term, then (b) ledger:forget scrubs all mirrors!
    {
        let db = rusqlite::Connection::open(&state_path)?;
        db.execute(
            "INSERT INTO orchestration_events VALUES('thread',?1,2)",
            [tid],
        )?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?1,'m3','assistant',?2,3000,0)",
            rusqlite::params![tid, json!({ "text": "第二轮常规推进已完成。" }).to_string()],
        )?;
    }
    let s2 = "请核对玄武绝密词条在第二轮回归中的表现并确认无残留。";
    f.runner.set_tab_reply(json!({ "suggested_reply": s2 }))?;
    call_ok(&f.service, "companion:tab:predict", &p);
    f.service.wait_for_connect_mirrors();
    let thr_seq2: Value = serde_json::from_str(&fs::read_to_string(&thread_file)?)?;
    assert_eq!(thr_seq2["tabSuggestion"]["sequence"], 2);

    let mut forget = p.clone();
    forget["term"] = json!("玄武绝密词条");
    call_ok(&f.service, "companion:ledger:forget", &forget);
    f.service.wait_for_connect_mirrors();

    let proj_after_forget_raw = fs::read_to_string(&proj_file)?;
    let thr_after_forget_raw = fs::read_to_string(&thread_file)?;
    assert!(
        !proj_after_forget_raw.contains("玄武绝密词条"),
        "forgotten term remained in project.json: {proj_after_forget_raw}"
    );
    assert!(
        !thr_after_forget_raw.contains("玄武绝密词条"),
        "forgotten term remained in thread mirror: {thr_after_forget_raw}"
    );
    let thr_after_forget: Value = serde_json::from_str(&thr_after_forget_raw)?;
    assert_eq!(thr_after_forget["tabSuggestion"], Value::Null);
    assert_eq!(thr_after_forget["claims"].as_array().map(Vec::len), Some(1));
    assert_eq!(thr_after_forget["claims"][0]["id"], "claim-keep");
    assert_eq!(
        thr_after_forget["chatTurns"].as_array().map(Vec::len),
        Some(2)
    );
    let proj_after_forget: Value = serde_json::from_str(&proj_after_forget_raw)?;
    assert!(proj_after_forget.get("chatTurns").is_none());
    assert_eq!(
        proj_after_forget["strategyCard"]["items"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );

    // (c) Hit a Block rule -> thread mirror immediately writes blocked: true, tabSuggestion: null, claims: [], chatTurns: [].
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [
                        Rule::Regex {
                            pattern: "MIRROR_BLOCK_SENTINEL_888".into(),
                            action: Action::Block,
                        }
                    ]
                }
            }
        }),
    );
    {
        let db = rusqlite::Connection::open(&state_path)?;
        db.execute(
            "INSERT INTO orchestration_events VALUES('thread',?1,3)",
            [tid],
        )?;
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES(?1,'m4','user',?2,4000,0)",
            rusqlite::params![
                tid,
                json!({ "text": "输入包含敏感拦截词 MIRROR_BLOCK_SENTINEL_888" }).to_string()
            ],
        )?;
    }
    let blocked_res = f.service.dispatch("companion:tab:predict", &p);
    assert_eq!(blocked_res["ok"], false);
    assert_eq!(blocked_res["code"], "REDACTION_BLOCKED");
    f.service.wait_for_connect_mirrors();

    let thr_blocked_raw = fs::read_to_string(&thread_file)?;
    assert!(!thr_blocked_raw.contains("MIRROR_BLOCK_SENTINEL_888"));
    let thr_blocked: Value = serde_json::from_str(&thr_blocked_raw)?;
    assert_eq!(thr_blocked["blocked"], true);
    assert_eq!(thr_blocked["tabSuggestion"], Value::Null);
    assert_eq!(thr_blocked["anchorMessageIdHash"], Value::Null);
    assert_eq!(thr_blocked["claims"], json!([]));
    assert_eq!(thr_blocked["chatTurns"], json!([]));
    assert_eq!(thr_blocked["riskAlert"], Value::Null);

    let proj_blocked_raw = fs::read_to_string(&proj_file)?;
    let proj_blocked: Value = serde_json::from_str(&proj_blocked_raw)?;
    assert!(proj_blocked.get("chatTurns").is_none());
    assert!(
        !proj_blocked_raw.contains("常规模块结构清晰且测试完备"),
        "project.json must never leak side-chat turns of blocked threads: {proj_blocked_raw}"
    );
    Ok(())
}

#[test]
fn connect_mirror_key_matches_cross_language_uuid_and_v5_vectors() -> Result<()> {
    let f = Fixture::new("connect-mirror-keys")?;
    let project = f.root.join("project");
    init_git_repo_for_mirror(&project, &f.root)?;
    let state_path = f.root.join("projection.sqlite");

    let upper_uuid = "AABBCCDD-1122-4333-8444-5566778899AB";
    let colon_tid = "thread:project:bdd43d:e9e45c";
    for tid in [upper_uuid, colon_tid] {
        init_streaming_projection(
            &state_path,
            "proj-tab",
            tid,
            1,
            &[(
                "m1",
                "assistant",
                "跨语言 mirror_key 向量校验完成。",
                1000,
                0,
            )],
        )?;
        let mut p = f.local_params();
        p["threadId"] = json!(tid);
        call_ok(&f.service, "companion:thread:state", &p);
    }
    f.service.wait_for_connect_mirrors();

    let uuid_file =
        project.join(".t3-hub/companion/threads/aabbccdd-1122-4333-8444-5566778899ab.json");
    let v5_file =
        project.join(".t3-hub/companion/threads/2aab7518-a7f2-5a7f-969e-0400ea25b5a2.json");
    assert!(
        uuid_file.is_file(),
        "UUID must map to lowercase verbatim filename: {}",
        uuid_file.display()
    );
    assert!(
        v5_file.is_file(),
        "non-UUID must map to exact UUIDv5 SHA-256 filename: {}",
        v5_file.display()
    );
    let uuid_json: Value = serde_json::from_str(&fs::read_to_string(&uuid_file)?)?;
    let v5_json: Value = serde_json::from_str(&fs::read_to_string(&v5_file)?)?;
    assert_eq!(uuid_json["threadId"], upper_uuid);
    assert_eq!(v5_json["threadId"], colon_tid);
    Ok(())
}

#[test]
fn connect_mirror_hub_memory_boundaries_preserve_id_category_summary() -> Result<()> {
    let f = Fixture::new("connect-mirror-hub-mem")?;
    let project = f.root.join("project");
    init_git_repo_for_mirror(&project, &f.root)?;
    let state_path = f.root.join("projection.sqlite");
    init_streaming_projection(
        &state_path,
        "proj-tab",
        "thread-hub-mem",
        1,
        &[(
            "m1",
            "assistant",
            "已完成 Hub Memory 边界读取前置同步。",
            1000,
            0,
        )],
    )?;

    let vault = t3_memory::MemoryVault::open_offline(f.root.join("memory"))?;
    let save_req = serde_json::from_value(json!({
        "projectRoot": project,
        "module": "constraints",
        "kind": "redline",
        "title": "跨设备路径隔离红线",
        "content": "严禁将宿主绝对文件系统路径写入跨设备镜像快照",
        "agent": "user",
        "evidenceState": "verified"
    }))?;
    assert!(vault.save(&save_req)?.item.is_some());
    drop(vault);

    let mut p = f.local_params();
    p["threadId"] = json!("thread-hub-mem");
    call_ok(&f.service, "companion:wiki:get", &p);
    f.service.wait_for_connect_mirrors();

    let proj_file = project.join(".t3-hub/companion/project.json");
    let proj: Value = serde_json::from_str(&fs::read_to_string(&proj_file)?)?;
    assert!(proj.get("chatTurns").is_none());
    let hub_mem = &proj["wiki"]["hubMemory"];
    assert_eq!(
        hub_mem["available"], true,
        "hubMemory must be available: {proj}"
    );
    assert_eq!(hub_mem["readonly"], true);
    let count = hub_mem["boundaryCount"].as_u64().unwrap_or(0);
    assert!(
        count >= 1,
        "expected boundaryCount >= 1 in mirrored wiki.hubMemory, got: {hub_mem}"
    );
    let boundaries = hub_mem["boundaries"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(boundaries.len() as u64, count);
    let b0 = &boundaries[0];
    assert!(
        b0["id"].as_str().is_some_and(|s| !s.trim().is_empty()),
        "missing boundary id: {b0}"
    );
    assert_eq!(
        b0["category"], "redline",
        "expected category='redline': {b0}"
    );
    let summary = b0["summary"].as_str().ok_or(Error::Invalid)?;
    assert!(
        summary.contains("跨设备路径隔离红线")
            && summary.contains("严禁将宿主绝对文件系统路径写入跨设备镜像快照"),
        "unexpected boundary summary: {summary}"
    );
    assert!(
        b0.get("module").is_none(),
        "must not emit legacy module field: {b0}"
    );
    assert!(
        b0.get("kind").is_none(),
        "must not emit legacy kind field: {b0}"
    );
    Ok(())
}

#[test]
fn connect_mirror_cold_restart_sweeps_historical_threads_on_forget_clear_and_block() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new("connect-mirror-cold-restart")?;
    let project = f.root.join("project");
    init_git_repo_for_mirror(&project, &f.root)?;
    let state_path = f.root.join("projection.sqlite");

    let t1 = "11111111-aaaa-4bbb-8ccc-111111111111";
    let t2 = "22222222-aaaa-4bbb-8ccc-222222222222";
    init_streaming_projection(
        &state_path,
        "proj-tab",
        t1,
        1,
        &[
            (
                "m1-u",
                "user",
                "记录 COLD_BLOCK_SENTINEL_777 常规底线与冷重启遗忘词条",
                1000,
                0,
            ),
            ("m1-a", "assistant", "已完成历史线程首轮核验。", 2000, 0),
        ],
    )?;

    let runner1 = Arc::new(FastTabMockRunner::default());
    let service1 = Arc::new(Service::new(&f.root, runner1.clone())?);
    let mut p1 = f.local_params();
    p1["threadId"] = json!(t1);

    // Seed strategy item, side-chat turns (one with forgotten term, one clean), and tabSuggestion on t1.
    let mut sreq = p1.clone();
    sreq["op"] = json!("add");
    sreq["baseRevision"] = json!(0);
    sreq["item"] = json!({ "kind": "redline", "text": "严控冷重启遗忘词条外泄" });
    call_ok(&service1, "companion:strategy:apply", &sreq);

    runner1.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "关于冷重启遗忘词条的私聊分析记录。",
        "suggested_reply": "请核查冷重启遗忘词条。",
        "refs": []
    }))?;
    let mut ask1 = p1.clone();
    ask1["mode"] = json!("ask");
    ask1["text"] = json!("看下冷重启遗忘词条的状态");
    call_ok(&service1, "companion:analyze", &ask1);

    runner1.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "complete",
        "text": "常规健康检查一切正常。",
        "suggested_reply": "请保持常规检查。",
        "refs": []
    }))?;
    let mut ask2 = p1.clone();
    ask2["mode"] = json!("ask");
    ask2["text"] = json!("常规检查怎么样？");
    call_ok(&service1, "companion:analyze", &ask2);

    runner1.set_tab_reply(json!({
        "suggested_reply": "请继续检查冷重启遗忘词条的镜像落盘状态并汇报。"
    }))?;
    call_ok(&service1, "companion:tab:predict", &p1);
    call_ok(&service1, "companion:wiki:get", &p1);
    service1.wait_for_connect_mirrors();

    let proj_file = project.join(".t3-hub/companion/project.json");
    let t1_file = project.join(format!(".t3-hub/companion/threads/{t1}.json"));
    let registry_file = f.root.join("companion/mirror-roots.json");
    assert!(proj_file.is_file());
    assert!(t1_file.is_file());
    assert!(
        registry_file.is_file(),
        "mirror-roots.json must be persisted under hub/companion"
    );
    assert_eq!(
        fs::symlink_metadata(&registry_file)?.permissions().mode() & 0o777,
        0o600
    );
    let t1_initial_raw = fs::read_to_string(&t1_file)?;
    assert!(t1_initial_raw.contains("冷重启遗忘词条"));
    assert!(t1_initial_raw.contains("常规健康检查一切正常"));
    let t1_initial: Value = serde_json::from_str(&t1_initial_raw)?;
    assert_eq!(t1_initial["blocked"], false);
    assert!(t1_initial["tabSuggestion"].is_object());
    assert_eq!(t1_initial["chatTurns"].as_array().map(Vec::len), Some(4));

    // Simulate cold restart #1: drop service1 and create a brand-new Service (empty known_roots).
    drop(service1);
    let root = f.root.clone();

    init_streaming_projection(
        &state_path,
        "proj-tab",
        t2,
        1,
        &[("m2-a", "assistant", "新线程上下文已就绪。", 3000, 0)],
    )?;
    let runner2 = Arc::new(FastTabMockRunner::default());
    let service2 = Arc::new(Service::new(&root, runner2)?);
    let p2 = json!({
        "environmentId": "local",
        "projectId": "proj-tab",
        "worktreeId": "wt-tab",
        "threadId": t2,
        "projectRoot": project,
        "statePath": state_path,
        "protocolVersion": 3
    });

    // (a) ledger:forget from t2 ONLY must sweep and scrub historical sibling t1 on disk.
    let mut forget = p2.clone();
    forget["term"] = json!("冷重启遗忘词条");
    call_ok(&service2, "companion:ledger:forget", &forget);
    service2.wait_for_connect_mirrors();

    let proj_after_forget = fs::read_to_string(&proj_file)?;
    let t1_after_forget_raw = fs::read_to_string(&t1_file)?;
    assert!(
        !proj_after_forget.contains("冷重启遗忘词条"),
        "forgotten term remained in project.json after restart: {proj_after_forget}"
    );
    assert!(
        !t1_after_forget_raw.contains("冷重启遗忘词条"),
        "forgotten term remained in historical t1 mirror after restart: {t1_after_forget_raw}"
    );
    let t1_after_forget: Value = serde_json::from_str(&t1_after_forget_raw)?;
    assert_eq!(t1_after_forget["tabSuggestion"], Value::Null);
    assert_eq!(
        t1_after_forget["chatTurns"].as_array().map(Vec::len),
        Some(2),
        "clean chatTurns on t1 should remain until chat:clear"
    );

    // (b) chat:clear(allThreads: true) from t2 ONLY must sweep and clear historical sibling t1 chatTurns.
    let mut clear_all = p2;
    clear_all["allThreads"] = json!(true);
    call_ok(&service2, "companion:chat:clear", &clear_all);
    service2.wait_for_connect_mirrors();

    let t1_after_clear_raw = fs::read_to_string(&t1_file)?;
    assert!(
        !t1_after_clear_raw.contains("常规健康检查一切正常"),
        "cleared chatTurns remained in historical t1 mirror: {t1_after_clear_raw}"
    );
    let t1_after_clear: Value = serde_json::from_str(&t1_after_clear_raw)?;
    assert_eq!(t1_after_clear["chatTurns"], json!([]));
    assert_eq!(t1_after_clear["blocked"], false);

    // (c) Simulate cold restart #2: brand-new Service, ZERO thread calls, direct config:set adding Block rule!
    drop(service2);
    let runner3 = Arc::new(FastTabMockRunner::default());
    let service3 = Arc::new(Service::new(&root, runner3)?);
    call_ok(
        &service3,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [
                        Rule::Regex {
                            pattern: "COLD_BLOCK_SENTINEL_777".into(),
                            action: Action::Block,
                        }
                    ]
                }
            }
        }),
    );
    service3.wait_for_connect_mirrors();

    let t1_after_block_raw = fs::read_to_string(&t1_file)?;
    assert!(!t1_after_block_raw.contains("COLD_BLOCK_SENTINEL_777"));
    let t1_after_block: Value = serde_json::from_str(&t1_after_block_raw)?;
    assert_eq!(
        t1_after_block["blocked"], true,
        "cold config:set Block rule must flip historical t1 mirror to blocked:true: {t1_after_block}"
    );
    assert_eq!(t1_after_block["chatTurns"], json!([]));
    assert_eq!(t1_after_block["tabSuggestion"], Value::Null);
    assert_eq!(t1_after_block["anchorMessageIdHash"], Value::Null);
    assert_eq!(t1_after_block["claims"], json!([]));
    assert_eq!(t1_after_block["riskAlert"], Value::Null);

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn v3_directions_test1_schema_and_legacy_or_partial_reply_compat() -> Result<()> {
    let f = Fixture::new("v3-dir-schema-compat")?;
    f.init_projection(
        1,
        &[
            ("m1", "user", "帮我梳理结算对账接口收尾事项", 1000),
            ("m2", "assistant", "主链路对账校验已完成。", 2000),
        ],
    )?;
    let p = f.local_params();

    let legacy_text = "请继续跑通结算对账的集成回归用例，确认无差异后再汇报结论。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": legacy_text }))?;

    let out = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(out["cached"], false);
    assert_eq!(
        out["tabSuggestion"],
        json!({
            "sequence": 1,
            "text": legacy_text,
            "directions": [],
        })
    );

    {
        let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
        let call = calls.last().ok_or(Error::Invalid)?;
        let schema = call.schema.as_ref().ok_or(Error::Invalid)?;
        assert_eq!(schema["required"], json!(["suggested_reply", "directions"]));
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(
            schema["properties"]["directions"],
            json!({
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["tag", "tone", "label", "prompt"],
                    "additionalProperties": false,
                    "properties": {
                        "tag": { "type": "string" },
                        "tone": { "type": "string", "enum": ["green", "amber", "blue", "purple"] },
                        "label": { "type": "string" },
                        "prompt": { "type": "string" }
                    }
                }
            })
        );
        assert!(call.prompt.contains("directions"));
    }

    // Advance to sequence 2 and verify partial/missing direction fields do not fail deserialization.
    f.init_projection(2, &[("m3", "assistant", "已完成第二轮基础验证。", 3000)])?;
    let text2 = "请直接推进并发账单核验并在完成后给出四行白话验收结论。";
    f.runner.set_tab_reply(json!({
        "suggested_reply": text2,
        "directions": [
            { "label": "缺提示词应被过滤" },
            { "label": "顺势跑完并发验收", "prompt": "请直接跑完并发账单核验的回归测试并给出验收结论。" }
        ]
    }))?;
    let out2 = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(
        out2["tabSuggestion"],
        json!({
            "sequence": 2,
            "text": text2,
            "directions": [
                {
                    "tag": "推进",
                    "tone": "green",
                    "label": "顺势跑完并发验收",
                    "prompt": "请直接跑完并发账单核验的回归测试并给出验收结论。"
                }
            ]
        })
    );
    Ok(())
}

#[test]
fn v3_directions_test2_three_directions_normalized_across_fresh_cache_and_thread_state()
-> Result<()> {
    let f = Fixture::new("v3-dir-three-e2e")?;
    f.init_projection(
        1,
        &[
            ("m1", "user", "把退款重试幂等逻辑落地", 1000),
            (
                "m2",
                "assistant",
                "退款重试幂等逻辑已经实现并通过基础检查。",
                2000,
            ),
        ],
    )?;
    let p = f.local_params();

    let main_text = "请把退款重试的并发与超时边界全部补跑一遍回归测试，确认零重复退款后汇报结论。";
    let overlong_tag = "推进方向标签超长一二三四五六七八";
    let expected_tag0: String = overlong_tag.chars().take(12).collect();
    let p1 = "请直接执行全量退款回归测试，重点核对并发回调下不会出现双倍退费并输出简要验收结果。";
    let p2 =
        "请顺手检查极端超时与第三方网关半途断开的重试幂等边界，确认异常分支提示清晰且状态一致。";
    let p3 = "先不要继续扩写功能，帮我对比当前幂等键粒度与按业务流水号锁定的优缺点后再决定。";
    let p4 = "请土豆姐先定下重试幂等的红线并查清并发超时的影响面，再挑一条最硬核的边界建议落地。";

    f.runner.set_tab_reply(json!({
        "suggested_reply": main_text,
        "directions": [
            {
                "tag": format!("  {overlong_tag}  "),
                "tone": "green",
                "label": "  跑全量退款回归  ",
                "prompt": format!("  {p1}  ")
            },
            {
                "tag": "重复项",
                "tone": "amber",
                "label": "同提示词重复",
                "prompt": p1
            },
            {
                "tag": "   ",
                "tone": "unknown-tone",
                "label": "  补查网关超时边界  ",
                "prompt": format!(" {p2} ")
            },
            {
                "tag": "探讨",
                "tone": "blue",
                "label": "  先聊清幂等键粒度  ",
                "prompt": format!(" {p3} ")
            },
            {
                "tag": "土豆姐",
                "tone": "purple",
                "label": "  土豆姐定红线查影响面  ",
                "prompt": format!(" {p4} ")
            },
            {
                "tag": "多余项",
                "tone": "green",
                "label": "超过四条上限",
                "prompt": "第五条不重复方向应当被截断在最多四条以内。"
            }
        ]
    }))?;

    let expected_dirs = json!([
        {
            "tag": expected_tag0,
            "tone": "green",
            "label": "跑全量退款回归",
            "prompt": p1,
        },
        {
            "tag": "优化",
            "tone": "amber",
            "label": "补查网关超时边界",
            "prompt": p2,
        },
        {
            "tag": "探讨",
            "tone": "blue",
            "label": "先聊清幂等键粒度",
            "prompt": p3,
        },
        {
            "tag": "土豆姐",
            "tone": "purple",
            "label": "土豆姐定红线查影响面",
            "prompt": p4,
        }
    ]);
    let expected_suggestion = json!({
        "sequence": 1,
        "text": main_text,
        "directions": expected_dirs,
    });

    // 1) Fresh predict_tab
    let fresh = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(fresh["cached"], false);
    assert_eq!(fresh["tabSuggestion"], expected_suggestion);
    assert_eq!(f.runner.call_count()?, 1);

    // 2) Cached predict_tab (0 extra LLM calls)
    let cached = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(cached["cached"], true);
    assert_eq!(cached["tabSuggestion"], expected_suggestion);
    assert_eq!(f.runner.call_count()?, 1);

    // 3) companion:thread:state (same Service & reopened Service)
    let st = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(st["tabSuggestion"], expected_suggestion);
    let reopened = Service::new(&f.root, f.runner.clone())?;
    let st_reopened = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(st_reopened["tabSuggestion"], expected_suggestion);
    Ok(())
}

#[test]
fn v3_directions_test3_sensitive_and_forgotten_directions_never_persist_or_return() -> Result<()> {
    let f = Fixture::new("v3-dir-sec-filter")?;
    f.init_projection(
        1,
        &[
            ("m1", "user", "检查订单清结算批次任务", 1000),
            (
                "m2",
                "assistant",
                "订单清结算批次任务已完成首轮验证。",
                2000,
            ),
        ],
    )?;
    let p = f.local_params();

    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [Rule::Regex {
                        pattern: "DIR_HARD_SECRET_999".into(),
                        action: Action::Block,
                    }]
                }
            }
        }),
    );
    let mut forget = p.clone();
    forget["term"] = json!("已遗忘敏感模块");
    call_ok(&f.service, "companion:ledger:forget", &forget);

    let main_text = "请继续跑完清结算批次的跨日边界回归测试并输出简洁验收结论。";
    let safe_prompt = "请顺手核对节假日顺延批次与空批次场景，确认不会产生异常告警后汇报结果。";
    f.runner.set_tab_reply(json!({
        "suggested_reply": main_text,
        "directions": [
            {
                "tag": "推进",
                "tone": "green",
                "label": "含秘钥标题 DIR_HARD_SECRET_999",
                "prompt": "这条在短标题里命中了硬阻断秘钥，绝不能落盘或返回。"
            },
            {
                "tag": "优化",
                "tone": "amber",
                "label": "核对节假日空批次",
                "prompt": safe_prompt
            },
            {
                "tag": "探讨",
                "tone": "blue",
                "label": "评估历史模块处理",
                "prompt": "先和我确认已遗忘敏感模块的后续替代方案再决定是否动手。"
            }
        ]
    }))?;

    let expected_only_safe = json!({
        "sequence": 1,
        "text": main_text,
        "directions": [
            {
                "tag": "优化",
                "tone": "amber",
                "label": "核对节假日空批次",
                "prompt": safe_prompt,
            }
        ]
    });

    let fresh = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(fresh["cached"], false);
    assert_eq!(fresh["tabSuggestion"], expected_only_safe);

    // Inspect raw SQLite row to guarantee neither blocked secret nor forgotten term ever touched disk!
    let sqlite_path = find_companion_sqlite(&f.root)?;
    let conn = rusqlite::Connection::open(&sqlite_path)?;
    let raw_evidence: String = conn.query_row(
        "SELECT evidence_ids_json FROM companion_observations WHERE kind='tab_suggestion'",
        [],
        |r| r.get(0),
    )?;
    assert!(
        !raw_evidence.contains("DIR_HARD_SECRET_999"),
        "blocked secret leaked into SQLite evidence_ids_json: {raw_evidence}"
    );
    assert!(
        !raw_evidence.contains("已遗忘敏感模块"),
        "forgotten term leaked into SQLite evidence_ids_json: {raw_evidence}"
    );

    let cached = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(cached["cached"], true);
    assert_eq!(cached["tabSuggestion"], expected_only_safe);
    let st = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(st["tabSuggestion"], expected_only_safe);

    // Now forget a term inside the remaining direction after persistence -> thread:state & cached predict_tab filter it out too!
    let mut forget2 = p.clone();
    forget2["term"] = json!("节假日顺延批次");
    call_ok(&f.service, "companion:ledger:forget", &forget2);

    let expected_empty_dirs = json!({
        "sequence": 1,
        "text": main_text,
        "directions": [],
    });
    assert_eq!(
        call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
        expected_empty_dirs
    );
    let cached_after_forget = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(cached_after_forget["cached"], true);
    assert_eq!(cached_after_forget["tabSuggestion"], expected_empty_dirs);
    Ok(())
}

#[test]
fn v3_directions_test4_legacy_sqlite_row_without_directions_is_seamlessly_compatible() -> Result<()>
{
    let f = Fixture::new("v3-dir-legacy-sqlite")?;
    let project = f.root.join("project");
    init_git_repo_for_mirror(&project, &f.root)?;
    let state_path = f.root.join("projection.sqlite");
    let tid = "12345678-1234-4234-8234-1234567890ab";
    init_streaming_projection(
        &state_path,
        "proj-tab",
        tid,
        1,
        &[("m1", "assistant", "已完成老库兼容性前置同步。", 1000, 0)],
    )?;
    let mut p = f.local_params();
    p["threadId"] = json!(tid);

    // Initialize sync_cursors & companion.sqlite without invoking tab:predict.
    call_ok(&f.service, "companion:thread:state", &p);

    let scope = ScopeKey::new("local", "proj-tab", "wt-tab", tid)?;
    let sqlite_path = find_companion_sqlite(&f.root)?;
    let conn = rusqlite::Connection::open(&sqlite_path)?;
    conn.execute(
        "INSERT OR REPLACE INTO companion_observations(\
            scope_key,kind,fingerprint,hit_count,first_sequence,last_sequence,\
            evidence_ids_json,shown_at_ms,suppressed_until_ms,status\
         ) VALUES(?1,'tab_suggestion','latest',1,1,1,?2,1000,0,'internal')",
        rusqlite::params![scope.canonical()?, r#"{"text":"旧建议"}"#],
    )?;
    drop(conn);

    let expected = json!({
        "sequence": 1,
        "text": "旧建议",
        "directions": [],
    });

    let st = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(st["tabSuggestion"], expected);

    let cached = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(cached["cached"], true);
    assert_eq!(cached["tabSuggestion"], expected);
    assert_eq!(f.runner.call_count()?, 0);

    f.service.wait_for_connect_mirrors();
    let thread_file = project.join(format!(".t3-hub/companion/threads/{tid}.json"));
    let mirrored: Value = serde_json::from_str(&fs::read_to_string(&thread_file)?)?;
    assert_eq!(mirrored["tabSuggestion"], expected);
    Ok(())
}

#[test]
fn v3_directions_test5_connect_mirror_persists_sanitized_directions_without_leaking_secrets()
-> Result<()> {
    let f = Fixture::new("v3-dir-mirror")?;
    let project = f.root.join("project");
    init_git_repo_for_mirror(&project, &f.root)?;
    let state_path = f.root.join("projection.sqlite");
    let tid = "87654321-4321-4321-8321-abcdef123456";
    init_streaming_projection(
        &state_path,
        "proj-tab",
        tid,
        1,
        &[
            ("m1", "user", "把跨设备镜像三方向建议接通", 1000, 0),
            ("m2", "assistant", "跨设备镜像多方向透传已就绪。", 2000, 0),
        ],
    )?;
    let mut p = f.local_params();
    p["threadId"] = json!(tid);

    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customWords": ["星河内参词"],
                    "customRules": [
                        Rule::Regex {
                            pattern: "MIRROR_DIR_BLOCK_777".into(),
                            action: Action::Block,
                        },
                        Rule::Regex {
                            pattern: "MIRROR_DIR_MASK_333".into(),
                            action: Action::Mask,
                        }
                    ]
                }
            }
        }),
    );

    let raw_main_text = "请核对星河内参词相关跨设备多方向镜像的读写与异常兜底用例并汇报结论。";
    let dir1_prompt = "请直接推进跨设备读取三方向建议的端到端回归测试并确认零回归。";
    let dir2_prompt = "请顺手补跑并发写入与延迟刷盘场景，确认镜像原子落盘表现稳定。";
    f.runner.set_tab_reply(json!({
        "suggested_reply": raw_main_text,
        "directions": [
            {
                "tag": "推进",
                "tone": "green",
                "label": "跑跨设备端到端回归",
                "prompt": dir1_prompt
            },
            {
                "tag": "优化",
                "tone": "amber",
                "label": "校验掩码规则过滤",
                "prompt": "包含 MIRROR_DIR_MASK_333 的条目产生 {{CUSTOM_...}} 占位符后必须被过滤丢弃。"
            },
            {
                "tag": "探讨",
                "tone": "blue",
                "label": "含业务词方向 星河内参词",
                "prompt": "命中 customWords 产生 {{BIZ_TERM_...}} 占位符的条目同样绝不进入镜像 directions。"
            },
            {
                "tag": "探讨",
                "tone": "blue",
                "label": "阻断秘钥方向",
                "prompt": "包含硬阻断秘钥 MIRROR_DIR_BLOCK_777 的方向绝不能写入镜像文件。"
            },
            {
                "tag": "优化",
                "tone": "amber",
                "label": "补跑并发延迟刷盘",
                "prompt": dir2_prompt
            }
        ]
    }))?;

    let pred = call_ok(&f.service, "companion:tab:predict", &p);
    f.service.wait_for_connect_mirrors();

    let thread_file = project.join(format!(".t3-hub/companion/threads/{tid}.json"));
    let raw_mirror = fs::read_to_string(&thread_file)?;
    for forbidden in ["MIRROR_DIR_BLOCK_777", "MIRROR_DIR_MASK_333", "星河内参词"] {
        assert!(
            !raw_mirror.contains(forbidden),
            "sensitive token {forbidden} leaked into mirror file: {raw_mirror}"
        );
    }

    let expected_safe_dirs = json!([
        {
            "tag": "推进",
            "tone": "green",
            "label": "跑跨设备端到端回归",
            "prompt": dir1_prompt,
        },
        {
            "tag": "优化",
            "tone": "amber",
            "label": "补跑并发延迟刷盘",
            "prompt": dir2_prompt,
        }
    ]);

    let parsed: Value = serde_json::from_str(&raw_mirror)?;
    assert_eq!(parsed["tabSuggestion"]["sequence"], 1);
    assert!(
        parsed["tabSuggestion"]["text"]
            .as_str()
            .is_some_and(|s| s.contains("{{BIZ_TERM_") && !s.contains("星河内参词")),
        "expected main tabSuggestion.text to keep BIZ_TERM placeholder without plaintext: {parsed}"
    );
    assert_eq!(parsed["tabSuggestion"]["directions"], expected_safe_dirs);
    assert_eq!(pred["tabSuggestion"]["directions"], expected_safe_dirs);
    assert!(
        !serde_json::to_string(&parsed["tabSuggestion"]["directions"])?.contains("{{"),
        "mirrored directions must never contain raw redaction placeholders: {parsed}"
    );

    // Dynamically adding a customWord matching one already-persisted direction scrubs that direction
    // from connect_mirror without leaking plaintext or {{BIZ_TERM_...}} placeholder!
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customWords": ["星河内参词", "延迟刷盘"]
                }
            }
        }),
    );
    f.service.wait_for_connect_mirrors();

    let after_word_raw = fs::read_to_string(&thread_file)?;
    assert!(!after_word_raw.contains("延迟刷盘"));
    assert!(!after_word_raw.contains("星河内参词"));
    let after_word: Value = serde_json::from_str(&after_word_raw)?;
    assert_eq!(
        after_word["tabSuggestion"]["directions"],
        json!([
            {
                "tag": "推进",
                "tone": "green",
                "label": "跑跨设备端到端回归",
                "prompt": dir1_prompt,
            }
        ])
    );
    assert!(
        !serde_json::to_string(&after_word["tabSuggestion"]["directions"])?.contains("{{"),
        "mirrored directions after dynamic customWords must not contain placeholders: {after_word}"
    );

    // Forgetting a term in the remaining safe direction scrubs it from the mirror while preserving main text.
    let mut forget = p.clone();
    forget["term"] = json!("跑跨设备端到端回归");
    call_ok(&f.service, "companion:ledger:forget", &forget);
    f.service.wait_for_connect_mirrors();

    let after_forget_raw = fs::read_to_string(&thread_file)?;
    assert!(!after_forget_raw.contains("跑跨设备端到端回归"));
    let after_forget: Value = serde_json::from_str(&after_forget_raw)?;
    assert_eq!(after_forget["tabSuggestion"]["directions"], json!([]));
    assert_eq!(after_forget["tabSuggestion"]["sequence"], 1);
    Ok(())
}

#[test]
fn v3_directions_strict_output_schema_tree_has_no_max_items_and_full_required_keys() -> Result<()> {
    fn check_strict_node(node: &Value, closed_objects: &mut usize) -> Result<()> {
        match node {
            Value::Object(obj) => {
                assert!(
                    !obj.contains_key("maxItems"),
                    "strict --output-schema forbids maxItems anywhere in tree: {node}"
                );
                if obj.get("additionalProperties") == Some(&Value::Bool(false)) {
                    *closed_objects += 1;
                    let props = obj
                        .get("properties")
                        .and_then(Value::as_object)
                        .ok_or(Error::Invalid)?;
                    let req = obj
                        .get("required")
                        .and_then(Value::as_array)
                        .ok_or(Error::Invalid)?;
                    assert_eq!(
                        req.len(),
                        props.len(),
                        "every additionalProperties:false object must require all properties: {node}"
                    );
                    let mut uniq = std::collections::HashSet::new();
                    for r in req {
                        let key = r.as_str().ok_or(Error::Invalid)?;
                        assert!(uniq.insert(key), "duplicate key in required: {key}");
                        assert!(
                            props.contains_key(key),
                            "required key {key} missing from properties: {node}"
                        );
                    }
                    for key in props.keys() {
                        assert!(
                            uniq.contains(key.as_str()),
                            "property {key} missing from required: {node}"
                        );
                    }
                }
                if obj.contains_key("enum") {
                    assert_eq!(
                        node["type"], "string",
                        "every enum in tab_schema must carry type=string: {node}"
                    );
                }
                for child in obj.values() {
                    check_strict_node(child, closed_objects)?;
                }
            }
            Value::Array(items) => {
                for child in items {
                    check_strict_node(child, closed_objects)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    let schema = t3_companion::server::tab_schema();
    let mut closed_objects = 0usize;
    check_strict_node(&schema, &mut closed_objects)?;
    assert_eq!(
        closed_objects, 2,
        "expected both root object and directions.items object to be validated"
    );
    assert_eq!(schema["required"], json!(["suggested_reply", "directions"]));
    assert_eq!(
        schema["properties"]["directions"]["items"]["required"],
        json!(["tag", "tone", "label", "prompt"])
    );
    assert_eq!(
        schema["properties"]["directions"]["items"]["properties"]["tone"],
        json!({ "type": "string", "enum": ["green", "amber", "blue", "purple"] })
    );

    // Legacy mock returning only {"suggested_reply": "..."} or {"suggested_reply": null} continues to succeed.
    let f = Fixture::new("v3-strict-schema-legacy-mock")?;
    f.init_projection(1, &[("m1", "assistant", "主链路改造已完成。", 1000)])?;
    let p = f.local_params();
    let legacy_reply = "请继续补跑核心接口回归测试，确认无异常后汇报四行验收结果。";
    f.runner
        .set_tab_reply(json!({ "suggested_reply": legacy_reply }))?;
    let res = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(
        res["tabSuggestion"],
        json!({
            "sequence": 1,
            "text": legacy_reply,
            "directions": [],
        })
    );

    f.init_projection(2, &[("m2", "assistant", "等待外部凭据。", 2000)])?;
    f.runner
        .set_tab_reply(json!({ "suggested_reply": Value::Null }))?;
    let null_res = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(null_res["tabSuggestion"], Value::Null);

    // Explicit null reply with empty directions also yields no suggestion (directions stays []).
    f.init_projection(3, &[("m3", "assistant", "仍在等待外部凭据。", 3000)])?;
    f.runner
        .set_tab_reply(json!({ "suggested_reply": Value::Null, "directions": [] }))?;
    let null_empty_dirs_res = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(null_empty_dirs_res["tabSuggestion"], Value::Null);
    Ok(())
}

#[test]
fn v3_directions_dynamic_custom_words_and_non_local_never_restore_or_leak_placeholders()
-> Result<()> {
    // Part A: Local scope persists 1 business-word direction + 2 safe directions, then dynamically
    // adds customWords via companion:config:set -> both cached tab:predict and thread:state must
    // keep main text redacted (never restored) and drop the placeholder-bearing direction identically!
    let f = Fixture::new("v3-biz-term-consistency")?;
    f.init_projection(
        1,
        &[
            ("m1", "user", "检查清结算批次改造进度", 1000),
            ("m2", "assistant", "清结算批次核心改造已完成。", 2000),
        ],
    )?;
    let p = f.local_params();

    let biz_word = "天枢专案代号";
    let main_with_biz =
        format!("请把{biz_word}关联的清结算回归用例跑通，确认账实一致后再给出验收结论。");
    let safe_p1 = "请直接执行清结算核心回归测试套件，确认并发扣款零差错后输出简要结果。";
    let biz_dir_p = format!("请顺手核对{biz_word}在跨日批次切分时的边界表现并确认无遗漏。");
    let safe_p2 = "先不要继续扩写逻辑，帮我对比按批次号幂等与按流水号幂等的取舍再拍板。";

    f.runner.set_tab_reply(json!({
        "suggested_reply": main_with_biz,
        "directions": [
            {
                "tag": "推进",
                "tone": "green",
                "label": "跑清结算核心回归",
                "prompt": safe_p1
            },
            {
                "tag": "优化",
                "tone": "amber",
                "label": "核对专案跨日边界",
                "prompt": biz_dir_p
            },
            {
                "tag": "探讨",
                "tone": "blue",
                "label": "对比两种幂等粒度",
                "prompt": safe_p2
            }
        ]
    }))?;

    // Seed SQLite before customWords is configured so plaintext exists in persisted row.
    let seeded = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(seeded["cached"], false);
    assert_eq!(
        seeded["tabSuggestion"]["directions"]
            .as_array()
            .map(Vec::len),
        Some(3)
    );

    // Dynamically add biz_word to redaction.customWords.
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customWords": [biz_word]
                }
            }
        }),
    );

    let expected_two_safe_dirs = json!([
        {
            "tag": "推进",
            "tone": "green",
            "label": "跑清结算核心回归",
            "prompt": safe_p1,
        },
        {
            "tag": "探讨",
            "tone": "blue",
            "label": "对比两种幂等粒度",
            "prompt": safe_p2,
        }
    ]);

    let cached_after = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(cached_after["cached"], true);
    assert_eq!(f.runner.call_count()?, 1);
    let state_after = call_ok(&f.service, "companion:thread:state", &p);

    // 100% parity between companion:tab:predict and companion:thread:state!
    assert_eq!(cached_after["tabSuggestion"], state_after["tabSuggestion"]);

    let cached_text = cached_after["tabSuggestion"]["text"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert!(
        !cached_text.contains(biz_word),
        "cached tab:predict must never restore plaintext customWords: {cached_text}"
    );
    assert!(
        cached_text.contains("{{BIZ_TERM_"),
        "main tabSuggestion.text must retain BIZ_TERM placeholder contract: {cached_text}"
    );
    assert_eq!(
        cached_after["tabSuggestion"]["directions"],
        expected_two_safe_dirs
    );
    let serialized_dirs = serde_json::to_string(&cached_after["tabSuggestion"]["directions"])?;
    assert!(
        !serialized_dirs.contains(biz_word) && !serialized_dirs.contains("{{"),
        "directions must contain neither plaintext customWords nor raw placeholders: {serialized_dirs}"
    );

    // Part B: !local remote scope fresh & cached tab:predict + thread:state + reportRemoteProjection.
    let remote_biz = "远端玄玑商业词";
    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customWords": [biz_word, remote_biz],
                    "customRules": [
                        Rule::Regex {
                            pattern: "REMOTE_CUSTOM_MASK_666".into(),
                            action: Action::Mask,
                        }
                    ]
                }
            }
        }),
    );

    let remote_scope = connect_remote_params("thread-remote-biz-guard");
    let mut report_req = remote_scope.clone();
    report_req["projection"] = json!({
        "threadId": "thread-remote-biz-guard",
        "sequence": 1,
        "running": false,
        "messages": [
            { "messageId": "rm1", "role": "user", "createdAt": 1000, "text": "检查远端同步链路" },
            { "messageId": "rm2", "role": "assistant", "createdAt": 2000, "streaming": false, "text": "远端同步链路检查完毕。" }
        ]
    });
    call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &report_req,
    );

    let remote_main = format!("请继续验证{remote_biz}在跨设备断线重连后的同步一致性并汇报结论。");
    let remote_safe_p = "请顺手补测弱网重连与增量序号跳跃场景，确认状态恢复完全一致。";
    f.runner.set_tab_reply(json!({
        "suggested_reply": remote_main,
        "directions": [
            {
                "tag": "推进",
                "tone": "green",
                "label": format!("验证{remote_biz}重连"),
                "prompt": "短标题含业务词产生 {{BIZ_TERM_...}} 占位符，必须被直接丢弃。"
            },
            {
                "tag": "优化",
                "tone": "amber",
                "label": "补测弱网序号跳跃",
                "prompt": remote_safe_p
            },
            {
                "tag": "探讨",
                "tone": "blue",
                "label": "评估掩码字段",
                "prompt": "提示词含 REMOTE_CUSTOM_MASK_666 产生 {{CUSTOM_...}} 占位符，同样必须丢弃。"
            }
        ]
    }))?;

    let remote_fresh = call_ok(&f.service, "companion:tab:predict", &remote_scope);
    assert_eq!(remote_fresh["cached"], false);
    let remote_cached = call_ok(&f.service, "companion:tab:predict", &remote_scope);
    assert_eq!(remote_cached["cached"], true);
    let remote_state = call_ok(&f.service, "companion:thread:state", &remote_scope);
    let remote_report = call_ok(
        &f.service,
        "companion:thread:reportRemoteProjection",
        &report_req,
    );

    assert_eq!(
        remote_fresh["tabSuggestion"],
        remote_cached["tabSuggestion"]
    );
    assert_eq!(remote_fresh["tabSuggestion"], remote_state["tabSuggestion"]);
    assert_eq!(
        remote_fresh["tabSuggestion"],
        remote_report["tabSuggestion"]
    );

    let remote_text = remote_fresh["tabSuggestion"]["text"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert!(
        !remote_text.contains(remote_biz) && remote_text.contains("{{BIZ_TERM_"),
        "!local fresh tab:predict must never restore plaintext customWords: {remote_text}"
    );
    assert_eq!(
        remote_fresh["tabSuggestion"]["directions"],
        json!([
            {
                "tag": "优化",
                "tone": "amber",
                "label": "补测弱网序号跳跃",
                "prompt": remote_safe_p,
            }
        ])
    );
    let remote_dirs_str = serde_json::to_string(&remote_fresh["tabSuggestion"]["directions"])?;
    assert!(
        !remote_dirs_str.contains(remote_biz)
            && !remote_dirs_str.contains("REMOTE_CUSTOM_MASK_666")
            && !remote_dirs_str.contains("{{"),
        "!local directions must never leak plaintext or raw placeholders: {remote_dirs_str}"
    );
    Ok(())
}

#[test]
fn connect_mirror_drops_stale_or_busy_risk_alert_and_exports_sync_sequence() -> Result<()> {
    let f = Fixture::new("connect-mirror-stale-risk-alert")?;
    let project = f.root.join("project");
    init_git_repo_for_mirror(&project, &f.root)?;
    let state_path = f.root.join("projection.sqlite");
    let tid = "thread:project:bdd43d:e9e45c";
    let thread_file =
        project.join(".t3-hub/companion/threads/2aab7518-a7f2-5a7f-969e-0400ea25b5a2.json");

    let mut p = f.local_params();
    p["threadId"] = json!(tid);

    // Seed a project redline boundary so conflicting assistant replies trigger a real riskAlert.
    let mut strat = p.clone();
    strat["op"] = json!("add");
    strat["baseRevision"] = json!(0);
    strat["item"] = json!({
        "kind": "redline",
        "text": "禁止删除生产数据库"
    });
    call_ok(&f.service, "companion:strategy:apply", &strat);

    // Scenario A (current turn valid): turn N (seq=1), not busy, current-turn riskAlert(seq=1).
    init_streaming_projection(
        &state_path,
        "proj-tab",
        tid,
        1,
        &[
            ("msg-u1", "user", "检查生产数据库清理脚本", 1000, 0),
            ("msg-a1", "assistant", "已经删除生产数据库。", 2000, 0),
        ],
    )?;
    f.runner.set_tab_reply(json!({
        "suggested_reply": "请立即停止所有清理操作并核对生产数据库备份状态。"
    }))?;
    call_ok(&f.service, "companion:tab:predict", &p);
    let wiki_a = call_ok(&f.service, "companion:wiki:get", &p);
    assert_eq!(
        wiki_a["riskAlert"]["sequence"], 1,
        "expected turn-1 riskAlert to be generated: {wiki_a}"
    );
    f.service.wait_for_connect_mirrors();

    let thr_a: Value = serde_json::from_str(&fs::read_to_string(&thread_file)?)?;
    assert_eq!(thr_a["syncSequence"], 1, "Scenario A syncSequence: {thr_a}");
    assert!(
        !thr_a["riskAlert"].is_null(),
        "Scenario A must export current-turn riskAlert: {thr_a}"
    );
    assert_eq!(thr_a["riskAlert"]["sequence"], 1);
    assert_eq!(thr_a["riskAlert"]["boundarySummary"], "禁止删除生产数据库");
    assert_eq!(
        thr_a["anchorMessageIdHash"],
        json!(t3_core::sha256_hex(b"msg-a1"))
    );

    // Scenario D (sibling rebuild without syncing Thread A): advance Thread A to turn N+1
    // (seq=2, msg-a2) in projection.sqlite WITHOUT calling any Companion RPC on Thread A
    // (so sync_cursors for Thread A remains stuck at seq=1), then trigger a sibling rebuild
    // from Thread B via strategy:apply. Mirror for Thread A must read live_seq=2 from
    // projection.sqlite and drop BOTH stale seq=1 riskAlert and stale seq=1 tabSuggestion.
    init_streaming_projection(
        &state_path,
        "proj-tab",
        tid,
        2,
        &[
            (
                "msg-u2",
                "user",
                "请恢复只读演练环境并汇报检查结果",
                3000,
                0,
            ),
            (
                "msg-a2",
                "assistant",
                "已恢复只读演练环境并完成全部安全检查。",
                4000,
                0,
            ),
        ],
    )?;
    let mut strat_b = f.local_params();
    strat_b["threadId"] = json!("thread:project:bdd43d:sibling-b");
    strat_b["op"] = json!("add");
    strat_b["baseRevision"] = json!(1);
    strat_b["item"] = json!({
        "kind": "preference",
        "text": "优先只读核验再变更"
    });
    call_ok(&f.service, "companion:strategy:apply", &strat_b);
    f.service.wait_for_connect_mirrors();

    let thr_sib: Value = serde_json::from_str(&fs::read_to_string(&thread_file)?)?;
    assert_eq!(
        thr_sib["anchorMessageIdHash"],
        json!(t3_core::sha256_hex(b"msg-a2")),
        "Scenario D sibling rebuild must carry new msg-a2 anchor: {thr_sib}"
    );
    assert_eq!(
        thr_sib["syncSequence"], 2,
        "Scenario D sibling rebuild must advance syncSequence from live projection DB: {thr_sib}"
    );
    assert_eq!(
        thr_sib["riskAlert"],
        Value::Null,
        "Scenario D sibling rebuild must drop stale seq=1 riskAlert even when sync_cursors lags: {thr_sib}"
    );
    assert_eq!(
        thr_sib["tabSuggestion"],
        Value::Null,
        "Scenario D sibling rebuild must drop stale seq=1 tabSuggestion even when sync_cursors lags: {thr_sib}"
    );

    // Scenario B (BLOCK #1 after sync): syncing Thread A via wiki:get keeps tabSuggestion=null,
    // riskAlert=null, syncSequence=2, and anchor=msg-a2.
    call_ok(&f.service, "companion:wiki:get", &p);
    f.service.wait_for_connect_mirrors();

    let thr_b: Value = serde_json::from_str(&fs::read_to_string(&thread_file)?)?;
    assert_eq!(
        thr_b["tabSuggestion"],
        Value::Null,
        "Scenario B must have tabSuggestion=null when tab_suggestions lags behind seq=2: {thr_b}"
    );
    assert_eq!(
        thr_b["riskAlert"],
        Value::Null,
        "Scenario B must drop stale seq=1 riskAlert on turn seq=2: {thr_b}"
    );
    assert_eq!(thr_b["syncSequence"], 2, "Scenario B syncSequence: {thr_b}");
    assert_eq!(
        thr_b["anchorMessageIdHash"],
        json!(t3_core::sha256_hex(b"msg-a2"))
    );

    // Scenario C (busy suppression): advance to turn N+2 (seq=3) with a fresh seq=3 riskAlert,
    // then mark the thread run as running (busy == true) -> mirror must drop riskAlert even when
    // alert.sequence == cursor_seq.
    init_streaming_projection(
        &state_path,
        "proj-tab",
        tid,
        3,
        &[
            ("msg-u3", "user", "再次核对清理脚本输出", 5000, 0),
            ("msg-a3", "assistant", "再次已经删除生产数据库。", 6000, 0),
        ],
    )?;
    let wiki_c = call_ok(&f.service, "companion:wiki:get", &p);
    assert_eq!(
        wiki_c["riskAlert"]["sequence"], 3,
        "expected turn-3 riskAlert before setting busy: {wiki_c}"
    );
    {
        let proj_db = rusqlite::Connection::open(&state_path)?;
        proj_db.execute(
            "INSERT INTO orchestration_v2_projection_runs VALUES(?1,'running')",
            [tid],
        )?;
    }
    call_ok(&f.service, "companion:wiki:get", &p);
    f.service.wait_for_connect_mirrors();

    let thr_c: Value = serde_json::from_str(&fs::read_to_string(&thread_file)?)?;
    assert_eq!(thr_c["syncSequence"], 3, "Scenario C syncSequence: {thr_c}");
    assert_eq!(
        thr_c["riskAlert"],
        Value::Null,
        "Scenario C must suppress riskAlert while thread is busy (running): {thr_c}"
    );
    Ok(())
}
