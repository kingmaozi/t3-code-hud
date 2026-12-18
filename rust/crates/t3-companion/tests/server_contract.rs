use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};
use t3_companion::{
    config::Settings,
    runner::{CompanionRunner, Output, Usage},
    server::{Service, bind},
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
