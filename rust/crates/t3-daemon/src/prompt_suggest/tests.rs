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
        "",
    ] {
        assert_eq!(clean(text), "");
    }
    assert_eq!(clean(&"字".repeat(160)).chars().count(), 120);
}

fn payload() -> Value {
    json!({"threadId":"t","runId":"r","messages":[{"role":"user","text":"test"}]})
}

#[test]
fn thinking_modes() {
    for (model, mode, max, budget, effort) in [
        ("a:MAX", "auto", 4300, 4096, false),
        ("Ember", "auto", 2300, 2048, false),
        ("any/ember:max", "auto", 4300, 4096, true),
        ("any/ember:max", "off", 120, 0, false),
        ("any/ember:max", "on", 4300, 4096, true),
        ("fast", "on", 4300, 4096, false),
        ("r1", "auto", 4300, 4096, false),
        ("Reasoner", "auto", 4300, 4096, false),
        ("thinking-v2", "auto", 4300, 4096, false),
        ("mini", "auto", 120, 0, false),
    ] {
        let body = claude_body("{}", model, mode);
        assert_eq!(body["max_tokens"], max);
        assert_eq!(body["model"], if effort { "any/ember" } else { model });
        assert_eq!(
            body["thinking"]["budget_tokens"].as_u64().unwrap_or(0),
            budget
        );
        assert_eq!(body.get("thinking").is_some(), budget > 0);
        assert_eq!(body["output_config"]["effort"] == "max", effort);
    }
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
        let body = claude_body(&context(&payload())?, "test/deep:max", "auto");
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
    for mode in ["auto", "on", "off"] {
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
            assert_eq!(body["options"]["num_predict"], 120);
            assert_eq!(body["messages"][0]["content"], SYSTEM);
            assert_eq!(body["messages"][1]["role"], "user");
            assert_eq!(
                body.get("think"),
                if mode == "off" {
                    Some(&Value::Bool(false))
                } else {
                    None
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
