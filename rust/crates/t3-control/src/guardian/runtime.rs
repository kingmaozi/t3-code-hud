//! Host operations isolated from the handoff state machine.

use super::*;
use crate::{
    NativeProcessEnvInspector, ProcessEnvInspector, TelemetryGuardConfig, TelemetryGuardService,
};
use std::io::{Read, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

pub(super) struct Process {
    pub app: PathBuf,
    pub bin: PathBuf,
    pub pid: i32,
    pub elapsed_sec: Option<u64>,
    pub debug_port: bool,
}

pub(super) struct Node {
    pub bin: PathBuf,
    pub electron: bool,
}

pub(super) trait HandoffRuntime {
    fn now(&self) -> Instant;
    fn sleep(&mut self, duration: Duration);
    fn installed(&self, app: &Path) -> bool;
    fn find_process(&mut self, app: &Path) -> Option<Process>;
    fn alive(&mut self, pid: i32) -> bool;
    fn start_token(&mut self, pid: i32) -> Option<String>;
    fn home_override(&mut self, proc: &Process) -> Result<Option<PathBuf>, ()>;
    fn is_mounted(&mut self, run: &Path, pid: i32) -> bool;
    fn busy(&mut self, directory: &Path) -> bool;
    fn apply_staged(&mut self, hot_reload: bool) -> bool;
    fn node_runtime(&mut self, proc: &Process) -> Option<Node>;
    fn quit(&mut self, app: &Path);
    fn bootstrap(&mut self, node: &Node, app: &Path, plugin: &Path, home: Option<&Path>) -> bool;
    fn notify(&mut self, title: &str, message: &str);
}

pub(super) struct SystemHandoffRuntime<'a> {
    telemetry: TelemetryGuardService<NativeProcessEnvInspector>,
    config: &'a GuardianConfig,
    target: Option<(PathBuf, i32)>,
}

impl<'a> SystemHandoffRuntime<'a> {
    pub(super) fn new(config: &'a GuardianConfig) -> Self {
        Self {
            telemetry: TelemetryGuardService::new(
                TelemetryGuardConfig::with_home_dir(&config.home_dir),
                NativeProcessEnvInspector,
            ),
            config,
            target: None,
        }
    }
}

impl HandoffRuntime for SystemHandoffRuntime<'_> {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn installed(&self, app: &Path) -> bool {
        app.join("Contents/MacOS").is_dir()
    }

    fn find_process(&mut self, app: &Path) -> Option<Process> {
        let bin = fs::read_dir(app.join("Contents/MacOS"))
            .ok()?
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.path().is_file())
            .min_by_key(|e| {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                (!name.replace(' ', "").contains("t3code"), name)
            })?
            .path();
        let out = Command::new("/bin/ps")
            .args(["-axww", "-o", "pid=,etime=,command="])
            .env("LC_ALL", "C")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let proc = parse_process(app, &bin, &String::from_utf8_lossy(&out.stdout))?;
        self.target = Some((proc.app.clone(), proc.pid));
        Some(proc)
    }

    fn alive(&mut self, pid: i32) -> bool {
        pid > 0 && crate::pid_is_alive(pid).unwrap_or(true)
    }

    fn start_token(&mut self, pid: i32) -> Option<String> {
        NativeProcessEnvInspector.process_start_token(pid)
    }

    fn home_override(&mut self, proc: &Process) -> Result<Option<PathBuf>, ()> {
        let env = self
            .telemetry
            .read_process_env(proc.pid, Some(proc.bin.to_str().ok_or(())?))
            .ok_or(())?;
        Ok(env.env.get("T3CODE_HOME").map(PathBuf::from))
    }

    fn is_mounted(&mut self, run: &Path, pid: i32) -> bool {
        self.alive(pid) && check_hud(run, pid).unwrap_or(false)
    }

    fn busy(&mut self, directory: &Path) -> bool {
        has_active_t3_work(&directory.join("statev2.sqlite"))
    }

    fn apply_staged(&mut self, hot_reload: bool) -> bool {
        let Some(mut cmd) = self.config.staged_command(hot_reload) else {
            return false;
        };
        cmd.arg("apply-staged");
        if hot_reload {
            let Some((app, pid)) = &self.target else {
                return false;
            };
            cmd.arg("--hot-reload")
                .env("T3_APP_PATH", app)
                .env("T3_HUD_IDLE_PID", pid.to_string());
        } else if let Some(app) = &self.config.env_app_path {
            cmd.env("T3_APP_PATH", app);
        }
        cmd.status().is_ok_and(|s| s.success())
    }

    fn node_runtime(&mut self, proc: &Process) -> Option<Node> {
        let candidates = std::env::var_os("T3_HUD_NODE_BIN")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .into_iter()
            .chain([
                PathBuf::from("/opt/homebrew/bin/node"),
                PathBuf::from("/usr/local/bin/node"),
                PathBuf::from("node"),
            ]);
        for bin in candidates {
            let node = Node {
                bin,
                electron: false,
            };
            if node.capable() {
                return Some(node);
            }
        }
        if !electron_enabled(&proc.app) {
            return None;
        }
        let node = Node {
            bin: proc.bin.clone(),
            electron: true,
        };
        node.capable().then_some(node)
    }

    fn quit(&mut self, app: &Path) {
        let script = "on run argv\nset targetApp to item 1 of argv\ntell application targetApp to quit\nend run";
        run_bounded(
            Command::new("/usr/bin/osascript")
                .args(["-e", script])
                .arg(app),
            5,
        );
    }

    fn bootstrap(&mut self, node: &Node, app: &Path, plugin: &Path, home: Option<&Path>) -> bool {
        run_bounded(&mut node.bootstrap_command(app, plugin, home), 30)
    }

    fn notify(&mut self, title: &str, message: &str) {
        let script = "on run argv\ndisplay notification (item 2 of argv) with title (item 1 of argv)\nend run";
        run_bounded(
            Command::new("/usr/bin/osascript").args(["-e", script, title, message]),
            3,
        );
    }
}

fn parse_process(app: &Path, bin: &Path, text: &str) -> Option<Process> {
    let prefix = bin.to_str()?;
    text.lines().find_map(|line| {
        let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
        let pid = pid.parse::<i32>().ok().filter(|p| *p > 0)?;
        let (etime, cmd) = rest.trim_start().split_once(char::is_whitespace)?;
        let tail = cmd.trim_start().strip_prefix(prefix)?;
        if (!tail.is_empty() && !tail.starts_with(' ')) || tail.starts_with(" Helper") {
            return None;
        }
        let mut debug_port = false;
        for arg in tail.split_whitespace() {
            let flag = arg.split('=').next()?;
            if matches!(flag, "-e" | "-p" | "--eval" | "--print" | "--type")
                || [".cjs", ".mjs", ".js"].iter().any(|ext| arg.ends_with(ext))
            {
                return None;
            }
            debug_port |= arg.starts_with("--remote-debugging-port=");
        }
        Some(Process {
            app: app.to_owned(),
            bin: bin.to_owned(),
            pid,
            elapsed_sec: parse_etime_seconds(etime),
            debug_port,
        })
    })
}

impl Node {
    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.env_remove("NODE_OPTIONS")
            .env_remove("ELECTRON_RUN_AS_NODE");
        if self.electron {
            cmd.env("ELECTRON_RUN_AS_NODE", "1");
        }
        cmd
    }

    fn capable(&self) -> bool {
        run_bounded(self.command().args(["-e", r#"if (typeof fetch !== "function" || typeof WebSocket !== "function") process.exit(2);"#]), 4)
    }

    fn bootstrap_command(&self, app: &Path, plugin: &Path, home: Option<&Path>) -> Command {
        let mut cmd = self.command();
        cmd.arg(plugin.join("bootstrap.cjs"))
            .env("T3_APP_PATH", app)
            .env("T3_HUD_DIR", plugin)
            .env_remove("T3CODE_HOME");
        if let Some(value) = home {
            cmd.env("T3CODE_HOME", value);
        }
        cmd
    }
}

// Only the child helper is subject to this timeout. Never signal the T3 PID.
fn run_bounded(command: &mut Command, seconds: u64) -> bool {
    let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn electron_enabled(app: &Path) -> bool {
    let base = app.join("Contents/Frameworks/Electron Framework.framework");
    ["Versions/A/Electron Framework", "Electron Framework"]
        .iter()
        .map(|name| base.join(name))
        .find(|p| p.is_file())
        .and_then(|p| fs::File::open(p).ok())
        .is_some_and(run_as_node_enabled)
}

const FUSE: &str = "dL7pKGdnNz796PbbjQWNKmHXBZaB9tsX";

fn run_as_node_enabled(mut file: impl Read) -> bool {
    let Ok(pattern) = regex::bytes::Regex::new(FUSE) else {
        return false;
    };
    let mut buf = vec![0; 256 * 1024];
    let mut kept = 0;
    loop {
        let Ok(n) = file.read(&mut buf[kept..]) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        let len = kept + n;
        if let Some(hit) = pattern.find(&buf[..len]) {
            match &buf[hit.end()..len] {
                [b'1', ..] | [1, 1..=255, b'1', ..] => return true,
                [] | [1] | [1, _] => {}
                _ => return false,
            }
        }
        kept = len.min(FUSE.len() + 2);
        buf.copy_within(len - kept..len, 0);
    }
}

fn rpc_endpoint(raw: &[u8], pid: i32) -> Option<(u16, String)> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Rpc {
        pid: i32,
        url: String,
        admin_token: String,
    }
    let rpc: Rpc = serde_json::from_slice(raw).ok()?;
    let port = rpc.url.strip_prefix("http://127.0.0.1:")?;
    let port = port.strip_suffix('/').unwrap_or(port);
    if pid != rpc.pid
        || !port.bytes().all(|b| b.is_ascii_digit())
        || rpc.admin_token.is_empty()
        || !rpc.admin_token.bytes().all(|b| b.is_ascii_graphic())
    {
        return None;
    }
    Some((
        port.parse::<u16>().ok().filter(|p| *p > 0)?,
        rpc.admin_token,
    ))
}

fn check_hud(run: &Path, pid: i32) -> Option<bool> {
    let guard = SafePathGuard::new(run).ok()?;
    let marker = guard
        .read_regular_limited(Path::new("active.pid"), 64)
        .ok()?;
    if std::str::from_utf8(&marker).ok()?.trim() != pid.to_string() {
        return None;
    }
    let rpc = guard
        .read_regular_limited(Path::new(&format!("rpc-{pid}.json")), 65536)
        .ok()?;
    let (port, token) = rpc_endpoint(&rpc, pid)?;
    // Never inherit curl configuration, follow redirects, use proxies or expose the token in argv.
    let mut child = Command::new("/usr/bin/curl")
        .args([
            "-q",
            "--silent",
            "--noproxy",
            "*",
            "--max-time",
            "0.750",
            "--max-filesize",
            "65536",
            "--include",
            "--header",
            "@-",
        ])
        .arg(format!("http://127.0.0.1:{port}/admin/status"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let written = child
        .stdin
        .take()
        .is_some_and(|mut input| writeln!(input, "X-T3-Hud-Token: {token}").is_ok());
    let out = child.wait_with_output().ok()?;
    Some(written && out.status.success() && mounted_response(&out.stdout, pid))
}

fn mounted_response(raw: &[u8], pid: i32) -> bool {
    let Ok(resp) = crate::parse_curl_include_response(raw, 65536) else {
        return false;
    };
    let Ok(body) = resp.json::<serde_json::Value>() else {
        return false;
    };
    resp.status == 200
        && body["ok"] == true
        && body["pid"] == pid
        && body
            .get("lastInjectError")
            .is_some_and(serde_json::Value::is_null)
        && body["mounted"] == true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn hud_probe_authenticates_against_an_isolated_loopback_fixture() -> T3Result<()> {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::thread;

        let dir = crate::guardian::tests::TempDir::new("hud-probe")?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let rpc = serde_json::json!({"pid": 42, "url": format!("http://127.0.0.1:{port}"), "adminToken": "fixture"});
        fs::write(dir.0.join("rpc-42.json"), rpc.to_string())?;
        fs::write(dir.0.join("active.pid"), "41")?;
        assert_eq!(check_hud(&dir.0, 42), None);
        fs::write(dir.0.join("active.pid"), "42\n")?;
        let server = thread::spawn(move || -> std::io::Result<String> {
            let (mut socket, _) = listener.accept()?;
            socket.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut request = String::new();
            let mut reader = BufReader::new(&socket);
            while !request.ends_with("\r\n\r\n") && reader.read_line(&mut request)? > 0 {}
            socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")?;
            socket.write_all(br#"{"ok":true,"mounted":true,"pid":42,"lastInjectError":null}"#)?;
            Ok(request)
        });
        assert_eq!(check_hud(&dir.0, 42), Some(true));
        let req = server
            .join()
            .map_err(|_| T3Error::Other("fixture server failed".to_owned()))??;
        assert!(req.starts_with("GET /admin/status HTTP/"));
        assert!(req.lines().any(|line| line == "X-T3-Hud-Token: fixture"));
        Ok(())
    }

    #[test]
    fn status_requires_exact_healthy_pid_and_explicit_null_error() {
        let good = r#"{"ok":true,"mounted":true,"pid":42,"lastInjectError":null}"#;
        let check = |status, body: &str| {
            mounted_response(
                format!("HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\n\r\n{body}")
                    .as_bytes(),
                42,
            )
        };
        assert!(check(200, good));
        assert!(!check(201, good));
        assert!(!check(302, good));
        for invalid in [
            good.replace("42", "43"),
            good.replace("null", r#""failed""#),
            good.replace("true", "false"),
            good.replace("lastInjectError", "missing"),
            good.replace("mounted", "missing"),
            good.replace("ok", "missing"),
            "{".to_owned(),
        ] {
            assert!(!check(200, &invalid));
        }
    }

    #[test]
    fn rpc_only_accepts_matching_loopback_root_and_single_line_token() {
        let parse = |url, token, pid| {
            let rpc = serde_json::json!({"url":url,"adminToken":token,"pid":pid});
            rpc_endpoint(rpc.to_string().as_bytes(), 42)
        };
        let url = "http://127.0.0.1:1234";
        assert_eq!(parse(url, "test", 42), Some((1234, "test".to_owned())));
        assert!(parse("http://127.0.0.1:1234/", "test", 42).is_some());
        for bad in [
            "http://localhost:1234",
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:1234/path",
            "http://127.0.0.1:1234@other",
            "http://127.0.0.1:1234#fragment",
            "http://127.0.0.1:1234?query",
            "https://127.0.0.1:1234",
        ] {
            assert!(parse(bad, "test", 42).is_none());
        }
        assert!(parse(url, "test", 41).is_none());
        assert!(parse(url, "", 42).is_none());
        assert!(parse(url, "test\r\nother: bad", 42).is_none());
    }

    #[test]
    fn fuse_accepts_only_verified_enabled_wires_even_across_chunk_edges() {
        for (wire, enabled) in [
            ("10100", true),
            ("01111", false),
            ("\x01\x09100", true),
            ("\x01\x09011", false),
            ("\x01\x00", false),
            ("", false),
            ("x", false),
        ] {
            let mut fw = vec![0; 256 * 1024 - 8];
            fw.extend_from_slice(FUSE.as_bytes());
            fw.extend_from_slice(wire.as_bytes());
            assert_eq!(run_as_node_enabled(fw.as_slice()), enabled);
        }
        assert!(!run_as_node_enabled(&b"no sentinel"[..]));
    }

    #[test]
    fn node_command_sets_and_removes_environment_without_spawning() {
        for electron in [true, false] {
            for home in [Some(Path::new("/custom data")), None] {
                let node = Node {
                    bin: "mock".into(),
                    electron,
                };
                let cmd = node.bootstrap_command(Path::new("/T3.app"), Path::new("/plugin"), home);
                assert_eq!(
                    cmd.get_args().collect::<Vec<_>>(),
                    [OsStr::new("/plugin/bootstrap.cjs")]
                );
                let env = cmd.get_envs().collect::<std::collections::HashMap<_, _>>();
                assert_eq!(env[OsStr::new("NODE_OPTIONS")], None);
                assert_eq!(
                    env[OsStr::new("ELECTRON_RUN_AS_NODE")],
                    electron.then_some(OsStr::new("1"))
                );
                assert_eq!(env[OsStr::new("T3CODE_HOME")], home.map(Path::as_os_str));
                assert_eq!(env[OsStr::new("T3_APP_PATH")], Some(OsStr::new("/T3.app")));
                assert_eq!(env[OsStr::new("T3_HUD_DIR")], Some(OsStr::new("/plugin")));
            }
        }
    }

    #[test]
    fn process_discovery_ignores_electron_helpers_and_script_hosts() {
        let app = Path::new("/T3 Code.app");
        let bin = app.join("Contents/MacOS/T3 Code");
        let text = [
            " --type=renderer",
            " -p 123",
            " --eval=123",
            " helper.js",
            " hud-cdp-host.cjs",
            " Helper",
            " --remote-debugging-port=0",
        ]
        .iter()
        .enumerate()
        .map(|(i, tail)| format!(" {} 00:02 {}{tail}\n", i + 1, bin.display()))
        .collect::<String>();
        let proc = parse_process(app, &bin, &text);
        assert!(proc.is_some_and(|p| p.pid == 7 && p.elapsed_sec == Some(2) && p.debug_port));
    }
}
