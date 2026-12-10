//! Adversarial boundary regression tests (part B: P1-6 through P1-12 and P2-1).

use super::chunks::{
    ChunkPayloadInput, PACK_PROTOCOL_VERSION, cleanup_stale_pack_artifacts,
    encode_base64_chunk_markdown, reassemble_and_verify_chunks, verify_chunks_from_dir,
};
use super::classify::{classify_message, ingest_message_fragment};
use super::dispatch_reserve::{ReservationInput, ReserveOutcome, reserve_dispatch_slot};
use super::io_lock::{resolve_abs_path, with_state_lock_opts};
use super::ledger::{create_empty_ledger, load_ledger};
use super::state_machine::{dispatch_with_transport, watch_with_transport};
use super::tests_adversarial::{AdvTempDir, ScriptedTransport, adv_paths, flags, healthy_json};
use super::transport::{inspect_upstream_payload_error, is_dot_healthy};
use super::util::{now_millis, parse_iso_utc, sha256_hex, write_file_atomic, write_json_atomic};
use super::{EXIT_CHANNEL_UNAVAILABLE, EXIT_ERROR, EXIT_PATH_VIOLATION, EXIT_TIMEOUT};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
#[test]
fn p1_6_lock_eloop_symlink_times_out_instead_of_spinning() -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let tmp = AdvTempDir::new("p1-6-eloop")?;
    let lock_loop = tmp.path.join("loop.lock");
    symlink(&lock_loop, &lock_loop).map_err(|e| format!("create self symlink: {e}"))?;

    let started = now_millis();
    let err = with_state_lock_opts(&lock_loop, 80, 1000, || Ok(()))
        .err()
        .ok_or("expected LOCK_TIMEOUT on ELOOP symlink")?;
    let elapsed = now_millis() - started;
    if err.code != "LOCK_TIMEOUT" {
        return Err(format!("expected LOCK_TIMEOUT, got {err:?}"));
    }
    if elapsed > 2_000 {
        return Err(format!("lock timeout took too long: {elapsed}ms"));
    }

    // Dangling symlink must also time out cleanly instead of spinning
    let lock_dangling = tmp.path.join("dangling.lock");
    symlink(tmp.path.join("nonexistent-target"), &lock_dangling)
        .map_err(|e| format!("create dangling symlink: {e}"))?;
    let err2 = with_state_lock_opts(&lock_dangling, 80, 1000, || Ok(()))
        .err()
        .ok_or("expected LOCK_TIMEOUT on dangling symlink")?;
    if err2.code != "LOCK_TIMEOUT" {
        return Err(format!(
            "expected LOCK_TIMEOUT on dangling symlink, got {err2:?}"
        ));
    }
    Ok(())
}

#[test]
fn p1_7_locked_policy_tightening_rejects_before_snapshot_and_wip() -> Result<(), String> {
    let tmp = AdvTempDir::new("p1-7-tighten")?;
    // Policy allows only 2 minutes (120_000ms), while request asks for 300_000ms
    let paths = adv_paths(&tmp, 2.0)?;
    let raw = b"Implement feature X\n";
    let sha = sha256_hex(raw);
    let outcome = reserve_dispatch_slot(&ReservationInput {
        paths: &paths,
        repo: "acme/class-b",
        lane: "coding",
        key: "k-tight",
        task_id: "t-tight",
        safe_task_id: "t-tight",
        is_write: true,
        deadline_ms: 300_000,
        raw_bytes: raw,
        message_text: "Implement feature X\n",
        payload_sha256: &sha,
        explicit_issue: None,
        keep_open: false,
        fetch_receipt: false,
        conv_flag: None,
        state_file_flag: None,
        branch_flag: None,
        receipt_key_flag: None,
    })
    .map_err(|e| e.message)?;

    match outcome {
        ReserveOutcome::Rejected((payload, code)) => {
            if code != EXIT_ERROR
                || payload.get("code").and_then(Value::as_str)
                    != Some("WRITE_DEADLINE_EXCEEDS_POLICY")
            {
                return Err(format!("unexpected rejection: code={code} {payload}"));
            }
        }
        ReserveOutcome::Reserved(_) => {
            return Err("expected WRITE_DEADLINE_EXCEEDS_POLICY rejection".to_owned());
        }
    }

    // Neither snapshot nor WIP entry may have been written
    let snap_dir = paths.state_dir.join("snapshots");
    if snap_dir.exists() && fs::read_dir(&snap_dir).is_ok_and(|mut d| d.next().is_some()) {
        return Err("snapshot must not be written before deadline check".to_owned());
    }
    let ledger = load_ledger(&paths.ledger_path).map_err(|e| e.message)?;
    let wip_len = ledger
        .get("wip")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if wip_len != 0 {
        return Err(format!(
            "wip must stay empty on rejected deadline, got {ledger}"
        ));
    }
    Ok(())
}

#[test]
fn p1_8_bare_flags_and_health_null_state_rejected() -> Result<(), String> {
    let tmp = AdvTempDir::new("p1-8-flags")?;
    let paths = adv_paths(&tmp, 15.0)?;
    let msg_file = tmp.path.join("prompt.txt");
    write_file_atomic(&msg_file, b"hello\n", 0o600).map_err(|e| e.message)?;
    let msg_str = msg_file.to_string_lossy().into_owned();
    let mut transport = ScriptedTransport {
        health_resp: Ok(healthy_json()),
        send_resp: Ok(json!({ "state": "confirmed", "conversationId": "c1" })),
        messages_queue: VecDeque::new(),
        wait_queue: VecDeque::new(),
    };

    // Bare --poll-ms -> INVALID_TIME_PARAM
    let bare_poll = flags(&[
        "--repo",
        "acme/class-b",
        "--lane",
        "review",
        "--message-file",
        &msg_str,
        "--key",
        "k-bp",
        "--poll-ms",
    ]);
    let err = dispatch_with_transport(&bare_poll, &paths, &mut transport)
        .err()
        .ok_or("expected error for bare --poll-ms")?;
    if err.code != "INVALID_TIME_PARAM" {
        return Err(format!("expected INVALID_TIME_PARAM, got {err:?}"));
    }

    // Bare --lane / --repo / --conversation in watch -> INVALID_FLAG_VALUE
    let state_file = tmp.path.join("s.state.json");
    write_json_atomic(
        &state_file,
        &json!({
            "schema": "t3-dots-task-state/1",
            "binding": {
                "repo": "acme/class-b",
                "lane": "review",
                "taskId": "t1",
                "conversationId": "conv-1"
            }
        }),
        0o600,
    )
    .map_err(|e| e.message)?;
    let sf_str = state_file.to_string_lossy().into_owned();
    for bare_flag in ["--lane", "--repo", "--conversation", "--task-id"] {
        let wf = flags(&["--state-file", &sf_str, bare_flag]);
        let werr = watch_with_transport(&wf, &paths, &mut transport)
            .err()
            .ok_or_else(|| format!("expected error for bare {bare_flag}"))?;
        if werr.code != "INVALID_FLAG_VALUE" {
            return Err(format!(
                "expected INVALID_FLAG_VALUE for {bare_flag}, got {werr:?}"
            ));
        }
    }

    // Health with explicit login.state = null or wrong type must be rejected
    let mut h_null = healthy_json();
    if let Some(obj) = h_null.as_object_mut() {
        obj.insert("login".to_owned(), json!({ "state": null }));
    }
    let (ok_null, _) = is_dot_healthy(&h_null);
    if ok_null {
        return Err("expected login.state=null to fail health check".to_owned());
    }
    let mut h_num = healthy_json();
    if let Some(obj) = h_num.as_object_mut() {
        obj.insert("login".to_owned(), json!({ "state": 123 }));
    }
    let (ok_num, _) = is_dot_healthy(&h_num);
    if ok_num {
        return Err("expected login.state=123 to fail health check".to_owned());
    }

    // Upstream payload with state: null must be rejected
    let check_null =
        inspect_upstream_payload_error(&json!({ "state": null, "messages": [] }), "chatMessages");
    if !check_null.is_error {
        return Err("expected state:null chatMessages payload to fail".to_owned());
    }
    Ok(())
}

#[test]
fn p1_9_numeric_ts_filter_and_utf16_emoji_fragment_splicing() -> Result<(), String> {
    // Numeric historical ts <= afterTs must be ignored and NOT falsely finalize
    let tmp = AdvTempDir::new("p1-9-numts")?;
    let paths = adv_paths(&tmp, 15.0)?;
    let msg_file = tmp.path.join("prompt.txt");
    write_file_atomic(&msg_file, b"Review prompt\n", 0o600).map_err(|e| e.message)?;
    let msg_str = msg_file.to_string_lossy().into_owned();
    let mut transport = ScriptedTransport {
        health_resp: Ok(healthy_json()),
        send_resp: Ok(json!({
            "state": "confirmed",
            "conversationId": "conv-numts",
            "messageTs": "1700000000.000100"
        })),
        messages_queue: VecDeque::from([Ok(json!({
            "state": "ok",
            "messages": [{
                "ts": 1700000000,
                "text": "Old stale final <!-- DOTS_FINAL -->"
            }]
        }))]),
        wait_queue: VecDeque::from([Ok(json!({ "state": "timeout" }))]),
    };
    let parsed = flags(&[
        "--repo",
        "acme/class-b",
        "--lane",
        "review",
        "--message-file",
        &msg_str,
        "--key",
        "k-numts",
        "--poll-ms",
        "50",
        "--deadline-ms",
        "120",
    ]);
    let (res, code) =
        dispatch_with_transport(&parsed, &paths, &mut transport).map_err(|e| e.message)?;
    if code != EXIT_TIMEOUT || res.get("status").and_then(Value::as_str) != Some("TIMEOUT") {
        return Err(format!(
            "stale numeric ts FINAL must be filtered out and timeout, got code={code} {res}"
        ));
    }

    // Emoji UTF-16 offset overlap splicing
    // "🚀🎉abc<!-- DO" has UTF-16 length: 2 + 2 + 3 + 7 = 14 ("🚀🎉abc" is 7 UTF-16 units, 5 chars)
    let mut buffers = Map::new();
    let (_, r1) = ingest_message_fragment(
        &mut buffers,
        &json!({
            "ts": "1700000200.000001",
            "offset": 0,
            "incomplete": true,
            "text": "🚀🎉abc<!-- DO"
        }),
    );
    if r1 {
        return Err("first incomplete fragment should not be ready".to_owned());
    }
    let (ts, r2) = ingest_message_fragment(
        &mut buffers,
        &json!({
            "ts": "1700000200.000001",
            "offset": 7,
            "incomplete": false,
            "text": "<!-- DOTS_FINAL -->"
        }),
    );
    if !r2 {
        return Err("second fragment should complete".to_owned());
    }
    let assembled = buffers
        .get(&ts)
        .and_then(|v| v.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if assembled != "🚀🎉abc<!-- DOTS_FINAL -->" || classify_message(assembled, "review") != "FINAL"
    {
        return Err(format!("UTF-16 emoji splice corrupted text: {assembled:?}"));
    }
    Ok(())
}

#[test]
fn p1_10_manifest_explicit_null_or_numeric_file_rejected() -> Result<(), String> {
    let tmp = AdvTempDir::new("p1-10-manifest")?;
    let payload = b"hello chunk";
    let sha = sha256_hex(payload);
    let enc = encode_base64_chunk_markdown(1, 1, payload, &sha).map_err(|e| e.message)?;
    let chunk_path = tmp.path.join("chunk_01.md");
    write_file_atomic(&chunk_path, enc.markdown.as_bytes(), 0o600).map_err(|e| e.message)?;

    for bad_file in [Value::Null, json!(123), json!("../escape.md")] {
        let manifest = json!({
            "protocolVersion": PACK_PROTOCOL_VERSION,
            "totalChunks": 1,
            "totalBytes": payload.len(),
            "totalSha256": sha,
            "chunks": [{
                "index": 1,
                "file": bad_file,
                "rawBytes": payload.len(),
                "sha256": sha,
            }]
        });
        let m_path = tmp.path.join("manifest.json");
        write_json_atomic(&m_path, &manifest, 0o600).map_err(|e| e.message)?;
        let err = verify_chunks_from_dir(&m_path.to_string_lossy(), &tmp.path.to_string_lossy())
            .err()
            .ok_or("expected INVALID_MANIFEST for bad file field")?;
        if err.code != "INVALID_MANIFEST" {
            return Err(format!("expected INVALID_MANIFEST, got {err:?}"));
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn p1_11_trailing_slash_symlink_and_ascii_digit_cleanup() -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let tmp = AdvTempDir::new("p1-11-cleanup")?;
    let real_dir = tmp.path.join("real");
    fs::create_dir_all(&real_dir).map_err(|e| e.to_string())?;
    let ascii_chunk = real_dir.join("chunk_01.md");
    let unicode_chunk = real_dir.join("chunk_\u{0661}.md");
    let manifest_file = real_dir.join("manifest.json");
    let issue_file = real_dir.join("issue.md");
    write_file_atomic(&ascii_chunk, b"a", 0o600).map_err(|e| e.message)?;
    write_file_atomic(&unicode_chunk, b"u", 0o600).map_err(|e| e.message)?;
    write_file_atomic(&manifest_file, b"{}", 0o600).map_err(|e| e.message)?;
    write_file_atomic(&issue_file, b"# issue", 0o600).map_err(|e| e.message)?;

    let sym_dir = tmp.path.join("sym");
    symlink(&real_dir, &sym_dir).map_err(|e| e.to_string())?;
    let sym_with_slash = format!("{}/", sym_dir.to_string_lossy());
    if resolve_abs_path(&sym_with_slash) != sym_dir {
        return Err("resolve_abs_path must strip trailing slash".to_owned());
    }

    // Passing <symlink>/ must NOT clean inside symlink target!
    let out_inside_sym = PathBuf::from(format!("{sym_with_slash}issue.md"));
    cleanup_stale_pack_artifacts(Some(Path::new(&sym_with_slash)), Some(&out_inside_sym));
    if !ascii_chunk.exists() || !manifest_file.exists() || !issue_file.exists() {
        return Err("cleanup traversed symlink dir with trailing slash!".to_owned());
    }

    // Real dir cleanup deletes ASCII chunk_01.md & manifest.json, preserves Unicode digit chunk_١.md
    cleanup_stale_pack_artifacts(Some(&real_dir), None);
    if ascii_chunk.exists() || manifest_file.exists() {
        return Err("expected ASCII chunk and manifest to be cleaned".to_owned());
    }
    if !unicode_chunk.exists() {
        return Err("Unicode digit chunk file must not be deleted".to_owned());
    }
    Ok(())
}

#[test]
fn p1_12_lowercase_t_z_iso_timestamps_in_ledger() -> Result<(), String> {
    let upper = parse_iso_utc("2026-11-16T08:30:45.123Z").ok_or("upper parse failed")?;
    let lower = parse_iso_utc("2026-11-16t08:30:45.123z").ok_or("lower parse failed")?;
    if upper != lower {
        return Err("lowercase t/z timestamp mismatch".to_owned());
    }

    let tmp = AdvTempDir::new("p1-12-iso")?;
    let ledger_path = tmp.path.join("ledger.json");
    let mut ledger = create_empty_ledger();
    if let Some(arr) = ledger.get_mut("wip").and_then(Value::as_array_mut) {
        arr.push(json!({
            "id": "node-wip-1",
            "repo": "acme/class-b",
            "branch": "dots/node-wip-1",
            "lane": "coding",
            "status": "pending",
            "createdAt": "2026-11-16t08:30:45z",
            "writeDeadlineAt": "2026-11-16t08:45:45z"
        }));
    }
    write_json_atomic(&ledger_path, &ledger, 0o600).map_err(|e| e.message)?;
    let loaded = load_ledger(&ledger_path).map_err(|e| e.message)?;
    if loaded
        .get("wip")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
        != 1
    {
        return Err("expected ledger with lowercase t/z to load cleanly".to_owned());
    }
    Ok(())
}

#[test]
fn p2_1_invalid_utf8_reassembled_payload_returns_exit_17() -> Result<(), String> {
    let bad_bytes = vec![0xffu8, 0xfe, 0x80];
    let sha = sha256_hex(&bad_bytes);
    let enc = encode_base64_chunk_markdown(1, 1, &bad_bytes, &sha).map_err(|e| e.message)?;
    let manifest = json!({
        "protocolVersion": PACK_PROTOCOL_VERSION,
        "totalChunks": 1,
        "totalBytes": bad_bytes.len(),
        "totalSha256": sha,
        "chunks": [{
            "index": 1,
            "file": "chunk_01.md",
            "rawBytes": bad_bytes.len(),
            "sha256": sha,
        }]
    });
    let err = reassemble_and_verify_chunks(
        &manifest,
        &[ChunkPayloadInput {
            source_label: "chunk_01.md".to_owned(),
            file_name: Some("chunk_01.md".to_owned()),
            text: enc.markdown,
        }],
    )
    .err()
    .ok_or("expected INVALID_UTF8_PATH error")?;
    if err.code != "INVALID_UTF8_PATH" || err.exit_code != EXIT_PATH_VIOLATION {
        return Err(format!(
            "expected INVALID_UTF8_PATH exit 17, got code={} exit={}",
            err.code, err.exit_code
        ));
    }
    if EXIT_CHANNEL_UNAVAILABLE != 5 {
        return Err("sanity check failed".to_owned());
    }
    Ok(())
}
