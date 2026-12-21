use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};
use t3_companion::{
    Error, Result, ScopeKey,
    advisor::{AdvisorResult, AdvisorRunner, AdvisorStatus},
    brief::project_brief_key,
    config::Settings,
    runner::{CompanionRunner, Output, Usage},
    server::Service,
};

const HISTORY: &str = "companion:chat:history";
const CLEAR: &str = "companion:chat:clear";
const ANALYZE: &str = "companion:analyze";

#[derive(Default)]
struct Fake(Mutex<Vec<String>>);
impl Fake {
    fn record(&self, prompt: &str) -> Result<()> {
        self.0
            .lock()
            .map_err(|_| Error::Invalid)?
            .push(prompt.into());
        Ok(())
    }
}
impl CompanionRunner for Fake {
    fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
        self.record(prompt)?;
        let evidence = evidence(prompt)?;
        let mut reply = json!({"type":"Final","verdict":"complete","decision_kind":"verify_risk",
            "text":"完成检查","primary_action":{"draft_prompt":"跟进 MoonCo"}});
        if !evidence["humanTimeline"][0].is_null() {
            reply["refs"] = json!(["m"]);
            if evidence["mode"] == "director" {
                reply["claims"] = json!([{"source_message_id":"m","kind":"goal","polarity":"require","quote":"ship"}]);
            }
        }
        Ok(Output {
            text: reply.to_string(),
            usage: Usage::default(),
        })
    }
}
fn evidence(prompt: &str) -> Result<Value> {
    Ok(serde_json::from_str(
        prompt.rsplit_once("证据=").ok_or(Error::Invalid)?.1,
    )?)
}
impl AdvisorRunner for Fake {
    fn status(&self) -> AdvisorStatus {
        AdvisorStatus {
            available: true,
            reason: None,
        }
    }
    fn advise(&self, _: &Path, prompt: &str, _: Duration, _: &AtomicBool) -> Result<AdvisorResult> {
        self.record(prompt)?;
        Ok(AdvisorResult {
            summary: "按计划推进".into(),
            ..Default::default()
        })
    }
}
struct Fixture {
    root: PathBuf,
    fake: Arc<Fake>,
}
impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("chat-{name}-{}", std::process::id()));
        fs::create_dir(&root)?;
        let f = Self {
            root,
            fake: Arc::default(),
        };
        fs::create_dir(f.root.join("project"))?;
        let db = Connection::open(f.root.join("state.sqlite"))?;
        db.execute_batch(r#"CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',1),('thread','b',2);
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES('t','p'),('b','p');
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES('t','m','user','{"text":"ship"}',1),('b','m','user','{"text":"ship"}',2);"#)?;
        for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
            db.execute_batch(&format!("CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"))?;
        }
        Ok(f)
    }
    fn params(&self) -> Value {
        json!({"environmentId":"local","projectId":"p","worktreeId":"w","threadId":"t",
            "projectRoot":self.root.join("project"),"statePath":self.root.join("state.sqlite"),
            "mode":"ask","text":"现在进展如何"})
    }
    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(
            self.root
                .join("companion")
                .join(project_brief_key("p")?)
                .join("companion.sqlite"),
        )?)
    }
    fn service(&self) -> Result<Service> {
        Service::with_advisor(&self.root, self.fake.clone(), self.fake.clone())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn call(s: &Service, action: &str, p: &Value) -> Value {
    let result = s.dispatch(action, p);
    assert_eq!(result["ok"], true, "{action} {result}");
    result
}

#[test]
fn manual_turns_survive_reopen_and_automatic_is_excluded() -> Result<()> {
    let f = Fixture::new("persist")?;
    let mut p = f.params();
    let s = f.service()?;
    for (action, mode) in [
        (ANALYZE, "ask"),
        (ANALYZE, "director"),
        ("companion:rewrite", "rewrite"),
    ] {
        p["mode"] = json!(mode);
        p["text"] = json!(mode);
        call(&s, action, &p);
    }
    call(&s, "companion:supervise:start", &p);
    p["automatic"] = json!(true);
    p["mode"] = json!("director");
    p["text"] = json!("");
    call(&s, ANALYZE, &p);
    drop(s);
    let out = call(&f.service()?, HISTORY, &p);
    assert_eq!(out["total"], 6);
    assert_eq!(out["turns"].as_array().map(Vec::len), Some(6));
    for (i, text) in ["ask", "director", "rewrite"].into_iter().enumerate() {
        let user = &out["turns"][2 * i];
        let reply = &out["turns"][2 * i + 1];
        assert_eq!(user["role"], "user");
        assert_eq!(user["text"], text);
        assert!(user["id"].as_i64() < reply["id"].as_i64());
        assert_eq!(reply["role"], "assistant");
        assert_eq!(reply["threadId"], "t");
        assert_eq!(reply["text"], "完成检查");
        assert_eq!(reply["draftPrompt"], "跟进 MoonCo");
        assert_eq!(reply["verdict"], "complete");
        assert_eq!(reply["decisionKind"], "verify_risk");
        assert_eq!(reply["refs"], json!(["m"]));
        assert!(reply["createdAtMs"].as_i64().is_some_and(|v| v > 0));
    }
    Ok(())
}

#[test]
fn redaction_is_persistent_and_only_live_scope_restores_business_words() -> Result<()> {
    let f = Fixture::new("redact")?;
    let s = f.service()?;
    call(
        &s,
        "companion:config:set",
        &json!({"config":{"redaction":{"customWords":["MoonCo"]}}}),
    );
    let mut p = f.params();
    let key = ["sk", "-synthetic", "1010101010"].concat();
    let token = ["Synthetic", "Token987654321"].concat();
    p["text"] = json!(format!("MoonCo {key} Bearer {token}"));
    call(&s, ANALYZE, &p);
    let stored: String = f.db()?.query_row(
        "SELECT group_concat(user_text || assistant_text || coalesce(suggested_reply,'')) FROM companion_exchanges",
        [],
        |r| r.get(0),
    )?;
    assert!(
        !stored.contains(&key) && !stored.contains(&token) && !stored.contains("MoonCo"),
        "{stored}"
    );
    assert!(stored.contains("{{API_KEY_"));
    let live = call(&s, HISTORY, &p);
    assert!(
        live["turns"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("MoonCo"))
    );
    assert_eq!(live["turns"][1]["draftPrompt"], "跟进 MoonCo");
    assert!(!live.to_string().contains(&token));
    p["allThreads"] = json!(true);
    let all_live = call(&s, HISTORY, &p);
    assert!(all_live.to_string().contains("MoonCo"));
    assert!(!all_live.to_string().contains(&token));
    drop(s);
    p["allThreads"] = json!(false);
    assert!(
        !call(&f.service()?, HISTORY, &p)
            .to_string()
            .contains("MoonCo")
    );
    Ok(())
}

#[test]
fn scope_clear_preserves_sibling_evidence_and_ledger() -> Result<()> {
    let f = Fixture::new("scope")?;
    let s = f.service()?;
    let mut p = f.params();
    p["mode"] = json!("director");
    call(&s, ANALYZE, &p);
    let mut sibling = p.clone();
    sibling["threadId"] = json!("b");
    call(&s, ANALYZE, &sibling);
    let ledger = call(&s, "companion:ledger:list", &p);
    assert_eq!(ledger["claims"].as_array().map(Vec::len), Some(0));
    let stats = || -> Result<(i64, i64, i64)> {
        Ok(f.db()?.query_row("SELECT (SELECT count(*) FROM claims),(SELECT count(*) FROM ledger_events),(SELECT count(*) FROM companion_messages)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?)
    };
    let before = stats()?;
    assert!(before.0 == 0 && before.1 == 0 && before.2 > 0);
    assert_eq!(call(&s, HISTORY, &p)["total"], 2);
    p["allThreads"] = json!(true);
    let all = call(&s, HISTORY, &p);
    assert_eq!(all["total"], 4);
    assert_eq!(all["turns"][0]["threadId"], "t");
    assert_eq!(all["turns"][3]["threadId"], "b");
    p["allThreads"] = json!(false);
    assert_eq!(call(&s, CLEAR, &p)["cleared"], 2);
    assert_eq!(call(&s, CLEAR, &p)["cleared"], 0);
    assert_eq!(call(&s, HISTORY, &p)["total"], 0);
    assert_eq!(call(&s, HISTORY, &sibling)["total"], 2);
    assert_eq!(call(&s, "companion:ledger:list", &p), ledger);
    assert_eq!(before, stats()?);
    p["environmentId"] = json!("remote");
    call(&s, ANALYZE, &p);
    assert_eq!(call(&s, HISTORY, &p)["total"], 2);
    p["allThreads"] = json!(true);
    assert_eq!(s.dispatch(HISTORY, &p)["code"], "INVALID_PARAMS");
    assert_eq!(s.dispatch(CLEAR, &p)["code"], "INVALID_PARAMS");
    p["allThreads"] = json!(false);
    assert_eq!(call(&s, CLEAR, &p)["cleared"], 2);
    Ok(())
}

#[test]
fn server_history_is_redacted_recent_and_ignores_client() -> Result<()> {
    let f = Fixture::new("context")?;
    let s = f.service()?;
    let mut p = f.params();
    p["history"] = json!([]);
    for i in 0..5 {
        p["text"] = json!(format!("turn{i}"));
        call(&s, ANALYZE, &p);
    }
    p["history"] = json!([{"role":"user","text":"from-client"}]);
    call(&s, "companion:rewrite", &p);
    p["history"] = json!([]);
    p["automatic"] = json!(true);
    call(&s, "companion:supervise:start", &p);
    call(&s, ANALYZE, &p);
    let prompts = f.fake.0.lock().map_err(|_| Error::Invalid)?;
    let prior = evidence(&prompts[4])?;
    assert_eq!(prior["chatHistory"].as_array().map(Vec::len), Some(8));
    assert_eq!(
        prior["chatHistory"][0],
        json!({"role":"user","text":"turn0"})
    );
    assert_eq!(
        prior["chatHistory"][5],
        json!({"role":"assistant","text":"完成检查"})
    );
    assert_eq!(
        evidence(&prompts[5])?["chatHistory"]
            .as_array()
            .map(Vec::len),
        Some(10)
    );
    assert!(!prompts[5].contains("from-client"));
    assert!(evidence(&prompts[6])?.get("chatHistory").is_none());
    Ok(())
}

#[test]
fn both_prompts_require_a_single_plain_language_draft_paragraph() -> Result<()> {
    let f = Fixture::new("prompt")?;
    let s = f.service()?;
    let p = f.params();
    call(&s, ANALYZE, &p);
    call(&s, "companion:advisor:run", &p);
    let prompts = f.fake.0.lock().map_err(|_| Error::Invalid)?;
    assert_eq!(prompts.len(), 2);
    for prompt in prompts.iter() {
        for phrase in [
            "技术总裁（CTO）",
            "老板（CEO）",
            "严禁出现",
            "绝对路径",
            "相对路径",
            "代码文件名",
            "行号",
            "Git 分支名",
            "提交哈希",
            "函数",
            "字段名",
            "接口名",
            "开发黑话",
            "SQLite",
            "30 秒",
            "拍板",
            "非空草稿只写一段",
            "中文大白话指令",
            "不出现双段标题",
            "自行定位代码执行",
        ] {
            assert!(prompt.contains(phrase), "{phrase}");
        }
        assert!(!prompt.contains("【大白话目标（可直接改）】"));
        assert!(!prompt.contains("【给主 AI 的工程细节】"));
        assert!(!prompt.contains("【给执行 AI 的技术明细】"));
    }
    assert!(prompts[0].contains("NeedRead"));
    Ok(())
}

#[test]
fn history_limits_and_retention() -> Result<()> {
    let f = Fixture::new("limits")?;
    let s = f.service()?;
    let mut p = f.params();
    call(&s, ANALYZE, &p);
    let key = ScopeKey::new("local", "p", "w", "t")?.canonical()?;
    f.db()?.execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<99)
        INSERT INTO companion_exchanges(scope_key,request_id,kind,user_text,assistant_text,refs_json,model_id,created_at_ms) SELECT ?,i,'complete:','seed','reply','[]','fake',i FROM n",[key])?;
    call(&s, ANALYZE, &p);
    let out = call(&s, HISTORY, &p);
    assert_eq!(out["total"], 200);
    assert_eq!(out["turns"].as_array().map(Vec::len), Some(40));
    assert_eq!(
        f.db()?
            .query_row("SELECT min(id) FROM companion_exchanges", [], |r| r
                .get::<_, i64>(0))?,
        2
    );
    for (limit, count) in [(-2, 1), (0, 1), (1000, 100)] {
        p["limit"] = json!(limit);
        let out = call(&s, HISTORY, &p);
        assert_eq!(out["turns"].as_array().map(Vec::len), Some(count));
        assert_eq!(out["turns"][count - 1]["id"], 202);
    }
    p["limit"] = json!(1.5);
    assert_eq!(s.dispatch(HISTORY, &p)["code"], "INVALID_PARAMS");
    p["limit"] = json!(20);
    p["allThreads"] = json!("true");
    assert_eq!(s.dispatch(HISTORY, &p)["code"], "INVALID_PARAMS");
    Ok(())
}

#[test]
fn empty_input_saves_reply_only_and_failed_insert_leaves_no_partial_turn() -> Result<()> {
    let f = Fixture::new("atomic")?;
    let s = f.service()?;
    let mut p = f.params();
    p["mode"] = json!("director");
    p["text"] = json!("  ");
    call(&s, ANALYZE, &p);
    let before = call(&s, HISTORY, &p);
    assert_eq!(before["total"], 1);
    assert_eq!(before["turns"][0]["role"], "assistant");
    f.db()?.execute_batch(
        "CREATE TRIGGER reject_assistant BEFORE INSERT ON companion_exchanges BEGIN SELECT RAISE(ABORT,'simulated failure'); END;",
    )?;
    p["mode"] = json!("ask");
    p["text"] = json!("继续");
    assert_eq!(s.dispatch(ANALYZE, &p)["ok"], false);
    assert_eq!(call(&s, HISTORY, &p), before);
    Ok(())
}

#[test]
fn oversized_user_text_is_masked_before_utf8_clipping() -> Result<()> {
    let f = Fixture::new("oversized-user")?;
    let s = f.service()?;
    let mut p = f.params();
    let key = ["sk", "-synthetic", "1010101010"].concat();
    let padding = "中".repeat(15_000);
    // Only a fragment too short for the detector fits before the boundary.
    for remaining in [7, 1, 0] {
        let prefix = "a".repeat(16 * 1024 - remaining);
        p["text"] = if remaining == 0 {
            json!(format!("{padding} {key}"))
        } else {
            json!(format!("{prefix}{key} {padding} {key}"))
        };
        call(&s, ANALYZE, &p);
        let (chars, stored): (i64, String) = f.db()?.query_row(
            "SELECT length(user_text),user_text FROM companion_exchanges ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        eprintln!("remaining={remaining} stored={} bytes", stored.len());
        assert!(chars <= 16_384 && stored.len() <= 16_384);
        assert!(!stored.contains("sk-") && !stored.contains("{{"));
        if remaining == 0 {
            assert!(stored == padding[..16_383]);
        } else {
            assert!(stored == prefix);
        }
    }
    Ok(())
}

#[test]
fn oversized_history_budgets_serialized_live_and_cross_thread_pages() -> Result<()> {
    let f = Fixture::new("oversized-page")?;
    let s = f.service()?;
    let mut p = f.params();
    let word = "业务词".repeat(32);
    call(
        &s,
        "companion:config:set",
        &json!({"config":{"redaction":{"customWords":[word]}}}),
    );
    p["text"] = json!(word);
    p["limit"] = json!(100);
    call(&s, ANALYZE, &p);
    let db = f.db()?;
    let (scope, token): (String, String) = db.query_row(
        "SELECT scope_key,user_text FROM companion_exchanges",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert!(token.starts_with("{{BIZ_TERM_"));
    let body = "\"\\\n\t".repeat(4096);
    let mut draft = token.repeat(512);
    draft.push_str(&"\n".repeat(32 * 1024 - draft.len()));
    db.execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<100)
        INSERT INTO companion_exchanges(scope_key,request_id,kind,user_text,assistant_text,suggested_reply,refs_json,model_id,created_at_ms)
        SELECT ?,i,'complete:','',?,?,'[]','fake',i FROM n", [&scope, &body, &draft])?;
    for (legacy, with_draft) in [(false, true), (true, true), (true, false)] {
        if legacy {
            let large = "中\n\"\\".repeat(900 * 1024 / 6);
            db.execute("INSERT INTO companion_exchanges(scope_key,request_id,kind,user_text,assistant_text,suggested_reply,refs_json,model_id,created_at_ms)
                VALUES(?1,hex(randomblob(8)),'complete:','',?2,?3,'[]','fake',101)", rusqlite::params![scope, large, with_draft.then_some(&large)])?;
        }
        for all in [false, true] {
            p["allThreads"] = json!(all);
            let out = call(&s, HISTORY, &p);
            let size = serde_json::to_vec(&out)?.len();
            let turns = out["turns"].as_array().ok_or(Error::Invalid)?;
            eprintln!(
                "legacy={legacy} draft={with_draft} all={all} turns={} bytes={size}",
                turns.len()
            );
            assert!(size < 600 * 1024);
            assert!(size <= 512 * 1024);
            let total = 100;
            let latest = 101 + usize::from(legacy) + usize::from(!with_draft);
            assert_eq!(out["total"], total);
            assert_eq!(turns.len(), if legacy { 1 } else { 2 });
            for (i, turn) in turns.iter().rev().enumerate() {
                assert_eq!(turn["id"], (latest - i) * 2);
                let text = turn["text"].as_str().ok_or(Error::Invalid)?;
                let prompt = turn["draftPrompt"].as_str();
                if legacy {
                    assert!(text.starts_with("中\n"));
                    assert_eq!(prompt.is_some(), with_draft);
                    assert!(prompt.is_none_or(|p| p.starts_with("中\n")));
                } else {
                    assert!(text == body);
                    assert!(prompt.is_some_and(|p| p.starts_with(&word)));
                }
            }
        }
    }
    Ok(())
}

// The model response must fit the protocol limits. Masking MoonCo then expands
// the reply or draft past the storage limit, before live UI restoration.
fn masked_reply_service(f: &Fixture, text: &str, draft: &str) -> Result<Service> {
    struct Reply(String);
    impl CompanionRunner for Reply {
        fn run(&self, _: &Settings, _: &str, _: &AtomicBool) -> Result<Output> {
            Ok(Output {
                text: self.0.clone(),
                usage: Usage::default(),
            })
        }
    }
    let reply = json!({"type":"Final","verdict":"complete","text":text,
        "primary_action":{"draft_prompt":draft}});
    let s = Service::with_advisor(&f.root, Arc::new(Reply(reply.to_string())), f.fake.clone())?;
    call(
        &s,
        "companion:config:set",
        &json!({"config":{"redaction":{"customWords":["MoonCo"]}}}),
    );
    Ok(s)
}

#[test]
fn clipping_preserves_ordinary_braces_in_text_drafts_and_oversized_pages() -> Result<()> {
    let f = Fixture::new("ordinary-braces")?;
    let start = "MoonCo ${{";
    let draft = format!("{start}{}", "b".repeat(32 * 1024 - start.len()));
    let s = masked_reply_service(&f, "完成检查", &draft)?;
    let mut p = f.params();
    let input = String::from("{{format!(\"expected brace\") ") + &"a".repeat(20_000);
    p["text"] = json!(input);
    call(&s, ANALYZE, &p);
    p["allThreads"] = json!(true);
    let mut out = call(&s, HISTORY, &p);
    let text = out["turns"][0]["text"].as_str().ok_or(Error::Invalid)?;
    assert_eq!(text.len(), 16 * 1024);
    assert!(text == &input[..16 * 1024]);
    let stored_draft: String = f.db()?.query_row(
        "SELECT suggested_reply FROM companion_exchanges ORDER BY id DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(stored_draft.len(), 32 * 1024);
    assert!(stored_draft.starts_with("{{BIZ_TERM_") && stored_draft.contains("}} ${{bbb"));
    let draft = out["turns"][1]["draftPrompt"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert_eq!(
        draft.len(),
        32 * 1024 - ("{{BIZ_TERM_0123456789abcdef}}".len() - "MoonCo".len())
    );
    assert!(draft.starts_with("MoonCo ${{bbb"));
    p["history"] = out["turns"].take();
    p["text"] = json!("继续");
    call(&s, ANALYZE, &p);

    f.db()?.execute(
        "UPDATE companion_exchanges SET assistant_text=?,suggested_reply=NULL WHERE id=(SELECT max(id) FROM companion_exchanges)",
        [String::from("{{") + &"x".repeat(600 * 1024)],
    )?;
    let page = call(&s, HISTORY, &p);
    let newest = page["turns"][0]["text"].as_str().ok_or(Error::Invalid)?;
    assert!(newest.starts_with("{{") && newest.len() > 500 * 1024);
    assert!(serde_json::to_vec(&page)?.len() <= 512 * 1024);
    Ok(())
}

#[test]
fn clipping_rolls_back_only_inside_a_complete_vault_placeholder() -> Result<()> {
    let f = Fixture::new("placeholder-cuts")?;
    let s = f.service()?;
    let mut p = f.params();
    let key = ["sk", "-synthetic", "1010101010"].concat();
    let token_len = "{{API_KEY_0123456789abcdef}}".len();
    let max_token = "{{".to_owned() + &"X1_".repeat(14) + "A_0123456789abcdef}}";
    let overlong = max_token.replacen("{{", "{{A", 1);
    assert_eq!(max_token.len(), 64);
    let limit = 16 * 1024;
    for (tail, cut, rollback) in [
        (key.as_str(), 1, true),
        (key.as_str(), 12, true),
        (key.as_str(), token_len - 1, true),
        (key.as_str(), 0, false),
        (max_token.as_str(), 20, true),
        (overlong.as_str(), 20, false),
        ("{{foo}}", 1, false),
        ("{{kind_0123456789abcdef}}", 8, false),
        ("{{API_KEY_0123456789abcdeF}}", 20, false),
        ("{{API_KEY_0123456789abcdef}}!", token_len, false),
    ] {
        // The 64-byte lookback starts inside a multibyte character.
        let mut prefix = String::from("{{") + &"中".repeat((limit - cut - 2) / 3);
        prefix.push_str(&"x".repeat(limit - cut - prefix.len()));
        let input = format!("{prefix}{tail}");
        p["text"] = json!(input);
        call(&s, ANALYZE, &p);
        let stored: String = f.db()?.query_row(
            "SELECT user_text FROM companion_exchanges ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let expected = if rollback { &prefix } else { &input[..limit] };
        assert!(
            stored == expected,
            "cut={cut}, stored={} bytes",
            stored.len()
        );
    }
    Ok(())
}

#[test]
fn clipping_skips_blank_users_and_drafts_and_retries_the_reply() -> Result<()> {
    let f = Fixture::new("blank-clips")?;
    let padded = |limit| " ".repeat(limit - "MoonCo".len()) + "MoonCo";
    let text = padded(16 * 1024);
    let s = masked_reply_service(&f, &text, &padded(32 * 1024))?;
    let mut p = f.params();
    p["text"] = json!(text);
    call(&s, ANALYZE, &p);
    let mut out = call(&s, HISTORY, &p);
    assert_eq!(out["total"], 1);
    assert_eq!(out["turns"][0]["role"], "assistant");
    assert_eq!(out["turns"][0]["text"], "MoonCo");
    assert!(out["turns"][0]["draftPrompt"].is_null());
    let stored: String =
        f.db()?
            .query_row("SELECT assistant_text FROM companion_exchanges", [], |r| {
                r.get(0)
            })?;
    assert!(stored.starts_with("{{BIZ_TERM_") && stored.ends_with("}}"));
    p["history"] = out["turns"].take();
    p["text"] = json!("继续");
    call(&s, ANALYZE, &p);
    drop(s);

    // Six legacy blank rows must not displace the three valid turns.
    f.db()?.execute(
        "INSERT INTO companion_chat_turns(scope_key,project_id,thread_id,role,redacted_text,created_at_ms)
         SELECT scope_key,project_id,thread_id,'user',blank,created_at_ms FROM companion_chat_turns
         CROSS JOIN (SELECT '' AS blank UNION ALL SELECT ?)",
        [" \t\u{3000}"],
    )?;
    p["history"] = json!([]);
    call(&f.service()?, "companion:rewrite", &p);
    let prompts = f.fake.0.lock().map_err(|_| Error::Invalid)?;
    let context = evidence(&prompts[0])?;
    let history = context["chatHistory"].as_array().ok_or(Error::Invalid)?;
    assert_eq!(history.len(), 2);
    assert!(
        history
            .iter()
            .all(|t| t["text"].as_str().is_some_and(|s| !s.trim().is_empty()))
    );
    Ok(())
}

#[test]
fn translate_question_keeps_text_without_persisting_draft_after_reopen() -> Result<()> {
    let f = Fixture::new("translate-question")?;
    let text = "是否保留原设置？";
    let s = masked_reply_service(&f, text, "TRANS_DRAFT")?;
    let mut p = f.params();
    p["mode"] = json!("translate_question");
    p["automatic"] = json!(false);
    p["text"] = json!("Keep the current settings?");
    let result = call(&s, ANALYZE, &p);
    assert!(
        result["analysis"]["primary_action"].is_null()
            && result["analysis"]["suggested_reply"].is_null()
    );
    drop(s);

    let history = call(&f.service()?, HISTORY, &p);
    assert_eq!(history["total"], 2);
    let reply = &history["turns"][1];
    assert_eq!(reply["role"], "assistant");
    assert_eq!(reply["text"], text);
    assert_eq!(reply.get("draftPrompt"), Some(&Value::Null));
    let stored: Option<String> = f.db()?.query_row(
        "SELECT suggested_reply FROM companion_exchanges",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(stored, None);
    Ok(())
}
