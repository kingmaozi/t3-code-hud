use std::collections::VecDeque;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use t3_core::{T3Error, T3Result};

use super::agy_parse::{output_looks_signed_out, output_shows_model_turn};
use super::types::{AGY_STREAM_MAX_BYTES, AgyCliInvocation, AgyCliOutput, AgyCommandRunner};

/// Production [`AgyCommandRunner`] spawning the verified binary in an isolated
/// Unix process group with closed stdin, allowlist-only environment, concurrent
/// bounded stdout/stderr draining, and immediate `SIGKILL` of the entire process
/// group on live L2 model-turn, L3 signed-out, or overflow detection.
#[derive(Debug, Default, Clone)]
pub struct SystemAgyCommandRunner;

#[cfg(unix)]
fn kill_process_group(child_pid: u32) {
    if let Ok(pgid) = libc::pid_t::try_from(child_pid)
        && pgid > 0
    {
        // SAFETY: `pgid` is a positive PID belonging to the child process we spawned
        // with `setpgid(0, 0)`, and `SIGKILL` is a valid signal number. Sending to
        // `-pgid` terminates the entire process group including any grandchild holding
        // stdout/stderr pipes open.
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
            let _ = libc::kill(pgid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_process_group(_child_pid: u32) {}

struct LiveStreamMonitor {
    child_pid: u32,
    per_stream_cap: usize,
    max_combined: usize,
    total_bytes: AtomicUsize,
    kill_triggered: AtomicBool,
    model_turn: AtomicBool,
    signed_out: AtomicBool,
    overflowed: AtomicBool,
}

impl LiveStreamMonitor {
    fn trigger_kill(&self) {
        self.kill_triggered.store(true, Ordering::Release);
        kill_process_group(self.child_pid);
    }
}

fn tail_window_utf8(buf: &[u8], max_window: usize) -> std::borrow::Cow<'_, str> {
    let start = buf.len().saturating_sub(max_window);
    String::from_utf8_lossy(&buf[start..])
}

fn drain_stream_with_live_guard<R: Read>(
    mut reader: R,
    monitor: Arc<LiveStreamMonitor>,
) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut stream_total = 0usize;

    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                stream_total = stream_total.saturating_add(n);
                let prev_total = monitor.total_bytes.fetch_add(n, Ordering::SeqCst);
                let combined_total = prev_total.saturating_add(n);

                let remaining_cap = monitor.per_stream_cap.saturating_sub(buf.len());
                let to_copy = n.min(remaining_cap);
                if to_copy > 0 {
                    buf.extend_from_slice(&chunk[..to_copy]);
                }

                // Live L2 / L3 check on every incoming chunk (handles both line-delimited
                // output and split JSON fragments without waiting for process exit).
                let window = tail_window_utf8(&buf, 8192);
                let tail_hit_l2 = output_shows_model_turn(&window);
                let chunk_hit_l2 = if !tail_hit_l2 && to_copy < n {
                    let chunk_str = String::from_utf8_lossy(&chunk[..n]);
                    output_shows_model_turn(&chunk_str)
                } else {
                    false
                };
                if tail_hit_l2 || chunk_hit_l2 {
                    monitor.model_turn.store(true, Ordering::Release);
                    monitor.trigger_kill();
                    break;
                }
                let tail_hit_l3 = output_looks_signed_out(&window);
                let chunk_hit_l3 = if !tail_hit_l3 && to_copy < n {
                    let chunk_str = String::from_utf8_lossy(&chunk[..n]);
                    output_looks_signed_out(&chunk_str)
                } else {
                    false
                };
                if tail_hit_l3 || chunk_hit_l3 {
                    monitor.signed_out.store(true, Ordering::Release);
                    monitor.trigger_kill();
                    break;
                }

                if stream_total > monitor.per_stream_cap || combined_total > monitor.max_combined {
                    monitor.overflowed.store(true, Ordering::Release);
                    monitor.trigger_kill();
                    break;
                }

                if monitor.kill_triggered.load(Ordering::Acquire) {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    buf
}

impl AgyCommandRunner for SystemAgyCommandRunner {
    fn run(&self, invocation: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
        let mut cmd = Command::new(&invocation.bin_path);
        cmd.args(&invocation.args)
            .env_clear()
            .envs(&invocation.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(unix)]
        // SAFETY: `libc::setpgid(0, 0)` is POSIX async-signal-safe, accesses no Rust
        // heap or shared memory, and places the child into a dedicated process group
        // whose PGID equals its PID so `kill(-pgid, SIGKILL)` reaps all descendants.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = cmd.spawn()?;
        let child_pid = child.id();
        let per_stream_cap = invocation.max_bytes.min(AGY_STREAM_MAX_BYTES);
        let monitor = Arc::new(LiveStreamMonitor {
            child_pid,
            per_stream_cap,
            max_combined: invocation.max_bytes,
            total_bytes: AtomicUsize::new(0),
            kill_triggered: AtomicBool::new(false),
            model_turn: AtomicBool::new(false),
            signed_out: AtomicBool::new(false),
            overflowed: AtomicBool::new(false),
        });

        let stdout_handle = child.stdout.take().map(|stdout| {
            let mon = Arc::clone(&monitor);
            thread::spawn(move || drain_stream_with_live_guard(stdout, mon))
        });
        let stderr_handle = child.stderr.take().map(|stderr| {
            let mon = Arc::clone(&monitor);
            thread::spawn(move || drain_stream_with_live_guard(stderr, mon))
        });

        let deadline = Instant::now() + invocation.timeout;
        let mut timed_out = false;
        let mut exit_status = None;

        loop {
            if monitor.kill_triggered.load(Ordering::Acquire) {
                kill_process_group(child_pid);
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            match child.try_wait()? {
                Some(status) => {
                    exit_status = Some(status);
                    break;
                }
                None => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        monitor.trigger_kill();
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }

        // Ensure no stray grandchild keeps pipes open before joining reader threads.
        if timed_out || monitor.kill_triggered.load(Ordering::Acquire) {
            kill_process_group(child_pid);
        }

        let stdout_bytes = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr_bytes = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        let overflowed = monitor.overflowed.load(Ordering::Acquire)
            || stdout_bytes.len().saturating_add(stderr_bytes.len()) > invocation.max_bytes;
        let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
        let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
        let model_turn_detected = monitor.model_turn.load(Ordering::Acquire)
            || output_shows_model_turn(&stdout)
            || output_shows_model_turn(&stderr);
        let signed_out_detected = monitor.signed_out.load(Ordering::Acquire)
            || output_looks_signed_out(&stdout)
            || output_looks_signed_out(&stderr);
        let exit_code = if timed_out || monitor.kill_triggered.load(Ordering::Acquire) {
            None
        } else {
            exit_status.and_then(|s| s.code())
        };

        Ok(AgyCliOutput {
            exit_code,
            stdout,
            stderr,
            timed_out,
            overflowed,
            model_turn_detected,
            signed_out_detected,
        })
    }
}

/// In-memory mock [`AgyCommandRunner`] for zero-subprocess unit testing.
#[derive(Debug, Default)]
pub struct MockAgyCommandRunner {
    responses: Mutex<VecDeque<T3Result<AgyCliOutput>>>,
    invocations: Mutex<Vec<AgyCliInvocation>>,
}

impl MockAgyCommandRunner {
    /// Creates an empty mock runner.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues an output to be returned for the next CLI invocation.
    pub fn push_output(&self, out: AgyCliOutput) {
        if let Ok(mut q) = self.responses.lock() {
            q.push_back(Ok(out));
        }
    }

    /// Returns all recorded CLI invocations.
    #[must_use]
    pub fn invocations(&self) -> Vec<AgyCliInvocation> {
        self.invocations
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Returns the total number of spawn attempts recorded.
    #[must_use]
    pub fn spawn_count(&self) -> usize {
        self.invocations.lock().map(|g| g.len()).unwrap_or(0)
    }
}

impl AgyCommandRunner for MockAgyCommandRunner {
    fn run(&self, invocation: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
        if let Ok(mut list) = self.invocations.lock() {
            list.push(invocation.clone());
        }
        let next = self
            .responses
            .lock()
            .map_err(|_| T3Error::Other("MockAgyCommandRunner mutex poisoned".to_owned()))?
            .pop_front();
        match next {
            Some(res) => res,
            None => Err(T3Error::Other(
                "MockAgyCommandRunner has no queued output".to_owned(),
            )),
        }
    }
}
