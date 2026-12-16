use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
};

#[test]
fn loopback_only_and_framing_limits() {
    for url in [
        "https://localhost",
        "http://127.0.0.1.example",
        "http://localhost@evil",
        "http://[::1]:0",
        "http://localhost:3000/x?y",
        "http://localhost:3000/x#z",
        "http://localhost:3000/x/../y",
        "http://localhost:3000/x/%2e%2e",
        "http://localhost:3000/x\r\nHeader:",
        "http://localhost:3000//host",
        "http://localhost:3000/hello world",
        "http://127.0.0.2",
        "http://localhost:80\r\nX:",
    ] {
        assert!(http::address(url).is_err());
    }
    for url in [
        "http://localhost:3425/",
        "http://127.0.0.1",
        "http://[::1]:80/sub/path/",
        "http://localhost:3000/anthropic",
    ] {
        assert!(http::address(url).is_ok_and(|(a, _)| a.ip().is_loopback()));
    }
    for head in [
        "Content-Length: 524289\r\n\r\n",
        "Transfer-Encoding: chunked\r\n\r\n80001\r\n",
        "Content-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n",
        "Transfer-Encoding: chunked\r\n\r\n2\r\na",
    ] {
        assert!(http::response(&mut format!("HTTP/1.1 200 OK\r\n{head}").as_bytes()).is_err());
    }
    assert_eq!(
        http::response(&mut &b"HTTP/1.1 502 ignored\r\n\r\n"[..]),
        Err("GATEWAY_HTTP")
    );
}

#[test]
fn text_cleanup() {
    assert_eq!(clean("  1. “继续\n 完成测试” "), "继续 完成测试");
    assert_eq!(clean("- `do it`"), "do it");
    for text in [
        "\"\"",
        "Delegated task x",
        "无法预测。",
        "没有明确下一步",
        "继续",
        "继续吧！",
        "继续做",
        "好的",
        "好",
        "好吧",
        "可以",
        "行",
        "收到",
        "明白了",
        "知道了",
        "谢谢",
        "感谢",
        "试试",
        "试一下",
        "试试看",
        "Continue.",
        "go ahead!",
        "yes",
        "yep",
        "OK",
        "okay",
        "sure",
        "thanks",
        "thank you",
        "looks good",
        "LGTM!",
        "Sounds good…",
        "",
    ] {
        assert_eq!(clean(text), "");
    }
    let specific = "继续把 tests/hud-prompt-suggestion.test.cjs 跑完";
    assert_eq!(clean(specific), specific);
    assert_eq!(clean(&"字".repeat(160)).chars().count(), 120);
}

fn payload() -> Value {
    json!({"threadId":"t","runId":"r","messages":[{"role":"user","text":"test"}]})
}

#[test]
fn rejects_echoes_of_original_and_recent_turns() -> TestResult {
    let ctx = context(
        &json!({"threadId":"t","runId":"r","originalRequest":"检查预测设置",
        "messages":[{"role":"user","text":"改为七档"},{"role":"assistant","text":"已改完，待验证。"}]}),
    )?;
    for reply in [
        "检查预测设置？",
        "改为七档！",
        "已改完，待验证？",
        "我来帮你跑测试",
        "Let me run the tests",
    ] {
        assert_eq!(ctx.suggestion(reply), "");
    }
    assert_eq!(ctx.suggestion("验证七档设置持久化"), "验证七档设置持久化");
    Ok(())
}

#[test]
fn conversation_keeps_roles_and_anchors() -> TestResult {
    let p = json!({"threadId":"t","runId":"r","originalRequest":"原始需求","threadTitle":"预测测试","branch":"release/foo","language":"zh",
        "messages":[{"role":"user","text":"第一步"},{"role":"user","text":"第二步"},
                    {"role":"assistant","text":"进展"},{"role":"assistant","text":"结论"},
                    {"role":"user","text":"选 B"},{"role":"assistant","text":"已改好"}],
        "planSteps":[{"status":"pending","text":"跑单测"},{"status":"completed","text":"不要带入"}]});
    let messages = context(&p)?.conversation();
    let claude = claude_body(&messages, "any", "off");
    let ollama = ollama_body(messages, "local", "low");
    let turns = claude["messages"].as_array().ok_or("turns")?;
    assert_eq!(turns.len(), 5);
    assert_eq!(
        turns[0],
        json!({"role":"user","content":"原始需求\n\n第一步\n\n第二步"})
    );
    assert_eq!(
        turns[1],
        json!({"role":"assistant","content":"进展\n\n结论"})
    );
    assert_eq!(turns[2]["content"], "选 B");
    assert_eq!(turns[3]["content"], "已改好");
    for (i, turn) in turns.iter().enumerate() {
        assert_eq!(turn["role"], if i % 2 == 0 { "user" } else { "assistant" });
        assert_eq!(ollama["messages"][i + 1], *turn);
    }
    let trigger = turns[4]["content"].as_str().ok_or("trigger")?;
    for hint in ["[SUGGESTION MODE]", "预测测试", "release/foo", "跑单测"] {
        assert!(trigger.contains(hint));
    }
    assert!(!trigger.contains("不要带入"));
    Ok(())
}

#[test]
fn conversation_normalizes_edges_without_repeating_first_request() -> TestResult {
    let mut p = payload();
    p["originalRequest"] = json!("test");
    let turns = context(&p)?.conversation();
    assert_eq!(turns.len(), 1);
    assert!(turns[0].text.starts_with("test\n\n[SUGGESTION MODE]"));
    let mut p = payload();
    p["messages"] = json!([{"role":"assistant","text":"done"},{"role":"user","text":"next"}]);
    let turns = context(&p)?.conversation();
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[0].role, "user");
    assert_eq!(turns[1].role, "assistant");
    assert_eq!(turns[2].role, "user");
    assert!(turns[2].text.starts_with("next\n\n[SUGGESTION MODE]"));
    Ok(())
}

#[test]
fn thinking_modes() -> TestResult {
    assert_eq!(Config::parse(json!({"thinking":"on"}))?.thinking, "high");
    for (model, mode, max, budget, effort) in [
        ("a:MAX", "auto", 4300, 4096, "high"),
        ("Ember", "auto", 2300, 2048, "medium"),
        ("v4.1-Flash", "auto", 2300, 2048, "medium"),
        ("any/ember:max", "auto", 4300, 4096, "high"),
        ("any/ember:max", "off", 120, 0, "off"),
        ("any/ember:max", "low", 1280, 1024, "low"),
        ("mini", "medium", 2300, 2048, "medium"),
        ("mini", "high", 4300, 4096, "high"),
        ("mini", "xhigh", 8500, 8192, "xhigh"),
        ("mini", "max", 16800, 16384, "max"),
        ("r1", "auto", 4300, 4096, "high"),
        ("Reasoner", "auto", 4300, 4096, "high"),
        ("thinking-v2", "auto", 4300, 4096, "high"),
        ("mini", "auto", 120, 0, "off"),
    ] {
        let cfg = Config::parse(json!({"thinking":mode}))?;
        let body = claude_body(&context(&payload())?.conversation(), model, &cfg.thinking);
        assert_eq!(body["max_tokens"], max);
        assert_eq!(
            body["model"],
            if model == "any/ember:max" {
                "any/ember"
            } else {
                model
            }
        );
        if budget == 0 {
            assert!(body.get("thinking").is_none());
            assert!(body.get("output_config").is_none());
        } else {
            assert_eq!(
                body["thinking"],
                json!({"type":"enabled","budget_tokens":budget})
            );
            assert_eq!(body["output_config"], json!({"effort":effort}));
        }
    }
    Ok(())
}

#[test]
fn local_prediction_both_framings() -> std::result::Result<(), Box<dyn std::error::Error>> {
    for chunked in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = thread::spawn(move || -> std::io::Result<()> {
            let (mut stream, _) = listener.accept()?;
            let mut reader = BufReader::new(&stream);
            let mut len = 0;
            for line in reader.by_ref().lines() {
                let line = line?;
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.strip_prefix("Content-Length: ") {
                    len = n.parse().unwrap_or_default();
                }
            }
            let mut request = vec![0; len];
            reader.read_exact(&mut request)?;
            let sent: Value = serde_json::from_slice(&request)?;
            assert_eq!(sent["model"], "test/deep:max");
            let reply=json!({"content":[{"type":"thinking","text":"ignored"},{"type":"text","text":"- 继续验证功能"}]}).to_string();
            write!(stream, "HTTP/1.1 200 OK\r\n")?;
            if chunked {
                write!(
                    stream,
                    "Transfer-Encoding: chunked\r\n\r\n1;ext=y\r\n{}\r\n{:x}\r\n{}\r\n0\r\nX-End: 1\r\n\r\n",
                    &reply[..1],
                    reply.len() - 1,
                    &reply[1..]
                )?;
            } else {
                write!(stream, "Content-Length: {}\r\n\r\n{reply}", reply.len())?;
            }
            Ok(())
        });
        let body = claude_body(
            &context(&payload())?.conversation(),
            "test/deep:max",
            "auto",
        );
        let response = http::post(&url, "/v1/messages", "", "", &body)?;
        assert_eq!(
            clean(response["content"][1]["text"].as_str().ok_or("text")?),
            "继续验证功能"
        );
        server.join().map_err(|_| "mock server")??;
    }
    Ok(())
}

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn serve(listener: &TcpListener, expected: &str, reply: Value) -> std::io::Result<Value> {
    let (mut stream, _) = listener.accept()?;
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    assert_eq!(line.trim(), format!("{expected} HTTP/1.1"));
    let mut size = 0;
    for line in reader.by_ref().lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if expected.starts_with("GET ") {
            let lower = line.to_ascii_lowercase();
            assert!(!lower.starts_with("content-length:") && !lower.starts_with("content-type:"));
        }
        if let Some(length) = line.strip_prefix("Content-Length: ") {
            size = length.parse().unwrap_or_default();
        }
        if expected.contains("/api/") {
            assert!(!line.starts_with("Authorization:") && !line.starts_with("x-api-key:"));
        }
    }
    let mut body = vec![0; size];
    reader.read_exact(&mut body)?;
    let reply = reply.to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}",
        reply.len()
    )?;
    if body.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_slice(&body)?)
    }
}

#[test]
fn ollama_auto_tags_then_chat() -> TestResult {
    for (mode, limit) in [
        ("auto", 1024),
        ("off", 120),
        ("low", 512),
        ("medium", 1024),
        ("high", 2048),
        ("xhigh", 4096),
        ("max", 4096),
    ] {
        let mut gateway = Gateway::load(Path::new("."), "ollama")?;
        assert_eq!(gateway.url, OLLAMA);
        let listener = TcpListener::bind("127.0.0.1:0")?;
        gateway.url = format!("http://{}", listener.local_addr()?);
        let server = thread::spawn(move || -> std::io::Result<()> {
            let tags = json!({"models":[{"name":"bad id"},{"name":"local:9b"},{"name":"local:9b"},{"name":"fast"}]});
            assert!(serve(&listener, "GET /api/tags", tags)?.is_null());
            let body = serve(
                &listener,
                "POST /api/chat",
                json!({"message":{"content":"- 继续验证"}}),
            )?;
            assert_eq!(body["model"], "local:9b");
            assert_eq!(body["stream"], false);
            assert_eq!(body["options"]["num_predict"], limit);
            assert_eq!(body["messages"][0]["content"], SYSTEM);
            assert_eq!(body["messages"][1]["role"], "user");
            assert_eq!(
                body.get("think"),
                match mode {
                    "auto" => None,
                    "off" => Some(&Value::Bool(false)),
                    _ => Some(&Value::Bool(true)),
                }
            );
            Ok(())
        });
        let cfg = Config {
            source: "ollama".into(),
            thinking: mode.into(),
            ..Config::default()
        };
        let response = predict(&gateway, &payload(), &cfg)?;
        server.join().map_err(|_| "mock server")??;
        assert_eq!(response["suggestion"], "继续验证");
        assert_eq!(response["model"], "local:9b");
    }
    Ok(())
}

#[test]
fn claude_gateway_auto_and_prefix() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let gateway = Gateway {
        url: format!("http://{}/anthropic/", listener.local_addr()?),
        ollama: false,
        token: "mock-only".into(),
        key: String::new(),
        preferred: None,
        declared: vec!["declared".into()],
    };
    let server = thread::spawn(move || -> std::io::Result<()> {
        let mut models = vec![
            json!({"id":"mock-only"}),
            json!({"id":"regular"}),
            json!({"id":"regular"}),
            json!({"id":"some-Mini"}),
        ];
        models.extend((0..90).map(|n| json!({"id":format!("extra-{n}")})));
        serve(
            &listener,
            "GET /anthropic/v1/models",
            json!({"data":models}),
        )?;
        let body = serve(
            &listener,
            "POST /anthropic/v1/messages",
            json!({"content":[{"type":"text","text":"mock-only"}]}),
        )?;
        assert_eq!(body["model"], "some-Mini");
        Ok(())
    });
    let discovery = gateway.discover();
    assert!(discovery.reachable);
    assert_eq!(discovery.ids.len(), MAX_MODELS);
    assert_eq!(discovery.ids[..3], ["declared", "regular", "some-Mini"]);
    assert_eq!(discovery.resolved.as_deref(), Some("some-Mini"));
    let cfg = Config {
        model: discovery.resolved.ok_or("no model")?,
        ..Config::default()
    };
    assert_eq!(predict(&gateway, &payload(), &cfg), Err("INVALID_RESPONSE"));
    server.join().map_err(|_| "mock server")??;
    Ok(())
}

#[cfg(unix)]
#[test]
fn gateway_rejects_linked_and_oversized_settings() -> TestResult {
    use std::os::unix::fs::symlink;
    let home = std::env::temp_dir().join(format!("t3-gateway-{}", std::process::id()));
    fs::create_dir(&home)?;
    fs::create_dir(home.join(".claude"))?;
    fs::create_dir_all(home.join(".t3/userdata"))?;
    let target = home.join("outside.json");
    fs::write(
        &target,
        r#"{"model":"linked","textGenerationModelSelection":{"instanceId":"claudeAgent","model":"linked"}}"#,
    )?;
    let claude = home.join(".claude/settings.json");
    symlink(&target, &claude)?;
    let linked = Gateway::load(&home, "claude_code");
    fs::remove_file(&claude)?;
    fs::write(&claude, vec![b' '; 2 * 1024 * 1024 + 1])?;
    let large = Gateway::load(&home, "claude_code");
    fs::remove_file(&claude)?;
    symlink(&target, home.join(".t3/userdata/settings.json"))?;
    let selection = Gateway::load(&home, "claude_code")?;
    fs::remove_dir_all(home)?;
    assert!(matches!(linked, Err("GATEWAY_SETTINGS_READ")));
    assert!(matches!(large, Err("GATEWAY_SETTINGS_READ")));
    assert_eq!(selection.preferred, None);
    Ok(())
}
