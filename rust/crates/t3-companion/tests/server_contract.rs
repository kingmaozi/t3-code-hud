use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use t3_companion::{
    config::Settings,
    runner::{CompanionRunner, Output, Usage},
    server::{Service, bind, serve},
    *,
};

struct Fixture(PathBuf);
impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let path = std::env::temp_dir()
            .canonicalize()?
            .join(format!("r2-{name}-{}", std::process::id()));
        fs::create_dir(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        Ok(Self(path))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
struct Final;
impl CompanionRunner for Final {
    fn run(&self, _: &Settings, _: &str, _: &AtomicBool) -> Result<Output> {
        Ok(Output {
            text: json!({"type":"Final","verdict":"complete","text":"done"}).to_string(),
            usage: Usage::default(),
        })
    }
}
fn check_before_analysis(service: &Service, action: &str, p: &Value) {
    let first = service.dispatch(action, p);
    let second = service.dispatch(action, p);
    assert_eq!(first["sync"]["sequence"], 1, "{first}");
    assert_eq!(first["sync"]["state"], "candidate_done", "{first}");
    assert_eq!(second["sync"]["state"], "verifying", "{second}");
    assert_eq!(second["analyzedThrough"], 0);
}
#[test]
fn local_completed_before_analysis() -> Result<()> {
    let dir = Fixture::new("local")?;
    let path = dir.0.join("source.sqlite");
    let src = rusqlite::Connection::open(&path)?;
    src.execute_batch("CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
    INSERT INTO orchestration_events VALUES('thread','t',1);
    CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER) STRICT;
    INSERT INTO orchestration_v2_projection_messages VALUES('t','m','user','{\"text\":\"ship\"}',1);")?;
    for table in ["runs", "runtime_requests", "turn_items", "subagents"] {
        src.execute_batch(&format!(
            "CREATE TABLE orchestration_v2_projection_{table}(thread_id TEXT,status TEXT) STRICT;"
        ))?;
    }
    let service = Service::new(&dir.0, Arc::new(Final))?;
    let p = json!({"environmentId":"local","projectId":"p","worktreeId":"w","threadId":"t","statePath":path});
    check_before_analysis(&service, "companion:thread:state", &p);
    assert_eq!(
        service
            .dispatch("companion:thread:state", &p)
            .get("workspaceSummary"),
        Some(&Value::Null)
    );
    let root = dir.0.join("project");
    fs::create_dir(&root)?;
    let mut p = p;
    p["projectRoot"] = json!(root);
    let plans = dir.0.join("task-plans");
    fs::create_dir(&plans)?;
    let sample = ["sk", "-synthetic", "1010101010"].concat();
    fs::write(plans.join("t.json"),json!({"threadId":"t","projectRoot":root,"title":sample,"steps":[{"text":"first","status":"completed"},{"text":"last","status":"pending"}]}).to_string())?;
    let state = service.dispatch("companion:thread:state", &p);
    assert_eq!(state["ctoMode"], "milestone");
    assert_eq!(state["lastMessageAtMs"], 1);
    p["op"] = json!("setMode");
    p["baseRevision"] = json!(0);
    p["mode"] = json!("active");
    assert_eq!(
        service.dispatch("companion:strategy:apply", &p)["mode"],
        "active"
    );
    let reopened = Service::new(&dir.0, Arc::new(Final))?;
    assert_eq!(
        reopened.dispatch("companion:thread:state", &p)["ctoMode"],
        "explore"
    );
    assert_eq!(
        service.dispatch("companion:brief:setMode", &p)["code"],
        "PROTOCOL_RETIRED"
    );
    p.as_object_mut()
        .ok_or(Error::Invalid)?
        .remove("baseRevision");
    p.as_object_mut().ok_or(Error::Invalid)?.remove("mode");
    let summary = &state["workspaceSummary"];
    assert_eq!(summary["planCompleted"], 1, "{state}");
    assert_eq!(summary["planTotal"], 2);
    assert_eq!(summary["dirtyFiles"], 0);
    assert_eq!(summary["siblingThreads"], 0);
    assert!(
        summary["planTitle"]
            .as_str()
            .is_some_and(|s| s.contains("{{API_KEY_"))
    );
    assert!(!state.to_string().contains(&sample));
    fs::write(
        root.join("README.md"),
        ["PROD", "_ROOT_", "PASSWORD", "=synthetic"].concat(),
    )?;
    p["text"] = json!("rewrite");
    for action in ["companion:analyze", "companion:rewrite"] {
        assert_eq!(service.dispatch(action, &p)["code"], "REDACTION_BLOCKED");
    }
    symlink(&root, dir.0.join("alias"))?;
    for invalid in [
        json!(dir.0.join("alias")),
        json!(root.join("README.md")),
        json!("project"),
    ] {
        p["projectRoot"] = invalid;
        assert_eq!(
            service
                .dispatch("companion:thread:state", &p)
                .get("workspaceSummary"),
            Some(&Value::Null)
        );
    }
    Ok(())
}
#[test]
fn remote_completed_before_analysis() -> Result<()> {
    let dir = Fixture::new("remote")?;
    let service = Service::new(&dir.0, Arc::new(Final))?;
    let mut p = json!({"environmentId":"remote","projectId":"p","worktreeId":"w","threadId":"t","projection":{"sequence":1,"threadId":"t","messages":[{"messageId":"m","role":"user","createdAt":1,"text":"ship"}]}});
    p["projectRoot"] = json!(dir.0);
    p["statePath"] = json!(dir.0.join("forged.sqlite"));
    fs::write(
        dir.0.join("README.md"),
        ["PROD", "_ROOT_", "PASSWORD", "=synthetic"].concat(),
    )?;
    p["mode"] = json!("director");
    assert_eq!(
        service.dispatch("companion:analyze", &p)["code"],
        "COMPANION_UNAVAILABLE"
    );
    p["text"] = json!("进展如何");
    assert_eq!(
        service.dispatch("companion:analyze", &p)["analysis"]["decision_kind"],
        "ready_to_close"
    );
    assert_eq!(
        service.dispatch("companion:brief:setMode", &p)["code"],
        "INVALID_PARAMS"
    );
    let action = "companion:thread:reportRemoteProjection";
    check_before_analysis(&service, action, &p);
    assert_eq!(service.dispatch("companion:analyze", &p)["ok"], true);
    let state = service.dispatch("companion:thread:state", &p);
    assert_eq!(state.get("ctoMode"), Some(&Value::Null));
    assert_eq!(state["lastMessageAtMs"], 1);
    assert_eq!(state["analyzedThrough"], 0);
    p["text"] = json!("  ");
    assert_eq!(
        service.dispatch("companion:analyze", &p)["analysis"]["verdict"],
        "complete"
    );
    assert_eq!(
        service.dispatch("companion:thread:state", &p)["analyzedThrough"],
        1
    );
    assert_eq!(
        service
            .dispatch("companion:thread:state", &p)
            .get("workspaceSummary"),
        Some(&Value::Null)
    );
    // Service initialization creates the settings directory. Remote dispatch must leave it empty.
    assert!(fs::read_dir(dir.0.join("companion"))?.next().is_none());
    p["projection"]["sequence"] = 2.into();
    p["projection"]["messages"] = json!([]);
    let next = service.dispatch(action, &p);
    assert_eq!(next["sync"]["state"], "candidate_done");
    assert_eq!(next["analyzedThrough"], 1);
    Ok(())
}
#[test]
fn socket_refuses_writable_parents() -> Result<()> {
    let dir = Fixture::new("mode")?;
    let socket = dir.0.join("s");
    for mode in [0o775, 0o777] {
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(mode))?;
        assert!(bind(&socket).is_err(), "bound in {mode:o}");
        assert!(!socket.exists());
    }
    Ok(())
}
#[test]
fn socket_refuses_symlink_parent() -> Result<()> {
    let dir = Fixture::new("link")?;
    symlink(&dir.0, dir.0.join("alias"))?;
    assert!(bind(&dir.0.join("alias/s")).is_err());
    assert!(!dir.0.join("s").exists());
    Ok(())
}
#[test]
fn socket_is_private_in_traversable_directory() -> Result<()> {
    let dir = Fixture::new("private")?;
    fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755))?;
    let socket = dir.0.join("s");
    let _listener = bind(&socket)?;
    assert_eq!(
        socket.symlink_metadata()?.permissions().mode() & 0o7777,
        0o600
    );
    Ok(())
}

#[test]
fn running_director_uses_local_brief_and_preserves_turn_end_review() -> Result<()> {
    struct Director;
    impl CompanionRunner for Director {
        fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
            let data: Value =
                serde_json::from_str(prompt.rsplit_once("证据=").ok_or(Error::Invalid)?.1)?;
            assert_eq!(data["mode"], "director");
            assert_eq!(data["strategy"]["mode"], "active");
            assert_eq!(data["strategy"]["items"][0]["text"], "keep desktop");
            assert_eq!(data["liveStreamingPreview"], "checking");
            assert!(prompt.contains("大白话") && prompt.contains("验收门禁命令"));
            Ok(Output {
                text:json!({"type":"Final","verdict":"complete","text":"正在检查","refs":["m"],
                    "claims":[{"source_message_id":"m","kind":"goal","polarity":"require","quote":"ship"}]}).to_string(),
                usage:Usage::default(),
            })
        }
    }
    let dir = Fixture::new("director")?;
    let path = dir.0.join("source.sqlite");
    let src = rusqlite::Connection::open(&path)?;
    src.execute_batch(r#"CREATE TABLE orchestration_events(aggregate_kind TEXT,stream_id TEXT,sequence INTEGER) STRICT;
        INSERT INTO orchestration_events VALUES('thread','t',4);
        CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,message_id TEXT,role TEXT,payload_json TEXT,created_at INTEGER) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES
        ('t','m','user','{"text":"ship"}',2),
        ('t','draft','assistant','{"text":"checking","streaming":true}',3),
        ('t','gone','user','{"deleted":true}',4);
        CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT,status TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_runs VALUES('t','running');
        CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id TEXT,status TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT,status TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT,status TEXT) STRICT;"#)?;
    let service = Service::new(&dir.0, Arc::new(Director))?;
    let mut p = json!({"environmentId":"local","projectId":"p","worktreeId":"w","threadId":"sibling","statePath":path,"ctoMode":"explore","text":"keep desktop"});
    p["op"] = json!("add");
    p["baseRevision"] = json!(0);
    p["item"] = json!({"kind":"goal","text":"keep desktop"});
    assert_eq!(service.dispatch("companion:strategy:apply", &p)["ok"], true);
    p["op"] = json!("setMode");
    p["mode"] = json!("active");
    p["baseRevision"] = json!(1);
    assert_eq!(service.dispatch("companion:strategy:apply", &p)["ok"], true);
    p.as_object_mut()
        .ok_or(Error::Invalid)?
        .remove("baseRevision");
    p["threadId"] = json!("t");
    p["text"] = json!("现在在干嘛");
    p["mode"] = json!("director");
    let result = service.dispatch("companion:analyze", &p);
    assert_eq!(result["revision"], 0, "{result}");
    let state = service.dispatch("companion:thread:state", &p);
    assert_eq!(state["sync"]["state"], "running");
    assert_eq!(state["analyzedThrough"], 0);
    assert_eq!(state["lastMessageAtMs"], 2);
    assert_eq!(state["ctoMode"], "explore");
    p["projectId"] = json!("other");
    assert_eq!(
        service.dispatch("companion:brief:get", &p)["brief"]["ctoMode"],
        "milestone"
    );
    Ok(())
}

fn uds_call_line(socket: &Path, req_line: &[u8]) -> Result<Value> {
    let mut client = UnixStream::connect(socket)?;
    client.set_read_timeout(Some(Duration::from_secs(15)))?;
    client.set_write_timeout(Some(Duration::from_secs(15)))?;
    let write_err = client
        .write_all(req_line)
        .and_then(|()| client.flush())
        .err();
    let mut raw = String::new();
    let read_res = BufReader::new(&client).read_line(&mut raw);
    assert!(
        write_err.is_none(),
        "uds write failed ({} bytes): write_err={write_err:?}, read_res={read_res:?}, raw_len={}",
        req_line.len(),
        raw.len()
    );
    let n = read_res?;
    assert!(
        n > 0 && !raw.trim().is_empty(),
        "uds returned empty EOF response ({} bytes)",
        req_line.len()
    );
    Ok(serde_json::from_str(&raw)?)
}

#[test]
fn uds_serve_handles_large_remote_projection_and_rejects_oversized_line() -> Result<()> {
    struct ServeGuard {
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<Result<()>>>,
    }
    impl ServeGuard {
        fn shutdown(&mut self) -> Result<()> {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                handle.join().map_err(|_| Error::Unavailable)??;
            }
            Ok(())
        }
    }
    impl Drop for ServeGuard {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    let dir = Fixture::new("uds-large")?;
    let socket = dir.0.join("s");
    let listener = bind(&socket)?;
    let service = Arc::new(Service::new(&dir.0, Arc::new(Final))?);
    let stop = Arc::new(AtomicBool::new(false));
    let server_service = Arc::clone(&service);
    let server_stop = Arc::clone(&stop);
    let mut guard = ServeGuard {
        stop,
        handle: Some(thread::spawn(move || {
            serve(listener, server_service, server_stop, None)
        })),
    };

    let msg_text = "跨设备同步会话投影样本。".repeat(60);
    let messages: Vec<Value> = (0..120)
        .map(|i| {
            json!({
                "messageId": format!("m{i}"),
                "role": if i % 2 == 0 { "user" } else { "assistant" },
                "createdAt": i64::from(i + 1),
                "text": msg_text,
            })
        })
        .collect();
    let mut req_json = serde_json::to_string(&json!({
        "id": 1,
        "action": "companion:thread:reportRemoteProjection",
        "payload": {
            "environmentId": "remote",
            "projectId": "p",
            "worktreeId": "w",
            "threadId": "t",
            "projection": {
                "sequence": 1,
                "threadId": "t",
                "messages": messages,
            },
        },
    }))?;
    req_json.push('\n');
    assert!(
        req_json.len() > 260 * 1024,
        "expected >260 KiB request, got {}",
        req_json.len()
    );

    let resp = uds_call_line(&socket, req_json.as_bytes())?;
    assert_eq!(resp["id"], 1, "{resp}");
    assert_eq!(resp["result"]["ok"], true, "{resp}");
    assert_eq!(resp["result"]["sync"]["sequence"], 1, "{resp}");
    assert_eq!(resp["result"]["sync"]["state"], "candidate_done", "{resp}");

    let mut state_req = serde_json::to_string(&json!({
        "id": 2,
        "action": "companion:thread:state",
        "payload": {
            "environmentId": "remote",
            "projectId": "p",
            "worktreeId": "w",
            "threadId": "t",
        },
    }))?;
    state_req.push('\n');
    let state_resp = uds_call_line(&socket, state_req.as_bytes())?;
    assert_eq!(state_resp["id"], 2, "{state_resp}");
    assert_eq!(state_resp["result"]["ok"], true, "{state_resp}");
    assert_eq!(state_resp["result"]["sync"]["sequence"], 1, "{state_resp}");

    let sample_body = "跨设备同步会话投影样本。".repeat(1366);
    assert!(sample_body.len() > 48 * 1024);
    let mut redact_req = serde_json::to_string(&json!({
        "id": 3,
        "action": "companion:redaction:test",
        "payload": {
            "text": sample_body,
        },
    }))?;
    redact_req.push('\n');
    let redact_resp = uds_call_line(&socket, redact_req.as_bytes())?;
    assert_eq!(redact_resp["id"], 3, "{redact_resp}");
    assert_eq!(redact_resp["result"]["ok"], true, "{redact_resp}");
    let masked_text = redact_resp["result"]["outcome"]["Masked"]["text"]
        .as_str()
        .ok_or(Error::Invalid)?;
    assert!(masked_text.len() > 32 * 1024);
    assert_eq!(masked_text.len(), sample_body.len());
    assert_eq!(masked_text, sample_body);

    let mut oversized = Vec::with_capacity(4 * 1024 * 1024 + 256);
    oversized.extend_from_slice(br#"{"id":4,"action":"companion:status","payload":{"pad":""#);
    oversized.resize(4 * 1024 * 1024 + 200, b'a');
    oversized.extend_from_slice(b"\"}}\n");
    assert!(oversized.len() > 4 * 1024 * 1024 + 128);
    {
        let mut client = UnixStream::connect(&socket)?;
        client.set_read_timeout(Some(Duration::from_secs(15)))?;
        client.set_write_timeout(Some(Duration::from_secs(15)))?;
        let _ = client.write_all(&oversized);
        let _ = client.flush();
        let mut rejected = String::new();
        let read_res = BufReader::new(&client).read_line(&mut rejected);
        assert!(
            read_res.is_err() || rejected.is_empty(),
            "expected oversized request to be rejected, got: {rejected}"
        );
    }

    let mut status_req = serde_json::to_string(&json!({
        "id": 5,
        "action": "companion:status",
        "payload": {},
    }))?;
    status_req.push('\n');
    let status_resp = uds_call_line(&socket, status_req.as_bytes())?;
    assert_eq!(status_resp["id"], 5, "{status_resp}");
    assert_eq!(status_resp["result"]["ok"], true, "{status_resp}");

    guard.shutdown()?;
    Ok(())
}
