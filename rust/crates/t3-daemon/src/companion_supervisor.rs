use serde_json::Value;
use std::{
    fs,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use t3_core::{T3Error, T3Result, sha256_hex};

#[cfg(unix)]
use std::os::unix::{ffi::OsStrExt, fs::DirBuilderExt};

const MAX_DIRECT_SOCKET_PATH_BYTES: usize = 100;
const MAX_UNIX_SOCK_PATH_BYTES: usize = 103;
const MAX_STDERR_SUMMARY_BYTES: usize = 2048;

fn unavailable() -> T3Error {
    T3Error::Other("companiond unavailable".into())
}

fn path_byte_len(p: &Path) -> usize {
    #[cfg(unix)]
    {
        p.as_os_str().as_bytes().len()
    }
    #[cfg(not(unix))]
    {
        p.to_string_lossy().len()
    }
}

fn effective_unix_path_len(p: &Path) -> usize {
    let raw_len = path_byte_len(p);
    #[cfg(target_os = "macos")]
    {
        let bytes = p.as_os_str().as_bytes();
        if bytes.starts_with(b"/tmp/") || bytes.starts_with(b"/var/") {
            return raw_len + b"/private".len();
        }
    }
    raw_len
}

fn canonicalized_unix_path_len(p: &Path) -> usize {
    let max_len = path_byte_len(p).max(effective_unix_path_len(p));
    let mut cur = Some(p);
    while let Some(ancestor) = cur {
        let lookup = if ancestor.as_os_str().is_empty() {
            Path::new(".")
        } else {
            ancestor
        };
        if let Ok(canon_ancestor) = fs::canonicalize(lookup) {
            let resolved = match p.strip_prefix(ancestor) {
                Ok(rel) if !rel.as_os_str().is_empty() => canon_ancestor.join(rel),
                _ => canon_ancestor,
            };
            let resolved_len = path_byte_len(&resolved).max(effective_unix_path_len(&resolved));
            return max_len.max(resolved_len);
        }
        cur = ancestor.parent();
    }
    max_len
}

fn ensure_private_fallback_dir(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "fallback companion socket directory is not a directory",
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)?;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            }
            #[cfg(not(unix))]
            {
                fs::create_dir_all(dir)
            }
        }
        Err(e) => Err(e),
    }
}

fn resolve_supervisor_socket_path_with_temp(run: &Path, temp_base: &Path) -> PathBuf {
    let direct = run.join("companiond.sock");
    if path_byte_len(&direct) <= MAX_DIRECT_SOCKET_PATH_BYTES
        && effective_unix_path_len(&direct) <= MAX_UNIX_SOCK_PATH_BYTES
        && canonicalized_unix_path_len(&direct) <= MAX_UNIX_SOCK_PATH_BYTES
    {
        return direct;
    }

    #[cfg(unix)]
    let digest = sha256_hex(run.as_os_str().as_bytes());
    #[cfg(not(unix))]
    let digest = sha256_hex(run.to_string_lossy().as_bytes());

    let short_dir_name = format!("t3c-{}", &digest[..16]);
    let normalized_temp = fs::canonicalize(temp_base).unwrap_or_else(|_| temp_base.to_path_buf());
    let candidate_dir = normalized_temp.join(&short_dir_name);
    let candidate_sock = candidate_dir.join("companiond.sock");
    if path_byte_len(&candidate_sock) <= MAX_UNIX_SOCK_PATH_BYTES
        && effective_unix_path_len(&candidate_sock) <= MAX_UNIX_SOCK_PATH_BYTES
        && canonicalized_unix_path_len(&candidate_sock) <= MAX_UNIX_SOCK_PATH_BYTES
        && ensure_private_fallback_dir(&candidate_dir).is_ok()
    {
        return candidate_sock;
    }

    let root_tmp_dir = PathBuf::from("/tmp").join(&short_dir_name);
    let _ = ensure_private_fallback_dir(&root_tmp_dir);
    root_tmp_dir.join("companiond.sock")
}

fn read_bounded_stderr_and_drain<R: Read>(
    mut reader: R,
    captured: Arc<Mutex<Vec<u8>>>,
    limit: usize,
) {
    let mut chunk = [0u8; 512];
    let mut kept = 0usize;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if kept < limit {
                    let take = (limit - kept).min(n);
                    if let Ok(mut buf) = captured.lock() {
                        let rem = limit.saturating_sub(buf.len());
                        let actual = take.min(rem);
                        buf.extend_from_slice(&chunk[..actual]);
                    }
                    kept = kept.saturating_add(take);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn looks_like_secret_token(tok: &str) -> bool {
    let trimmed = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | '(' | ')' | '['));
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("sk-")
        || lower.starts_with("ghp_")
        || lower.starts_with("gho_")
        || lower.starts_with("github_pat_")
        || lower.starts_with("xoxb-")
        || lower.starts_with("xoxp-")
        || [
            "token=",
            "api_key=",
            "apikey=",
            "secret=",
            "password=",
            "authorization:",
        ]
        .iter()
        .any(|prefix| lower.contains(prefix))
}

fn sanitize_stderr_summary(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let lossy = String::from_utf8_lossy(raw);
    let cleaned: String = lossy
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut tokens = Vec::new();
    let mut redact_next = false;
    for tok in cleaned.split_whitespace() {
        if redact_next {
            tokens.push("[REDACTED]");
            redact_next = false;
            continue;
        }
        if tok.eq_ignore_ascii_case("bearer") {
            tokens.push(tok);
            redact_next = true;
            continue;
        }
        if looks_like_secret_token(tok) {
            tokens.push("[REDACTED]");
        } else {
            tokens.push(tok);
        }
    }
    let joined = tokens.join(" ");
    let cap = joined.floor_char_boundary(MAX_STDERR_SUMMARY_BYTES.min(joined.len()));
    joined[..cap].to_owned()
}

fn unavailable_with_stderr(reason: &str, captured: &Arc<Mutex<Vec<u8>>>) -> T3Error {
    let summary = captured
        .lock()
        .ok()
        .map(|b| sanitize_stderr_summary(&b))
        .unwrap_or_default();
    if summary.is_empty() {
        T3Error::Other(format!("companiond unavailable ({reason})"))
    } else {
        T3Error::Other(format!("companiond unavailable ({reason}): {summary}"))
    }
}

struct State {
    child: Option<Child>,
    retry_at: Instant,
    failures: u32,
    closed: bool,
}
impl State {
    fn failed(&mut self) {
        self.failures = (self.failures + 1).min(7);
        self.retry_at = Instant::now() + Duration::from_millis(100 << self.failures);
    }
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            // SAFETY: this is our live, unreaped child, not a caller-provided PID.
            unsafe {
                libc::kill(child.id() as i32, libc::SIGTERM);
            }
            let end = Instant::now() + Duration::from_millis(800);
            while Instant::now() < end {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(15));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
pub(crate) struct Supervisor {
    socket: PathBuf,
    hub: PathBuf,
    state: Mutex<State>,
}
impl Supervisor {
    pub(crate) fn new(run: PathBuf, hub: PathBuf) -> Self {
        let socket = resolve_supervisor_socket_path_with_temp(&run, &std::env::temp_dir());
        Self {
            socket,
            hub,
            state: Mutex::new(State {
                child: None,
                retry_at: Instant::now(),
                failures: 0,
                closed: false,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket
    }

    #[cfg(test)]
    pub(crate) fn attach_test_child(&self, child: std::process::Child) -> T3Result<()> {
        let mut s = self.state.lock().map_err(|_| unavailable())?;
        s.child = Some(child);
        s.failures = 0;
        s.closed = false;
        Ok(())
    }

    fn start(&self, s: &mut State, timeout: Duration, userdata: &Path) -> T3Result<()> {
        let exe = std::env::current_exe()?;
        self.start_with_program(
            s,
            timeout,
            userdata,
            &exe,
            &[
                "companiond".into(),
                "--socket".into(),
                self.socket.as_os_str().to_os_string(),
                "--hub-dir".into(),
                self.hub.as_os_str().to_os_string(),
                "--userdata-dir".into(),
                userdata.as_os_str().to_os_string(),
                "--watch-pid".into(),
                std::process::id().to_string().into(),
                "--ready-json".into(),
            ],
        )
    }

    fn start_with_program(
        &self,
        s: &mut State,
        timeout: Duration,
        _userdata: &Path,
        program: &Path,
        args: &[std::ffi::OsString],
    ) -> T3Result<()> {
        if !self.socket.parent().is_some_and(|p| p.is_dir()) {
            return Err(unavailable());
        }
        let mut child = Command::new(program)
            .args(args)
            .stdout(Stdio::piped())
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let pid = child.id();
        let out = child.stdout.take();
        let err_pipe = child.stderr.take();
        s.child = Some(child);

        let stderr_buf = Arc::new(Mutex::new(Vec::with_capacity(256)));
        let stderr_handle = if let Some(err_stream) = err_pipe {
            let captured = Arc::clone(&stderr_buf);
            Some(
                thread::Builder::new()
                    .name("t3-companiond-stderr".into())
                    .spawn(move || {
                        read_bounded_stderr_and_drain(
                            err_stream,
                            captured,
                            MAX_STDERR_SUMMARY_BYTES,
                        );
                    })?,
            )
        } else {
            None
        };

        let out = out.ok_or_else(|| unavailable_with_stderr("missing stdout pipe", &stderr_buf))?;
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("t3-companiond-ready".into())
            .spawn(move || {
                let mut line = String::new();
                if BufReader::new(out.take(4096)).read_line(&mut line).is_ok()
                    && let Ok(value) = serde_json::from_str::<Value>(&line)
                {
                    let _ = tx.send(value);
                }
            })?;

        let wait_stderr_briefly = |h: &Option<thread::JoinHandle<()>>| {
            if let Some(handle) = h {
                let deadline = Instant::now() + Duration::from_millis(60);
                while !handle.is_finished() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        };

        let msg = match rx.recv_timeout(timeout.min(Duration::from_secs(3))) {
            Ok(v) => v,
            Err(_) => {
                wait_stderr_briefly(&stderr_handle);
                let err = unavailable_with_stderr("startup failed or timed out", &stderr_buf);
                eprintln!("t3-hub daemon: {err}");
                return Err(err);
            }
        };
        if msg["ok"] != true || msg["pid"] != pid || msg["socket"] != serde_json::json!(self.socket)
        {
            wait_stderr_briefly(&stderr_handle);
            let err = unavailable_with_stderr("invalid ready payload", &stderr_buf);
            eprintln!("t3-hub daemon: {err}");
            return Err(err);
        }
        Ok(())
    }
    pub(crate) fn request(
        &self,
        action: &str,
        payload: &Value,
        timeout: Duration,
        userdata: &std::path::Path,
    ) -> T3Result<Value> {
        let end = Instant::now() + timeout;
        let pid = {
            let mut s = self.state.lock().map_err(|_| unavailable())?;
            if s.closed || Instant::now() < s.retry_at || Instant::now() >= end {
                return Err(unavailable());
            }
            if let Some(child) = s.child.as_mut()
                && child.try_wait()?.is_some()
            {
                s.child = None;
                s.failed();
                return Err(unavailable());
            }
            if s.child.is_none()
                && let Err(e) = self.start(
                    &mut s,
                    end.saturating_duration_since(Instant::now()),
                    userdata,
                )
            {
                s.stop();
                s.failed();
                return Err(e);
            }
            s.child.as_ref().ok_or_else(unavailable)?.id()
        };
        let result = crate::uds_call(
            &self.socket,
            action,
            payload.clone(),
            end.saturating_duration_since(Instant::now()),
        );
        if let Ok(mut s) = self.state.lock()
            && s.child.as_ref().is_some_and(|child| child.id() == pid)
        {
            if result.is_ok() {
                s.failures = 0;
            } else if s
                .child
                .as_mut()
                .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
            {
                s.child = None;
                s.failed();
            }
        }
        result
    }
    pub(crate) fn stop_active(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.stop();
        }
    }
    pub(crate) fn shutdown(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            state.stop();
        }
    }
}
impl Drop for Supervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_spawn_backoff_and_shutdown() -> std::io::Result<()> {
        let s = Supervisor::new("/nonexistent/m2".into(), "/nonexistent/hub".into());
        assert!(
            s.request(
                "companion:status",
                &serde_json::json!({}),
                Duration::from_millis(50),
                std::path::Path::new("/nonexistent/userdata")
            )
            .is_err()
        );
        assert!(s.state.lock().is_ok_and(|v| v.retry_at > Instant::now()));
        s.shutdown();
        assert!(
            s.request(
                "companion:status",
                &serde_json::json!({}),
                Duration::from_millis(50),
                std::path::Path::new("/nonexistent/userdata")
            )
            .is_err()
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn long_run_dir_falls_back_to_short_private_socket_path() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let short_run = PathBuf::from("/tmp/t3c-short");
        let short_sup = Supervisor::new(short_run.clone(), "/nonexistent/hub".into());
        assert_eq!(short_sup.socket_path(), short_run.join("companiond.sock"));

        let long_run = std::env::temp_dir()
            .join("t3-sup-long-path-segment-alpha-0123456789")
            .join("t3-sup-long-path-segment-beta-0123456789")
            .join("t3-sup-long-path-segment-gamma-0123456789");
        assert!(
            long_run
                .join("companiond.sock")
                .as_os_str()
                .as_bytes()
                .len()
                > MAX_DIRECT_SOCKET_PATH_BYTES
        );
        let sup = Supervisor::new(long_run.clone(), "/nonexistent/hub".into());
        let sock = sup.socket_path().to_path_buf();
        assert!(
            sock.as_os_str().as_bytes().len() <= MAX_UNIX_SOCK_PATH_BYTES,
            "expected fallback <= 103B, got {}B: {}",
            sock.as_os_str().as_bytes().len(),
            sock.display()
        );
        let parent = sock
            .parent()
            .ok_or_else(|| io::Error::other("missing fallback parent"))?;
        let parent_name = parent
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| io::Error::other("invalid fallback dir name"))?;
        assert!(
            parent_name.starts_with("t3c-") && parent_name.len() == 20,
            "unexpected fallback parent dir name: {parent_name}"
        );
        let meta = fs::symlink_metadata(parent)?;
        assert!(meta.is_dir());
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        let _ = fs::remove_dir_all(parent);

        // Extreme temp_base (>100B itself) must still fall back to `/tmp/t3c-<16hex>/companiond.sock` <= 103B.
        let huge_temp = PathBuf::from(format!("/tmp/{}", "t".repeat(120)));
        let fallback2 = resolve_supervisor_socket_path_with_temp(&long_run, &huge_temp);
        assert!(fallback2.as_os_str().as_bytes().len() <= MAX_UNIX_SOCK_PATH_BYTES);
        assert!(
            effective_unix_path_len(&fallback2) <= MAX_UNIX_SOCK_PATH_BYTES,
            "effective canonical len exceeded 103B: {}",
            fallback2.display()
        );
        if let Some(p2) = fallback2.parent() {
            let _ = fs::remove_dir_all(p2);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn stderr_capture_caps_at_2kib_drains_eof_and_includes_failure_reason() -> io::Result<()> {
        let tmp_run = std::env::temp_dir().join(format!("t3c-stderr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_run);
        fs::create_dir_all(&tmp_run)?;

        let sup = Supervisor::new(tmp_run.clone(), tmp_run.join("hub"));
        let mut st = State {
            child: None,
            retry_at: Instant::now(),
            failures: 0,
            closed: false,
        };
        let script = concat!(
            "printf 'ENAMETOOLONG: bind companiond.sock failed token=supersecret123 ' >&2; ",
            "dd if=/dev/zero bs=1024 count=16 2>/dev/null | tr '\\0' 'Z' >&2; ",
            "exit 1"
        );
        let res = sup.start_with_program(
            &mut st,
            Duration::from_secs(2),
            &tmp_run,
            Path::new("/bin/sh"),
            &["-c".into(), script.into()],
        );
        st.stop();
        let _ = fs::remove_dir_all(&tmp_run);

        let err_msg = match res {
            Ok(()) => return Err(io::Error::other("expected failing child to return Err")),
            Err(e) => e.to_string(),
        };
        assert!(
            err_msg.contains("ENAMETOOLONG: bind companiond.sock failed"),
            "missing stderr diagnostic in error: {err_msg}"
        );
        assert!(
            !err_msg.contains("supersecret123"),
            "secret token must be redacted from stderr summary: {err_msg}"
        );
        assert!(
            err_msg.len() <= MAX_STDERR_SUMMARY_BYTES + 128,
            "stderr summary must be bounded, got len {}",
            err_msg.len()
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_tmp_and_var_96_to_100_byte_paths_fallback_before_private_expansion() -> io::Result<()>
    {
        // "companiond.sock" is 15B (+ '/' = 16B). Raw direct lengths 96B and 100B become
        // 104B and 108B (> 103B sun_path limit) once macOS expands /tmp or /var to /private/*.
        for (prefix, filler) in [("/tmp/", 'a'), ("/var/", 'v')] {
            for target_direct_len in [96usize, 100usize] {
                let run_len = target_direct_len - "/companiond.sock".len();
                let pad_len = run_len - prefix.len();
                let run = PathBuf::from(format!("{prefix}{}", filler.to_string().repeat(pad_len)));
                let direct = run.join("companiond.sock");
                assert_eq!(path_byte_len(&direct), target_direct_len);
                assert_eq!(effective_unix_path_len(&direct), target_direct_len + 8);
                assert!(effective_unix_path_len(&direct) > MAX_UNIX_SOCK_PATH_BYTES);
                assert!(canonicalized_unix_path_len(&direct) > MAX_UNIX_SOCK_PATH_BYTES);

                let sock = resolve_supervisor_socket_path_with_temp(&run, &std::env::temp_dir());
                let cleanup_parent = sock.parent().map(Path::to_path_buf);
                let canon_sock_len = canonicalized_unix_path_len(&sock);
                if sock != direct
                    && let Some(p) = cleanup_parent.as_deref()
                {
                    let _ = fs::remove_dir_all(p);
                }
                assert_ne!(
                    sock, direct,
                    "raw {target_direct_len}B path under {prefix} must fall back on macOS"
                );
                assert!(
                    effective_unix_path_len(&sock) <= MAX_UNIX_SOCK_PATH_BYTES
                        && canon_sock_len <= MAX_UNIX_SOCK_PATH_BYTES,
                    "fallback socket exceeded 103B (canon={canon_sock_len}): {}",
                    sock.display()
                );
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn short_symlink_to_overlong_real_dir_falls_back_to_short_socket_path() -> io::Result<()> {
        struct SymlinkCleanup {
            link: PathBuf,
            base: PathBuf,
        }
        impl Drop for SymlinkCleanup {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.link);
                let _ = fs::remove_dir_all(&self.base);
            }
        }

        let pid = std::process::id();
        let base = std::env::temp_dir().join(format!("t3c-sym-base-{pid}"));
        let _ = fs::remove_dir_all(&base);
        let real_long_dir = base.join(format!("real-long-target-{}", "x".repeat(95)));
        fs::create_dir_all(&real_long_dir)?;

        let short_link = PathBuf::from(format!("/tmp/t3l-{pid}"));
        let _ = fs::remove_file(&short_link);
        std::os::unix::fs::symlink(&real_long_dir, &short_link)?;
        let _guard = SymlinkCleanup {
            link: short_link.clone(),
            base,
        };

        for run in [short_link.clone(), short_link.join("nested-uncreated")] {
            let direct = run.join("companiond.sock");
            assert!(path_byte_len(&direct) <= MAX_DIRECT_SOCKET_PATH_BYTES);
            assert!(effective_unix_path_len(&direct) <= MAX_UNIX_SOCK_PATH_BYTES);
            assert!(canonicalized_unix_path_len(&direct) > MAX_UNIX_SOCK_PATH_BYTES);

            let sock = resolve_supervisor_socket_path_with_temp(&run, &std::env::temp_dir());
            let canon_sock_len = canonicalized_unix_path_len(&sock);
            if sock != direct
                && let Some(p) = sock.parent()
            {
                let _ = fs::remove_dir_all(p);
            }
            assert_ne!(
                sock,
                direct,
                "short symlink path {} expanding >103B must fall back",
                direct.display()
            );
            assert!(
                canon_sock_len <= MAX_UNIX_SOCK_PATH_BYTES,
                "fallback canonical socket exceeded 103B ({canon_sock_len}): {}",
                sock.display()
            );
        }
        Ok(())
    }
}
