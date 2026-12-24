use super::*;
use crate::backend::{CodeGraphBackend, MemoryBackend, PlanBackend, SkillBackend};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs;
use std::io::{Cursor, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use t3_core::{T3Error, T3Result, VerifiedProjectIdentity};
use t3_protocol::mcp::{
    ACTIVE_TOOL_NAMES, CallToolResult, JSONRPC_VERSION, JsonRpcId, JsonRpcRequest, JsonRpcResponse,
    TOOL_MEMORY_CONSOLIDATE, TOOL_MEMORY_READ, TOOL_MEMORY_ROLLBACK, TOOL_MEMORY_SEARCH,
    TOOL_MEMORY_STATUS, TOOL_MEMORY_WRITE, ToolContent, ToolDefinition,
};
use t3_protocol::memory::{
    ConsolidateRequest, MemoryModule, MemoryRecord, MemoryRevision, MemoryScope, RollbackRequest,
    RollbackResponse, SaveRequest, SearchRequest, SearchResponse,
};

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new(label: &str) -> T3Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("t3-mcp-srv-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
pub(super) struct MockState {
    pub(super) last_search: Option<SearchRequest>,
    pub(super) last_read: Option<SearchRequest>,
    pub(super) last_write: Option<SaveRequest>,
    pub(super) last_consolidate: Option<ConsolidateRequest>,
    pub(super) last_rollback: Option<RollbackRequest>,
    pub(super) last_plan: Option<(Option<PathBuf>, Value)>,
    pub(super) last_skill: Option<(String, Option<PathBuf>)>,
    pub(super) micro_index: Option<String>,
    pub(super) search_items: Vec<MemoryRecord>,
    pub(super) session_start_items: Vec<MemoryRecord>,
    pub(super) write_response: Option<Value>,
    pub(super) codegraph_skeleton: Option<String>,
    pub(super) codegraph_symbols: Vec<Value>,
    pub(super) last_codegraph_query: Option<String>,
    pub(super) codegraph_search_calls: usize,
    pub(super) codegraph_callers_calls: usize,
    pub(super) codegraph_search_with_callers_calls: usize,
}

#[derive(Clone, Default)]
pub(super) struct MockBackend {
    pub(super) state: Rc<RefCell<MockState>>,
}

impl MemoryBackend for MockBackend {
    fn status(&self, identity: &VerifiedProjectIdentity) -> T3Result<Value> {
        Ok(json!({
            "ok": true,
            "vaultAvailable": true,
            "projectRoot": identity.canonical_root().to_string_lossy(),
        }))
    }

    fn search(&self, _identity: &VerifiedProjectIdentity, req: &SearchRequest) -> SearchResponse {
        let mut st = self.state.borrow_mut();
        st.last_search = Some(req.clone());
        SearchResponse {
            ok: true,
            project_slug: Some("demo".to_owned()),
            items: st.search_items.clone(),
            error: None,
        }
    }

    fn session_start(
        &self,
        _identity: &VerifiedProjectIdentity,
        _req: &SearchRequest,
    ) -> SearchResponse {
        let st = self.state.borrow();
        let items = if st.session_start_items.is_empty() {
            st.search_items.clone()
        } else {
            st.session_start_items.clone()
        };
        SearchResponse {
            ok: true,
            project_slug: Some("demo".to_owned()),
            items,
            error: None,
        }
    }

    fn read(&self, _identity: &VerifiedProjectIdentity, req: &SearchRequest) -> SearchResponse {
        let mut st = self.state.borrow_mut();
        st.last_read = Some(req.clone());
        let items = match req.id.as_deref() {
            Some(target) => st
                .search_items
                .iter()
                .filter(|item| item.id == target)
                .cloned()
                .collect(),
            None => st.search_items.clone(),
        };
        SearchResponse {
            ok: true,
            project_slug: Some("demo".to_owned()),
            items,
            error: None,
        }
    }

    fn write(&self, _identity: &VerifiedProjectIdentity, req: &SaveRequest) -> T3Result<Value> {
        let mut st = self.state.borrow_mut();
        st.last_write = Some(req.clone());
        if let Some(custom) = st.write_response.clone() {
            return Ok(custom);
        }
        Ok(json!({
            "ok": true,
            "saved": true,
            "action": "created",
            "deduplicated": false,
            "conflict": false,
        }))
    }

    fn consolidate(
        &self,
        _identity: &VerifiedProjectIdentity,
        req: &ConsolidateRequest,
    ) -> T3Result<Value> {
        self.state.borrow_mut().last_consolidate = Some(req.clone());
        Ok(json!({
            "ok": true,
            "dryRun": req.dry_run.unwrap_or(false),
            "mergedCount": 0,
        }))
    }

    fn rollback(
        &self,
        _identity: &VerifiedProjectIdentity,
        req: &RollbackRequest,
    ) -> RollbackResponse {
        self.state.borrow_mut().last_rollback = Some(req.clone());
        RollbackResponse {
            ok: true,
            action: Some("rolled-back".to_owned()),
            restored_from_version: req.target_version,
            restored_from_revision_id: req.revision_id.clone(),
            item: None,
            error: None,
        }
    }

    fn micro_index(&self, _identity: &VerifiedProjectIdentity) -> Option<String> {
        self.state.borrow().micro_index.clone()
    }
}

impl PlanBackend for MockBackend {
    fn update_plan(
        &self,
        identity: Option<&VerifiedProjectIdentity>,
        args: &Value,
    ) -> T3Result<Value> {
        self.state.borrow_mut().last_plan = Some((
            identity.map(|i| i.canonical_root().to_path_buf()),
            args.clone(),
        ));
        Ok(json!({ "ok": true, "steps": 2 }))
    }
}

impl SkillBackend for MockBackend {
    fn read_skill(
        &self,
        slug: &str,
        relative_path: Option<&str>,
        identity: Option<&VerifiedProjectIdentity>,
    ) -> T3Result<Value> {
        self.state.borrow_mut().last_skill = Some((
            slug.to_owned(),
            identity.map(|i| i.canonical_root().to_path_buf()),
        ));
        Ok(json!({ "slug": slug, "content": "# Skill", "relativePath": relative_path }))
    }
}

impl CodeGraphBackend for MockBackend {
    fn status(&self, identity: &VerifiedProjectIdentity, refresh: bool) -> T3Result<Value> {
        Ok(json!({
            "ok": true,
            "projectSlug": identity.canonical_slug(),
            "refreshed": refresh,
            "fileCount": 12,
            "symbolCount": 88,
            "edgeCount": 140,
        }))
    }

    fn search(
        &self,
        _identity: &VerifiedProjectIdentity,
        query: &str,
        _kind: Option<&str>,
        _path_prefix: Option<&str>,
        limit: usize,
    ) -> T3Result<Value> {
        let mut st = self.state.borrow_mut();
        st.codegraph_search_calls += 1;
        st.last_codegraph_query = Some(query.to_owned());
        let mut items = st.codegraph_symbols.clone();
        items.truncate(limit);
        Ok(json!({
            "ok": true,
            "query": query,
            "items": items,
        }))
    }

    fn search_with_callers(
        &self,
        _identity: &VerifiedProjectIdentity,
        query: &str,
        _kind: Option<&str>,
        _path_prefix: Option<&str>,
        limit: usize,
        include_callers: bool,
        max_caller_symbols: usize,
        _callers_per_symbol: usize,
    ) -> T3Result<(Value, Vec<Value>)> {
        let mut st = self.state.borrow_mut();
        st.codegraph_search_with_callers_calls += 1;
        st.last_codegraph_query = Some(query.to_owned());
        let mut items = st.codegraph_symbols.clone();
        items.truncate(limit);
        let mut top_callers = Vec::new();
        if include_callers {
            for sym in items.iter().take(max_caller_symbols) {
                let name = sym
                    .get("qualifiedName")
                    .or_else(|| sym.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                top_callers.push(json!({
                    "symbol": name,
                    "relPath": sym.get("relPath").cloned().unwrap_or(Value::Null),
                    "lineStart": sym.get("lineStart").cloned().unwrap_or(Value::Null),
                    "callers": [
                        { "srcName": "handle_rpc", "srcRelPath": "src/rpc.rs", "edgeKind": "calls", "line": 42 }
                    ],
                }));
            }
        }
        Ok((Value::Array(items), top_callers))
    }

    fn callers(
        &self,
        _identity: &VerifiedProjectIdentity,
        symbol: &str,
        depth: usize,
        _limit: usize,
    ) -> T3Result<Value> {
        self.state.borrow_mut().codegraph_callers_calls += 1;
        Ok(json!({
            "ok": true,
            "symbol": symbol,
            "depth": depth,
            "items": [
                { "srcName": "handle_rpc", "srcRelPath": "src/rpc.rs", "edgeKind": "calls", "line": 42 }
            ]
        }))
    }

    fn callees(
        &self,
        _identity: &VerifiedProjectIdentity,
        symbol: &str,
        depth: usize,
        _limit: usize,
    ) -> T3Result<Value> {
        Ok(json!({
            "ok": true,
            "symbol": symbol,
            "depth": depth,
            "items": [
                { "dstName": "persist_state", "dstRelPath": "src/store.rs", "edgeKind": "calls", "line": 77 }
            ]
        }))
    }

    fn impact(
        &self,
        _identity: &VerifiedProjectIdentity,
        symbol: &str,
        depth: usize,
        _limit: usize,
    ) -> T3Result<Value> {
        Ok(json!({
            "ok": true,
            "target": symbol,
            "depth": depth,
            "affectedFiles": ["src/rpc.rs", "src/main.rs"],
            "affectedModules": ["src"],
        }))
    }

    fn readonly_skeleton_summary(&self, _identity: &VerifiedProjectIdentity) -> Option<String> {
        self.state.borrow().codegraph_skeleton.clone()
    }
}

pub(super) fn sample_record(id: &str, content: &str) -> MemoryRecord {
    MemoryRecord {
        id: id.to_owned(),
        project_slug: "demo".to_owned(),
        project_root: None,
        module: MemoryModule::Pitfalls,
        kind: "pitfall".to_owned(),
        title: "Avoid restarts".to_owned(),
        content: content.to_owned(),
        agent: "neon".to_owned(),
        tags: vec![],
        content_hash: None,
        created_at: "2026-12-09T00:00:00Z".to_owned(),
        updated_at: "2026-12-09T00:00:00Z".to_owned(),
        scope: MemoryScope::Shared,
        worktree_id: String::new(),
        branch_name: "main".to_owned(),
        version: 2,
        hit_count: 1,
        last_recalled_at: None,
        supersedes_id: None,
        history: vec![MemoryRevision {
            revision_id: "rev_1".to_owned(),
            version: 1,
            title: "Old".to_owned(),
            content: "Old content".to_owned(),
            updated_at: "2026-12-01T00:00:00Z".to_owned(),
            agent: "neon".to_owned(),
            reason: Some("updated".to_owned()),
        }],
        spec: Default::default(),
        score: Some(0.92),
    }
}

pub(super) fn call_tool_req(id: i64, name: &str, arguments: Value) -> JsonRpcRequest {
    JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id: JsonRpcId::Number(id),
        method: "tools/call".to_owned(),
        params: Some(json!({ "name": name, "arguments": arguments })),
    }
}

pub(super) fn decode_tool_result(
    resp: &JsonRpcResponse,
) -> Result<CallToolResult, Box<dyn std::error::Error>> {
    let Some(res) = &resp.result else {
        return Err("expected result in JsonRpcResponse".into());
    };
    Ok(serde_json::from_value(res.clone())?)
}

#[test]
fn bounded_limit_and_agent_write_scope_match_contract() {
    assert_eq!(bounded_memory_limit(None), 6);
    assert_eq!(bounded_memory_limit(Some(0)), 6);
    assert_eq!(bounded_memory_limit(Some(-5)), 6);
    assert_eq!(bounded_memory_limit(Some(1)), 1);
    assert_eq!(bounded_memory_limit(Some(12)), 12);
    assert_eq!(bounded_memory_limit(Some(999)), 20);

    assert_eq!(
        agent_write_scope(
            Some(MemoryScope::Shared),
            Some("wip"),
            &["worktree".to_owned()]
        ),
        MemoryScope::Shared
    );
    assert_eq!(
        agent_write_scope(None, Some("progress"), &[]),
        MemoryScope::Worktree
    );
    assert_eq!(
        agent_write_scope(None, Some("WIP"), &[]),
        MemoryScope::Worktree
    );
    assert_eq!(
        agent_write_scope(None, Some("scratch"), &[]),
        MemoryScope::Worktree
    );
    assert_eq!(
        agent_write_scope(None, Some("pitfall"), &[" wip ".to_owned()]),
        MemoryScope::Worktree
    );
    assert_eq!(
        agent_write_scope(None, Some("decision"), &["worktree".to_owned()]),
        MemoryScope::Worktree
    );
    assert_eq!(
        agent_write_scope(None, Some("constraint"), &["architecture".to_owned()]),
        MemoryScope::Shared
    );
}

#[test]
fn serve_stdio_supports_newline_and_content_length_and_silent_notifications()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("dual-frame")?;
    let identity = VerifiedProjectIdentity::bind(&dir.0)?;
    let mock = MockBackend::default();
    mock.state.borrow_mut().micro_index = Some("[T3 Memory Index] projectSlug=demo".to_owned());
    let mut server = McpServer::new(Some(identity), Box::new(mock));

    let init_body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#;
    let notif_body = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let ping_body = r#"{"jsonrpc":"2.0","id":"p-1","method":"ping"}"#;
    let list_body = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;

    let mut wire = Vec::new();
    write!(
        wire,
        "Content-Length: {}\r\n\r\n{}",
        init_body.len(),
        init_body
    )?;
    write!(
        wire,
        "Content-Length: {}\r\n\r\n{}",
        notif_body.len(),
        notif_body
    )?;
    writeln!(wire, "{ping_body}")?;
    writeln!(wire, "{list_body}")?;

    let mut output = Vec::new();
    server.serve_stdio(Cursor::new(wire), &mut output)?;
    assert!(server.is_initialized());

    let mut out_reader = Cursor::new(output);
    let (f1, m1) =
        read_frame(&mut out_reader, MAX_FRAME_BYTES)?.ok_or("missing initialize response")?;
    assert_eq!(m1, FrameMode::ContentLength);
    let r1: JsonRpcResponse = serde_json::from_slice(&f1)?;
    assert_eq!(r1.id, Some(JsonRpcId::Number(1)));
    let r1_res = r1.result.ok_or("missing init result")?;
    assert_eq!(r1_res["protocolVersion"], "2025-03-26");
    assert_eq!(r1_res["serverInfo"]["name"], "t3-hub");
    assert_eq!(r1_res["instructions"], "[T3 Memory Index] projectSlug=demo");

    let (f2, m2) = read_frame(&mut out_reader, MAX_FRAME_BYTES)?.ok_or("missing ping response")?;
    assert_eq!(m2, FrameMode::Newline);
    let r2: JsonRpcResponse = serde_json::from_slice(&f2)?;
    assert_eq!(r2.id, Some(JsonRpcId::String("p-1".to_owned())));
    assert_eq!(r2.result, Some(json!({})));

    let (f3, m3) =
        read_frame(&mut out_reader, MAX_FRAME_BYTES)?.ok_or("missing tools/list response")?;
    assert_eq!(m3, FrameMode::Newline);
    let r3: JsonRpcResponse = serde_json::from_slice(&f3)?;
    let tools_val = r3.result.ok_or("missing tools/list result")?;
    let tools: Vec<ToolDefinition> = serde_json::from_value(tools_val["tools"].clone())?;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ACTIVE_TOOL_NAMES);

    assert!(read_frame(&mut out_reader, MAX_FRAME_BYTES)?.is_none());
    Ok(())
}

#[test]
fn rejects_oversized_frame_for_both_dialects() -> Result<(), Box<dyn std::error::Error>> {
    let mock = MockBackend::default();
    let mut server = McpServer::new(None, Box::new(mock)).with_max_frame_bytes(64);

    let framed = b"Content-Length: 1024\r\n\r\n{}";
    let mut out = Vec::new();
    let err = server.serve_stdio(Cursor::new(framed.as_slice()), &mut out);
    assert!(matches!(err, Err(T3Error::Protocol(_))));

    let huge_line = format!("{}\n", "a".repeat(128));
    let err2 = server.serve_stdio(Cursor::new(huge_line.as_bytes()), &mut out);
    assert!(matches!(err2, Err(T3Error::Protocol(_))));
    Ok(())
}

#[cfg(unix)]
#[test]
fn content_length_stalled_body_times_out_on_unix_fd() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::net::UnixStream;

    let (mut tx, rx) = UnixStream::pair()?;
    tx.write_all(b"Content-Length: 120\r\n\r\n{\"partial\":true")?;
    tx.flush()?;

    let mock = MockBackend::default();
    let mut server =
        McpServer::new(None, Box::new(mock)).with_frame_body_timeout(Duration::from_millis(60));
    let mut out = Vec::new();

    let started = Instant::now();
    let err = server.serve_stdio_fd(rx, &mut out);
    let elapsed = started.elapsed();

    assert!(matches!(err, Err(T3Error::Protocol(ref msg)) if msg.contains("timed out")));
    assert!(
        elapsed < Duration::from_secs(2),
        "expected prompt timeout, took {elapsed:?}"
    );
    drop(tx);
    Ok(())
}

#[test]
fn live_memory_access_toggle_blocks_initialize_and_tool_calls()
-> Result<(), Box<dyn std::error::Error>> {
    let hub = TempDir::new("access-hub")?;
    let proj = TempDir::new("access-proj")?;
    let identity = VerifiedProjectIdentity::bind(&proj.0)?;
    let root_str = identity.canonical_root().to_string_lossy().into_owned();

    let mock = MockBackend::default();
    mock.state.borrow_mut().micro_index = Some("[T3 Memory Index] projectSlug=demo".to_owned());
    mock.state
        .borrow_mut()
        .search_items
        .push(sample_record("mem_1", "body"));

    let mut server = McpServer::new(Some(identity), Box::new(mock)).with_hub_dir(hub.0.clone());

    // 1. Missing memory-access.json defaults to enabled.
    let init_enabled = server.handle_request(&JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id: JsonRpcId::Number(1),
        method: "initialize".to_owned(),
        params: Some(json!({ "protocolVersion": "2024-11-05" })),
    });
    assert!(
        init_enabled
            .result
            .as_ref()
            .and_then(|v| v.get("instructions"))
            .is_some()
    );

    // 2. Flip memory-access.json to disabled at runtime.
    fs::write(
        hub.0.join("memory-access.json"),
        r#"{"version":1,"enabled":false}"#,
    )?;

    let init_disabled = server.handle_request(&JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id: JsonRpcId::Number(2),
        method: "initialize".to_owned(),
        params: Some(json!({ "protocolVersion": "2024-11-05" })),
    });
    assert!(
        init_disabled
            .result
            .as_ref()
            .and_then(|v| v.get("instructions"))
            .is_none(),
        "initialize must NOT inject memory when disabled"
    );

    let st = server.handle_request(&call_tool_req(3, TOOL_MEMORY_STATUS, json!({})));
    let st_res = decode_tool_result(&st)?;
    let ToolContent::Text { text } = &st_res.content[0];
    let st_json: Value = serde_json::from_str(text)?;
    assert_eq!(st_json["enabled"], false);
    assert_eq!(st_json["state"], "disabled");

    for tool in [
        (
            TOOL_MEMORY_SEARCH,
            json!({ "query": "wal", "projectRoot": root_str }),
        ),
        (
            TOOL_MEMORY_READ,
            json!({ "id": "mem_1", "projectRoot": root_str }),
        ),
        (
            TOOL_MEMORY_WRITE,
            json!({ "module": "pitfalls", "title": "t", "content": "c", "projectRoot": root_str }),
        ),
        (
            TOOL_MEMORY_CONSOLIDATE,
            json!({ "projectRoot": root_str, "dryRun": true }),
        ),
        (
            TOOL_MEMORY_ROLLBACK,
            json!({ "id": "mem_1", "targetVersion": 1, "projectRoot": root_str }),
        ),
    ] {
        let resp = server.handle_request(&call_tool_req(4, tool.0, tool.1));
        assert_eq!(
            decode_tool_result(&resp)?.is_error,
            Some(true),
            "{} must be blocked when memory-access.json disables access",
            tool.0
        );
    }

    // 3. Re-enable at runtime -> search works immediately.
    fs::write(
        hub.0.join("memory-access.json"),
        r#"{"version":1,"enabled":true}"#,
    )?;
    let ok_resp = server.handle_request(&call_tool_req(
        5,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "wal", "projectRoot": root_str }),
    ));
    assert_eq!(decode_tool_result(&ok_resp)?.is_error, None);

    // 4. Corrupted JSON fails closed.
    fs::write(hub.0.join("memory-access.json"), "{corrupt")?;
    let corrupt_resp = server.handle_request(&call_tool_req(
        6,
        TOOL_MEMORY_SEARCH,
        json!({ "query": "wal", "projectRoot": root_str }),
    ));
    assert_eq!(decode_tool_result(&corrupt_resp)?.is_error, Some(true));
    Ok(())
}
