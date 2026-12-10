//! Direct Unix domain socket NDJSON RPC client for local `code-dot.sock`.
//!
//! Communicates directly with an already-running `code-dot` daemon without ever invoking
//! `dot-dev` CLI or starting/restarting the daemon or Chrome.

use super::transport::{TransportError, classify_upstream_error};
use super::util::now_millis;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::io::{ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::time::{Duration, Instant};

const MAX_FRAME_BYTES: usize = 1024 * 1024;
static RPC_REQ_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_request_id() -> String {
    let seq = RPC_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("t3-relay-{}-{}-{seq}", std::process::id(), now_millis())
}

#[cfg(unix)]
pub fn call_code_dot_socket(
    socket_path: &Path,
    method: &str,
    params: Value,
    timeout_ms: u64,
) -> Result<Value, TransportError> {
    if fs::symlink_metadata(socket_path).is_err() {
        return Err(TransportError::channel_blocked(
            "DAEMON_UNAVAILABLE",
            "Local code-dot socket does not exist",
        ));
    }

    let req_id = next_request_id();
    let frame = format!(
        "{}\n",
        json!({
            "id": req_id,
            "method": method,
            "params": params,
        })
    );
    if frame.len() > MAX_FRAME_BYTES {
        return Err(TransportError {
            code: "RPC_REQUEST_TOO_LARGE".to_owned(),
            message: "RPC request frame exceeds size limit".to_owned(),
            is_channel_blocked: false,
            upstream: None,
        });
    }

    let timeout_clamped = timeout_ms.clamp(100, 120_000);
    let deadline = Instant::now() + Duration::from_millis(timeout_clamped);

    let mut stream = UnixStream::connect(socket_path).map_err(|err| {
        let raw = err.raw_os_error();
        let is_unavailable = matches!(
            err.kind(),
            ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::PermissionDenied
        ) || raw == Some(libc::ENOTSOCK);
        if is_unavailable {
            TransportError::channel_blocked(
                "DAEMON_UNAVAILABLE",
                format!("Local code-dot socket unavailable: {err}"),
            )
        } else {
            TransportError {
                code: "RPC_CLOSED".to_owned(),
                message: format!("Failed to connect to local code-dot socket: {err}"),
                is_channel_blocked: false,
                upstream: None,
            }
        }
    })?;

    let rem_write = deadline.saturating_duration_since(Instant::now());
    if rem_write.is_zero() {
        return Err(TransportError {
            code: "ETIMEDOUT".to_owned(),
            message: format!("Local code-dot socket timed out after {timeout_clamped}ms"),
            is_channel_blocked: false,
            upstream: None,
        });
    }
    let _ = stream.set_write_timeout(Some(rem_write));
    if let Err(err) = stream
        .write_all(frame.as_bytes())
        .and_then(|()| stream.flush())
    {
        if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
            return Err(TransportError {
                code: "ETIMEDOUT".to_owned(),
                message: format!("Local code-dot socket write timed out after {timeout_clamped}ms"),
                is_channel_blocked: false,
                upstream: None,
            });
        }
        return Err(TransportError {
            code: "RPC_CLOSED".to_owned(),
            message: format!("Local code-dot socket write failed: {err}"),
            is_channel_blocked: false,
            upstream: None,
        });
    }

    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let line_bytes = loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(TransportError {
                code: "ETIMEDOUT".to_owned(),
                message: format!("Local code-dot socket timed out after {timeout_clamped}ms"),
                is_channel_blocked: false,
                upstream: None,
            });
        }
        let rem = deadline.saturating_duration_since(now);
        let _ = stream.set_read_timeout(Some(rem.min(Duration::from_millis(200))));
        match stream.read(&mut chunk) {
            Ok(0) => {
                if !buf.is_empty() {
                    break buf;
                }
                return Err(TransportError {
                    code: "RPC_CLOSED".to_owned(),
                    message: "Local code-dot socket closed before response".to_owned(),
                    is_channel_blocked: false,
                    upstream: None,
                });
            }
            Ok(n) => {
                if buf.len().saturating_add(n) > MAX_FRAME_BYTES {
                    return Err(TransportError {
                        code: "RPC_RESPONSE_TOO_LARGE".to_owned(),
                        message: "Local code-dot response exceeds size limit".to_owned(),
                        is_channel_blocked: false,
                        upstream: None,
                    });
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
                    buf.truncate(nl_pos);
                    break buf;
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(TransportError {
                        code: "ETIMEDOUT".to_owned(),
                        message: format!(
                            "Local code-dot socket timed out after {timeout_clamped}ms"
                        ),
                        is_channel_blocked: false,
                        upstream: None,
                    });
                }
                continue;
            }
            Err(err) => {
                return Err(TransportError {
                    code: "RPC_CLOSED".to_owned(),
                    message: format!("Local code-dot socket read error: {err}"),
                    is_channel_blocked: false,
                    upstream: None,
                });
            }
        }
    };

    let line_str = std::str::from_utf8(&line_bytes).map_err(|_| TransportError {
        code: "RPC_PROTOCOL_ERROR".to_owned(),
        message: "Local code-dot response is not valid UTF-8".to_owned(),
        is_channel_blocked: false,
        upstream: None,
    })?;
    let reply: Value = serde_json::from_str(line_str.trim()).map_err(|_| TransportError {
        code: "RPC_PROTOCOL_ERROR".to_owned(),
        message: "Local code-dot response is not valid JSON".to_owned(),
        is_channel_blocked: false,
        upstream: None,
    })?;

    let Some(obj) = reply.as_object() else {
        return Err(TransportError {
            code: "RPC_PROTOCOL_ERROR".to_owned(),
            message: "Local code-dot response must be a JSON object".to_owned(),
            is_channel_blocked: false,
            upstream: None,
        });
    };
    if obj.get("id").and_then(Value::as_str) != Some(req_id.as_str()) {
        return Err(TransportError {
            code: "RPC_PROTOCOL_ERROR".to_owned(),
            message: "Local code-dot response id mismatch".to_owned(),
            is_channel_blocked: false,
            upstream: None,
        });
    }
    if obj.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(obj.get("result").cloned().unwrap_or(Value::Null));
    }
    if obj.get("ok").and_then(Value::as_bool) == Some(false)
        && let Some(err_val) = obj.get("error")
        && let Some(err_obj) = err_val.as_object()
        && let Some(err_code) = err_obj.get("code").and_then(Value::as_str)
    {
        let err_msg = err_obj.get("message").and_then(Value::as_str);
        let info = classify_upstream_error(Some(err_code), err_msg, Some(err_val));
        return Err(TransportError {
            code: info.upstream_code,
            message: info.upstream_reason,
            is_channel_blocked: info.is_channel_blocked,
            upstream: Some(err_val.clone()),
        });
    }
    Err(TransportError {
        code: "RPC_PROTOCOL_ERROR".to_owned(),
        message: "Local code-dot response missing ok result or error structure".to_owned(),
        is_channel_blocked: false,
        upstream: Some(reply),
    })
}

#[cfg(not(unix))]
pub fn call_code_dot_socket(
    _socket_path: &Path,
    _method: &str,
    _params: Value,
    _timeout_ms: u64,
) -> Result<Value, TransportError> {
    let _ = next_request_id();
    Err(TransportError::channel_blocked(
        "DAEMON_UNAVAILABLE",
        "Direct Unix socket transport is unavailable on non-Unix platforms",
    ))
}
