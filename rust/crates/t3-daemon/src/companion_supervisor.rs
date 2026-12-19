use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use t3_core::{T3Error, T3Result};
fn unavailable() -> T3Error {
    T3Error::Other("companiond unavailable".into())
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
        Self {
            socket: run.join("companiond.sock"),
            hub,
            state: Mutex::new(State {
                child: None,
                retry_at: Instant::now(),
                failures: 0,
                closed: false,
            }),
        }
    }
    fn start(&self, s: &mut State, timeout: Duration, userdata: &std::path::Path) -> T3Result<()> {
        if !self.socket.parent().is_some_and(|p| p.is_dir()) {
            return Err(unavailable());
        }
        let mut child = Command::new(std::env::current_exe()?)
            .arg("companiond")
            .arg("--socket")
            .arg(&self.socket)
            .arg("--hub-dir")
            .arg(&self.hub)
            .arg("--userdata-dir")
            .arg(userdata)
            .arg("--watch-pid")
            .arg(std::process::id().to_string())
            .arg("--ready-json")
            .stdout(Stdio::piped())
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let pid = child.id();
        let out = child.stdout.take();
        s.child = Some(child);
        let out = out.ok_or_else(unavailable)?;
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new().spawn(move || {
            let mut line = String::new();
            if BufReader::new(out.take(4096)).read_line(&mut line).is_ok()
                && let Ok(value) = serde_json::from_str::<Value>(&line)
            {
                let _ = tx.send(value);
            }
        })?;
        let msg = rx
            .recv_timeout(timeout.min(Duration::from_secs(3)))
            .map_err(|_| unavailable())?;
        if msg["ok"] != true || msg["pid"] != pid || msg["socket"] != serde_json::json!(self.socket)
        {
            return Err(unavailable());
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
}
