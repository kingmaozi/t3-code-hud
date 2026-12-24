use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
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
    server::{Service, prompt_enrich_schema},
    *,
};

struct RecordedCall {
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
struct EnrichMockRunner {
    calls: Mutex<Vec<RecordedCall>>,
    schema_reply_raw: Mutex<Option<String>>,
    analyze_reply: Mutex<Option<Value>>,
    gate: Mutex<Option<Arc<Gate>>>,
    run_calls: AtomicUsize,
    schema_calls: AtomicUsize,
}

impl EnrichMockRunner {
    fn set_enrich_reply(&self, value: Value) -> Result<()> {
        *self
            .schema_reply_raw
            .lock()
            .map_err(|_| Error::Unavailable)? = Some(value.to_string());
        Ok(())
    }

    fn set_enrich_raw_text(&self, text: impl Into<String>) -> Result<()> {
        *self
            .schema_reply_raw
            .lock()
            .map_err(|_| Error::Unavailable)? = Some(text.into());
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

    fn total_calls(&self) -> Result<usize> {
        Ok(self.calls.lock().map_err(|_| Error::Unavailable)?.len())
    }
}

impl CompanionRunner for EnrichMockRunner {
    fn run(&self, _settings: &Settings, prompt: &str, cancel: &AtomicBool) -> Result<Output> {
        self.run_calls.fetch_add(1, Ordering::AcqRel);
        self.calls
            .lock()
            .map_err(|_| Error::Unavailable)?
            .push(RecordedCall {
                prompt: prompt.to_owned(),
                schema: None,
            });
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
                    "verdict": "missing_items",
                    "text": "已按既有单条重写模式整理好指令。",
                    "suggested_reply": "请把订单导出时间范围校验补齐并跑通回归验证。",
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
        _settings: &Settings,
        prompt: &str,
        schema: &Value,
        cancel: &AtomicBool,
    ) -> Result<Output> {
        self.schema_calls.fetch_add(1, Ordering::AcqRel);
        self.calls
            .lock()
            .map_err(|_| Error::Unavailable)?
            .push(RecordedCall {
                prompt: prompt.to_owned(),
                schema: Some(schema.clone()),
            });
        let active_gate = self.gate.lock().map_err(|_| Error::Unavailable)?.clone();
        if let Some(gate) = active_gate {
            gate.block_until_released_or_cancelled(cancel, Duration::from_secs(5));
        }
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        let text = self
            .schema_reply_raw
            .lock()
            .map_err(|_| Error::Unavailable)?
            .clone()
            .unwrap_or_else(|| {
                json!({
                    "summary": "已结合项目红线补齐空输入与回滚验收。",
                    "gaps": [
                        { "category": "边界条件", "point": "补齐空区间与跨月边界校验" }
                    ],
                    "variants": [
                        {
                            "id": "recommended",
                            "tone": "green",
                            "label": "稳妥落地版（推荐）",
                            "focus": "贴合既有架构并补齐验证",
                            "prompt": "请按项目现有模块补齐导出时间范围校验并验证跨月场景。"
                        },
                        {
                            "id": "rigorous",
                            "tone": "amber",
                            "label": "严谨防漏版",
                            "focus": "覆盖并发与异常回滚",
                            "prompt": "请全面加固导出时间筛选边界、并发幂等与失败回滚并补齐单测。"
                        },
                        {
                            "id": "quick",
                            "tone": "blue",
                            "label": "精简快验版",
                            "focus": "最小闭环快速验证",
                            "prompt": "请仅做最小改动跑通导出时间筛选闭环并验证核心用例。"
                        }
                    ]
                })
                .to_string()
            });
        Ok(Output {
            text,
            usage: Usage::default(),
        })
    }
}

struct Fixture {
    root: PathBuf,
    service: Arc<Service>,
    runner: Arc<EnrichMockRunner>,
}

impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_nanos();
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("v3-enrich-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(root.join("project"))?;
        let runner = Arc::new(EnrichMockRunner::default());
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
            "projectId": "proj-enrich",
            "worktreeId": "wt-enrich",
            "threadId": "thread-enrich",
            "projectRoot": self.root.join("project"),
            "statePath": self.root.join("projection.sqlite"),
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
            "INSERT OR IGNORE INTO orchestration_v2_projection_threads VALUES('thread-enrich','proj-enrich')",
            [],
        )?;
        db.execute(
            "INSERT INTO orchestration_events VALUES('thread','thread-enrich',?)",
            [seq],
        )?;
        for (id, role, text, ts) in messages {
            db.execute(
                "INSERT INTO orchestration_v2_projection_messages VALUES('thread-enrich',?,?,?,?)",
                rusqlite::params![id, role, json!({"text": text}).to_string(), ts],
            )?;
        }
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.service.wait_for_connect_mirrors();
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

fn find_companion_sqlite(hub_root: &Path) -> Result<PathBuf> {
    let companion_dir = hub_root.join("companion");
    for entry in fs::read_dir(&companion_dir)? {
        let candidate = entry?.path().join("companion.sqlite");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(Error::Unavailable)
}

fn assert_strict_runner_schema(node: &Value, path: &str) -> Result<()> {
    const FORBIDDEN_KEYS: [&str; 4] = ["maxItems", "minItems", "minLength", "maxLength"];
    match node {
        Value::Object(map) => {
            for forbidden in FORBIDDEN_KEYS {
                assert!(
                    !map.contains_key(forbidden),
                    "forbidden schema keyword `{forbidden}` at {path}"
                );
            }
            if map.get("enum").is_some() {
                assert_eq!(
                    map.get("type").and_then(Value::as_str),
                    Some("string"),
                    "enum field at {path} must specify `\"type\": \"string\"`"
                );
            }
            if map.get("type").and_then(Value::as_str) == Some("object") {
                assert_eq!(
                    map.get("additionalProperties"),
                    Some(&Value::Bool(false)),
                    "object at {path} must set `additionalProperties: false`"
                );
                let props = map
                    .get("properties")
                    .and_then(Value::as_object)
                    .ok_or(Error::Invalid)?;
                let req = map
                    .get("required")
                    .and_then(Value::as_array)
                    .ok_or(Error::Invalid)?;
                let prop_keys: HashSet<&str> = props.keys().map(String::as_str).collect();
                let mut req_keys = HashSet::with_capacity(req.len());
                for entry in req {
                    req_keys.insert(entry.as_str().ok_or(Error::Invalid)?);
                }
                assert_eq!(
                    req_keys.len(),
                    req.len(),
                    "duplicate required keys at {path}"
                );
                assert_eq!(
                    prop_keys, req_keys,
                    "object at {path} must list every property in `required`"
                );
            }
            for (k, child) in map {
                assert_strict_runner_schema(child, &format!("{path}.{k}"))?;
            }
        }
        Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                assert_strict_runner_schema(child, &format!("{path}[{idx}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[test]
fn schema_redlines_and_status_feature_probe() -> Result<()> {
    let schema = prompt_enrich_schema();
    assert_strict_runner_schema(&schema, "$")?;
    assert_eq!(schema["required"], json!(["summary", "gaps", "variants"]));
    assert_eq!(
        schema["properties"]["variants"]["items"]["properties"]["id"]["enum"],
        json!(["recommended", "rigorous", "quick", "poteto_a", "poteto_b"])
    );
    assert_eq!(
        schema["properties"]["variants"]["items"]["properties"]["tone"]["enum"],
        json!(["green", "amber", "blue", "purple", "violet"])
    );

    let f = Fixture::new("status-probe")?;
    let status = call_ok(&f.service, "companion:status", &json!({}));
    assert_eq!(status["features"]["promptEnrich"], true);
    assert_eq!(status["features"]["privateWiki"], true);
    assert_eq!(status["features"]["privateMemory"], true);
    assert_eq!(status["features"]["grill"], true);
    assert_eq!(status["features"]["executionPermit"], true);
    Ok(())
}

#[test]
fn legacy_rewrite_without_enrich_mode_preserves_existing_behavior() -> Result<()> {
    let f = Fixture::new("legacy-rewrite")?;
    f.init_projection(1, &[("m1", "user", "帮我重构导出接口", 1000)])?;
    let p = f.local_params();

    f.runner.set_analyze_reply(json!({
        "type": "Final",
        "schema_version": 3,
        "verdict": "missing_items",
        "text": "已按既有单条重写模式整理好指令。",
        "suggested_reply": "请把订单导出时间范围校验补齐并跑通回归验证。",
        "refs": []
    }))?;
    let mut req_no_mode = p.clone();
    req_no_mode["text"] = json!("把导出接口加上分页");
    let out1 = call_ok(&f.service, "companion:rewrite", &req_no_mode);
    assert!(out1.get("enrich").is_none());
    assert_eq!(out1["analysis"]["type"], "Final");
    assert_eq!(
        out1["analysis"]["suggested_reply"],
        "请把订单导出时间范围校验补齐并跑通回归验证。"
    );

    let mut req_other_mode = p.clone();
    req_other_mode["mode"] = json!("rewrite_prompt");
    req_other_mode["text"] = json!("把导出接口加上分页与排序");
    let out2 = call_ok(&f.service, "companion:rewrite", &req_other_mode);
    assert!(out2.get("enrich").is_none());
    assert_eq!(out2["analysis"]["type"], "Final");

    assert_eq!(f.runner.run_calls.load(Ordering::Acquire), 2);
    assert_eq!(f.runner.schema_calls.load(Ordering::Acquire), 0);

    // Legacy rewrite still commits side-chat history as before.
    let history = call_ok(&f.service, "companion:chat:history", &p);
    assert!(
        history["total"].as_u64().unwrap_or_default() >= 2,
        "legacy rewrite should keep writing chat_history: {history}"
    );
    Ok(())
}

#[test]
fn enrich_rejects_empty_or_blocked_input_with_zero_runner_calls() -> Result<()> {
    let f = Fixture::new("reject-empty-blocked")?;
    f.init_projection(1, &[("m1", "user", "初始化项目", 1000)])?;
    let p = f.local_params();

    for bad_text in [json!(""), json!("   \n\t  "), Value::Null] {
        let mut req = p.clone();
        req["mode"] = json!("enrich");
        if !bad_text.is_null() {
            req["text"] = bad_text;
        }
        let err = f.service.dispatch("companion:rewrite", &req);
        assert_eq!(err["ok"], false, "expected failure for {req}: {err}");
        assert_eq!(err["code"], "INVALID_PARAMS", "unexpected code: {err}");
    }
    assert_eq!(f.runner.total_calls()?, 0);

    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [Rule::Regex {
                        pattern: "INPUT_HARD_BLOCK_888".into(),
                        action: Action::Block,
                    }]
                }
            }
        }),
    );

    let mut blocked_req = p;
    blocked_req["mode"] = json!("enrich");
    blocked_req["text"] = json!("请帮我接入 INPUT_HARD_BLOCK_888 密钥做鉴权");
    let blocked = f.service.dispatch("companion:rewrite", &blocked_req);
    assert_eq!(blocked["ok"], false);
    assert_eq!(blocked["code"], "REDACTION_BLOCKED");
    assert_eq!(f.runner.total_calls()?, 0);
    Ok(())
}

#[test]
fn enrich_injects_context_normalizes_five_directions_never_writes_chat_history_and_cancels()
-> Result<()> {
    let f = Fixture::new("enrich-full")?;
    fs::write(
        f.root.join("project/README.md"),
        "# 订单导出中心\n核心架构：采用流式游标分页，禁止全表加载到内存。\n",
    )?;
    f.init_projection(
        2,
        &[
            ("m1", "user", "严禁改动旧版账单表字段命名", 1000),
            (
                "m2",
                "assistant",
                "已确认保留旧版账单表全部列名与兼容视图。",
                2000,
            ),
        ],
    )?;
    let p = f.local_params();

    // Sync initial state, add strategy redline & goal, and lock human constraint m1.
    let st0 = call_ok(&f.service, "companion:thread:state", &p);
    let mut add_goal = p.clone();
    add_goal["op"] = json!("add");
    add_goal["baseRevision"] = json!(0);
    add_goal["item"] = json!({"kind": "goal", "text": "所有导出接口耗时控制在2秒内"});
    let card1 = call_ok(&f.service, "companion:strategy:apply", &add_goal);

    let mut add_redline = p.clone();
    add_redline["op"] = json!("add");
    add_redline["baseRevision"] = card1["revision"].clone();
    add_redline["item"] = json!({"kind": "redline", "text": "严禁引入外部付费队列组件"});
    call_ok(&f.service, "companion:strategy:apply", &add_redline);

    let mut lock_req = p.clone();
    lock_req["op"] = json!("addLockedConstraint");
    lock_req["baseRevision"] = st0["sessionRevision"].clone();
    lock_req["messageId"] = json!("m1");
    call_ok(&f.service, "companion:session:apply", &lock_req);

    // Check DB side-chat exchange count BEFORE enrich.
    let sqlite_path = find_companion_sqlite(&f.root)?;
    let count_exchanges = || -> Result<i64> {
        let conn = rusqlite::Connection::open(&sqlite_path)?;
        Ok(conn.query_row("SELECT count(*) FROM companion_exchanges", [], |r| r.get(0))?)
    };
    assert_eq!(count_exchanges()?, 0);
    assert_eq!(
        call_ok(&f.service, "companion:chat:history", &p)["total"],
        0
    );

    let long_summary = "补".repeat(185);
    let long_cat = "分类超长测试甲乙丙丁戊己庚辛壬癸子丑寅卯";
    let long_point = "要".repeat(165);
    let long_label = "标".repeat(35);
    let long_focus = "侧".repeat(100);
    let long_prompt_1 = format!("```markdown\n{}\n```", "稳".repeat(1850));
    let dup_prompt_1 = format!("  {}  ", "稳".repeat(1850));

    let fenced_reply = format!(
        "```json\n{}\n```",
        json!({
            "summary": long_summary,
            "gaps": [
                { "category": "   ", "point": "空分类应被过滤" },
                { "category": "空要点", "point": "   " },
                { "category": long_cat, "point": long_point },
                { "category": "重复项", "point": "要".repeat(140) },
                { "category": "边界二", "point": "处理空时间区间与跨时区偏移" },
                { "category": "防偏离三", "point": "复用现有流式游标分页不建新表" },
                { "category": "并发四", "point": "同一用户重复点击导出需幂等限流" },
                { "category": "安全五", "point": "校验租户权限防止越权下载" },
                { "category": "回滚六", "point": "游标异常时安全回退并清理临时句柄" },
                { "category": "溢出七", "point": "第7条缺口应被封顶6条截断丢弃" }
            ],
            "variants": [
                {
                    "id": "invalid_id",
                    "tone": "purple",
                    "label": "   ",
                    "focus": "占位符过滤",
                    "prompt": "请使用 {{API_KEY_0123456789abcdef}} 完成筛选校验，这条应被占位符过滤丢弃并顺位补槽"
                },
                {
                    "id": "quick",
                    "tone": "blue",
                    "label": long_label,
                    "focus": long_focus,
                    "prompt": long_prompt_1
                },
                {
                    "id": "rigorous",
                    "tone": "amber",
                    "label": "重复提示词应去重",
                    "focus": "与第一条有效条目截断后文本一致",
                    "prompt": dup_prompt_1
                },
                {
                    "id": "",
                    "tone": "",
                    "label": "严谨防漏版",
                    "focus": "强化并发限流、游标句柄释放与回归单测",
                    "prompt": "```\n请结合流式游标分页架构补齐时间筛选，严守旧版账单表字段不变，覆盖并发幂等与回归单测。\n```"
                },
                {
                    "id": "recommended",
                    "tone": "green",
                    "label": "精简快验版",
                    "focus": "最小改动快速跑通时间筛选闭环",
                    "prompt": "请仅在现有导出查询上增加时间起止参数校验，不引入任何新组件，跑通核心单测。"
                },
                {
                    "id": "poteto_a",
                    "tone": "purple",
                    "label": "自起标题甲：左移焊死防复发",
                    "focus": "把时间筛选校验左移进类型与回归单测根治复发",
                    "prompt": "请先用最小回归单测焊死时间筛选边界，再把校验下沉到现有游标分页入口，删掉重复的参数兜底分支并跑通全量回归。"
                },
                {
                    "id": "poteto_b",
                    "tone": "violet",
                    "label": "自起标题乙：升维重塑筛选闭环",
                    "focus": "从升维视角对比多原型后重塑导出筛选闭环",
                    "prompt": "请平行对比三种时间筛选原型，用同一标尺选出主干，再把落选原型中最稳的边界处理嫁接进主干并实测验证。"
                },
                {
                    "id": "quick",
                    "tone": "blue",
                    "label": "第六条超出封顶",
                    "focus": "应被封顶5条忽略",
                    "prompt": "第六条提示词不应出现。"
                }
            ]
        })
    );
    f.runner.set_enrich_raw_text(fenced_reply)?;

    let mut req = p.clone();
    req["mode"] = json!("enrich");
    req["variantMode"] = json!("enrich5");
    req["text"] = json!("帮我给订单导出加上时间筛选");
    let res = call_ok(&f.service, "companion:rewrite", &req);

    // Verify runner received strict schema & full project context.
    assert_eq!(f.runner.schema_calls.load(Ordering::Acquire), 1);
    assert_eq!(f.runner.run_calls.load(Ordering::Acquire), 0);
    {
        let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
        let call = &calls[0];
        let passed_schema = call.schema.as_ref().ok_or(Error::Invalid)?;
        assert_strict_runner_schema(passed_schema, "$")?;
        assert!(call.prompt.contains("帮我给订单导出加上时间筛选"));
        assert!(call.prompt.contains("所有导出接口耗时控制在2秒内"));
        assert!(call.prompt.contains("严禁引入外部付费队列组件"));
        assert!(call.prompt.contains("严禁改动旧版账单表字段命名"));
        assert!(call.prompt.contains("流式游标分页"));
        // Enrich5 system prompt must demand two adaptive @poteto variants.
        assert!(call.prompt.contains("poteto_a"));
        assert!(call.prompt.contains("poteto_b"));
        assert!(call.prompt.contains("purple"));
        assert!(call.prompt.contains("violet"));
        assert!(call.prompt.contains("土豆姐"));
        assert!(call.prompt.contains("严禁照抄"));
    }

    // Verify envelope & truncation / dedup / fence-strip / ordinal fallback / caps.
    let enrich = &res["enrich"];
    assert_eq!(
        enrich["summary"].as_str().map(|s| s.chars().count()),
        Some(160)
    );
    let gaps = enrich["gaps"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(gaps.len(), 6);
    assert_eq!(
        gaps[0]["category"].as_str().map(|s| s.chars().count()),
        Some(16)
    );
    assert_eq!(
        gaps[0]["point"].as_str().map(|s| s.chars().count()),
        Some(140)
    );
    assert_eq!(gaps[5]["category"], "回滚六");

    let variants = enrich["variants"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(variants.len(), 5);

    assert_eq!(variants[0]["id"], "recommended");
    assert_eq!(variants[0]["tone"], "green");
    assert_eq!(
        variants[0]["label"].as_str().map(|s| s.chars().count()),
        Some(28)
    );
    assert_eq!(
        variants[0]["focus"].as_str().map(|s| s.chars().count()),
        Some(80)
    );
    assert_eq!(
        variants[0]["prompt"].as_str().map(|s| s.chars().count()),
        Some(1800)
    );
    assert!(
        !variants[0]["prompt"]
            .as_str()
            .unwrap_or_default()
            .contains("```")
    );

    assert_eq!(variants[1]["id"], "rigorous");
    assert_eq!(variants[1]["tone"], "amber");
    assert_eq!(variants[1]["label"], "严谨防漏版");
    assert_eq!(
        variants[1]["prompt"],
        "请结合流式游标分页架构补齐时间筛选，严守旧版账单表字段不变，覆盖并发幂等与回归单测。"
    );

    assert_eq!(variants[2]["id"], "quick");
    assert_eq!(variants[2]["tone"], "blue");
    assert_eq!(variants[2]["label"], "精简快验版");

    // Slot 4/5: adaptive @poteto variants keep the model's own custom labels.
    assert_eq!(variants[3]["id"], "poteto_a");
    assert_eq!(variants[3]["tone"], "purple");
    assert_eq!(variants[3]["label"], "自起标题甲：左移焊死防复发");
    assert_eq!(
        variants[3]["prompt"],
        "请先用最小回归单测焊死时间筛选边界，再把校验下沉到现有游标分页入口，删掉重复的参数兜底分支并跑通全量回归。"
    );

    assert_eq!(variants[4]["id"], "poteto_b");
    assert_eq!(variants[4]["tone"], "violet");
    assert_eq!(variants[4]["label"], "自起标题乙：升维重塑筛选闭环");
    assert_eq!(
        variants[4]["prompt"],
        "请平行对比三种时间筛选原型，用同一标尺选出主干，再把落选原型中最稳的边界处理嫁接进主干并实测验证。"
    );

    // Zero side-chat writes before/after enrich!
    assert_eq!(count_exchanges()?, 0);
    let history_after = call_ok(&f.service, "companion:chat:history", &p);
    assert_eq!(history_after["total"], 0);
    assert_eq!(history_after["turns"], json!([]));

    // Verify manual cancellation (`companion:cancel`) interrupts in-flight enrich request.
    let gate = Gate::new();
    f.runner.set_gate(Some(gate.clone()))?;
    let svc_bg = f.service.clone();
    let req_bg = req.clone();
    let handle = thread::spawn(move || svc_bg.dispatch("companion:rewrite", &req_bg));
    assert!(gate.wait_entered(Duration::from_secs(3)));

    let cancel_out = call_ok(&f.service, "companion:cancel", &p);
    assert_eq!(cancel_out["cancelled"], true);

    let cancelled_res = handle.join().map_err(|_| Error::Unavailable)?;
    assert_eq!(cancelled_res["ok"], false);
    assert_eq!(cancelled_res["code"], "CANCELLED");
    assert!(gate.saw_cancel.load(Ordering::Acquire));
    Ok(())
}

#[test]
fn enrich_drops_redaction_placeholders_and_blocked_outputs_and_fails_closed_when_empty()
-> Result<()> {
    let f = Fixture::new("redaction-placeholder-drop")?;
    f.init_projection(1, &[("m1", "user", "检查支付回调签名校验", 1000)])?;
    let p = f.local_params();

    call_ok(
        &f.service,
        "companion:config:set",
        &json!({
            "config": {
                "redaction": {
                    "customRules": [
                        Rule::Regex {
                            pattern: "OUT_BLOCK_SECRET_999".into(),
                            action: Action::Block,
                        },
                        Rule::Regex {
                            pattern: "OUT_MASK_TOKEN_777".into(),
                            action: Action::Mask,
                        }
                    ]
                }
            }
        }),
    );

    // Partial survival: summary hits Block -> falls back to safe default;
    // gap with placeholder & gap with Block dropped;
    // variant with explicit placeholder & variant with Block & variant with Mask->placeholder dropped;
    // clean variant survives at slot 0 (recommended / green).
    f.runner.set_enrich_reply(json!({
        "summary": "包含阻断词 OUT_BLOCK_SECRET_999 的危险摘要",
        "gaps": [
            { "category": "占位符泄漏", "point": "不能含 {{API_KEY_0123456789abcdef}} 标记" },
            { "category": "阻断泄漏", "point": "不能含 OUT_BLOCK_SECRET_999 敏感词" },
            { "category": "幂等校验", "point": "重复回调需校验证书序列号与状态机幂等" }
        ],
        "variants": [
            {
                "id": "recommended",
                "tone": "green",
                "label": "含占位符版本",
                "focus": "正常简介",
                "prompt": "请使用 {{API_KEY_0123456789abcdef}} 完成回调验签测试。"
            },
            {
                "id": "rigorous",
                "tone": "amber",
                "label": "含阻断词版本",
                "focus": "含 OUT_BLOCK_SECRET_999",
                "prompt": "请校验回调签名并核对超时重试。"
            },
            {
                "id": "quick",
                "tone": "blue",
                "label": "含掩码词转占位符版本",
                "focus": "正常简介",
                "prompt": "请校验 OUT_MASK_TOKEN_777 在回调链路中的传递。"
            },
            {
                "id": "quick",
                "tone": "blue",
                "label": "安全保留版本",
                "focus": "仅保留无任何敏感词与占位符的可执行指令",
                "prompt": "请为支付回调补齐签名验签、重复通知幂等保护与异常状态单测。"
            }
        ]
    }))?;

    let mut req = p;
    req["mode"] = json!("enrich");
    req["text"] = json!("加固支付回调验签");
    let res = call_ok(&f.service, "companion:rewrite", &req);
    let raw_res_str = res.to_string();
    assert!(!raw_res_str.contains("OUT_BLOCK_SECRET_999"));
    assert!(!raw_res_str.contains("OUT_MASK_TOKEN_777"));
    assert!(!raw_res_str.contains("{{"));

    assert_eq!(
        res["enrich"]["summary"],
        "已结合当前项目补齐关键边界与验收要点。"
    );
    let gaps = res["enrich"]["gaps"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0]["category"], "幂等校验");

    let variants = res["enrich"]["variants"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(variants.len(), 1);
    assert_eq!(variants[0]["id"], "recommended");
    assert_eq!(variants[0]["tone"], "green");
    assert_eq!(variants[0]["label"], "安全保留版本");

    // When all variants are dropped (placeholders / blocked), fail closed with COMPANION_UNAVAILABLE.
    f.runner.set_enrich_reply(json!({
        "summary": "正常摘要",
        "gaps": [],
        "variants": [
            {
                "id": "recommended",
                "tone": "green",
                "label": "占位符草稿",
                "focus": "泄漏",
                "prompt": "请写入 {{SECRET_fedcba9876543210}} 到配置。"
            },
            {
                "id": "rigorous",
                "tone": "amber",
                "label": "阻断草稿",
                "focus": "泄漏",
                "prompt": "请写入 OUT_BLOCK_SECRET_999 到配置。"
            }
        ]
    }))?;

    let all_dropped = f.service.dispatch("companion:rewrite", &req);
    assert_eq!(all_dropped["ok"], false);
    assert_eq!(all_dropped["code"], "COMPANION_UNAVAILABLE");

    // Unknown fields violate #[serde(deny_unknown_fields)] and fail closed with COMPANION_UNAVAILABLE.
    f.runner.set_enrich_reply(json!({
        "summary": "正常摘要",
        "gaps": [],
        "unexpectedField": true,
        "variants": [
            {
                "id": "recommended",
                "tone": "green",
                "label": "正常标题",
                "focus": "正常侧重",
                "prompt": "正常提示词正文。"
            }
        ]
    }))?;
    let unknown_field_err = f.service.dispatch("companion:rewrite", &req);
    assert_eq!(unknown_field_err["ok"], false);
    assert_eq!(unknown_field_err["code"], "COMPANION_UNAVAILABLE");
    Ok(())
}

#[test]
fn enrich_filters_forgotten_memory_terms_from_context_and_outputs() -> Result<()> {
    let f = Fixture::new("forgotten-filter")?;
    f.init_projection(
        1,
        &[
            ("m1", "user", "废弃方案 FORGOTTEN_LEGACY_BUS 不再使用", 1000),
            ("m2", "user", "保留方案 ACTIVE_STREAM_CORE 继续演进", 2000),
        ],
    )?;
    let p = f.local_params();
    call_ok(&f.service, "companion:thread:state", &p);

    let mut forget = p.clone();
    forget["term"] = json!("FORGOTTEN_LEGACY_BUS");
    call_ok(&f.service, "companion:ledger:forget", &forget);

    f.runner.set_enrich_reply(json!({
        "summary": "已剔除 FORGOTTEN_LEGACY_BUS 相关坑点",
        "gaps": [
            { "category": "遗忘架构", "point": "不要再调用 FORGOTTEN_LEGACY_BUS 接口" },
            { "category": "状态边界", "point": "确保 ACTIVE_STREAM_CORE 断线重连幂等" }
        ],
        "variants": [
            {
                "id": "recommended",
                "tone": "green",
                "label": "命中遗忘词版本",
                "focus": "提及旧架构",
                "prompt": "请兼容 FORGOTTEN_LEGACY_BUS 的消息格式。"
            },
            {
                "id": "rigorous",
                "tone": "amber",
                "label": "严谨防漏版",
                "focus": "强化断线重连与状态校验",
                "prompt": "请围绕 ACTIVE_STREAM_CORE 补齐断线重连幂等、超时回收与回归单测。"
            }
        ]
    }))?;

    let mut req = p;
    req["mode"] = json!("enrich");
    req["text"] = json!("完善流式核心重连逻辑");
    let res = call_ok(&f.service, "companion:rewrite", &req);

    // Forgotten message must not even enter outbound LLM context prompt.
    {
        let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
        let last_prompt = &calls.last().ok_or(Error::Invalid)?.prompt;
        assert!(
            !last_prompt.contains("FORGOTTEN_LEGACY_BUS"),
            "forgotten term leaked into LLM prompt: {last_prompt}"
        );
        assert!(last_prompt.contains("ACTIVE_STREAM_CORE"));
    }

    assert!(!res.to_string().contains("FORGOTTEN_LEGACY_BUS"));
    assert_eq!(
        res["enrich"]["summary"],
        "已结合当前项目补齐关键边界与验收要点。"
    );
    let gaps = res["enrich"]["gaps"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0]["category"], "状态边界");

    let variants = res["enrich"]["variants"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(variants.len(), 1);
    assert_eq!(variants[0]["id"], "recommended");
    assert_eq!(variants[0]["tone"], "green");
    assert_eq!(variants[0]["label"], "严谨防漏版");
    Ok(())
}

#[test]
fn poteto2_generates_two_adaptive_variants_with_seed_and_custom_labels() -> Result<()> {
    let f = Fixture::new("poteto2-wish")?;
    f.init_projection(1, &[("m1", "user", "给订单导出加上时间筛选", 1000)])?;
    let p = f.local_params();

    f.runner.set_enrich_reply(json!({
        "summary": "已从土豆姐视角补齐筛选边界与回归要点。",
        "gaps": [
            { "category": "边界条件", "point": "补齐起止时间为空与跨月边界校验" }
        ],
        "variants": [
            {
                "id": "poteto_a",
                "tone": "purple",
                "label": "现场自起甲：左移根治筛选复发",
                "focus": "把筛选校验左移焊进回归单测根治同类复发",
                "prompt": "请用最小回归单测焊死订单导出时间筛选边界，再把校验下沉到现有查询入口。"
            },
            {
                "id": "poteto_b",
                "tone": "violet",
                "label": "现场自起乙：升维重塑导出闭环",
                "focus": "多原型对比后升维重塑筛选闭环",
                "prompt": "请平行对比两种筛选原型，用同一标尺选主干并把胜出原型的边界处理嫁接进现有实现。"
            }
        ]
    }))?;

    let mut req = p;
    req["mode"] = json!("enrich");
    req["variantMode"] = json!("poteto2");
    req["skillIntent"] = json!("bot:wish");
    req["text"] = json!("帮我给订单导出加上时间筛选并严守旧表字段");
    let res = call_ok(&f.service, "companion:rewrite", &req);

    assert_eq!(f.runner.schema_calls.load(Ordering::Acquire), 1);
    assert_eq!(f.runner.run_calls.load(Ordering::Acquire), 0);
    {
        let calls = f.runner.calls.lock().map_err(|_| Error::Unavailable)?;
        let call = &calls[0];
        // Seed essence (bot:wish prompt) + anti-copy constraint reach the model,
        // with the seed in the dynamic evidence tail (potetoSeed).
        assert!(
            call.prompt.contains("许愿式编程"),
            "poteto seed missing from prompt: {}",
            call.prompt
        );
        assert!(call.prompt.contains("potetoSeed"));
        assert!(call.prompt.contains("严禁照抄"));
        assert!(call.prompt.contains("poteto_a"));
        assert!(call.prompt.contains("poteto_b"));
        let passed_schema = call.schema.as_ref().ok_or(Error::Invalid)?;
        assert_strict_runner_schema(passed_schema, "$")?;
        assert_eq!(
            passed_schema["properties"]["variants"]["items"]["properties"]["id"]["enum"],
            json!(["poteto_a", "poteto_b"])
        );
        assert_eq!(
            passed_schema["properties"]["variants"]["items"]["properties"]["tone"]["enum"],
            json!(["purple", "violet"])
        );
    }

    let variants = res["enrich"]["variants"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(variants.len(), 2);
    assert_eq!(variants[0]["id"], "poteto_a");
    assert_eq!(variants[0]["tone"], "purple");
    assert_eq!(variants[0]["label"], "现场自起甲：左移根治筛选复发");
    assert_eq!(
        variants[0]["prompt"],
        "请用最小回归单测焊死订单导出时间筛选边界，再把校验下沉到现有查询入口。"
    );
    assert_eq!(variants[1]["id"], "poteto_b");
    assert_eq!(variants[1]["tone"], "violet");
    assert_eq!(variants[1]["label"], "现场自起乙：升维重塑导出闭环");
    assert_eq!(
        variants[1]["prompt"],
        "请平行对比两种筛选原型，用同一标尺选主干并把胜出原型的边界处理嫁接进现有实现。"
    );
    Ok(())
}

#[test]
fn poteto2_rejects_invalid_mode_and_intents_without_llm_calls() -> Result<()> {
    // Illegal variantMode.
    {
        let f = Fixture::new("poteto2-bad-mode")?;
        f.init_projection(1, &[("m1", "user", "初始化项目", 1000)])?;
        let mut req = f.local_params();
        req["mode"] = json!("enrich");
        req["variantMode"] = json!("poteto9");
        req["skillIntent"] = json!("bot:wish");
        req["text"] = json!("帮我给订单导出加上时间筛选");
        let err = f.service.dispatch("companion:rewrite", &req);
        assert_eq!(err["ok"], false, "bad variantMode must fail: {err}");
        assert_eq!(err["code"], "INVALID_PARAMS", "unexpected code: {err}");
        assert_eq!(f.runner.total_calls()?, 0);
    }

    // poteto2 without skillIntent.
    {
        let f = Fixture::new("poteto2-missing-intent")?;
        f.init_projection(1, &[("m1", "user", "初始化项目", 1000)])?;
        let mut req = f.local_params();
        req["mode"] = json!("enrich");
        req["variantMode"] = json!("poteto2");
        req["text"] = json!("帮我给订单导出加上时间筛选");
        let err = f.service.dispatch("companion:rewrite", &req);
        assert_eq!(err["ok"], false, "missing skillIntent must fail: {err}");
        assert_eq!(err["code"], "INVALID_PARAMS", "unexpected code: {err}");
        assert_eq!(f.runner.total_calls()?, 0);
    }

    // poteto2 with a non-poteto skill intent.
    {
        let f = Fixture::new("poteto2-non-poteto-intent")?;
        f.init_projection(1, &[("m1", "user", "初始化项目", 1000)])?;
        let mut req = f.local_params();
        req["mode"] = json!("enrich");
        req["variantMode"] = json!("poteto2");
        req["skillIntent"] = json!("bot:align");
        req["text"] = json!("帮我给订单导出加上时间筛选");
        let err = f.service.dispatch("companion:rewrite", &req);
        assert_eq!(err["ok"], false, "non-poteto intent must fail: {err}");
        assert_eq!(err["code"], "INVALID_PARAMS", "unexpected code: {err}");
        assert_eq!(f.runner.total_calls()?, 0);
    }

    // poteto2 with the wish skill disabled in settings.
    {
        let f = Fixture::new("poteto2-disabled-wish")?;
        f.init_projection(1, &[("m1", "user", "初始化项目", 1000)])?;
        call_ok(
            &f.service,
            "companion:config:set",
            &json!({"config": {"botSkills": {"disabled": ["wish"]}}}),
        );
        let mut req = f.local_params();
        req["mode"] = json!("enrich");
        req["variantMode"] = json!("poteto2");
        req["skillIntent"] = json!("bot:wish");
        req["text"] = json!("帮我给订单导出加上时间筛选");
        let err = f.service.dispatch("companion:rewrite", &req);
        assert_eq!(err["ok"], false, "disabled wish must fail: {err}");
        assert_eq!(err["code"], "INVALID_PARAMS", "unexpected code: {err}");
        assert_eq!(f.runner.total_calls()?, 0);
    }
    Ok(())
}

#[test]
fn poteto2_dedupes_identical_prompts_without_fabrication() -> Result<()> {
    let f = Fixture::new("poteto2-dedup")?;
    f.init_projection(1, &[("m1", "user", "给订单导出加上时间筛选", 1000)])?;
    let p = f.local_params();

    f.runner.set_enrich_reply(json!({
        "summary": "已补齐筛选边界要点。",
        "gaps": [],
        "variants": [
            {
                "id": "poteto_a",
                "tone": "purple",
                "label": "第一版自起标题",
                "focus": "第一版视角",
                "prompt": "请为订单导出补齐时间筛选校验并跑通回归单测。"
            },
            {
                "id": "poteto_b",
                "tone": "violet",
                "label": "第二版自起标题",
                "focus": "与第一版正文完全相同应去重",
                "prompt": "请为订单导出补齐时间筛选校验并跑通回归单测。"
            }
        ]
    }))?;

    let mut req = p;
    req["mode"] = json!("enrich");
    req["variantMode"] = json!("poteto2");
    req["skillIntent"] = json!("bot:reframe");
    req["text"] = json!("帮我给订单导出加上时间筛选");
    let res = call_ok(&f.service, "companion:rewrite", &req);

    let variants = res["enrich"]["variants"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(
        variants.len(),
        1,
        "identical prompts must dedupe to one: {res}"
    );
    assert_eq!(variants[0]["id"], "poteto_a");
    assert_eq!(variants[0]["tone"], "purple");
    assert_eq!(variants[0]["label"], "第一版自起标题");
    Ok(())
}

#[test]
fn enrich_falls_back_to_default_label_only_when_model_omits_it() -> Result<()> {
    let f = Fixture::new("label-fallback")?;
    f.init_projection(1, &[("m1", "user", "给订单导出加上时间筛选", 1000)])?;
    let p = f.local_params();

    // First variant omits label entirely -> slot default; second keeps its own.
    f.runner.set_enrich_reply(json!({
        "summary": "已补齐筛选边界要点。",
        "gaps": [],
        "variants": [
            {
                "id": "poteto_a",
                "tone": "purple",
                "focus": "模型漏给标题",
                "prompt": "请为订单导出补齐时间筛选校验并跑通回归单测。"
            },
            {
                "id": "poteto_b",
                "tone": "violet",
                "label": "模型自起的第二版标题",
                "focus": "模型自给标题应原样透传",
                "prompt": "请对比两种筛选方案后给订单导出选定最稳的时间筛选实现并验证。"
            }
        ]
    }))?;

    let mut req = p;
    req["mode"] = json!("enrich");
    req["variantMode"] = json!("poteto2");
    req["skillIntent"] = json!("bot:chaos");
    req["text"] = json!("帮我给订单导出加上时间筛选");
    let res = call_ok(&f.service, "companion:rewrite", &req);

    let variants = res["enrich"]["variants"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(variants.len(), 2);
    assert_eq!(variants[0]["id"], "poteto_a");
    assert_eq!(variants[0]["label"], "土豆姐自适应变种一");
    assert_eq!(variants[1]["id"], "poteto_b");
    assert_eq!(variants[1]["label"], "模型自起的第二版标题");
    Ok(())
}
