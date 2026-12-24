use std::collections::VecDeque;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::io::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;

use t3_core::{T3Error, T3Result};

use super::types::{MuseCliInvocation, MuseCliOutput, MuseCommandRunner};

/// Production [`MuseCommandRunner`] spawning `muse usage --json` in an
/// isolated Unix process group with closed stdin, allowlist-only environment,
/// single-threaded non-blocking `poll(2)` bounded stdout/stderr draining, and
/// main-thread-owned process-group cleanup on timeout or output overflow.
/// Unlike the AGY runner there are no L2/L3 content guards: `usage --json`
/// never runs a model turn.
#[derive(Debug, Default, Clone)]
pub struct SystemMuseCommandRunner;

#[cfg(unix)]
fn kill_process_group(child_pid: u32) {
    if let Ok(pgid) = libc::pid_t::try_from(child_pid)
        && pgid > 0
    {
        // SAFETY: `pgid` is the PID/PGID of the still-unreaped child spawned
        // with `setpgid(0, 0)`. Because we never reap `child` before all
        // process-group signals are sent, neither the PID nor the PGID can be
        // recycled by the kernel while `kill` executes.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
            libc::kill(pgid, libc::SIGKILL);
        }
    }
}

#[cfg(unix)]
fn set_nonblocking(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: `fd` is a valid open pipe descriptor owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is valid and `flags | O_NONBLOCK` is a valid `F_SETFL` flag mask.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Drains currently buffered bytes from a non-blocking pipe into `buf`.
///
/// Sets `*stream = None` on EOF or pipe error; returns `true` if cumulative
/// bytes across both streams exceed `max_bytes`.
#[cfg(unix)]
fn drain_nonblocking<R: Read>(
    stream: &mut Option<R>,
    buf: &mut Vec<u8>,
    total_bytes: &mut usize,
    max_bytes: usize,
) -> bool {
    let Some(reader) = stream.as_mut() else {
        return false;
    };
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => {
                *stream = None;
                return false;
            }
            Ok(n) => {
                *total_bytes = total_bytes.saturating_add(n);
                let remaining_cap = max_bytes.saturating_sub(buf.len());
                let to_copy = n.min(remaining_cap);
                if to_copy > 0 {
                    buf.extend_from_slice(&chunk[..to_copy]);
                }
                if *total_bytes > max_bytes {
                    *stream = None;
                    return true;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => return false,
            Err(_) => {
                *stream = None;
                return false;
            }
        }
    }
}

fn kill_and_wait(child: &mut std::process::Child) {
    match child.kill() {
        Ok(()) | Err(_) => {}
    }
    match child.wait() {
        Ok(_) | Err(_) => {}
    }
}

#[cfg(unix)]
fn run_bounded(invocation: &MuseCliInvocation) -> T3Result<MuseCliOutput> {
    let mut cmd = Command::new(&invocation.bin_path);
    cmd.args(&invocation.args)
        .env_clear()
        .envs(&invocation.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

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
    let mut stdout_stream = child.stdout.take();
    let mut stderr_stream = child.stderr.take();
    if let Some(ref s) = stdout_stream
        && let Err(err) = set_nonblocking(s.as_raw_fd())
    {
        drop(stdout_stream);
        drop(stderr_stream);
        kill_process_group(child_pid);
        kill_and_wait(&mut child);
        return Err(err.into());
    }
    if let Some(ref s) = stderr_stream
        && let Err(err) = set_nonblocking(s.as_raw_fd())
    {
        drop(stdout_stream);
        drop(stderr_stream);
        kill_process_group(child_pid);
        kill_and_wait(&mut child);
        return Err(err.into());
    }

    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let mut total_bytes = 0usize;
    let mut overflowed = false;
    let mut timed_out = false;
    let mut exit_status = None;
    let deadline = Instant::now() + invocation.timeout;

    // Single main-thread poll loop owns `child`, both pipe descriptors, and
    // signal targeting:
    // - No background reader threads can leak or block in `join()` if a
    //   detached `setsid()`/`setpgid()` descendant inherits the pipe FDs.
    // - `child.try_wait()` is NEVER called while either pipe is still open:
    //   keeping the leader unreaped (zombie if exited) pins its PID and PGID
    //   in the kernel table until any timeout/overflow `kill(-pgid, SIGKILL)`
    //   completes, eliminating both PID-reuse and PGID-reuse races.
    loop {
        if drain_nonblocking(
            &mut stdout_stream,
            &mut stdout_bytes,
            &mut total_bytes,
            invocation.max_bytes,
        ) || drain_nonblocking(
            &mut stderr_stream,
            &mut stderr_bytes,
            &mut total_bytes,
            invocation.max_bytes,
        ) {
            overflowed = true;
            break;
        }

        if stdout_stream.is_none() && stderr_stream.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    kill_process_group(child_pid);
                    kill_and_wait(&mut child);
                    return Err(err.into());
                }
            }
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            timed_out = true;
            break;
        }

        let wait_ms = i32::try_from(remaining.as_millis().min(20))
            .unwrap_or(20)
            .max(1);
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
        let mut nfds = 0usize;
        if let Some(ref s) = stdout_stream {
            pfds[nfds].fd = s.as_raw_fd();
            nfds += 1;
        }
        if let Some(ref s) = stderr_stream {
            pfds[nfds].fd = s.as_raw_fd();
            nfds += 1;
        }
        if nfds > 0 {
            // SAFETY: `pfds` contains `nfds <= 2` valid open pipe FDs owned by
            // `stdout_stream`/`stderr_stream` for the duration of `poll`.
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds as libc::nfds_t, wait_ms) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::Interrupted {
                    drop(stdout_stream);
                    drop(stderr_stream);
                    kill_process_group(child_pid);
                    kill_and_wait(&mut child);
                    return Err(err.into());
                }
            }
        } else {
            thread::sleep(Duration::from_millis(u64::try_from(wait_ms).unwrap_or(10)));
        }
    }

    if timed_out || overflowed {
        // Close our read ends immediately so any detached descendant sees EPIPE
        // and no file descriptor remains open after return. `child` has not
        // been reaped yet (`exit_status.is_none()`), so `child_pid` and its
        // PGID are still pinned until `kill_and_wait` reaps the leader below.
        drop(stdout_stream);
        drop(stderr_stream);
        kill_process_group(child_pid);
        kill_and_wait(&mut child);
    }

    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    let exit_code = if timed_out || overflowed {
        None
    } else {
        exit_status.and_then(|s| s.code())
    };

    Ok(MuseCliOutput {
        exit_code,
        stdout,
        stderr,
        timed_out,
        overflowed,
    })
}

#[cfg(not(unix))]
fn run_bounded(invocation: &MuseCliInvocation) -> T3Result<MuseCliOutput> {
    let mut cmd = Command::new(&invocation.bin_path);
    cmd.args(&invocation.args)
        .env_clear()
        .envs(&invocation.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + invocation.timeout;
    let mut timed_out = false;
    let mut exit_status = None;
    loop {
        if let Some(status) = child.try_wait()? {
            exit_status = Some(status);
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            kill_and_wait(&mut child);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let cap = invocation.max_bytes.saturating_add(1) as u64;
    if !timed_out {
        if let Some(stdout) = child.stdout.take() {
            let _ = stdout.take(cap).read_to_end(&mut stdout_bytes);
        }
        if let Some(stderr) = child.stderr.take() {
            let _ = stderr.take(cap).read_to_end(&mut stderr_bytes);
        }
    }
    let overflowed = stdout_bytes.len().saturating_add(stderr_bytes.len()) > invocation.max_bytes;
    stdout_bytes.truncate(invocation.max_bytes);
    stderr_bytes.truncate(invocation.max_bytes);
    Ok(MuseCliOutput {
        exit_code: if timed_out || overflowed {
            None
        } else {
            exit_status.and_then(|s| s.code())
        },
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
        overflowed,
    })
}

impl MuseCommandRunner for SystemMuseCommandRunner {
    fn run(&self, invocation: &MuseCliInvocation) -> T3Result<MuseCliOutput> {
        run_bounded(invocation)
    }
}

/// In-memory mock [`MuseCommandRunner`] for zero-subprocess unit testing.
/// Queued responses are returned FIFO and every invocation is recorded.
#[derive(Debug, Default, Clone)]
pub struct MockMuseCommandRunner {
    responses: Arc<Mutex<VecDeque<T3Result<MuseCliOutput>>>>,
    invocations: Arc<Mutex<Vec<MuseCliInvocation>>>,
}

impl MockMuseCommandRunner {
    /// Creates an empty mock runner (no queued output).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues an output to be returned for the next CLI invocation.
    pub fn push_output(&self, out: MuseCliOutput) {
        if let Ok(mut q) = self.responses.lock() {
            q.push_back(Ok(out));
        }
    }

    /// Queues a runner error to be returned for the next CLI invocation.
    pub fn push_error(&self, err: T3Error) {
        if let Ok(mut q) = self.responses.lock() {
            q.push_back(Err(err));
        }
    }

    /// Returns all recorded CLI invocations.
    #[must_use]
    pub fn calls(&self) -> Vec<MuseCliInvocation> {
        self.invocations
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Returns the total number of invocation attempts recorded.
    #[must_use]
    pub fn call_count(&self) -> usize {
        self.invocations.lock().map(|g| g.len()).unwrap_or(0)
    }
}

impl MuseCommandRunner for MockMuseCommandRunner {
    fn run(&self, invocation: &MuseCliInvocation) -> T3Result<MuseCliOutput> {
        if let Ok(mut list) = self.invocations.lock() {
            list.push(invocation.clone());
        }
        let next = self
            .responses
            .lock()
            .map_err(|_| T3Error::Other("MockMuseCommandRunner mutex poisoned".to_owned()))?
            .pop_front();
        match next {
            Some(res) => res,
            None => Err(T3Error::Other(
                "MockMuseCommandRunner has no queued output".to_owned(),
            )),
        }
    }
}
