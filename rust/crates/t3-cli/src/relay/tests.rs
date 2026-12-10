//! Comprehensive unit tests for `t3-hub relay` (Sync-First, zero unwrap/expect/panic).

use super::chunks::{
    ChunkPayloadInput, PACK_PROTOCOL_VERSION, encode_base64_chunk_markdown, parse_chunk_markdown,
    reassemble_and_verify_chunks,
};
use super::classify::{
    classify_message, compare_slack_ts, extract_target_issue_number, ingest_message_fragment,
};
use super::ledger::{
    add_frozen_write_task, apply_expired_write_deadlines, create_empty_ledger, load_ledger,
    save_ledger,
};
use super::pack_emit::parse_pack_meta_header;
use super::pack_git::parse_strict_github_repo_url;
use super::policy::{check_repo_policy, validate_policy};
use super::secrets::{is_pack_hard_denied, scan_secrets};
use super::state_machine::{RelayPaths, dispatch_with_transport, watch_with_transport};
use super::transport::{DotTransport, TransportError, is_dot_healthy};
use super::util::{
    base64_decode_canonical, base64_encode, format_iso_utc, normalize_relative_path, now_millis,
    parse_iso_utc, sha256_hex, truncate_utf8, write_json_atomic,
};
use super::{
    EXIT_CHANNEL_UNAVAILABLE, EXIT_EMERGENCY_STOP, EXIT_ERROR, EXIT_NEEDS_INTERACTION,
    EXIT_NORMAL_MODE, EXIT_OK, EXIT_REPO_FORBIDDEN, EXIT_SECRET_DETECTED, EXIT_SHARED_QUOTA,
    EXIT_TIMEOUT, EXIT_WIP_BACKPRESSURE, EXIT_WRITE_FROZEN, ParsedFlags,
};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, String> {
        let seq = TEST_DIR_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "t3-relay-unit-{prefix}-{}-{}-{seq}",
            std::process::id(),
            now_millis()
        ));
        fs::create_dir_all(&dir).map_err(|e| format!("create temp dir: {e}"))?;
        Ok(Self { path: dir })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sample_policy(mode: &str, quota_mode: &str, emergency_stop: bool) -> Value {
    json!({
        "schema": "t3-dots-policy/1",
        "mode": mode,
        "quotaMode": quota_mode,
        "emergencyStop": emergency_stop,
        "emergencyStopReason": if emergency_stop { json!("drill") } else { Value::Null },
        "maxConcurrency": 6,
        "writeReconcileTimeoutMin": 15,
        "readOnlyTimeoutMin": 30,
        "defaultRepoClass": "C",
        "wipBackpressure": {
            "maxPendingWriteBranches": 2,
            "maxPendingAgeHours": 24,
            "overflowLane": "pure-test"
        },
        "repos": {
            "acme/class-a": { "class": "A", "allowedLanes": ["advisor", "review"] },
            "acme/class-b": { "class": "B", "allowedLanes": ["advisor", "review", "coding", "pure-test"], "ciSecretIsolated": true },
            "acme/class-c": { "class": "C", "allowedLanes": [] }
        }
    })
}

fn healthy_payload() -> Value {
    json!({
        "ok": true,
        "ready": true,
        "daemon": "running",
        "slack": "ready",
        "connection": { "state": "ready" },
        "capabilities": {
            "chat": { "available": true, "send": true, "messages": true, "wait": true }
        }
    })
}

struct MockTransport {
    health_resp: Result<Value, TransportError>,
    send_resp: Result<Value, TransportError>,
    messages_queue: VecDeque<Result<Value, TransportError>>,
    wait_queue: VecDeque<Result<Value, TransportError>>,
    messages_calls: usize,
}

impl MockTransport {
    fn healthy_with_messages(msgs: Vec<Value>) -> Self {
        Self {
            health_resp: Ok(healthy_payload()),
            send_resp: Ok(json!({
                "state": "confirmed",
                "conversationId": "conv-mock-1",
                "messageTs": "1700000000.000100"
            })),
            messages_queue: msgs.into_iter().map(Ok).collect(),
            wait_queue: VecDeque::from([Ok(json!({ "state": "wakeup" }))]),
            messages_calls: 0,
        }
    }
}

impl DotTransport for MockTransport {
    fn kind(&self) -> &str {
        "mock"
    }

    fn health(&mut self, _timeout_ms: u64) -> Result<Value, TransportError> {
        self.health_resp.clone()
    }

    fn chat_send(
        &mut self,
        _snapshot_path: &Path,
        _message_text: &str,
        _key: &str,
        _conversation_id: Option<&str>,
        _timeout_ms: u64,
    ) -> Result<Value, TransportError> {
        self.send_resp.clone()
    }

    fn chat_messages(
        &mut self,
        _conversation_id: &str,
        _cursor: Option<&str>,
        _limit: usize,
        _timeout_ms: u64,
    ) -> Result<Value, TransportError> {
        self.messages_calls += 1;
        self.messages_queue
            .pop_front()
            .unwrap_or_else(|| Ok(json!({ "state": "ok", "messages": [] })))
    }

    fn chat_wait(
        &mut self,
        _conversation_id: &str,
        _after_ts: Option<&str>,
        _timeout_ms: u64,
    ) -> Result<Value, TransportError> {
        self.wait_queue
            .pop_front()
            .unwrap_or_else(|| Ok(json!({ "state": "timeout" })))
    }
}

fn make_paths(tmp: &TempDir) -> Result<RelayPaths, String> {
    let policy_path = tmp.path.join("dots-policy.json");
    let state_dir = tmp.path.join("state");
    let ledger_path = state_dir.join("ledger.json");
    let lock_path = state_dir.join(".relay.lock");
    write_json_atomic(
        &policy_path,
        &sample_policy("fusion", "independent", false),
        0o600,
    )
    .map_err(|e| e.message)?;
    Ok(RelayPaths {
        policy_path,
        state_dir,
        ledger_path,
        lock_path,
        dot_cli: None,
    })
}

fn flags_from(args: &[&str]) -> ParsedFlags {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    ParsedFlags::parse(&owned)
}

#[test]
fn util_time_base64_and_paths() -> Result<(), String> {
    let iso = "2026-11-16T08:30:45.123Z";
    let ms = parse_iso_utc(iso).ok_or("parse_iso_utc failed")?;
    if format_iso_utc(ms) != iso {
        return Err(format!("roundtrip mismatch: {}", format_iso_utc(ms)));
    }
    let tz_ms = parse_iso_utc("2026-11-16T16:30:45.123+08:00").ok_or("tz parse failed")?;
    if tz_ms != ms {
        return Err("timezone offset mismatch".to_owned());
    }
    let raw = b"hello rust relay \x00\xff";
    let b64 = base64_encode(raw);
    let dec = base64_decode_canonical(&b64).map_err(|()| "canonical decode failed")?;
    if dec != raw {
        return Err("base64 roundtrip mismatch".to_owned());
    }
    // Non-canonical trailing bits must be rejected
    if base64_decode_canonical("AB==").is_ok() {
        return Err("expected non-canonical base64 rejection".to_owned());
    }
    if normalize_relative_path("../etc/passwd").is_some()
        || normalize_relative_path("a\\b.js").is_some()
        || normalize_relative_path("./src//app.rs").as_deref() != Some("src/app.rs")
    {
        return Err("normalize_relative_path failed".to_owned());
    }
    if truncate_utf8("你好世界abc", 8) != "你..." {
        return Err("truncate_utf8 failed".to_owned());
    }
    Ok(())
}

#[test]
fn secrets_and_hard_deny_rules() -> Result<(), String> {
    let clean = scan_secrets("const token = process.env.API_KEY;\nconst pw = '<REDACTED>';\n")
        .map_err(|e| e.message)?;
    if !clean.ok || !clean.findings.is_empty() {
        return Err(format!("expected clean scan, got {:?}", clean.findings));
    }
    let dirty = scan_secrets(
        "ghp_1234567890abcdef123456\n{\"api_key\": \"real_secret_val_99\"}\n-----BEGIN RSA PRIVATE KEY-----\n",
    )
    .map_err(|e| e.message)?;
    if dirty.ok || dirty.findings.len() < 3 {
        return Err(format!("expected >=3 findings, got {:?}", dirty.findings));
    }
    if is_pack_hard_denied(".env").is_none()
        || is_pack_hard_denied("sub/.env.production").is_none()
        || is_pack_hard_denied("data/app.sqlite3").is_none()
        || is_pack_hard_denied("data/app.sqlite-wal").is_none()
        || is_pack_hard_denied("private/key.txt").is_none()
        || is_pack_hard_denied("src/main.rs").is_some()
    {
        return Err("is_pack_hard_denied failed".to_owned());
    }
    Ok(())
}

#[test]
fn policy_validation_and_repo_admission() -> Result<(), String> {
    let mut bad = sample_policy("fusion", "independent", false);
    if let Some(obj) = bad.as_object_mut() {
        obj.insert("defaultRepoClass".to_owned(), json!("B"));
    }
    if validate_policy(&bad, "test").is_ok() {
        return Err("expected defaultRepoClass!=C failure".to_owned());
    }

    let policy = sample_policy("fusion", "independent", false);
    let ledger = create_empty_ledger();
    let now = now_millis();

    let (_, code_a_rev) = check_repo_policy(
        Some("acme/class-a"),
        Some("review"),
        &policy,
        Some(&ledger),
        now,
    );
    let (_, code_a_cod) = check_repo_policy(
        Some("acme/class-a"),
        Some("coding"),
        &policy,
        Some(&ledger),
        now,
    );
    let (_, code_b_cod) = check_repo_policy(
        Some("acme/class-b"),
        Some("coding"),
        &policy,
        Some(&ledger),
        now,
    );
    let (_, code_c) = check_repo_policy(
        Some("acme/class-c"),
        Some("advisor"),
        &policy,
        Some(&ledger),
        now,
    );
    let (_, code_unk) = check_repo_policy(
        Some("acme/unknown"),
        Some("advisor"),
        &policy,
        Some(&ledger),
        now,
    );
    if (code_a_rev, code_a_cod, code_b_cod, code_c, code_unk)
        != (
            EXIT_OK,
            EXIT_REPO_FORBIDDEN,
            EXIT_OK,
            EXIT_REPO_FORBIDDEN,
            EXIT_REPO_FORBIDDEN,
        )
    {
        return Err("class A/B/C/unknown exit codes mismatch".to_owned());
    }

    let (_, code_stop) = check_repo_policy(
        Some("acme/class-b"),
        Some("advisor"),
        &sample_policy("fusion", "independent", true),
        Some(&ledger),
        now,
    );
    let (_, code_norm) = check_repo_policy(
        Some("acme/class-b"),
        Some("advisor"),
        &sample_policy("normal", "independent", false),
        Some(&ledger),
        now,
    );
    let (_, code_shared_rev) = check_repo_policy(
        Some("acme/class-b"),
        Some("review"),
        &sample_policy("fusion", "shared", false),
        Some(&ledger),
        now,
    );
    if (code_stop, code_norm, code_shared_rev)
        != (EXIT_EMERGENCY_STOP, EXIT_NORMAL_MODE, EXIT_SHARED_QUOTA)
    {
        return Err("stop/normal/shared exit codes mismatch".to_owned());
    }

    let mut frozen_ledger = create_empty_ledger();
    add_frozen_write_task(
        &mut frozen_ledger,
        "t-1",
        "acme/class-b",
        None,
        "WRITE_RECONCILE_TIMEOUT",
        None,
    );
    let (_, code_frozen) = check_repo_policy(
        Some("acme/class-b"),
        Some("coding"),
        &policy,
        Some(&frozen_ledger),
        now,
    );
    if code_frozen != EXIT_WRITE_FROZEN {
        return Err(format!("expected EXIT_WRITE_FROZEN, got {code_frozen}"));
    }

    let mut bp_ledger = create_empty_ledger();
    if let Some(arr) = bp_ledger.get_mut("wip").and_then(Value::as_array_mut) {
        let ts = format_iso_utc(now);
        arr.push(json!({"id":"w1","repo":"acme/class-b","branch":"b1","lane":"coding","status":"pending","createdAt":ts}));
        arr.push(json!({"id":"w2","repo":"acme/class-b","branch":"b2","lane":"coding","status":"pending","createdAt":ts}));
    }
    let (_, code_bp) = check_repo_policy(
        Some("acme/class-b"),
        Some("coding"),
        &policy,
        Some(&bp_ledger),
        now,
    );
    if code_bp != EXIT_WIP_BACKPRESSURE {
        return Err(format!("expected EXIT_WIP_BACKPRESSURE, got {code_bp}"));
    }
    Ok(())
}

#[test]
fn chunks_and_github_url_verification() -> Result<(), String> {
    if parse_strict_github_repo_url("https://github.com/acme/demo.git").as_deref()
        != Some("acme/demo")
        || parse_strict_github_repo_url("git@github.com:acme/demo.git").as_deref()
            != Some("acme/demo")
        || parse_strict_github_repo_url("https://user@github.com/acme/demo").is_some()
        || parse_strict_github_repo_url("https://evil.com/acme/demo").is_some()
    {
        return Err("parse_strict_github_repo_url failed".to_owned());
    }

    let payload = b"<!-- T3_DOTS_PACK_META_START -->\n```json\n{\"protocolVersion\":1,\"repo\":\"acme/demo\",\"lane\":\"review\",\"headSha\":\"0123456789abcdef0123456789abcdef01234567\",\"baseRef\":\"HEAD\",\"snapshotHash\":\"0123456789abcdef\",\"coverage\":\"complete\",\"files\":[\"src/a.rs\"]}\n```\n<!-- T3_DOTS_PACK_META_END -->\nHello chunks!";
    let meta = parse_pack_meta_header(std::str::from_utf8(payload).map_err(|e| e.to_string())?)
        .map_err(|e| e.message)?;
    if meta.get("repo").and_then(Value::as_str) != Some("acme/demo") {
        return Err("pack meta parse mismatch".to_owned());
    }

    let mid = payload.len() / 2;
    let p1 = &payload[..mid];
    let p2 = &payload[mid..];
    let sha1 = sha256_hex(p1);
    let sha2 = sha256_hex(p2);
    let c1 = encode_base64_chunk_markdown(1, 2, p1, &sha1).map_err(|e| e.message)?;
    let c2 = encode_base64_chunk_markdown(2, 2, p2, &sha2).map_err(|e| e.message)?;
    let parsed_c1 = parse_chunk_markdown(&c1.markdown, "chunk_01.md").map_err(|e| e.message)?;
    if parsed_c1.raw_buf != p1 {
        return Err("parsed chunk 1 mismatch".to_owned());
    }
    if parse_chunk_markdown(&format!("extra\n{}", c1.markdown), "bad").is_ok() {
        return Err("expected extra wrapper rejection".to_owned());
    }

    let manifest = json!({
        "protocolVersion": PACK_PROTOCOL_VERSION,
        "totalChunks": 2,
        "totalBytes": payload.len(),
        "totalSha256": sha256_hex(payload),
        "chunks": [
            { "index": 1, "file": "chunk_01.md", "rawBytes": p1.len(), "sha256": sha1 },
            { "index": 2, "file": "chunk_02.md", "rawBytes": p2.len(), "sha256": sha2 },
        ]
    });
    // Out-of-order input must reassemble deterministically by index
    let inputs = vec![
        ChunkPayloadInput {
            source_label: "chunk_02.md".to_owned(),
            file_name: Some("chunk_02.md".to_owned()),
            text: c2.markdown,
        },
        ChunkPayloadInput {
            source_label: "chunk_01.md".to_owned(),
            file_name: Some("chunk_01.md".to_owned()),
            text: c1.markdown,
        },
    ];
    let (summary, decoded) =
        reassemble_and_verify_chunks(&manifest, &inputs).map_err(|e| e.message)?;
    if summary.get("code").and_then(Value::as_str) != Some("CHUNKS_VERIFIED")
        || decoded.as_bytes() != payload
    {
        return Err("chunk reassembly mismatch".to_owned());
    }
    Ok(())
}

#[test]
fn classify_health_and_fragments() -> Result<(), String> {
    if !is_dot_healthy(&healthy_payload()).0 {
        return Err("expected healthy payload".to_owned());
    }
    if is_dot_healthy(&json!({ "daemon": "stopped", "slack": "ready" })).0 {
        return Err("expected unhealthy payload".to_owned());
    }
    if classify_message(
        "Verdict: PASS\nModel Used: GPT-6.2\n<!-- DOTS_FINAL -->",
        "review",
    ) != "FINAL"
        || classify_message("请点击审批按钮确认操作", "review") != "HUMAN_GATE_REQUIRED"
        || classify_message("请确认是否继续修改这个模块？", "review") != "NEEDS_INTERACTION"
        || classify_message("收到，正在分析中，稍后回复。", "review") != "ACK"
    {
        return Err("classify_message mismatch".to_owned());
    }
    if compare_slack_ts("1700000000.2", "1700000000.10") != Ordering::Greater {
        return Err("compare_slack_ts decimal comparison failed".to_owned());
    }
    if extract_target_issue_number(
        "See https://github.com/acme/class-b/issues/42.",
        "acme/class-b",
    ) != Some(42)
    {
        return Err("extract_target_issue_number failed".to_owned());
    }
    let mut bufs = Map::new();
    let (_, r1) = ingest_message_fragment(
        &mut bufs,
        &json!({ "ts": "100.1", "fragmentIndex": 0, "fragmentCount": 2, "incomplete": true, "text": "Part1 " }),
    );
    let (_, r2) = ingest_message_fragment(
        &mut bufs,
        &json!({ "ts": "100.1", "fragmentIndex": 1, "fragmentCount": 2, "incomplete": false, "text": "Part2 <!-- DOTS_FINAL -->" }),
    );
    if r1 || !r2 {
        return Err("fragment reassembly readiness mismatch".to_owned());
    }
    Ok(())
}

#[test]
fn state_machine_dispatch_watch_full_lifecycle() -> Result<(), String> {
    let tmp = TempDir::new("sm-final")?;
    let paths = make_paths(&tmp)?;
    let msg_path = tmp.path.join("prompt.txt");
    fs::write(&msg_path, "Please review src/lib.rs cleanly.\n").map_err(|e| e.to_string())?;
    let msg_str = msg_path.to_string_lossy().into_owned();

    // 1. Dispatch review -> FINAL + idempotent watch fast-return
    let mut mock = MockTransport::healthy_with_messages(vec![json!({
        "state": "ok",
        "messages": [
            { "ts": "1700000000.000100", "text": "old history <!-- DOTS_FINAL -->" },
            { "ts": "1700000001.000200", "text": "Verdict: PASS\nModel Used: GPT-6.2\n<!-- DOTS_FINAL -->" }
        ]
    })]);
    let dispatch_flags = flags_from(&[
        "dispatch",
        "--repo",
        "acme/class-b",
        "--lane",
        "review",
        "--message-file",
        &msg_str,
        "--key",
        "k-final-1",
        "--task-id",
        "task-final-1",
        "--poll-ms",
        "50",
        "--deadline-ms",
        "5000",
    ]);
    let (res, code) =
        dispatch_with_transport(&dispatch_flags, &paths, &mut mock).map_err(|e| e.message)?;
    if code != EXIT_OK || res.get("status").and_then(Value::as_str) != Some("FINAL") {
        return Err(format!("expected FINAL/0, got {code} {res}"));
    }
    let state_file = res
        .get("stateFile")
        .and_then(Value::as_str)
        .ok_or("missing stateFile")?;

    // Verify immutable snapshot exists
    let snap_dir = paths.state_dir.join("snapshots");
    let snap_count = fs::read_dir(&snap_dir).map_err(|e| e.to_string())?.count();
    if snap_count != 1 {
        return Err(format!("expected 1 snapshot, got {snap_count}"));
    }

    // Idempotent watch must NOT re-call chat_messages
    let calls_before = mock.messages_calls;
    let watch_flags = flags_from(&["watch", "--state-file", state_file, "--poll-ms", "50"]);
    let (wres, wcode) =
        watch_with_transport(&watch_flags, &paths, &mut mock).map_err(|e| e.message)?;
    if wcode != EXIT_OK
        || wres.get("status").and_then(Value::as_str) != Some("FINAL")
        || mock.messages_calls != calls_before
    {
        return Err(format!(
            "idempotent watch failed: code={wcode} calls={}->{}, res={wres}",
            calls_before, mock.messages_calls
        ));
    }

    // 2. Payload binding mismatch (same key, different message content -> exit 2)
    let msg2 = tmp.path.join("prompt2.txt");
    fs::write(&msg2, "Different content for same key.\n").map_err(|e| e.to_string())?;
    let msg2_str = msg2.to_string_lossy().into_owned();
    let bad_payload_flags = flags_from(&[
        "dispatch",
        "--repo",
        "acme/class-b",
        "--lane",
        "review",
        "--message-file",
        &msg2_str,
        "--key",
        "k-final-1",
        "--task-id",
        "task-final-1",
    ]);
    match dispatch_with_transport(&bad_payload_flags, &paths, &mut mock) {
        Err(e) if e.code == "PAYLOAD_BINDING_MISMATCH" && e.exit_code == EXIT_ERROR => {}
        other => return Err(format!("expected PAYLOAD_BINDING_MISMATCH, got {other:?}")),
    }

    // 3. State binding mismatch (different lane on same state file -> exit 2)
    let bad_state_flags = flags_from(&[
        "dispatch",
        "--repo",
        "acme/class-b",
        "--lane",
        "advisor",
        "--message-file",
        &msg_str,
        "--key",
        "k-final-1",
        "--task-id",
        "task-final-1",
        "--state-file",
        state_file,
    ]);
    match dispatch_with_transport(&bad_state_flags, &paths, &mut mock) {
        Err(e) if e.code == "STATE_BINDING_MISMATCH" && e.exit_code == EXIT_ERROR => {}
        other => return Err(format!("expected STATE_BINDING_MISMATCH, got {other:?}")),
    }

    // 4. Watch identity mismatch (exit 2)
    let bad_watch = flags_from(&["watch", "--state-file", state_file, "--lane", "coding"]);
    match watch_with_transport(&bad_watch, &paths, &mut mock) {
        Err(e) if e.code == "WATCH_IDENTITY_MISMATCH" && e.exit_code == EXIT_ERROR => {}
        other => return Err(format!("expected WATCH_IDENTITY_MISMATCH, got {other:?}")),
    }

    Ok(())
}

#[test]
fn state_machine_interaction_timeout_freeze_and_channel_fail_closed() -> Result<(), String> {
    let tmp = TempDir::new("sm-edge")?;
    let paths = make_paths(&tmp)?;
    let msg_path = tmp.path.join("prompt.txt");
    fs::write(&msg_path, "Implement helper cleanly.\n").map_err(|e| e.to_string())?;
    let msg_str = msg_path.to_string_lossy().into_owned();

    // 1. NEEDS_INTERACTION -> exit 3
    let mut mock_ni = MockTransport::healthy_with_messages(vec![json!({
        "state": "ok",
        "messages": [{ "ts": "1700000002.000100", "text": "请问需要修改哪些文件？" }]
    })]);
    let f_ni = flags_from(&[
        "dispatch",
        "--repo",
        "acme/class-b",
        "--lane",
        "review",
        "--message-file",
        &msg_str,
        "--key",
        "k-ni",
        "--poll-ms",
        "50",
        "--deadline-ms",
        "2000",
    ]);
    let (res_ni, code_ni) =
        dispatch_with_transport(&f_ni, &paths, &mut mock_ni).map_err(|e| e.message)?;
    if code_ni != EXIT_NEEDS_INTERACTION
        || res_ni.get("status").and_then(Value::as_str) != Some("NEEDS_INTERACTION")
    {
        return Err(format!(
            "expected NEEDS_INTERACTION/3, got {code_ni} {res_ni}"
        ));
    }

    // 2. Channel unavailable -> exit 5 + fallback: "normal" + tentative WIP released
    let mut mock_down = MockTransport {
        health_resp: Err(TransportError::channel_blocked(
            "DAEMON_UNAVAILABLE",
            "socket missing",
        )),
        send_resp: Err(TransportError::channel_blocked(
            "DAEMON_UNAVAILABLE",
            "socket missing",
        )),
        messages_queue: VecDeque::new(),
        wait_queue: VecDeque::new(),
        messages_calls: 0,
    };
    let f_down = flags_from(&[
        "dispatch",
        "--repo",
        "acme/class-b",
        "--lane",
        "coding",
        "--message-file",
        &msg_str,
        "--key",
        "k-down",
        "--poll-ms",
        "50",
        "--deadline-ms",
        "1000",
    ]);
    let (res_down, code_down) =
        dispatch_with_transport(&f_down, &paths, &mut mock_down).map_err(|e| e.message)?;
    if code_down != EXIT_CHANNEL_UNAVAILABLE
        || res_down.get("fallback").and_then(Value::as_str) != Some("normal")
    {
        return Err(format!(
            "expected exit 5 + fallback normal, got {code_down} {res_down}"
        ));
    }
    let ledger_after_down = load_ledger(&paths.ledger_path).map_err(|e| e.message)?;
    if !ledger_after_down
        .get("wip")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        return Err(
            "expected tentative WIP reservation released on channel unavailable".to_owned(),
        );
    }

    // 3. Write lane TIMEOUT -> exit 4 + WRITE_TIMEOUT_FROZEN + ledger frozen
    let mut mock_to = MockTransport::healthy_with_messages(vec![
        json!({ "state": "ok", "messages": [] }),
        json!({ "state": "ok", "messages": [] }),
    ]);
    mock_to.wait_queue = VecDeque::from([
        Ok(json!({ "state": "timeout" })),
        Ok(json!({ "state": "timeout" })),
    ]);
    let f_to = flags_from(&[
        "dispatch",
        "--repo",
        "acme/class-b",
        "--lane",
        "coding",
        "--message-file",
        &msg_str,
        "--key",
        "k-write-to",
        "--poll-ms",
        "50",
        "--deadline-ms",
        "100",
    ]);
    // Sleep inside chat_wait not needed: wait_queue returns immediately until deadline passes (~100ms)
    let (res_to, code_to) =
        dispatch_with_transport(&f_to, &paths, &mut mock_to).map_err(|e| e.message)?;
    if code_to != EXIT_TIMEOUT
        || res_to.get("status").and_then(Value::as_str) != Some("WRITE_TIMEOUT_FROZEN")
        || res_to.get("writeFrozen").and_then(Value::as_bool) != Some(true)
    {
        return Err(format!(
            "expected WRITE_TIMEOUT_FROZEN/4, got {code_to} {res_to}"
        ));
    }
    let ledger_frozen = load_ledger(&paths.ledger_path).map_err(|e| e.message)?;
    if ledger_frozen.get("writeFrozen").and_then(Value::as_bool) != Some(true) {
        return Err("expected ledger writeFrozen=true after write timeout".to_owned());
    }

    // 4. Secret in message file -> exit 11
    let secret_msg = tmp.path.join("secret.txt");
    fs::write(&secret_msg, "leak: ghp_1234567890abcdef12345678\n").map_err(|e| e.to_string())?;
    let secret_str = secret_msg.to_string_lossy().into_owned();
    let f_sec = flags_from(&[
        "dispatch",
        "--repo",
        "acme/class-b",
        "--lane",
        "review",
        "--message-file",
        &secret_str,
        "--key",
        "k-sec",
    ]);
    let (_, code_sec) =
        dispatch_with_transport(&f_sec, &paths, &mut mock_ni).map_err(|e| e.message)?;
    if code_sec != EXIT_SECRET_DETECTED {
        return Err(format!("expected EXIT_SECRET_DETECTED, got {code_sec}"));
    }

    // 5. Expired write deadline freezes ledger automatically
    let mut l_exp = create_empty_ledger();
    let past = format_iso_utc(now_millis() - 60_000);
    if let Some(arr) = l_exp.get_mut("wip").and_then(Value::as_array_mut) {
        arr.push(json!({
            "id": "exp-1", "repo": "acme/class-b", "branch": "dots/exp-1",
            "lane": "coding", "status": "pending", "createdAt": past, "writeDeadlineAt": past
        }));
    }
    let changed = apply_expired_write_deadlines(&mut l_exp, now_millis());
    save_ledger(&paths.ledger_path, &mut l_exp).map_err(|e| e.message)?;
    if !changed || l_exp.get("writeFrozen").and_then(Value::as_bool) != Some(true) {
        return Err("expected expired write deadline to freeze ledger".to_owned());
    }

    Ok(())
}
