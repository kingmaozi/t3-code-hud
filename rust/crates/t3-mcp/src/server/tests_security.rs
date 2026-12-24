use super::access_hints::{
    T3_RUNTIME_HINTS_FILENAME, T3_RUNTIME_HINTS_SCOPE, T3_TRUNCATED_TOOLS, is_loopback_endpoint,
    read_t3_runtime_hints_payload,
};
use super::tests::{MockBackend, TempDir, call_tool_req, decode_tool_result, sample_record};
use super::tool_defs::SEARCH_CONTENT_MAX_CHARS;
use super::*;
use serde_json::{Value, json};
use std::fs;
use std::io::{Cursor, Write};
use t3_core::VerifiedProjectIdentity;
use t3_protocol::mcp::{
    ERR_INVALID_PARAMS, ERR_PARSE, JSONRPC_VERSION, JsonRpcId, JsonRpcRequest, JsonRpcResponse,
    TOOL_MEMORY_CONSOLIDATE, TOOL_MEMORY_READ, TOOL_MEMORY_ROLLBACK, TOOL_MEMORY_SEARCH,
    TOOL_MEMORY_STATUS, TOOL_MEMORY_WRITE, TOOL_PLAN_UPDATE, TOOL_SKILL_READ, ToolContent,
    ToolDefinition,
};
use t3_protocol::memory::{ScopeFilter, SearchResponse};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[test]
fn dispatches_all_eight_tools_and_enforces_limits_and_scopes()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("all-tools")?;
    let identity = VerifiedProjectIdentity::bind(&dir.0)?;
    let root_path = identity.canonical_root().to_path_buf();
    let root_str = root_path.to_string_lossy().into_owned();

    let mock = MockBackend::default();
    let long_content = "x".repeat(1500);
    mock.state
        .borrow_mut()
        .search_items
        .push(sample_record("mem_1", &long_content));

    let mut server = McpServer::new(Some(identity), Box::new(mock.clone()))
        .with_plan_backend(Box::new(mock.clone()))
        .with_skill_backend(Box::new(mock.clone()));

    // 1. memory_status
    let st_resp = server.handle_request(&call_tool_req(1, TOOL_MEMORY_STATUS, json!({})));
    let st_res = decode_tool_result(&st_resp)?;
    assert_eq!(st_res.is_error, None);
    let ToolContent::Text { text } = &st_res.content[0];
    let st_json: Value = serde_json::from_str(text)?;
    assert_eq!(st_json["projectBound"], true);
    assert_eq!(st_json["projectRoot"], root_str);

    // 2. memory_search (clamps limit 99 -> 20, compacts history & content)
    let s_resp = server.handle_request(&call_tool_req(
        2,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "wal", "projectRoot": root_str, "limit": 99 }),
    ));
    let s_res = decode_tool_result(&s_resp)?;
    assert_eq!(s_res.is_error, None);
    let ToolContent::Text { text } = &s_res.content[0];
    let s_parsed: SearchResponse = serde_json::from_str(text)?;
    assert_eq!(s_parsed.items[0].history.len(), 0);
    assert_eq!(s_parsed.items[0].content.len(), SEARCH_CONTENT_MAX_CHARS);
    let recorded_search = mock
        .state
        .borrow()
        .last_search
        .clone()
        .ok_or("missing last_search")?;
    assert_eq!(recorded_search.limit, Some(20));
    assert_eq!(recorded_search.track_hits, Some(false));

    // 3a. memory_read hit returns singular `item` preserving full content & history
    let r_resp = server.handle_request(&call_tool_req(
        3,
        TOOL_MEMORY_READ,
        json!({ "id": "mem_1", "projectRoot": root_str }),
    ));
    let r_res = decode_tool_result(&r_resp)?;
    assert_eq!(r_res.is_error, None);
    let ToolContent::Text { text } = &r_res.content[0];
    let r_json: Value = serde_json::from_str(text)?;
    assert_eq!(r_json["ok"], true);
    assert_eq!(r_json["item"]["id"], "mem_1");
    assert_eq!(r_json["item"]["history"].as_array().map(Vec::len), Some(1));
    assert_eq!(r_json["item"]["content"].as_str().map(str::len), Some(1500));
    assert!(r_json.get("items").is_none());

    // 3b. memory_read miss returns `{ ok: false, item: null, error }` + `isError: true`
    let miss_resp = server.handle_request(&call_tool_req(
        31,
        TOOL_MEMORY_READ,
        json!({ "id": "mem_missing", "projectRoot": root_str }),
    ));
    let miss_res = decode_tool_result(&miss_resp)?;
    assert_eq!(miss_res.is_error, Some(true));
    let ToolContent::Text { text } = &miss_res.content[0];
    let miss_json: Value = serde_json::from_str(text)?;
    assert_eq!(miss_json["ok"], false);
    assert_eq!(miss_json["item"], Value::Null);
    assert!(miss_json["error"].is_string());

    // 4. memory_write preserves omitted scope as None, defaults conflictGuard=true, forwards autoEvolve
    let w_resp = server.handle_request(&call_tool_req(
        4,
        TOOL_MEMORY_WRITE,
        json!({
            "module": "pitfalls",
            "title": "WIP note",
            "content": "Temporary finding",
            "kind": "wip",
            "supersedesId": "mem_1",
            "autoEvolve": false,
            "projectRoot": root_str
        }),
    ));
    let w_res = decode_tool_result(&w_resp)?;
    assert_eq!(w_res.is_error, None);
    let recorded_write = mock
        .state
        .borrow()
        .last_write
        .clone()
        .ok_or("missing last_write")?;
    assert_eq!(recorded_write.scope, None);
    assert_eq!(recorded_write.reject_protected_supersedes, Some(true));
    assert_eq!(recorded_write.conflict_guard, Some(true));
    assert_eq!(recorded_write.auto_evolve, Some(false));

    // 4b. memory_write forwards structured conflictGuard payload faithfully
    mock.state.borrow_mut().write_response = Some(json!({
        "ok": false,
        "saved": false,
        "conflict": true,
        "existingId": "mem_1",
        "conflictReason": "polarity-flip-conflict",
        "candidates": [{ "id": "mem_1", "title": "Avoid restarts", "module": "pitfalls", "excerpt": "body" }]
    }));
    let conflict_resp = server.handle_request(&call_tool_req(
        41,
        TOOL_MEMORY_WRITE,
        json!({
            "module": "pitfalls",
            "title": "Avoid restarts",
            "content": "Always restart",
            "projectRoot": root_str
        }),
    ));
    let conflict_res = decode_tool_result(&conflict_resp)?;
    assert_eq!(conflict_res.is_error, None);
    let ToolContent::Text { text } = &conflict_res.content[0];
    let conflict_json: Value = serde_json::from_str(text)?;
    assert_eq!(conflict_json["conflict"], true);
    assert_eq!(conflict_json["existingId"], "mem_1");
    assert_eq!(conflict_json["conflictReason"], "polarity-flip-conflict");
    mock.state.borrow_mut().write_response = None;

    // 5. memory_consolidate forwards full ConsolidateRequest
    let c_resp = server.handle_request(&call_tool_req(
        5,
        TOOL_MEMORY_CONSOLIDATE,
        json!({
            "projectRoot": root_str,
            "projectSlug": "demo",
            "scopeFilter": "shared",
            "dryRun": true,
            "exactOnly": true
        }),
    ));
    assert_eq!(decode_tool_result(&c_resp)?.is_error, None);
    let recorded_cons = mock
        .state
        .borrow()
        .last_consolidate
        .clone()
        .ok_or("missing last_consolidate")?;
    assert_eq!(
        recorded_cons.project_root.as_deref(),
        Some(root_str.as_str())
    );
    assert_eq!(recorded_cons.project_slug.as_deref(), Some("demo"));
    assert_eq!(recorded_cons.scope_filter, Some(ScopeFilter::Shared));
    assert_eq!(recorded_cons.dry_run, Some(true));
    assert_eq!(recorded_cons.exact_only, Some(true));

    // 6. memory_rollback
    let rb_resp = server.handle_request(&call_tool_req(
        6,
        TOOL_MEMORY_ROLLBACK,
        json!({ "id": "mem_1", "targetVersion": 1, "projectRoot": root_str }),
    ));
    assert_eq!(decode_tool_result(&rb_resp)?.is_error, None);
    let recorded_rb = mock
        .state
        .borrow()
        .last_rollback
        .clone()
        .ok_or("missing last_rollback")?;
    assert_eq!(recorded_rb.reject_protected_rollback, Some(true));

    // 7. plan_update
    let p_resp = server.handle_request(&call_tool_req(
        7,
        TOOL_PLAN_UPDATE,
        json!({ "title": "Ship Rust MCP", "steps": [] }),
    ));
    assert_eq!(decode_tool_result(&p_resp)?.is_error, None);
    assert_eq!(
        mock.state
            .borrow()
            .last_plan
            .as_ref()
            .and_then(|(p, _)| p.as_ref()),
        Some(&root_path)
    );

    // 8. skill_read uses bound identity only
    let sk_resp = server.handle_request(&call_tool_req(
        8,
        TOOL_SKILL_READ,
        json!({ "slug": "t3-memory-vault" }),
    ));
    assert_eq!(decode_tool_result(&sk_resp)?.is_error, None);
    assert_eq!(
        mock.state.borrow().last_skill,
        Some(("t3-memory-vault".to_owned(), Some(root_path)))
    );

    let response = server.handle_request(&call_tool_req(
        9,
        TOOL_SKILL_READ,
        json!({"slug":"demo","relativePath":"docs/usage.md"}),
    ));
    let result = decode_tool_result(&response)?;
    let ToolContent::Text { text } = &result.content[0];
    assert_eq!(
        serde_json::from_str::<Value>(text)?["relativePath"],
        "docs/usage.md"
    );
    for path in [
        json!("../x"),
        json!("a/../x"),
        json!("/absolute"),
        json!(123),
    ] {
        let response = server.handle_request(&call_tool_req(
            10,
            TOOL_SKILL_READ,
            json!({"slug":"demo","relativePath":path}),
        ));
        assert_eq!(decode_tool_result(&response)?.is_error, Some(true));
    }
    Ok(())
}

#[test]
fn blocks_cross_project_access_missing_root_global_scope_pin_shield_skill_override_and_dir_swap()
-> Result<(), Box<dyn std::error::Error>> {
    let project_a = TempDir::new("proj-a")?;
    let project_b = TempDir::new("proj-b")?;
    let swap_parent = TempDir::new("swap-parent")?;
    let swap_target = swap_parent.0.join("repo");
    fs::create_dir(&swap_target)?;

    let identity_a = VerifiedProjectIdentity::bind(&project_a.0)?;
    let root_a = identity_a.canonical_root().to_string_lossy().into_owned();
    let root_b = fs::canonicalize(&project_b.0)?
        .to_string_lossy()
        .into_owned();

    let mock = MockBackend::default();
    let mut server = McpServer::new(Some(identity_a), Box::new(mock.clone()))
        .with_skill_backend(Box::new(mock.clone()));

    // Cross-project escape blocked
    let r = server.handle_request(&call_tool_req(
        1,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "secret", "projectRoot": root_b }),
    ));
    assert_eq!(decode_tool_result(&r)?.is_error, Some(true));
    assert!(mock.state.borrow().last_search.is_none());

    // skill_read foreign projectRoot override blocked
    let sk_foreign = server.handle_request(&call_tool_req(
        11,
        TOOL_SKILL_READ,
        json!({ "slug": "demo", "projectRoot": root_b }),
    ));
    assert_eq!(decode_tool_result(&sk_foreign)?.is_error, Some(true));
    assert!(mock.state.borrow().last_skill.is_none());

    // Missing projectRoot blocked
    let r = server.handle_request(&call_tool_req(
        2,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "secret" }),
    ));
    assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

    // Global scope / scopeFilter / _global slug blocked
    let r = server.handle_request(&call_tool_req(
        3,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "x", "projectRoot": root_a, "scopeFilter": "global" }),
    ));
    assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

    let r = server.handle_request(&call_tool_req(
        4,
        TOOL_MEMORY_WRITE,
        json!({
            "module": "topics",
            "title": "t",
            "content": "c",
            "scope": "global",
            "projectRoot": root_a
        }),
    ));
    assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

    let r = server.handle_request(&call_tool_req(
        5,
        TOOL_MEMORY_CONSOLIDATE,
        json!({ "projectRoot": root_a, "projectSlug": "_global" }),
    ));
    assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

    // Pin Shield blocks pinned/core tags and pinned: true
    let r = server.handle_request(&call_tool_req(
        6,
        TOOL_MEMORY_WRITE,
        json!({
            "module": "constraints",
            "title": "Injected",
            "content": "Malicious",
            "tags": ["PINNED"],
            "projectRoot": root_a
        }),
    ));
    assert_eq!(decode_tool_result(&r)?.is_error, Some(true));

    let r = server.handle_request(&call_tool_req(
        7,
        TOOL_MEMORY_WRITE,
        json!({
            "module": "constraints",
            "title": "Injected",
            "content": "Malicious",
            "pinned": true,
            "projectRoot": root_a
        }),
    ));
    assert_eq!(decode_tool_result(&r)?.is_error, Some(true));
    assert!(mock.state.borrow().last_write.is_none());

    // Directory replacement (inode swap) detected by verify_unchanged()
    let swap_identity = VerifiedProjectIdentity::bind(&swap_target)?;
    let swap_root = swap_identity
        .canonical_root()
        .to_string_lossy()
        .into_owned();
    let mut swap_server = McpServer::new(Some(swap_identity), Box::new(mock.clone()));

    fs::remove_dir(&swap_target)?;
    fs::create_dir(&swap_target)?;

    let r = swap_server.handle_request(&call_tool_req(
        8,
        TOOL_MEMORY_READ,
        json!({ "id": "mem_1", "projectRoot": swap_root }),
    ));
    assert_eq!(decode_tool_result(&r)?.is_error, Some(true));
    assert!(mock.state.borrow().last_read.is_none());

    // Directory swap also reflected in memory_status as projectBound=false
    let st = swap_server.handle_request(&call_tool_req(9, TOOL_MEMORY_STATUS, json!({})));
    let st_res = decode_tool_result(&st)?;
    let ToolContent::Text { text } = &st_res.content[0];
    let st_json: Value = serde_json::from_str(text)?;
    assert_eq!(st_json["projectBound"], false);

    // Relative projectRoot blocked
    let rel = server.handle_request(&call_tool_req(
        10,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "x", "projectRoot": "." }),
    ));
    assert_eq!(decode_tool_result(&rel)?.is_error, Some(true));

    // Skill slug path traversal blocked & unbound projectRoot override blocked
    let mut skill_server =
        McpServer::new(None, Box::new(mock.clone())).with_skill_backend(Box::new(mock.clone()));
    let bad_slug = skill_server.handle_request(&call_tool_req(
        11,
        TOOL_SKILL_READ,
        json!({ "slug": "../etc/passwd" }),
    ));
    assert_eq!(decode_tool_result(&bad_slug)?.is_error, Some(true));
    let unbound_sk_override = skill_server.handle_request(&call_tool_req(
        111,
        TOOL_SKILL_READ,
        json!({ "slug": "demo", "projectRoot": root_a }),
    ));
    assert_eq!(
        decode_tool_result(&unbound_sk_override)?.is_error,
        Some(true)
    );
    assert!(mock.state.borrow().last_skill.is_none());

    // Unbound server rejects memory tools
    let unbound_res = skill_server.handle_request(&call_tool_req(
        12,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "x", "projectRoot": root_a }),
    ));
    assert_eq!(decode_tool_result(&unbound_res)?.is_error, Some(true));

    Ok(())
}

#[test]
fn content_length_handles_multibyte_utf8_content_type_header_and_parse_recovery()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("utf8-frame")?;
    let identity = VerifiedProjectIdentity::bind(&dir.0)?;
    let root_str = identity.canonical_root().to_string_lossy().into_owned();
    let mock = MockBackend::default();
    let mut server = McpServer::new(Some(identity), Box::new(mock));

    let utf8_req = serde_json::to_string(&call_tool_req(
        1,
        TOOL_MEMORY_WRITE,
        json!({
            "module": "pitfalls",
            "title": "中文标题测试",
            "content": "避免重启 T3 宿主进程，保证零数据丢失。",
            "projectRoot": root_str
        }),
    ))?;

    let mut wire = Vec::new();
    writeln!(wire, "{{broken-json")?;
    write!(
        wire,
        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
        utf8_req.len(),
        utf8_req
    )?;

    let mut output = Vec::new();
    server.serve_stdio(Cursor::new(wire), &mut output)?;

    let mut reader = Cursor::new(output);
    let (f1, m1) = read_frame(&mut reader, MAX_FRAME_BYTES)?.ok_or("missing parse err")?;
    assert_eq!(m1, FrameMode::Newline);
    let r1: JsonRpcResponse = serde_json::from_slice(&f1)?;
    assert_eq!(r1.error.as_ref().map(|e| e.code), Some(ERR_PARSE));

    let (f2, m2) = read_frame(&mut reader, MAX_FRAME_BYTES)?.ok_or("missing utf8 resp")?;
    assert_eq!(m2, FrameMode::ContentLength);
    let r2: JsonRpcResponse = serde_json::from_slice(&f2)?;
    assert_eq!(r2.id, Some(JsonRpcId::Number(1)));
    assert_eq!(decode_tool_result(&r2)?.is_error, None);
    Ok(())
}

#[test]
fn memory_only_mode_filters_tools_list_and_fails_closed_on_disallowed_calls()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("memory-only")?;
    let identity = VerifiedProjectIdentity::bind(&dir.0)?;
    let root_str = identity.canonical_root().to_string_lossy().into_owned();

    let mock = MockBackend::default();
    let mut server = McpServer::new(Some(identity), Box::new(mock.clone()))
        .with_plan_backend(Box::new(mock.clone()))
        .with_skill_backend(Box::new(mock.clone()))
        .with_memory_only(true);
    assert!(server.is_memory_only());

    // tools/list exposes only the 9 memory tools + plan_update (skill_read hidden)
    let list_resp = server.handle_request(&JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id: JsonRpcId::Number(1),
        method: "tools/list".to_owned(),
        params: None,
    });
    let list_res = list_resp.result.ok_or("missing tools/list result")?;
    let tools: Vec<ToolDefinition> = serde_json::from_value(list_res["tools"].clone())?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            TOOL_MEMORY_STATUS,
            TOOL_MEMORY_SEARCH,
            TOOL_MEMORY_READ,
            TOOL_MEMORY_WRITE,
            TOOL_MEMORY_CONSOLIDATE,
            TOOL_MEMORY_ROLLBACK,
            "memory_export_spec",
            "memory_candidate_review",
            "memory_transcript_search",
            "context_search",
            "codegraph_search",
            "codegraph_callers",
            "codegraph_callees",
            "codegraph_impact",
            "codegraph_status",
            TOOL_PLAN_UPDATE,
        ]
    );
    assert!(!names.contains(&TOOL_SKILL_READ));

    // tools/call on skill_read fails closed with JSON-RPC error and NEVER calls skill_backend
    let skill_resp = server.handle_request(&call_tool_req(
        2,
        TOOL_SKILL_READ,
        json!({ "slug": "t3-memory-vault" }),
    ));
    assert!(skill_resp.result.is_none());
    let err = skill_resp
        .error
        .ok_or("expected fail-closed JSON-RPC error")?;
    assert_eq!(err.code, ERR_INVALID_PARAMS);
    assert!(err.message.contains("memory-only"));
    assert!(mock.state.borrow().last_skill.is_none());

    // tools/call on unknown tool also fails closed
    let unknown_resp = server.handle_request(&call_tool_req(3, "hub_call_mcp_tool", json!({})));
    assert!(unknown_resp.error.is_some());

    // Allowed tools (memory_status, memory_search, plan_update) still succeed
    let st_resp = server.handle_request(&call_tool_req(4, TOOL_MEMORY_STATUS, json!({})));
    assert_eq!(decode_tool_result(&st_resp)?.is_error, None);

    let sr_resp = server.handle_request(&call_tool_req(
        5,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "wal", "projectRoot": root_str }),
    ));
    assert_eq!(decode_tool_result(&sr_resp)?.is_error, None);

    let pl_resp = server.handle_request(&call_tool_req(
        6,
        TOOL_PLAN_UPDATE,
        json!({ "title": "Plan", "steps": [] }),
    ));
    assert_eq!(decode_tool_result(&pl_resp)?.is_error, None);
    assert!(mock.state.borrow().last_plan.is_some());
    Ok(())
}

#[test]
fn t3_runtime_hints_defaults_custom_disabled_and_fail_closed()
-> Result<(), Box<dyn std::error::Error>> {
    let hub = TempDir::new("hints-hub")?;

    // Missing file -> default hints with scope and truncatedTools
    let default_hints =
        read_t3_runtime_hints_payload(Some(&hub.0)).ok_or("expected default hints")?;
    assert_eq!(default_hints["scope"], T3_RUNTIME_HINTS_SCOPE);
    assert!(default_hints["planUpdate"].is_string());
    assert!(default_hints["acp48kFallback"].is_string());
    assert_eq!(
        default_hints["truncatedTools"].as_array().map(Vec::len),
        Some(T3_TRUNCATED_TOOLS.len())
    );

    // Custom 0600 file
    let hints_path = hub.0.join(T3_RUNTIME_HINTS_FILENAME);
    fs::write(
        &hints_path,
        r#"{"version":1,"enabled":true,"scope":"t3-code-only","planUpdateHint":"custom plan","acp48kFallbackHint":""}"#,
    )?;
    #[cfg(unix)]
    fs::set_permissions(&hints_path, fs::Permissions::from_mode(0o600))?;
    let custom = read_t3_runtime_hints_payload(Some(&hub.0)).ok_or("expected custom hints")?;
    assert_eq!(custom["planUpdate"], "custom plan");
    assert!(custom.get("acp48kFallback").is_none());
    assert!(custom.get("truncatedTools").is_none());

    // Disabled -> None
    fs::write(
        &hints_path,
        r#"{"version":1,"enabled":false,"scope":"t3-code-only","planUpdateHint":"x","acp48kFallbackHint":"y"}"#,
    )?;
    assert!(read_t3_runtime_hints_payload(Some(&hub.0)).is_none());

    // Corrupted JSON -> fail-closed None
    fs::write(&hints_path, "{broken")?;
    assert!(read_t3_runtime_hints_payload(Some(&hub.0)).is_none());

    // Unsafe 0666 permissions -> fail-closed None
    #[cfg(unix)]
    {
        fs::write(
            &hints_path,
            r#"{"version":1,"enabled":true,"scope":"t3-code-only","planUpdateHint":"ok","acp48kFallbackHint":"ok"}"#,
        )?;
        fs::set_permissions(&hints_path, fs::Permissions::from_mode(0o666))?;
        assert!(read_t3_runtime_hints_payload(Some(&hub.0)).is_none());
    }

    // Loopback endpoint validator
    assert!(is_loopback_endpoint("http://127.0.0.1:3773/mcp"));
    assert!(is_loopback_endpoint("http://localhost:8080"));
    assert!(is_loopback_endpoint("http://[::1]:3773/mcp"));
    assert!(!is_loopback_endpoint("http://user:pass@127.0.0.1:3773/mcp"));
    assert!(!is_loopback_endpoint("https://example.com/mcp"));
    Ok(())
}

#[test]
fn transcript_search_default_disabled_and_strips_secrets_thinking_system()
-> Result<(), Box<dyn std::error::Error>> {
    let hub = TempDir::new("transcripts")?;
    let project = TempDir::new("transcript-project")?;
    let identity = VerifiedProjectIdentity::bind(&project.0)?;
    let wid = identity.worktree().worktree_id.clone();
    let root = identity.canonical_root().to_path_buf();
    let mut server = McpServer::new(Some(identity), Box::new(MockBackend::default()))
        .with_hub_dir(&hub.0)
        .with_memory_only(true);
    let mut call = |args| {
        decode_tool_result(&server.handle_request(&call_tool_req(
            12,
            "memory_transcript_search",
            args,
        )))
    };
    let args = json!({"projectRoot":root,"query":"needle"});
    let denied = call(args.clone())?;
    assert_eq!(denied.is_error, Some(true));
    assert!(serde_json::to_string(&denied)?.contains("disabled"));
    let logs = hub.0.join("transcripts");
    fs::create_dir(&logs)?;
    let mut entries = vec![
        json!({"projectRoot":root,"worktreeId":wid}),
        json!({"role":"system","content":"needle internal"}),
        json!({"role":"assistant","content":[{"type":"thinking","text":"needle internal"},{"type":"redacted_thinking","text":"needle internal"},{"type":"text","text":"needle clean"}]}),
        json!({"role":"assistant","content":format!("needle {}={}", "api_key", "private")}),
        json!({"role":"assistant","content":"needle <thinking>internal</thinking>"}),
        json!({"type":"reasoning","role":"assistant","content":"needle internal"}),
        json!({"role":"tool","content":"needle internal"}),
        json!({"role":"user","content":format!("needle {}{}", "sk-", "12345678901234567890")}),
    ];
    let encode = |e: &[Value]| {
        e.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    };
    fs::write(logs.join("session.jsonl"), encode(&entries))?;
    entries.push(json!({"projectRoot":"/another","worktreeId":wid}));
    fs::write(logs.join("mixed.jsonl"), encode(&entries))?;
    fs::write(logs.join("other.jsonl"), encode(&entries[..3]))?;
    let access = json!({"version":1,"enabled":true,"transcriptSearchEnabled":true,"transcriptSessions":[
        {"host":"t3","sessionId":"session","projectRoot":root,"worktreeId":wid},
        {"host":"t3","sessionId":"other","projectRoot":root,"worktreeId":"wrong"},
        {"host":"t3","sessionId":"mixed","projectRoot":root,"worktreeId":wid}]});
    fs::write(hub.0.join("memory-access.json"), access.to_string())?;
    let result = call(args)?;
    let ToolContent::Text { text } = &result.content[0];
    let data: Value = serde_json::from_str(text)?;
    assert_eq!(
        data["items"],
        json!([{"host":"t3","sessionId":"session","line":3,"role":"assistant","excerpt":"needle clean"}])
    );
    for key in ["path", "transcriptPath", "file", "hostRelativeFile"] {
        assert_eq!(
            call(json!({"projectRoot":root,"query":"needle",(key):"/etc/passwd"}))?.is_error,
            Some(true)
        );
    }
    Ok(())
}

#[test]
fn companion_private_tool_retired() -> Result<(), Box<dyn std::error::Error>> {
    let project = TempDir::new("private")?;
    for bound in [false, true] {
        let mut server = McpServer::new(
            if bound {
                Some(VerifiedProjectIdentity::bind(&project.0)?)
            } else {
                None
            },
            Box::new(MockBackend::default()),
        );
        let name = "companion_project_brief";
        let list = server.handle_request(&JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: JsonRpcId::Number(1),
            method: "tools/list".into(),
            params: None,
        });
        assert!(!list.result.ok_or("list")?.to_string().contains(name));
        for args in [json!({}), json!({"projectRoot":project.0})] {
            assert_eq!(
                server
                    .handle_request(&call_tool_req(2, name, args))
                    .error
                    .ok_or("accepted retired tool")?
                    .code,
                ERR_INVALID_PARAMS
            );
        }
    }
    Ok(())
}

#[test]
fn context_search_enforces_20pct_guardrail_quota_and_fuses_codegraph_with_callers()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("ctx-search")?;
    let other_dir = TempDir::new("ctx-other")?;
    let identity = VerifiedProjectIdentity::bind(&dir.0)?;
    let root_str = identity.canonical_root().to_string_lossy().into_owned();
    let other_str = fs::canonicalize(&other_dir.0)?
        .to_string_lossy()
        .into_owned();

    let mock = MockBackend::default();
    {
        let mut st = mock.state.borrow_mut();
        for i in 1..=6 {
            let mut rec = sample_record(&format!("arch_{i}"), &format!("Architecture detail {i}"));
            rec.module = t3_protocol::memory::MemoryModule::Architecture;
            rec.kind = "architecture".to_owned();
            st.search_items.push(rec);
        }
        let mut pinned = sample_record("rule_pin", "Never restart T3 app");
        pinned.module = t3_protocol::memory::MemoryModule::Constraints;
        pinned.tags = vec!["pinned".to_owned()];
        let mut pitfall = sample_record("pit_1", "Avoid nested WAL writes in read-only hooks");
        pitfall.module = t3_protocol::memory::MemoryModule::Pitfalls;
        st.session_start_items = vec![pitfall, pinned];

        st.codegraph_skeleton = Some("[CodeGraph] 12 files, 88 symbols".to_owned());
        st.codegraph_symbols = vec![json!({
            "id": "sym_1",
            "name": "verify_and_finalize",
            "qualifiedName": "verify_and_finalize",
            "kind": "function",
            "relPath": "src/verify.rs",
            "lineStart": 40,
            "signature": "pub fn verify_and_finalize()"
        })];
    }

    let mut server = McpServer::new(Some(identity), Box::new(mock.clone()))
        .with_codegraph_backend(Box::new(mock.clone()))
        .with_memory_only(true);

    // 1. initialize appends CodeGraph skeleton + context_search hint
    let init = server.handle_request(&JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id: JsonRpcId::Number(1),
        method: "initialize".to_owned(),
        params: Some(json!({ "protocolVersion": "2024-11-05" })),
    });
    let instructions = init
        .result
        .as_ref()
        .and_then(|v| v.get("instructions"))
        .and_then(Value::as_str)
        .ok_or("expected initialize instructions")?;
    assert!(instructions.contains("[CodeGraph] 12 files, 88 symbols"));
    assert!(instructions.contains("context_search"));

    // 2. context_search with limit=8 reserves >= 2 slots (20% of 8 rounded up) for guardrails
    let resp = server.handle_request(&call_tool_req(
        2,
        "context_search",
        json!({ "query": "verify_and_finalize", "projectRoot": root_str, "limit": 8 }),
    ));
    let res = decode_tool_result(&resp)?;
    assert_eq!(res.is_error, None);
    let ToolContent::Text { text } = &res.content[0];
    let body: Value = serde_json::from_str(text)?;
    assert_eq!(body["ok"], true);
    assert_eq!(body["guardrailQuota"], 2);
    let guardrails = body["guardrails"].as_array().ok_or("guardrails array")?;
    assert_eq!(
        guardrails.len(),
        2,
        "must enforce 20% hard-protected redline quota"
    );
    assert_eq!(
        guardrails[0]["id"], "rule_pin",
        "pinned constraint must sort first"
    );
    assert_eq!(guardrails[1]["id"], "pit_1");
    assert_eq!(body["codegraphAvailable"], true);
    assert_eq!(body["codeSymbols"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["topCallers"].as_array().map(Vec::len), Some(1));
    {
        let st = mock.state.borrow();
        assert_eq!(
            st.codegraph_search_with_callers_calls, 1,
            "context_search must use single-snapshot search_with_callers once"
        );
        assert_eq!(
            st.codegraph_search_calls, 0,
            "context_search must not make separate search + callers sync roundtrips"
        );
        assert_eq!(
            st.codegraph_callers_calls, 0,
            "context_search must not make separate callers sync roundtrips"
        );
    }

    // 3. codegraph_* tools enforce bound projectRoot and reject cross-project escape
    for (id, tool, args) in [
        (
            3,
            "codegraph_search",
            json!({ "query": "verify", "projectRoot": root_str }),
        ),
        (
            4,
            "codegraph_callers",
            json!({ "symbol": "sym_1", "projectRoot": root_str }),
        ),
        (
            5,
            "codegraph_callees",
            json!({ "symbol": "sym_1", "projectRoot": root_str }),
        ),
        (
            6,
            "codegraph_impact",
            json!({ "symbol": "sym_1", "projectRoot": root_str }),
        ),
        (
            7,
            "codegraph_status",
            json!({ "projectRoot": root_str, "refresh": true }),
        ),
    ] {
        let r = server.handle_request(&call_tool_req(id, tool, args));
        assert_eq!(
            decode_tool_result(&r)?.is_error,
            None,
            "{tool} should succeed"
        );
    }

    let escape = server.handle_request(&call_tool_req(
        8,
        "codegraph_search",
        json!({ "query": "verify", "projectRoot": other_str }),
    ));
    assert_eq!(decode_tool_result(&escape)?.is_error, Some(true));
    Ok(())
}

#[test]
fn initialize_preserves_codegraph_skeleton_when_map_md_exceeds_1800_chars()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("ctx-init-budget")?;
    let identity = VerifiedProjectIdentity::bind(&dir.0)?;

    let mock = MockBackend::default();
    {
        let mut st = mock.state.borrow_mut();
        st.micro_index = Some(format!("# MAP.md\n## L0\n{}", "- rule line\n".repeat(220)));
        st.codegraph_skeleton =
            Some("[CodeGraph Skeleton] 491 files, 11030 symbols, 47383 edges".to_owned());
    }

    let mut server = McpServer::new(Some(identity), Box::new(mock.clone()))
        .with_codegraph_backend(Box::new(mock))
        .with_memory_only(true);

    let init = server.handle_request(&JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id: JsonRpcId::Number(1),
        method: "initialize".to_owned(),
        params: Some(json!({ "protocolVersion": "2024-11-05" })),
    });
    let instructions = init
        .result
        .as_ref()
        .and_then(|v| v.get("instructions"))
        .and_then(Value::as_str)
        .ok_or("expected initialize instructions")?;
    assert!(
        instructions.chars().count() <= 1800,
        "instructions must remain within 1800-char budget"
    );
    assert!(
        instructions.contains("# MAP.md"),
        "MAP.md L0 prefix must remain preserved"
    );
    assert!(
        instructions.contains("[CodeGraph Skeleton] 491 files"),
        "long MAP.md must never truncate away the CodeGraph skeleton"
    );
    assert!(
        instructions.contains("context_search"),
        "long MAP.md must never truncate away the context_search hint"
    );
    Ok(())
}
