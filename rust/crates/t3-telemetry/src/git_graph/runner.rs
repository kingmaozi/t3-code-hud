//! Hardened, environment-whitelisted, bounded-output read-only `git` subprocess runner.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Default wall-clock timeout for a single read-only `git` subprocess (`5s`).
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Default maximum stdout bytes buffered from a `git` subprocess (`8 MiB`).
pub const DEFAULT_MAX_GIT_STDOUT_BYTES: usize = 8 * 1024 * 1024;

/// Default maximum stderr bytes buffered from a `git` subprocess (`256 KiB`).
pub const DEFAULT_MAX_GIT_STDERR_BYTES: usize = 256 * 1024;

pub(super) const GIT_ALLOWED_PASSTHROUGH_ENV_VARS: [&str; 6] =
    ["PATH", "HOME", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR"];

pub(crate) fn verify_git_repo(repo_path: &Path) -> Result<PathBuf, String> {
    verify_with_options(repo_path, false, None)
}

pub(super) fn verify_with_options(
    repo_path: &Path,
    already_verified: bool,
    deadline: Option<Instant>,
) -> Result<PathBuf, String> {
    check_deadline(deadline)?;
    let meta = fs::metadata(repo_path).map_err(|_| "当前会话未关联本地 Git 仓库目录".to_owned())?;
    if !meta.is_dir() {
        return Err("当前会话未关联本地 Git 仓库目录".to_owned());
    }
    let canonical =
        fs::canonicalize(repo_path).map_err(|_| "当前会话未关联本地 Git 仓库目录".to_owned())?;
    if already_verified {
        return Ok(canonical);
    }
    let inside = run_git_with_deadline(
        &canonical,
        &["rev-parse", "--is-inside-work-tree"],
        deadline,
    )
    .map_err(|err| {
        if err.starts_with("git timed out") {
            err
        } else {
            "当前项目目录尚未初始化 Git 仓库".to_owned()
        }
    })?;
    if inside.trim() != "true" {
        return Err("当前项目目录尚未初始化 Git 仓库".to_owned());
    }
    Ok(canonical)
}

pub(super) fn build_git_command(repo_dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear();
    for var in GIT_ALLOWED_PASSTHROUGH_ENV_VARS {
        if let Some(val) = std::env::var_os(var) {
            cmd.env(var, val);
        }
    }
    cmd.arg("--no-optional-locks")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("diff.external=")
        .arg("-c")
        .arg("core.textconv=false")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .current_dir(repo_dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");

    if let Some((&subcmd, rest)) = args.split_first() {
        cmd.arg(subcmd);
        if matches!(subcmd, "diff" | "log" | "show") {
            cmd.arg("--no-ext-diff").arg("--no-textconv");
        }
        cmd.args(rest);
    }

    cmd
}

/// Executes a hardened, read-only `git` subprocess in `repo_dir` with strict timeout and
/// stdout/stderr byte limits.
///
/// Clears the inherited environment (`env_clear()`), passes through only the minimal
/// whitelist (`PATH`, `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TMPDIR`), pins
/// `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0`, `GIT_CONFIG_NOSYSTEM=1`, and
/// `GIT_CONFIG_GLOBAL=/dev/null`, forces `--no-optional-locks`, disables `core.fsmonitor`,
/// `diff.external`, `core.textconv`, and `core.hooksPath`, passes `--no-ext-diff` /
/// `--no-textconv` for `diff`/`log`/`show`, closes stdin, and kills + reaps the child
/// process immediately on timeout or output-limit overflow.
pub fn run_git_bounded(
    repo_dir: &Path,
    args: &[&str],
    timeout: Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
) -> Result<String, String> {
    let cmd = build_git_command(repo_dir, args);
    run_command_bounded(cmd, timeout, max_stdout_bytes, max_stderr_bytes)
}

pub(crate) fn run_git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    run_git_with_deadline(cwd, args, None)
}

#[cfg(test)]
thread_local! {
    pub(super) static COMMANDS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn check_deadline(deadline: Option<Instant>) -> Result<(), String> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err("git timed out: deadline exceeded".to_owned());
    }
    Ok(())
}

pub(crate) fn run_git_with_deadline(
    cwd: &Path,
    args: &[&str],
    deadline: Option<Instant>,
) -> Result<String, String> {
    check_deadline(deadline)?;
    let cmd = build_git_command(cwd, args);
    let timeout = deadline.map_or(DEFAULT_GIT_TIMEOUT, |end| {
        end.saturating_duration_since(Instant::now())
            .min(DEFAULT_GIT_TIMEOUT)
    });
    #[cfg(test)]
    COMMANDS.with_borrow_mut(|commands| commands.push(args.join(" ")));
    let result = run_command_bounded(
        cmd,
        timeout,
        DEFAULT_MAX_GIT_STDOUT_BYTES,
        DEFAULT_MAX_GIT_STDERR_BYTES,
    );
    check_deadline(deadline)?;
    result
}

pub(super) fn run_command_bounded(
    mut cmd: Command,
    timeout: Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
) -> Result<String, String> {
    let started = Instant::now();
    if timeout.is_zero() {
        return Err("git timed out before spawn".to_owned());
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("git execution failed: {err}"))?;

    let Some(stdout_pipe) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("git execution failed: missing stdout pipe".to_owned());
    };
    let Some(stderr_pipe) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("git execution failed: missing stderr pipe".to_owned());
    };

    let stdout_exceeded = Arc::new(AtomicBool::new(false));
    let stderr_exceeded = Arc::new(AtomicBool::new(false));

    let stdout_flag = Arc::clone(&stdout_exceeded);
    let stdout_handle =
        thread::spawn(move || read_pipe_bounded(stdout_pipe, max_stdout_bytes, stdout_flag));

    let stderr_flag = Arc::clone(&stderr_exceeded);
    let stderr_handle =
        thread::spawn(move || read_pipe_bounded(stderr_pipe, max_stderr_bytes, stderr_flag));

    let status = loop {
        if stdout_exceeded.load(Ordering::Acquire) {
            reap_and_join(&mut child, stdout_handle, stderr_handle);
            return Err(format!(
                "git stdout exceeded limit of {max_stdout_bytes} bytes"
            ));
        }
        if stderr_exceeded.load(Ordering::Acquire) {
            reap_and_join(&mut child, stdout_handle, stderr_handle);
            return Err(format!(
                "git stderr exceeded limit of {max_stderr_bytes} bytes"
            ));
        }

        match child.try_wait() {
            Ok(Some(exit_status)) => break exit_status,
            Ok(None) => {
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    reap_and_join(&mut child, stdout_handle, stderr_handle);
                    return Err(format!("git timed out after {} ms", timeout.as_millis()));
                }
                let remain = timeout.saturating_sub(elapsed);
                thread::sleep(remain.min(Duration::from_millis(5)));
            }
            Err(err) => {
                reap_and_join(&mut child, stdout_handle, stderr_handle);
                return Err(format!("git wait failed: {err}"));
            }
        }
    };

    let stdout_bytes = match stdout_handle.join() {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(msg)) => {
            let _ = stderr_handle.join();
            return Err(format!("git stdout error: {msg}"));
        }
        Err(_) => {
            let _ = stderr_handle.join();
            return Err("git stdout reader thread panicked".to_owned());
        }
    };
    let stderr_bytes = match stderr_handle.join() {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(msg)) => return Err(format!("git stderr error: {msg}")),
        Err(_) => return Err("git stderr reader thread panicked".to_owned()),
    };

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();
        if stderr.is_empty() {
            return Err(format!("git exited with status {status}"));
        }
        return Err(stderr);
    }

    Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
}

fn reap_and_join(
    child: &mut std::process::Child,
    stdout_handle: thread::JoinHandle<Result<Vec<u8>, String>>,
    stderr_handle: thread::JoinHandle<Result<Vec<u8>, String>>,
) {
    let _ = child.kill();
    let _ = child.wait();
    let _ = stdout_handle.join();
    let _ = stderr_handle.join();
}

fn read_pipe_bounded(
    mut pipe: impl Read,
    max_bytes: usize,
    exceeded: Arc<AtomicBool>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut chunk = [0_u8; 8_192];
    loop {
        let n = match pipe.read(&mut chunk) {
            Ok(0) => return Ok(out),
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(format!("pipe read failed: {err}")),
        };
        if out.len().saturating_add(n) > max_bytes {
            exceeded.store(true, Ordering::Release);
            return Err(format!("output exceeded limit of {max_bytes} bytes"));
        }
        out.extend_from_slice(&chunk[..n]);
    }
}
