//! Bounded subprocess execution with parent-enforced wall-clock timeout and output byte caps.
//!
//! Never hangs on stuck children or open pipes: spawns with piped stdout/stderr, drains
//! non-blockingly with `poll` (on Unix), checks wall-clock deadline and byte limits continuously,
//! and guarantees `kill()` + `wait()` reaping on timeout or overflow.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};

pub const DEFAULT_CLI_MAX_BYTES: usize = 10 * 1024 * 1024;
pub const DEFAULT_GIT_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_GIT_MAX_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct BoundedExecOptions {
    pub timeout_ms: u64,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
}

#[derive(Debug)]
pub struct BoundedOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub enum BoundedExecError {
    SpawnFailed(String),
    TimedOut {
        timeout_ms: u64,
    },
    OutputLimitExceeded {
        stream: &'static str,
        limit_bytes: usize,
    },
}

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn set_nonblocking(fd: RawFd) -> Result<(), std::io::Error> {
    // SAFETY: `fcntl(F_GETFL)` queries descriptor flags on a valid owned pipe fd.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fcntl(F_SETFL)` enables `O_NONBLOCK` on the owned pipe fd.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
enum DrainResult {
    Progress,
    Eof,
    LimitExceeded,
}

#[cfg(unix)]
fn drain_nonblocking<R: Read>(reader: &mut R, buf: &mut Vec<u8>, limit: usize) -> DrainResult {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return DrainResult::Eof,
            Ok(n) => {
                if buf.len().saturating_add(n) > limit {
                    let take = limit.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                    return DrainResult::LimitExceeded;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                return DrainResult::Progress;
            }
            Err(_) => return DrainResult::Eof,
        }
    }
}

#[cfg(unix)]
fn poll_fds(stdout_fd: Option<RawFd>, stderr_fd: Option<RawFd>, wait_ms: i32) {
    let mut pfds = [
        libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut count: libc::nfds_t = 0;
    if let Some(fd) = stdout_fd {
        pfds[count as usize].fd = fd;
        count += 1;
    }
    if let Some(fd) = stderr_fd {
        pfds[count as usize].fd = fd;
        count += 1;
    }
    if count == 0 {
        std::thread::sleep(Duration::from_millis(u64::try_from(wait_ms).unwrap_or(5)));
        return;
    }
    // SAFETY: `pfds` is a stack array of length 2 and `count <= 2` holds valid open pipe fds.
    let _ = unsafe { libc::poll(pfds.as_mut_ptr(), count, wait_ms) };
}

#[cfg(unix)]
pub fn run_command_bounded(
    cmd: &mut Command,
    opts: BoundedExecOptions,
) -> Result<BoundedOutput, BoundedExecError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| BoundedExecError::SpawnFailed(e.to_string()))?;

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    if let Some(ref p) = out_pipe
        && let Err(e) = set_nonblocking(p.as_raw_fd())
    {
        kill_and_reap(&mut child);
        return Err(BoundedExecError::SpawnFailed(format!(
            "Failed to configure nonblocking stdout pipe: {e}"
        )));
    }
    if let Some(ref p) = err_pipe
        && let Err(e) = set_nonblocking(p.as_raw_fd())
    {
        kill_and_reap(&mut child);
        return Err(BoundedExecError::SpawnFailed(format!(
            "Failed to configure nonblocking stderr pipe: {e}"
        )));
    }

    let timeout_ms = opts.timeout_ms.max(1);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();

    loop {
        if let Some(ref mut p) = out_pipe {
            match drain_nonblocking(p, &mut stdout_buf, opts.max_stdout_bytes) {
                DrainResult::Progress => {}
                DrainResult::Eof => {
                    out_pipe = None;
                }
                DrainResult::LimitExceeded => {
                    drop(out_pipe);
                    drop(err_pipe);
                    kill_and_reap(&mut child);
                    return Err(BoundedExecError::OutputLimitExceeded {
                        stream: "stdout",
                        limit_bytes: opts.max_stdout_bytes,
                    });
                }
            }
        }
        if let Some(ref mut p) = err_pipe {
            match drain_nonblocking(p, &mut stderr_buf, opts.max_stderr_bytes) {
                DrainResult::Progress => {}
                DrainResult::Eof => {
                    err_pipe = None;
                }
                DrainResult::LimitExceeded => {
                    drop(out_pipe);
                    drop(err_pipe);
                    kill_and_reap(&mut child);
                    return Err(BoundedExecError::OutputLimitExceeded {
                        stream: "stderr",
                        limit_bytes: opts.max_stderr_bytes,
                    });
                }
            }
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                // Final non-blocking drain of any buffered bytes written before exit.
                if let Some(ref mut p) = out_pipe
                    && matches!(
                        drain_nonblocking(p, &mut stdout_buf, opts.max_stdout_bytes),
                        DrainResult::LimitExceeded
                    )
                {
                    return Err(BoundedExecError::OutputLimitExceeded {
                        stream: "stdout",
                        limit_bytes: opts.max_stdout_bytes,
                    });
                }
                if let Some(ref mut p) = err_pipe
                    && matches!(
                        drain_nonblocking(p, &mut stderr_buf, opts.max_stderr_bytes),
                        DrainResult::LimitExceeded
                    )
                {
                    return Err(BoundedExecError::OutputLimitExceeded {
                        stream: "stderr",
                        limit_bytes: opts.max_stderr_bytes,
                    });
                }
                return Ok(BoundedOutput {
                    status,
                    stdout: stdout_buf,
                    stderr: stderr_buf,
                });
            }
            Ok(None) => {}
            Err(e) => {
                drop(out_pipe);
                drop(err_pipe);
                kill_and_reap(&mut child);
                return Err(BoundedExecError::SpawnFailed(format!(
                    "Failed to poll child process: {e}"
                )));
            }
        }

        let now = Instant::now();
        if now >= deadline {
            drop(out_pipe);
            drop(err_pipe);
            kill_and_reap(&mut child);
            return Err(BoundedExecError::TimedOut { timeout_ms });
        }

        let rem_ms = deadline.saturating_duration_since(now).as_millis();
        let wait_ms = i32::try_from(rem_ms.clamp(1, 20)).unwrap_or(20);
        poll_fds(
            out_pipe.as_ref().map(AsRawFd::as_raw_fd),
            err_pipe.as_ref().map(AsRawFd::as_raw_fd),
            wait_ms,
        );
    }
}

#[cfg(not(unix))]
pub fn run_command_bounded(
    cmd: &mut Command,
    opts: BoundedExecOptions,
) -> Result<BoundedOutput, BoundedExecError> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::thread;

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| BoundedExecError::SpawnFailed(e.to_string()))?;

    let exceeded_stdout = Arc::new(AtomicBool::new(false));
    let exceeded_stderr = Arc::new(AtomicBool::new(false));
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();

    let read_capped = |mut pipe: Box<dyn Read + Send>, limit: usize, flag: Arc<AtomicBool>| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if buf.len().saturating_add(n) > limit {
                            let take = limit.saturating_sub(buf.len());
                            buf.extend_from_slice(&chunk[..take]);
                            flag.store(true, Ordering::Release);
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            buf
        })
    };

    let out_handle = out_pipe.map(|p| {
        read_capped(
            Box::new(p),
            opts.max_stdout_bytes,
            Arc::clone(&exceeded_stdout),
        )
    });
    let err_handle = err_pipe.map(|p| {
        read_capped(
            Box::new(p),
            opts.max_stderr_bytes,
            Arc::clone(&exceeded_stderr),
        )
    });

    let timeout_ms = opts.timeout_ms.max(1);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);

    let status = loop {
        if exceeded_stdout.load(Ordering::Acquire) {
            kill_and_reap(&mut child);
            let _ = out_handle.and_then(|h| h.join().ok());
            let _ = err_handle.and_then(|h| h.join().ok());
            return Err(BoundedExecError::OutputLimitExceeded {
                stream: "stdout",
                limit_bytes: opts.max_stdout_bytes,
            });
        }
        if exceeded_stderr.load(Ordering::Acquire) {
            kill_and_reap(&mut child);
            let _ = out_handle.and_then(|h| h.join().ok());
            let _ = err_handle.and_then(|h| h.join().ok());
            return Err(BoundedExecError::OutputLimitExceeded {
                stream: "stderr",
                limit_bytes: opts.max_stderr_bytes,
            });
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {}
            Err(e) => {
                kill_and_reap(&mut child);
                return Err(BoundedExecError::SpawnFailed(e.to_string()));
            }
        }
        if Instant::now() >= deadline {
            kill_and_reap(&mut child);
            let _ = out_handle.and_then(|h| h.join().ok());
            let _ = err_handle.and_then(|h| h.join().ok());
            return Err(BoundedExecError::TimedOut { timeout_ms });
        }
        thread::sleep(Duration::from_millis(10));
    };

    let stdout = out_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(BoundedOutput {
        status,
        stdout,
        stderr,
    })
}
