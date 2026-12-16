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
        "http://localhost:3000/x",
        "http://127.0.0.2",
        "http://localhost:80\r\nX:",
    ] {
        assert!(http::address(url).is_err());
    }
    for url in [
        "http://localhost:3425/",
        "http://127.0.0.1",
        "http://[::1]:80",
    ] {
        assert!(http::address(url).is_ok_and(|a| a.ip().is_loopback()));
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
fn model_presets() -> Result<()> {
    for (model, max, budget) in [
        (FLASH_MAX, 4300, 4096),
        (MUSE, 2300, 2048),
        (MUSE_MAX, 4300, 4096),
        (FLASH, 120, 0),
        (LOCAL, 120, 0),
    ] {
        let body = request_body(&payload(), model)?;
        assert_eq!(body["max_tokens"], max);
        assert_eq!(body["model"], if model == MUSE_MAX { MUSE } else { model });
        assert_eq!(
            body["thinking"]["budget_tokens"].as_u64().unwrap_or(0),
            budget
        );
        assert_eq!(body["output_config"]["effort"] == "max", model == MUSE_MAX);
    }
    assert!(request_body(&payload(), "antigravity").is_err());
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
            assert_eq!(sent["model"], FLASH_MAX);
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
        let body = request_body(&payload(), FLASH_MAX)?;
        let response = http::post(&url, "", "", &body)?;
        assert_eq!(
            clean(response["content"][1]["text"].as_str().ok_or("text")?),
            "继续验证功能"
        );
        server.join().map_err(|_| "mock server")??;
    }
    Ok(())
}
