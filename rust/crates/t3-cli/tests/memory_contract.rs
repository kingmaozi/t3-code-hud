//! Isolated binary-level MCP and read-only recall tests.
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use t3_memory::schema::{put_vector, upsert_record};
use t3_memory::{MemoryVault, MicroIndexRequest};
use t3_protocol::memory::{MemoryModule, MemoryRecord, MemoryScope};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Result<Self> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "t3-cli-contract-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir)?;
        fs::create_dir(dir.join("project"))?;
        Ok(Self(dir.canonicalize()?))
    }
    fn run(&self, args: &[&str], input: &str) -> Result<String> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_t3-hub"))
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .args(args)
            .arg("--hub-dir")
            .arg(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or("stdin")?
            .write_all(input.as_bytes())?;
        let out = child.wait_with_output()?;
        assert!(out.status.success());
        Ok(String::from_utf8(out.stdout)?)
    }
    fn mcp(&self, root: &Path, name: &str, args: Value) -> Result<Value> {
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
        let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}});
        let out = self.run(
            &[
                "mcp",
                "--project-root",
                root.to_str().ok_or("root")?,
                "--embed-url",
                "offline",
            ],
            &format!("{init}\n{call}\n"),
        )?;
        let response: Value = serde_json::from_str(out.lines().nth(1).ok_or("no result")?)?;
        Ok(serde_json::from_str(
            response["result"]["content"][0]["text"]
                .as_str()
                .ok_or("missing text")?,
        )?)
    }
    fn seed(&self, root: &Path, title: &str, body: &str) -> Result<MemoryRecord> {
        let vault = MemoryVault::open_offline(self.0.join("memory"))?;
        let req = serde_json::from_value(
            json!({"projectRoot":root,"module":"pitfalls","title":title,"content":body,"tags":["pinned"],"agent":"user","autoEvolve":false}),
        )?;
        vault.save(&req)?.item.ok_or_else(|| "missing seed".into())
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn unbound_and_disabled_initialize_and_status_never_create_a_vault() -> Result<()> {
    let sb = Sandbox::new()?;
    let missing = sb.mcp(&sb.0.join("missing"), "memory_status", json!({}))?;
    assert_eq!(missing["projectBound"], false);
    assert!(!sb.0.join("memory").exists());
    fs::write(
        sb.0.join("memory-access.json"),
        r#"{"version":1,"enabled":false}"#,
    )?;
    let disabled = sb.mcp(&sb.0.join("project"), "memory_status", json!({}))?;
    assert_eq!(disabled["projectBound"], true);
    assert_eq!(disabled["enabled"], false);
    assert!(!sb.0.join("memory").exists());
    fs::remove_file(sb.0.join("memory-access.json"))?;
    fs::write(
        sb.0.join("installed-plugins.json"),
        r#"{"plugins":{"t3-hub-memory":{"enabled":false}}}"#,
    )?;
    let plugin_off = sb.mcp(&sb.0.join("project"), "memory_status", json!({}))?;
    assert_eq!(plugin_off["enabled"], false);
    assert!(!sb.0.join("memory").exists());
    fs::remove_file(sb.0.join("installed-plugins.json"))?;
    let empty = sb.mcp(&sb.0.join("project"), "memory_status", json!({}))?;
    assert_eq!(empty["enabled"], true);
    assert_eq!(empty["vaultAvailable"], false);
    assert_eq!(empty["indexedVectors"], 0);
    assert!(!sb.0.join("memory").exists());
    Ok(())
}

#[test]
fn status_counts_only_project_shared_and_current_checkout_vectors() -> Result<()> {
    let sb = Sandbox::new()?;
    let root = sb.0.join("project");
    let other = sb.0.join("other");
    fs::create_dir(&other)?;
    let shared = sb.seed(
        &root,
        "Shared rule",
        "A shared rule visible to both checkouts.",
    )?;
    let foreign = sb.seed(&other, "Other rule", "Outside project.")?;
    let conn = Connection::open(sb.0.join("memory/index.sqlite"))?;
    let mut local = shared.clone();
    local.id = "mem_local".into();
    local.scope = MemoryScope::Worktree;
    local.worktree_id = t3_core::resolve_worktree_context(&root)?.worktree_id;
    let mut hidden = local.clone();
    hidden.id = "mem_hidden".into();
    hidden.worktree_id = "~other".into();
    for rec in [&shared, &foreign, &local, &hidden] {
        upsert_record(&conn, rec)?;
        assert!(put_vector(
            &conn,
            &rec.id,
            "test",
            &[1., 0.],
            &rec.updated_at
        )?);
    }
    drop(conn);
    let result = sb.mcp(&root, "memory_status", json!({}))?;
    assert_eq!(result["indexedVectors"], 2);
    assert_eq!(
        sb.mcp(&other, "memory_status", json!({}))?["indexedVectors"],
        1
    );
    Ok(())
}

#[test]
fn search_forwards_drift_and_marks_unicode_truncation_but_read_is_complete() -> Result<()> {
    let sb = Sandbox::new()?;
    let root = sb.0.join("project");
    let body = format!(
        "See src/missing.rs for violetanchor. {} END",
        "例".repeat(1010)
    );
    let seed = sb.seed(&root, "violetanchor", &body)?;
    let search = sb.mcp(
        &root,
        "memory_search",
        json!({"projectRoot":root,"query":"violetanchor"}),
    )?;
    assert!(
        search["driftWarnings"][&seed.id]
            .as_str()
            .is_some_and(|s| s.contains("src/missing.rs")),
        "{search}"
    );
    assert_eq!(search["items"][0]["truncated"], true);
    assert_eq!(
        search["items"][0]["content"]
            .as_str()
            .ok_or("body")?
            .chars()
            .count(),
        1000
    );
    let read = sb.mcp(
        &root,
        "memory_read",
        json!({"projectRoot":root,"id":seed.id}),
    )?;
    assert_eq!(read["item"]["content"], body);
    assert!(read["item"].get("truncated").is_none());
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/missing.rs"), "")?;
    let clean = sb.mcp(
        &root,
        "memory_search",
        json!({"projectRoot":root,"query":"violetanchor"}),
    )?;
    assert!(clean.get("driftWarnings").is_none());
    Ok(())
}

#[test]
fn oldest_rules_survive_recent_windows_and_recall_honors_both_switches() -> Result<()> {
    let sb = Sandbox::new()?;
    let root = sb.0.join("project");
    let seed = sb.seed(&root, "Oldest safeguard", "Do not publish unless verified.")?;
    let conn = Connection::open(sb.0.join("memory/index.sqlite"))?;
    let mut rec = seed.clone();
    rec.tags.clear();
    rec.module = MemoryModule::Constraints;
    rec.id = "mem_old_constraint".into();
    rec.title = "Old constraint".into();
    rec.content = "Always preserve the exception.".into();
    upsert_record(&conn, &rec)?;
    rec.module = MemoryModule::Pitfalls;
    rec.updated_at = "2099-12-31T00:00:00.000Z".into();
    for n in 0..125 {
        rec.id = format!("mem_new{n}");
        rec.title = format!("Recent {n}");
        rec.content = format!("Recent ordinary detail {n}");
        upsert_record(&conn, &rec)?;
    }
    drop(conn);
    let _ = sb.seed(
        &root,
        "Regenerate index",
        "Refresh the shared project index.",
    )?;
    let vault = MemoryVault::open_readonly_offline(sb.0.join("memory"))?;
    let index = vault.build_micro_index(&MicroIndexRequest {
        project_root: Some(root.display().to_string()),
        ..Default::default()
    })?;
    assert!(index.pinned_ids.contains(&seed.id));
    let disk = fs::read_to_string(
        sb.0.join("memory/projects")
            .join(&seed.project_slug)
            .join("INDEX.md"),
    )?;
    for text in [&index.text, &disk] {
        assert!(
            text.contains("Oldest safeguard") && text.contains("Old constraint"),
            "{text}"
        );
    }
    let payload = json!({"cwd":root,"session_id":"recall","prompt":"safeguard"}).to_string();
    for (file, config) in [
        ("memory-access.json", json!({"version":1,"enabled":false})),
        (
            "installed-plugins.json",
            json!({"plugins":{"t3-hub-memory":{"enabled":false}}}),
        ),
    ] {
        fs::write(sb.0.join(file), config.to_string())?;
        for kind in ["session-start", "pre-invocation"] {
            let out: Value = serde_json::from_str(&sb.run(&["hook", kind], &payload)?)?;
            assert_eq!(
                out,
                serde_json::to_value(t3_protocol::hook::HookInjectOutput::silent_noop())?
            );
        }
        fs::remove_file(sb.0.join(file))?;
    }
    let out: Value = serde_json::from_str(&sb.run(&["hook", "session-start"], &payload)?)?;
    let context = out["additionalContext"].as_str().ok_or("missing context")?;
    assert!(
        context.contains("Do not publish unless verified.")
            && context.contains("Always preserve the exception."),
        "{context}"
    );
    assert!(context.find("Old constraint") < context.find("Recent "));
    Ok(())
}

#[test]
fn mcp_candidate_to_spec_and_session_map_roundtrip() -> Result<()> {
    let sb = Sandbox::new()?;
    let root = sb.0.join("project");
    let result=sb.mcp(&root,"memory_write",json!({"projectRoot":root,"module":"constraints","title":"Balance invariant","content":"Orders cannot overspend","subsystem":"orders","payload":{"trigger":{"amount":-1},"expected":{"accepted":false}}}))?;
    let id = result["item"]["id"].as_str().ok_or("candidate ID")?;
    assert_eq!(result["item"]["vaultTier"], "candidate");
    let export = || sb.mcp(&root, "memory_export_spec", json!({"projectRoot":root}));
    assert_eq!(export()?["records"], json!([]));
    let candidates = sb.mcp(
        &root,
        "memory_candidate_review",
        json!({"projectRoot":root,"action":"list"}),
    )?;
    assert_eq!(candidates["items"][0]["id"], id);
    assert_eq!(
        sb.mcp(
            &root,
            "memory_candidate_review",
            json!({"projectRoot":root,"action":"approve","id":id})
        )?["ok"],
        true
    );
    let spec = export()?;
    assert_eq!(spec["records"][0]["vaultTier"], "verified");
    assert_eq!(spec["records"][0]["evidenceState"], "unverified");
    assert_eq!(spec["records"][0]["grade"], "D");
    let payload = json!({"cwd":root,"session_id":"engineering"}).to_string();
    let hook: Value = serde_json::from_str(&sb.run(&["hook", "session-start"], &payload)?)?;
    assert!(
        hook["additionalContext"]
            .as_str()
            .is_some_and(|v| v.contains("# MAP.md") && v.contains("wiki/orders.md"))
    );
    Ok(())
}

#[test]
fn companion_private_state_unavailable_to_mcp() -> Result<()> {
    let box_dir = Sandbox::new()?;
    let root = box_dir.0.join("project");
    let userdata = box_dir.0.join(".t3/userdata");
    fs::create_dir_all(&userdata)?;
    let db = Connection::open(userdata.join("statev2.sqlite"))?;
    db.execute_batch("CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY, workspace_root TEXT, deleted_at TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,payload_json TEXT,deleted_at TEXT) STRICT;")?;
    db.execute(
        "INSERT INTO projection_projects VALUES('proj-opaque',?1,NULL)",
        [root.to_string_lossy().as_ref()],
    )?;
    let service = t3_companion::server::Service::new(
        &box_dir.0,
        std::sync::Arc::new(t3_companion::runner::CliRunner),
    )?;
    let saved=service.dispatch("companion:strategy:apply",&json!({"environmentId":"local","projectId":"proj-opaque","worktreeId":"w","threadId":"t","op":"add","baseRevision":0,"item":{"id":"x","kind":"goal","text":"private-sentinel"}}));
    assert_eq!(saved["ok"], true);
    let out=box_dir.run(&["mcp","--project-root",root.to_str().ok_or("root")?,"--embed-url","offline"],concat!(
 r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,"
",
 r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,"
",
 r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"companion_project_brief","arguments":{}}}"#,"
"))?;
    let rows = out
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    assert!(rows[1]["result"]["tools"].is_array());
    assert!(!rows[1].to_string().contains("companion_project_brief"));
    assert_eq!(rows[2]["error"]["code"], -32602);
    assert!(!out.contains("private-sentinel"));
    assert!(!box_dir.0.join("memory").exists());
    Ok(())
}

#[test]
fn context_search_guardrail_backfill_strictly_honors_scope_filter() -> Result<()> {
    let sb = Sandbox::new()?;
    let root = sb.0.join("project");

    let vault = MemoryVault::open_offline(sb.0.join("memory"))?;
    // 1. Shared topic matching query "alpha" (hits 1 regular memory, triggering guardrail backfill).
    vault.save(&serde_json::from_value(json!({
        "projectRoot": root,
        "module": "topics",
        "kind": "note",
        "scope": "shared",
        "title": "alpha architecture overview",
        "content": "alpha service handles shared routing",
        "agent": "user",
        "autoEvolve": false
    }))?)?;
    // 2. Worktree-private pinned constraint (does NOT match "alpha", ONLY reachable via backfill).
    vault.save(&serde_json::from_value(json!({
        "projectRoot": root,
        "module": "constraints",
        "kind": "constraint",
        "scope": "worktree",
        "title": "worktree-only secret rule",
        "content": "PRIVATE_WT_GUARDRAIL_NEVER_IN_SHARED",
        "tags": ["pinned"],
        "agent": "user",
        "autoEvolve": false
    }))?)?;
    // 3. Shared pinned constraint (does NOT match "alpha").
    vault.save(&serde_json::from_value(json!({
        "projectRoot": root,
        "module": "constraints",
        "kind": "constraint",
        "scope": "shared",
        "title": "shared global redline",
        "content": "SHARED_GUARDRAIL_VISIBLE_IN_SHARED",
        "tags": ["pinned"],
        "agent": "user",
        "autoEvolve": false
    }))?)?;
    drop(vault);

    // Query with explicit scope="shared" -> MUST NOT leak PRIVATE_WT_GUARDRAIL_NEVER_IN_SHARED!
    let shared_res = sb.mcp(
        &root,
        "context_search",
        json!({
            "projectRoot": root,
            "query": "alpha",
            "scope": "shared",
            "limit": 6,
            "includeCode": false
        }),
    )?;
    let shared_dump = shared_res.to_string();
    assert!(
        shared_dump.contains("SHARED_GUARDRAIL_VISIBLE_IN_SHARED"),
        "expected shared guardrail in {shared_dump}"
    );
    assert!(
        !shared_dump.contains("PRIVATE_WT_GUARDRAIL_NEVER_IN_SHARED"),
        "scope=shared leaked worktree-private guardrail: {shared_dump}"
    );

    // Query with explicit scope="worktree" -> MUST NOT include SHARED_GUARDRAIL_VISIBLE_IN_SHARED!
    let wt_res = sb.mcp(
        &root,
        "context_search",
        json!({
            "projectRoot": root,
            "query": "alpha",
            "scope": "worktree",
            "limit": 6,
            "includeCode": false
        }),
    )?;
    let wt_dump = wt_res.to_string();
    assert!(
        wt_dump.contains("PRIVATE_WT_GUARDRAIL_NEVER_IN_SHARED"),
        "expected worktree guardrail in {wt_dump}"
    );
    assert!(
        !wt_dump.contains("SHARED_GUARDRAIL_VISIBLE_IN_SHARED"),
        "scope=worktree leaked shared guardrail: {wt_dump}"
    );
    Ok(())
}
