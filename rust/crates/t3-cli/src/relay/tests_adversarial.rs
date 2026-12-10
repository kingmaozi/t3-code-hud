//! Adversarial boundary regression tests covering R1 review findings P1-1 through P1-12 and P2-1.

use super::pack_git::run_git_command_bounded;
use super::proc_exec::{BoundedExecError, BoundedExecOptions, run_command_bounded};
use super::receipt::{parse_receipt_comment_url, verify_receipt_comment_payload};
use super::secrets::{
    MAX_SCAN_STEPS_PER_FILE, scan_secrets, scan_secrets_with_budget, scan_strict_or_err,
};
use super::state_machine::{RelayPaths, dispatch_with_transport};
use super::transport::{
    CliDotTransport, DotTransport, TransportError, probe_dot_health_with_transport,
};
use super::util::{now_millis, write_file_atomic, write_json_atomic};
use super::{EXIT_ERROR, EXIT_JUMPBOX_UNSAFE, EXIT_OK, EXIT_SECRET_DETECTED, ParsedFlags};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

static ADV_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) struct AdvTempDir {
    pub(super) path: PathBuf,
}

impl AdvTempDir {
    pub(super) fn new(prefix: &str) -> Result<Self, String> {
        let seq = ADV_DIR_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "t3-relay-adv-{prefix}-{}-{}-{seq}",
            std::process::id(),
            now_millis()
        ));
        fs::create_dir_all(&dir).map_err(|e| format!("create temp dir: {e}"))?;
        Ok(Self { path: dir })
    }
}

impl Drop for AdvTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn adv_policy(write_timeout_min: f64) -> Value {
    json!({
        "schema": "t3-dots-policy/1",
        "mode": "fusion",
        "quotaMode": "independent",
        "emergencyStop": false,
        "emergencyStopReason": null,
        "maxConcurrency": 6,
        "writeReconcileTimeoutMin": write_timeout_min,
        "readOnlyTimeoutMin": 30,
        "defaultRepoClass": "C",
        "wipBackpressure": {
            "maxPendingWriteBranches": 2,
            "maxPendingAgeHours": 24,
            "overflowLane": "pure-test"
        },
        "repos": {
            "acme/class-b": {
                "class": "B",
                "allowedLanes": ["advisor", "review", "coding", "pure-test"],
                "ciSecretIsolated": true
            }
        }
    })
}

pub(super) fn adv_paths(tmp: &AdvTempDir, write_timeout_min: f64) -> Result<RelayPaths, String> {
    let policy_path = tmp.path.join("dots-policy.json");
    let state_dir = tmp.path.join("state");
    let ledger_path = state_dir.join("ledger.json");
    let lock_path = state_dir.join(".relay.lock");
    write_json_atomic(&policy_path, &adv_policy(write_timeout_min), 0o600)
        .map_err(|e| e.message)?;
    Ok(RelayPaths {
        policy_path,
        state_dir,
        ledger_path,
        lock_path,
        dot_cli: None,
    })
}

pub(super) fn flags(args: &[&str]) -> ParsedFlags {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    ParsedFlags::parse(&owned)
}

pub(super) fn healthy_json() -> Value {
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

pub(super) struct ScriptedTransport {
    pub(super) health_resp: Result<Value, TransportError>,
    pub(super) send_resp: Result<Value, TransportError>,
    pub(super) messages_queue: VecDeque<Result<Value, TransportError>>,
    pub(super) wait_queue: VecDeque<Result<Value, TransportError>>,
}

impl DotTransport for ScriptedTransport {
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

#[cfg(unix)]
#[test]
fn p1_1_direct_unix_socket_rpc_and_missing_fallback() -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;

    let tmp = AdvTempDir::new("p1-1")?;
    let sock_dir = AdvTempDir {
        path: PathBuf::from(format!(
            "/tmp/t3s-{}-{}",
            std::process::id(),
            ADV_DIR_SEQ.fetch_add(1, AtomicOrdering::Relaxed)
        )),
    };
    fs::create_dir_all(&sock_dir.path).map_err(|e| format!("create sock dir: {e}"))?;
    let missing_sock = sock_dir.path.join("missing.sock");
    let mut down = CliDotTransport::direct_socket(missing_sock);
    let down_health = probe_dot_health_with_transport(&mut down, None, 1000);
    if down_health.get("ready").and_then(Value::as_bool) != Some(false)
        || down_health.get("reason").and_then(Value::as_str) != Some("DAEMON_UNAVAILABLE")
        || down_health.get("fallback").and_then(Value::as_str) != Some("normal")
    {
        return Err(format!(
            "expected DAEMON_UNAVAILABLE fallback, got {down_health}"
        ));
    }

    let sock_path = sock_dir.path.join("code-dot.sock");
    let listener = UnixListener::bind(&sock_path).map_err(|e| format!("bind sock: {e}"))?;
    let server = thread::spawn(move || {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut line = String::new();
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(s) => s,
                Err(_) => break,
            });
            if reader.read_line(&mut line).is_err() {
                break;
            }
            let Ok(req) = serde_json::from_str::<Value>(line.trim()) else {
                break;
            };
            let id = req.get("id").and_then(Value::as_str).unwrap_or("");
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            let result = match method {
                "health" => healthy_json(),
                "chat_send" => json!({
                    "state": "confirmed",
                    "conversationId": "conv-sock-1",
                    "messageTs": "1700000100.000001"
                }),
                "chat_messages" => json!({
                    "state": "ok",
                    "messages": [{
                        "ts": "1700000101.000002",
                        "text": "Verdict: PASS\nModel Used: GPT-6.2 Astra (max)\n<!-- DOTS_FINAL -->"
                    }]
                }),
                _ => json!({ "state": "timeout" }),
            };
            let reply = format!("{}\n", json!({ "id": id, "ok": true, "result": result }));
            let _ = stream.write_all(reply.as_bytes());
        }
    });

    let paths = adv_paths(&tmp, 15.0)?;
    let msg_file = tmp.path.join("msg.txt");
    write_file_atomic(&msg_file, b"Direct socket test prompt\n", 0o600).map_err(|e| e.message)?;
    let msg_str = msg_file.to_string_lossy().into_owned();
    let parsed = flags(&[
        "--repo",
        "acme/class-b",
        "--lane",
        "review",
        "--message-file",
        &msg_str,
        "--key",
        "k-sock-1",
        "--poll-ms",
        "50",
        "--deadline-ms",
        "3000",
    ]);
    let mut sock_transport = CliDotTransport::direct_socket(sock_path);
    if sock_transport.kind() != "direct-socket-client" {
        return Err(format!(
            "expected direct-socket-client, got {}",
            sock_transport.kind()
        ));
    }
    let (res, code) =
        dispatch_with_transport(&parsed, &paths, &mut sock_transport).map_err(|e| e.message)?;
    let _ = server.join();
    if code != EXIT_OK || res.get("status").and_then(Value::as_str) != Some("FINAL") {
        return Err(format!(
            "expected FINAL via direct socket, got code={code} {res}"
        ));
    }
    Ok(())
}

#[test]
fn p1_2_cjk_adjacent_secrets_and_scan_budget() -> Result<(), String> {
    let cases = [
        ("GITHUB_TOKEN", "中文密钥ghp_1234567890abcdef123456后置"),
        ("SLACK_TOKEN", "前置xoxb-1234567890-abcdef中文"),
        ("AI_API_KEY", "测试sk-proj-1234567890abcdef结束"),
        ("AWS_ACCESS_KEY", "凭证AKIAIOSFODNN7EXAMPLE完成"),
    ];
    for (expected_rule, sample) in cases {
        let err = scan_strict_or_err(sample, "cjk-test")
            .err()
            .ok_or_else(|| format!("failed to detect {expected_rule} in {sample}"))?;
        if err.code != "SECRET_DETECTED" || err.exit_code != EXIT_SECRET_DETECTED {
            return Err(format!("unexpected error for {expected_rule}: {err:?}"));
        }
    }

    // Small custom budget exceeded
    let repeated_small = "{\"password\": \"<REDACTED>\"}\n".repeat(25);
    let err_small = scan_secrets_with_budget(&repeated_small, 10)
        .err()
        .ok_or("expected SCAN_BUDGET_EXCEEDED for small budget")?;
    if err_small.code != "SCAN_BUDGET_EXCEEDED" || err_small.exit_code != EXIT_JUMPBOX_UNSAFE {
        return Err(format!("unexpected small budget err: {err_small:?}"));
    }

    // Default 200,000 budget exceeded
    let repeated_200k = "{\"password\":\"<REDACTED>\"}\n".repeat(MAX_SCAN_STEPS_PER_FILE + 5);
    let err_200k = scan_secrets(&repeated_200k)
        .err()
        .ok_or("expected SCAN_BUDGET_EXCEEDED for 200k budget")?;
    if err_200k.code != "SCAN_BUDGET_EXCEEDED" || err_200k.exit_code != EXIT_JUMPBOX_UNSAFE {
        return Err(format!("unexpected 200k budget err: {err_200k:?}"));
    }
    Ok(())
}

#[test]
fn p1_3_receipt_verification_and_no_silent_final_when_unverified() -> Result<(), String> {
    let key = "acme/class-b#42:t-rec:0123456789abcdef";
    let msg =
        "Receipt: https://github.com/acme/class-b/issues/42#issuecomment-777\n<!-- DOTS_FINAL -->";
    let parsed_url = parse_receipt_comment_url(msg, "acme/class-b", Some(42))
        .ok_or("expected receipt url parse")?;
    if parsed_url.comment_id != "777" {
        return Err(format!("wrong comment_id: {}", parsed_url.comment_id));
    }

    let good_comment = json!({
        "issue_url": "https://api.github.com/repos/acme/class-b/issues/42",
        "body": format!("<!-- DOTS_RECEIPT key={key} -->\nVerdict: PASS\n")
    });
    let ok_res = verify_receipt_comment_payload(
        Some(&good_comment),
        "acme/class-b",
        Some(42),
        Some("t-rec"),
        Some(key),
    );
    if !ok_res.ok {
        return Err(format!("expected verified receipt, got {ok_res:?}"));
    }

    let wrong_issue_comment = json!({
        "issue_url": "https://api.github.com/repos/acme/class-b/issues/99",
        "body": format!("<!-- DOTS_RECEIPT key={key} -->\nVerdict: PASS\n")
    });
    let bad_issue = verify_receipt_comment_payload(
        Some(&wrong_issue_comment),
        "acme/class-b",
        Some(42),
        Some("t-rec"),
        Some(key),
    );
    if bad_issue.ok || bad_issue.code != "RECEIPT_ISSUE_MISMATCH" {
        return Err(format!(
            "expected RECEIPT_ISSUE_MISMATCH, got {bad_issue:?}"
        ));
    }

    // dispatch with --fetch-receipt but missing receipt key must NOT save FINAL or exit 0
    let tmp = AdvTempDir::new("p1-3-unverified")?;
    let paths = adv_paths(&tmp, 15.0)?;
    let msg_file = tmp.path.join("prompt.txt");
    write_file_atomic(&msg_file, b"Review issue #42\n", 0o600).map_err(|e| e.message)?;
    let msg_str = msg_file.to_string_lossy().into_owned();
    let mut transport = ScriptedTransport {
        health_resp: Ok(healthy_json()),
        send_resp: Ok(json!({
            "state": "confirmed",
            "conversationId": "conv-rec-1",
            "messageTs": "1700000000.000100"
        })),
        messages_queue: VecDeque::from([Ok(json!({
            "state": "ok",
            "messages": [{
                "ts": "1700000001.000200",
                "text": "Verdict: PASS\n<!-- DOTS_FINAL -->"
            }]
        }))]),
        wait_queue: VecDeque::new(),
    };
    let parsed = flags(&[
        "--repo",
        "acme/class-b",
        "--lane",
        "review",
        "--message-file",
        &msg_str,
        "--key",
        "k-rec-fail",
        "--task-id",
        "t-rec-fail",
        "--issue",
        "42",
        "--fetch-receipt",
        "--poll-ms",
        "50",
        "--deadline-ms",
        "3000",
    ]);
    let (res, code) =
        dispatch_with_transport(&parsed, &paths, &mut transport).map_err(|e| e.message)?;
    if code != EXIT_ERROR
        || res.get("ok").and_then(Value::as_bool) != Some(false)
        || res.get("status").and_then(Value::as_str) != Some("RECEIPT_UNVERIFIED")
        || res
            .get("issueAutoClose")
            .and_then(|c| c.get("skippedReason"))
            .and_then(Value::as_str)
            != Some("RECEIPT_UNVERIFIED")
    {
        return Err(format!(
            "expected RECEIPT_UNVERIFIED exit 2, got code={code} {res}"
        ));
    }
    let sf = res
        .get("stateFile")
        .and_then(Value::as_str)
        .ok_or("missing stateFile")?;
    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(sf).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if persisted.get("final").is_some_and(|v| !v.is_null()) {
        return Err(format!(
            "state.final must not be saved when receipt unverified: {persisted}"
        ));
    }
    Ok(())
}

#[test]
fn p1_4_subprocess_wall_clock_timeout_and_output_cap() -> Result<(), String> {
    let mut sleep_cmd = Command::new("sleep");
    sleep_cmd.arg("30");
    let started = now_millis();
    let res = run_command_bounded(
        &mut sleep_cmd,
        BoundedExecOptions {
            timeout_ms: 120,
            max_stdout_bytes: 1024,
            max_stderr_bytes: 1024,
        },
    );
    let elapsed = now_millis() - started;
    if !matches!(res, Err(BoundedExecError::TimedOut { .. })) {
        return Err(format!("expected TimedOut, got {res:?}"));
    }
    if elapsed > 3_000 {
        return Err(format!("timeout took too long: {elapsed}ms"));
    }

    let mut noisy_cmd = Command::new("sh");
    noisy_cmd.args([
        "-c",
        "dd if=/dev/zero bs=1024 count=64 2>/dev/null | tr '\\0' 'A'",
    ]);
    let cap_res = run_command_bounded(
        &mut noisy_cmd,
        BoundedExecOptions {
            timeout_ms: 5_000,
            max_stdout_bytes: 512,
            max_stderr_bytes: 1024,
        },
    );
    if !matches!(
        cap_res,
        Err(BoundedExecError::OutputLimitExceeded {
            stream: "stdout",
            ..
        })
    ) {
        return Err(format!("expected OutputLimitExceeded, got {cap_res:?}"));
    }

    let git_err =
        run_git_command_bounded(&["--help".to_owned()], "GIT_ERROR", EXIT_ERROR, 5_000, 16)
            .err()
            .ok_or("expected git output cap failure")?;
    if git_err.code != "GIT_ERROR" {
        return Err(format!("unexpected git error: {git_err:?}"));
    }
    Ok(())
}

#[test]
fn p1_5_freeze_and_release_never_swallow_ledger_errors() -> Result<(), String> {
    let tmp = AdvTempDir::new("p1-5-ledger-err")?;
    let paths = adv_paths(&tmp, 15.0)?;
    let msg_file = tmp.path.join("prompt.txt");
    write_file_atomic(&msg_file, b"Write task\n", 0o600).map_err(|e| e.message)?;
    let msg_str = msg_file.to_string_lossy().into_owned();

    // Transport that corrupts ledger right before returning DELIVERY_UNKNOWN!
    struct CorruptingTransport {
        ledger_path: PathBuf,
    }
    impl DotTransport for CorruptingTransport {
        fn kind(&self) -> &str {
            "corrupting"
        }
        fn health(&mut self, _timeout_ms: u64) -> Result<Value, TransportError> {
            Ok(healthy_json())
        }
        fn chat_send(
            &mut self,
            _snapshot_path: &Path,
            _message_text: &str,
            _key: &str,
            _conversation_id: Option<&str>,
            _timeout_ms: u64,
        ) -> Result<Value, TransportError> {
            let _ = fs::write(&self.ledger_path, "{corrupt-json");
            Err(TransportError {
                code: "UPSTREAM_500".to_owned(),
                message: "gateway exploded".to_owned(),
                is_channel_blocked: false,
                upstream: None,
            })
        }
        fn chat_messages(
            &mut self,
            _conversation_id: &str,
            _cursor: Option<&str>,
            _limit: usize,
            _timeout_ms: u64,
        ) -> Result<Value, TransportError> {
            Ok(json!({ "state": "ok", "messages": [] }))
        }
        fn chat_wait(
            &mut self,
            _conversation_id: &str,
            _after_ts: Option<&str>,
            _timeout_ms: u64,
        ) -> Result<Value, TransportError> {
            Ok(json!({ "state": "timeout" }))
        }
    }

    let mut transport = CorruptingTransport {
        ledger_path: paths.ledger_path.clone(),
    };
    let parsed = flags(&[
        "--repo",
        "acme/class-b",
        "--lane",
        "coding",
        "--message-file",
        &msg_str,
        "--key",
        "k-freeze-err",
        "--task-id",
        "t-freeze-err",
    ]);
    let (res, code) =
        dispatch_with_transport(&parsed, &paths, &mut transport).map_err(|e| e.message)?;
    if code != EXIT_ERROR
        || res.get("writeFrozen").and_then(Value::as_bool) != Some(false)
        || res.get("code").and_then(Value::as_str) != Some("INVALID_LEDGER")
        || res.get("upstreamCode").and_then(Value::as_str) != Some("UPSTREAM_500")
    {
        return Err(format!(
            "expected writeFrozen=false + INVALID_LEDGER + upstreamCode=UPSTREAM_500, got code={code} {res}"
        ));
    }

    // Also verify release_tentative failure when health fails is NOT swallowed
    let tmp2 = AdvTempDir::new("p1-5-release-err")?;
    let paths2 = adv_paths(&tmp2, 15.0)?;
    let msg2 = tmp2.path.join("prompt2.txt");
    write_file_atomic(&msg2, b"Write task 2\n", 0o600).map_err(|e| e.message)?;
    let msg2_str = msg2.to_string_lossy().into_owned();
    struct HealthCorruptingTransport {
        ledger_path: PathBuf,
    }
    impl DotTransport for HealthCorruptingTransport {
        fn kind(&self) -> &str {
            "health-corrupting"
        }
        fn health(&mut self, _timeout_ms: u64) -> Result<Value, TransportError> {
            let _ = fs::write(&self.ledger_path, "{broken-ledger");
            Err(TransportError::channel_blocked(
                "DAEMON_UNAVAILABLE",
                "daemon down",
            ))
        }
        fn chat_send(
            &mut self,
            _snapshot_path: &Path,
            _message_text: &str,
            _key: &str,
            _conversation_id: Option<&str>,
            _timeout_ms: u64,
        ) -> Result<Value, TransportError> {
            Ok(json!({}))
        }
        fn chat_messages(
            &mut self,
            _conversation_id: &str,
            _cursor: Option<&str>,
            _limit: usize,
            _timeout_ms: u64,
        ) -> Result<Value, TransportError> {
            Ok(json!({}))
        }
        fn chat_wait(
            &mut self,
            _conversation_id: &str,
            _after_ts: Option<&str>,
            _timeout_ms: u64,
        ) -> Result<Value, TransportError> {
            Ok(json!({}))
        }
    }
    let mut t2 = HealthCorruptingTransport {
        ledger_path: paths2.ledger_path.clone(),
    };
    let p2 = flags(&[
        "--repo",
        "acme/class-b",
        "--lane",
        "coding",
        "--message-file",
        &msg2_str,
        "--key",
        "k-rel-err",
        "--task-id",
        "t-rel-err",
    ]);
    let (res2, code2) = dispatch_with_transport(&p2, &paths2, &mut t2).map_err(|e| e.message)?;
    if code2 != EXIT_ERROR
        || res2.get("code").and_then(Value::as_str) != Some("INVALID_LEDGER")
        || res2.get("upstreamCode").and_then(Value::as_str) != Some("DOT_CHANNEL_UNAVAILABLE")
    {
        return Err(format!(
            "expected release error INVALID_LEDGER + upstreamCode=DOT_CHANNEL_UNAVAILABLE, got code={code2} {res2}"
        ));
    }
    Ok(())
}
