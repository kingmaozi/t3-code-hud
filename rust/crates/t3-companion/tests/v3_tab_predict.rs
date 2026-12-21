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
        json!({"sequence": 1, "text": suggestion})
    );
    assert!(out.get("executionDraft").is_none());

    // Verify fast-track runner settings & minimal 1-field schema.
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
        assert_eq!(schema["required"], json!(["suggested_reply"]));
        assert_eq!(
            schema["properties"]["suggested_reply"],
            json!({"anyOf": [{"type": "string"}, {"type": "null"}]})
        );
        assert!(call.prompt.contains("订单导出"));
    }

    // Persisted in SQLite, readable at 0ms by thread:state and after Service reopen,
    // without touching analyzedThrough or observations.
    let st_after = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st_after["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion})
    );
    assert_eq!(st_after["analyzedThrough"], 0);
    assert_eq!(st_after["observations"].as_array().map(Vec::len), Some(0));

    let reopened = Service::new(&f.root, f.runner.clone())?;
    let st_reopened = call_ok(&reopened, "companion:thread:state", &p);
    assert_eq!(
        st_reopened["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion})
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
        json!({"sequence": 1, "text": suggestion})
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
        json!({"sequence": 1, "text": suggestion})
    );
    assert_eq!(f.runner.call_count()?, 1);

    // Follow-up request hits persisted cache with 0 additional LLM calls.
    let third = call_ok(&f.service, "companion:tab:predict", &p);
    assert_eq!(third["cached"], true);
    assert_eq!(
        third["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion})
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
        json!({"sequence": 1, "text": suggestion})
    );

    // Returning to the thread recovers the persisted suggestion at 0ms via thread:state.
    let st = call_ok(&f.service, "companion:thread:state", &p);
    assert_eq!(
        st["tabSuggestion"],
        json!({"sequence": 1, "text": suggestion})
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
        json!({"sequence": 1, "text": fast_suggestion})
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
        json!({"sequence": 1, "text": fast_suggestion}),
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
        json!({"sequence": 1, "text": fast_suggestion})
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
            json!({"sequence": 1, "text": slow_suggestion})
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
            json!({"sequence": 1, "text": fast_suggestion})
        );
        assert_eq!(
            call_ok(&f.service, "companion:thread:state", &p)["tabSuggestion"],
            json!({"sequence": 1, "text": fast_suggestion})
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
            json!({"sequence": 2, "text": seq2_suggestion})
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
            json!({"sequence": 2, "text": seq2_suggestion}),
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
        json!({ "sequence": 1, "text": suggestion })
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
        json!({ "sequence": 1, "text": suggestion })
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
    assert_eq!(st1["tabSuggestion"], json!({ "sequence": 1, "text": s1 }));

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
        json!({ "sequence": 2, "text": s2 })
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
        json!({ "sequence": 1, "text": suggestion }),
        "expected Condvar wake-up well under 5s interval (elapsed={wake_elapsed:?})"
    );
    assert_eq!(f.runner.call_count()?, 1);
    Ok(())
}
