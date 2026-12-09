//! Read-only external quota readers:
//! - Antigravity (AGY) manual-only CLI reader with 4-layer safety guardrails
//! - Devin quota reader (`toml_edit` lossless `credentials.toml` + [`HttpTransport`])
//! - OpenCode Go quota reader (`auth.json` + [`HttpTransport`])
//! - Unified `read_external_quotas` aggregator aligned with `quota:external`

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use t3_core::{SafePathGuard, T3Error, T3Result, sha256_hex};
use toml_edit::DocumentMut;

use crate::http_transport::{HttpRequest, HttpTransport, ParsedUrl};

/// Signals that this reader strictly enforces the manual-only AGY probe gate.
pub const SUPPORTS_MANUAL_PROBE_GATE: bool = true;
/// Minimum official AGY CLI version required for `/usage`.
pub const MIN_USAGE_CLI_VERSION: &str = "1.1.11";
/// Success cooldown / TTL for AGY manual probes (600s).
pub const AGY_CACHE_TTL_MS: u64 = 600_000;
/// Error backoff for AGY probes (300s).
pub const AGY_ERROR_BACKOFF_MS: u64 = 300_000;
/// Signed-out backoff for AGY probes (600s).
pub const AGY_SIGNED_OUT_BACKOFF_MS: u64 = 600_000;
/// Persisted AGY quota state filename under `<plugin_dir>/run/`.
pub const AGY_STATE_FILE: &str = "agy-quota-state.json";
/// Persisted AGY model-turn latch filename under `<plugin_dir>/run/`.
pub const AGY_LATCH_FILE: &str = "agy-quota-latch.json";
/// Cross-process directory lock aligned with `src/hub-agy-quota.cjs:1001` (`run/agy-quota.lock`).
pub const AGY_LOCK_FILE: &str = "agy-quota.lock";

/// Default Devin API server URL when omitted from `credentials.toml`.
pub const DEVIN_DEFAULT_SERVER_URL: &str = "https://server.codeium.com";
/// Default Devin cache TTL (120s).
pub const DEVIN_CACHE_TTL_MS: u64 = 120_000;
/// Default Devin error backoff (300s).
pub const DEVIN_ERROR_BACKOFF_MS: u64 = 300_000;

/// Default OpenCode Go usage endpoint.
pub const OPENCODE_GO_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
/// Default OpenCode Go cache TTL (120s).
pub const OPENCODE_GO_CACHE_TTL_MS: u64 = 120_000;
/// Default OpenCode Go error backoff (300s).
pub const OPENCODE_GO_ERROR_BACKOFF_MS: u64 = 300_000;

const MAX_OUTPUT_BYTES: usize = 512 * 1024;
const AGY_STREAM_MAX_BYTES: usize = 256 * 1024;
const MAX_VERSION_OUTPUT_BYTES: usize = 64 * 1024;
const MIN_VALID_RESET_MS: i64 = 946_684_800_000; // 2000-01-01T00:00:00Z
const MAX_VALID_RESET_MS: i64 = 8_640_000_000_000_000;

const POSIX_ENV_ALLOWLIST: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "TERM",
];

// ---------------------------------------------------------------------------
// Shared quota wire types
// ---------------------------------------------------------------------------

/// Single quota window (5-hour, daily, weekly, monthly, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// Stable window identifier (e.g. `devin-weekly`, `opencode-go-5h`).
    pub id: String,
    /// Kind (`session`, `weekly`, `daily`, `monthly`, `5h`, `other`).
    pub kind: String,
    /// Display label.
    pub label: String,
    /// Used quota percentage (`0.0..=100.0`, rounded to 0.1).
    pub used_percent: f64,
    /// Window duration in minutes when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u64>,
    /// ISO-8601 UTC reset timestamp when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// Usage limits payload attached to a [`QuotaProvider`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimits {
    /// Optional source tag (e.g. `opencode-go-api`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Optional ISO-8601 UTC check timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    /// Ordered quota windows.
    pub windows: Vec<QuotaWindow>,
}

/// Normalized external quota provider entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaProvider {
    /// Provider instance ID (e.g. `antigravity`, `acpRegistry_devin`, `opencode-go`).
    pub instance_id: String,
    /// Driver identifier (`antigravity`, `devin`, `opencode`).
    pub driver: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Optional subscription plan name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
    /// Parsed usage limits and windows.
    pub usage_limits: UsageLimits,
}

// ---------------------------------------------------------------------------
// AGY manual-only 4-layer guardrail reader
// ---------------------------------------------------------------------------

/// Command invocation specification passed to [`AgyCommandRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyCliInvocation {
    /// Verified T3-managed AGY executable path.
    pub bin_path: PathBuf,
    /// Exact CLI arguments (`["--version"]` or `["-p", "/usage", ...]`).
    pub args: Vec<String>,
    /// Minimal allowlist non-interactive environment (L4).
    pub env: BTreeMap<String, String>,
    /// Execution timeout.
    pub timeout: Duration,
    /// Maximum combined output bytes.
    pub max_bytes: usize,
    /// Must always be `true` (L4 closed stdin).
    pub stdin_closed: bool,
}

/// Captured result of running an AGY CLI command.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgyCliOutput {
    /// Process exit code if terminated normally.
    pub exit_code: Option<i32>,
    /// Captured stdout text.
    pub stdout: String,
    /// Captured stderr text.
    pub stderr: String,
    /// Whether the process timed out and was killed.
    pub timed_out: bool,
    /// Whether output exceeded `max_bytes`.
    pub overflowed: bool,
    /// Whether L2 model-turn signal triggered an immediate kill.
    pub model_turn_detected: bool,
    /// Whether L3 signed-out signal triggered an immediate kill.
    pub signed_out_detected: bool,
}

/// Injectable command runner trait for AGY CLI probes.
///
/// Unit tests inject [`MockAgyCommandRunner`] and NEVER spawn a real AGY CLI binary.
pub trait AgyCommandRunner: Send + Sync {
    /// Runs a single bounded AGY CLI invocation under L4 environment isolation.
    fn run(&self, invocation: &AgyCliInvocation) -> T3Result<AgyCliOutput>;
}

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

/// Options for [`AgyQuotaReader::read_agy_quotas`].
///
/// Defaults strictly to `allow_probe = false` (fail-closed cache-only read).
#[derive(Debug, Clone, Copy, Default)]
pub struct AgyProbeOptions {
    /// Must be explicitly `true` (manual user action) to permit spawning AGY CLI.
    pub allow_probe: bool,
}

/// Response returned by [`AgyQuotaReader::read_agy_quotas`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyQuotaResponse {
    /// Always `true`.
    pub ok: bool,
    /// Whether at least one AGY provider has cached/probed usage limits.
    pub available: bool,
    /// Whether the result came from cache without spawning a probe.
    pub cached: bool,
    /// Always `true`: AGY probes are manual-only.
    pub manual_only: bool,
    /// Whether at least one unlatched AGY candidate exists.
    pub can_probe: bool,
    /// Whether all configured AGY binaries are latched off due to L2 model-turn detection.
    pub latched: bool,
    /// Earliest persisted cooldown deadline (epoch ms) when all candidates are cooling down.
    pub cooldown_until: Option<u64>,
    /// Optional reason when disabled (`disabled_by_config`, `config_unsafe`, `config_invalid`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Normalized AGY quota providers.
    pub providers: Vec<QuotaProvider>,
}

/// Parsed semver triple with optional prerelease tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Semver {
    /// Major version.
    pub major: u64,
    /// Minor version.
    pub minor: u64,
    /// Patch version.
    pub patch: u64,
    /// Prerelease identifiers.
    pub prerelease: Vec<String>,
    /// Canonical string representation.
    pub raw: String,
}

/// Parses a semantic version string (`v?X.Y.Z[-pre][+build]`).
#[must_use]
pub fn parse_semver(input: &str) -> Option<Semver> {
    static SEMVER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = SEMVER_RE
        .get_or_init(|| {
            Regex::new(r"^v?(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$").ok()
        })
        .as_ref()?;
    let caps = re.captures(input.trim())?;
    let major = caps.get(1)?.as_str().parse::<u64>().ok()?;
    let minor = caps.get(2)?.as_str().parse::<u64>().ok()?;
    let patch = caps.get(3)?.as_str().parse::<u64>().ok()?;
    let pre_str = caps.get(4).map(|m| m.as_str());
    let prerelease = pre_str
        .map(|s| s.split('.').map(ToOwned::to_owned).collect())
        .unwrap_or_default();
    let raw = match pre_str {
        Some(p) => format!("{major}.{minor}.{patch}-{p}"),
        None => format!("{major}.{minor}.{patch}"),
    };
    Some(Semver {
        major,
        minor,
        patch,
        prerelease,
        raw,
    })
}

/// Parses strict single-line `<bin> --version` output matching L1 gate rules.
#[must_use]
pub fn parse_strict_cli_version_output(text: &str) -> Option<Semver> {
    static CLI_VER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static BARE_VER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() != 1 {
        return None;
    }
    let line = lines[0];
    let cli_re = CLI_VER_RE
        .get_or_init(|| {
            Regex::new(
                r"(?i)^(?:antigravity|agy)(?:\s+cli)?\s+v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?:\+[0-9A-Za-z.-]+)?$",
            )
            .ok()
        })
        .as_ref()?;
    if let Some(caps) = cli_re.captures(line) {
        return parse_semver(caps.get(1)?.as_str());
    }
    let bare_re = BARE_VER_RE
        .get_or_init(|| {
            Regex::new(r"^v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?:\+[0-9A-Za-z.-]+)?$").ok()
        })
        .as_ref()?;
    let caps = bare_re.captures(line)?;
    parse_semver(caps.get(1)?.as_str())
}

/// Compares two semver strings (`Some(Ordering)` when both are valid).
#[must_use]
pub fn compare_semver(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    let pa = parse_semver(a)?;
    let pb = parse_semver(b)?;
    let core = (pa.major, pa.minor, pa.patch).cmp(&(pb.major, pb.minor, pb.patch));
    if core != Ordering::Equal {
        return Some(core);
    }
    match (pa.prerelease.is_empty(), pb.prerelease.is_empty()) {
        (true, true) => Some(Ordering::Equal),
        (true, false) => Some(Ordering::Greater),
        (false, true) => Some(Ordering::Less),
        (false, false) => {
            let max_len = pa.prerelease.len().max(pb.prerelease.len());
            for i in 0..max_len {
                match (pa.prerelease.get(i), pb.prerelease.get(i)) {
                    (None, Some(_)) => return Some(Ordering::Less),
                    (Some(_), None) => return Some(Ordering::Greater),
                    (Some(ai), Some(bi)) if ai != bi => {
                        match (ai.parse::<u64>(), bi.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => return Some(na.cmp(&nb)),
                            (Ok(_), Err(_)) => return Some(Ordering::Less),
                            (Err(_), Ok(_)) => return Some(Ordering::Greater),
                            (Err(_), Err(_)) => return Some(ai.cmp(bi)),
                        }
                    }
                    _ => {}
                }
            }
            Some(Ordering::Equal)
        }
    }
}

/// Parses JSON objects line-by-line or as a single document from CLI output.
fn parse_json_objects(text: &str) -> Vec<Value> {
    let mut objects = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if (line.starts_with('{') || line.starts_with('['))
            && let Ok(val) = serde_json::from_str::<Value>(line)
            && (val.is_object() || val.is_array())
        {
            objects.push(val);
        }
    }
    if objects.is_empty() {
        let trimmed = text.trim();
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && (val.is_object() || val.is_array())
        {
            objects.push(val);
        }
    }
    objects
}

fn node_indicates_model_turn(node: &Value) -> bool {
    let Some(obj) = node.as_object() else {
        return false;
    };
    if let Some(turns) = obj.get("num_turns").and_then(Value::as_f64)
        && turns > 0.0
    {
        return true;
    }
    if let Some(cid) = obj.get("conversation_id").and_then(Value::as_str)
        && !cid.trim().is_empty()
    {
        return true;
    }
    false
}

/// L2 guardrail: detects whether CLI output shows any model turn (`num_turns > 0`
/// or non-empty `conversation_id`) — including partial/unclosed JSON streams.
#[must_use]
pub fn output_shows_model_turn(text: &str) -> bool {
    static NUM_TURNS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CONV_ID_RE: OnceLock<Option<Regex>> = OnceLock::new();
    if text.trim().is_empty() {
        return false;
    }
    for obj in parse_json_objects(text) {
        if node_indicates_model_turn(&obj) {
            return true;
        }
        if let Some(stats) = obj.get("stats")
            && node_indicates_model_turn(stats)
        {
            return true;
        }
        if let Some(res) = obj.get("result")
            && node_indicates_model_turn(res)
        {
            return true;
        }
    }
    if let Some(re) = NUM_TURNS_RE
        .get_or_init(|| Regex::new(r#""num_turns"\s*:\s*(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)"#).ok())
        .as_ref()
    {
        for caps in re.captures_iter(text) {
            if let Some(raw) = caps.get(1)
                && let Ok(n) = raw.as_str().parse::<f64>()
                && n > 0.0
            {
                return true;
            }
        }
    }
    if let Some(re) = CONV_ID_RE
        .get_or_init(|| Regex::new(r#""conversation_id"\s*:\s*("(?:[^"\\]|\\.)*")"#).ok())
        .as_ref()
    {
        for caps in re.captures_iter(text) {
            if let Some(raw) = caps.get(1)
                && let Ok(s) = serde_json::from_str::<String>(raw.as_str())
                && !s.trim().is_empty()
            {
                return true;
            }
        }
    }
    false
}

/// L3 guardrail: detects interactive sign-in / unauthenticated output.
#[must_use]
pub fn output_looks_signed_out(text: &str) -> bool {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    if text.trim().is_empty() {
        return false;
    }
    let pats = PATTERNS.get_or_init(|| {
        [
            r"(?i)authentication\s+required\.\s*please\s+visit\s+the\s+url",
            r"(?i)\bauthentication\s+required\b",
            r"(?i)\bnot\s+logged\s+in\b",
            r"(?i)\bnot\s+signed\s+in\b",
            r"(?i)\bunauthenticated\b",
            r"(?i)\brun\s+(?:agy|antigravity)\s+login\b",
            r"(?i)\bno\s+credentials\b",
            r#"(?i)AGY_ERROR[^\r\n]*(?:status\s*[=:]\s*["']?UNAUTHENTICATED["']?|error_code\s*[=:]\s*["']?401["']?)"#,
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    });
    if pats.iter().any(|re| re.is_match(text)) {
        return true;
    }
    for obj in parse_json_objects(text) {
        let status = obj
            .get("status")
            .or_else(|| obj.get("error").and_then(|e| e.get("status")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        if status == "UNAUTHENTICATED" {
            return true;
        }
        let err_code = obj
            .get("error_code")
            .or_else(|| obj.get("errorCode"))
            .or_else(|| obj.get("error").and_then(|e| e.get("error_code")))
            .or_else(|| obj.get("error").and_then(|e| e.get("code")))
            .and_then(Value::as_i64);
        if err_code == Some(401) {
            let is_agy_err = obj.get("type").and_then(Value::as_str) == Some("AGY_ERROR")
                || obj.get("error").and_then(Value::as_str) == Some("AGY_ERROR")
                || status == "ERROR"
                || status == "FAILED"
                || text.contains("AGY_ERROR");
            if is_agy_err {
                return true;
            }
        }
    }
    false
}

/// L4 guardrail: builds a minimal allowlist non-interactive environment for AGY CLI.
pub fn build_usage_cli_env(
    base_env: &BTreeMap<String, String>,
    profile_dir: &Path,
    user_data_anchor: &Path,
) -> T3Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (k, v) in base_env {
        let upper = k.to_ascii_uppercase();
        if POSIX_ENV_ALLOWLIST.contains(&upper.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }

    let guard = SafePathGuard::new(user_data_anchor)?;
    let verified_profile = guard.assert_no_symlink_segments(profile_dir, false)?;
    let meta = fs::symlink_metadata(&verified_profile)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(T3Error::SymlinkEscape {
            path: verified_profile,
        });
    }

    out.insert(
        "GEMINI_HOME".to_owned(),
        verified_profile.to_string_lossy().into_owned(),
    );
    out.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "true".to_owned());
    out.insert("NO_BROWSER".to_owned(), "1".to_owned());
    out.insert("BROWSER".to_owned(), "/usr/bin/false".to_owned());
    Ok(out)
}

/// Parses AGY CLI `/usage --output-format json` stdout into sorted [`QuotaWindow`]s.
#[must_use]
pub fn parse_agy_cli_usage_windows(stdout: &str, requested_at_ms: u64) -> Vec<QuotaWindow> {
    let objects = parse_json_objects(stdout);
    let Some(usage_obj) = objects.iter().find(|obj| {
        obj.get("status").and_then(Value::as_str) == Some("SUCCESS")
            && obj
                .get("command")
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str)
                == Some("usage")
            && obj
                .get("command")
                .and_then(|c| c.get("data"))
                .and_then(|d| d.get("groups"))
                .is_some_and(Value::is_array)
    }) else {
        return Vec::new();
    };

    let Some(groups) = usage_obj
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut windows = Vec::new();
    for group in groups {
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let raw_group_id = group.get("id").and_then(Value::as_str).unwrap_or("").trim();
        let raw_group_name = group
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let group_id_low = raw_group_id.to_ascii_lowercase();

        for bucket in buckets {
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(raw_rem) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            if !raw_rem.is_finite() {
                continue;
            }
            let clamped = raw_rem.clamp(0.0, 1.0);
            let used_percent = ((1.0 - clamped) * 1000.0).round() / 10.0;

            let raw_bucket_id = bucket
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let win_type = bucket
                .get("window")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let id = if !raw_bucket_id.is_empty() {
                raw_bucket_id.to_owned()
            } else if !raw_group_id.is_empty() && !win_type.is_empty() {
                format!("{raw_group_id}-{win_type}")
            } else if !raw_group_id.is_empty() {
                raw_group_id.to_owned()
            } else if !win_type.is_empty() {
                win_type.clone()
            } else {
                bucket
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("quota")
                    .to_owned()
            };
            let id_low = id.to_ascii_lowercase();

            let (kind, window_duration_mins, window_label) = if win_type == "5h" {
                ("session".to_owned(), Some(300u64), "5-hour".to_owned())
            } else if win_type == "weekly" {
                ("weekly".to_owned(), Some(10080u64), "Weekly".to_owned())
            } else {
                let fallback = bucket
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Quota")
                    .to_owned();
                ("other".to_owned(), None, fallback)
            };

            let family = if id_low.starts_with("gemini-argon-") || group_id_low == "gemini-argon" {
                if raw_group_name.is_empty() {
                    "Gemini Argon"
                } else {
                    raw_group_name
                }
            } else if id_low.starts_with("gemini-carbon-") || group_id_low == "gemini-carbon" {
                if raw_group_name.is_empty() {
                    "Gemini Carbon"
                } else {
                    raw_group_name
                }
            } else if id_low.starts_with("gemini-") || group_id_low == "gemini" {
                "Gemini"
            } else if id_low.starts_with("3p-") || group_id_low == "3p" {
                "Claude & GPT (shared)"
            } else if !raw_group_name.is_empty() {
                raw_group_name
            } else {
                &id
            };

            let label = format!("{family} · {window_label}");
            let has_description = bucket.get("description").is_some_and(|v| !v.is_null());
            let resets_at = normalize_agy_reset_time(
                bucket.get("reset_time"),
                clamped,
                has_description,
                window_duration_mins,
                requested_at_ms,
            );

            windows.push(QuotaWindow {
                id,
                kind,
                label,
                used_percent,
                window_duration_mins,
                resets_at,
            });
        }
    }

    windows.sort_by_key(agy_window_sort_rank);
    windows
}

fn agy_window_sort_rank(win: &QuotaWindow) -> u32 {
    let id_low = win.id.to_ascii_lowercase();
    let is_5h = win.kind == "session" || win.window_duration_mins == Some(300);
    let is_weekly = win.kind == "weekly" || win.window_duration_mins == Some(10080);
    let sub_rank = if is_5h {
        0
    } else if is_weekly {
        1
    } else {
        2
    };
    if id_low.starts_with("gemini-argon-") || id_low.starts_with("gemini-carbon-") {
        20 + sub_rank
    } else if id_low.starts_with("gemini-") {
        10 + sub_rank
    } else if id_low.starts_with("3p-") {
        30 + sub_rank
    } else {
        40 + sub_rank
    }
}

fn normalize_agy_reset_time(
    raw: Option<&Value>,
    clamped_remaining: f64,
    has_description: bool,
    window_duration_mins: Option<u64>,
    requested_at_ms: u64,
) -> Option<String> {
    let val = raw?;
    let parsed_ms = parse_timestamp_ms_value(val)?;
    if !(MIN_VALID_RESET_MS..=MAX_VALID_RESET_MS).contains(&parsed_ms) {
        return None;
    }
    if (clamped_remaining - 1.0).abs() < f64::EPSILON
        && !has_description
        && let Some(mins) = window_duration_mins
    {
        let expected =
            (requested_at_ms as i64).saturating_add((mins as i64).saturating_mul(60_000));
        if (parsed_ms - expected).abs() <= 60_000 {
            return None;
        }
    }
    Some(crate::format_iso_utc(parsed_ms as u64))
}

/// Configuration for [`AgyQuotaReader`].
#[derive(Clone)]
pub struct AgyQuotaConfig {
    /// Base `.t3` directory.
    pub base_dir: PathBuf,
    /// Userdata directory (`<base_dir>/userdata`).
    pub user_data_dir: PathBuf,
    /// Managed tools directory (`<base_dir>/tools`).
    pub tools_dir: PathBuf,
    /// HUD plugin directory (`<base_dir>/hud-plugin`).
    pub plugin_dir: PathBuf,
    /// Target platform (`"darwin"`, `"linux"`, etc.).
    pub platform: String,
    /// Target CPU architecture (`"arm64"`, `"x64"`, etc.).
    pub arch: String,
    /// Base environment to filter through L4 allowlist.
    pub base_env: BTreeMap<String, String>,
    /// Success cooldown duration in milliseconds (default 600s).
    pub cache_ttl_ms: u64,
    /// Error backoff duration in milliseconds (default 300s).
    pub error_backoff_ms: u64,
    /// Signed-out backoff duration in milliseconds (default 600s).
    pub signed_out_backoff_ms: u64,
    /// Injectable clock returning epoch milliseconds.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl std::fmt::Debug for AgyQuotaConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgyQuotaConfig")
            .field("base_dir", &self.base_dir)
            .field("user_data_dir", &self.user_data_dir)
            .field("tools_dir", &self.tools_dir)
            .field("plugin_dir", &self.plugin_dir)
            .field("platform", &self.platform)
            .field("arch", &self.arch)
            .finish()
    }
}

impl AgyQuotaConfig {
    /// Creates an isolated AGY config rooted under `base_dir` (e.g. `<tmp>/.t3`).
    #[must_use]
    pub fn with_base_dir(base_dir: impl AsRef<Path>) -> Self {
        let base = base_dir.as_ref().to_path_buf();
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "x86_64" => "x64",
            other => other,
        };
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            other => other,
        };
        Self {
            user_data_dir: base.join("userdata"),
            tools_dir: base.join("tools"),
            plugin_dir: base.join("hud-plugin"),
            base_dir: base,
            platform: platform.to_owned(),
            arch: arch.to_owned(),
            base_env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
            cache_ttl_ms: AGY_CACHE_TTL_MS,
            error_backoff_ms: AGY_ERROR_BACKOFF_MS,
            signed_out_backoff_ms: AGY_SIGNED_OUT_BACKOFF_MS,
            clock: Arc::new(system_now_ms),
        }
    }
}

#[derive(Debug, Clone)]
struct AgyInstance {
    instance_id: String,
    display_name: String,
    binary_path: Option<String>,
    profile_dir: PathBuf,
}

#[derive(Debug, Clone)]
struct ManagedBinary {
    bin_path: PathBuf,
    real_path: PathBuf,
    canonical_key: String,
    record_key: String,
    release_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedAgyRecord {
    usage_limits: Option<UsageLimits>,
    next_probe_at: u64,
    owner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedAgyStateFile {
    version: u32,
    instances: BTreeMap<String, PersistedAgyRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedLatchFile {
    version: u32,
    latched: Vec<String>,
}

/// Manual-only Antigravity (AGY) quota reader enforcing all 4 safety guardrails.
pub struct AgyQuotaReader<R: AgyCommandRunner> {
    config: AgyQuotaConfig,
    runner: R,
    memory_latch: Mutex<HashSet<String>>,
    latch_persist_failed: AtomicBool,
    version_cache: Mutex<HashSet<String>>,
}

impl<R: AgyCommandRunner> AgyQuotaReader<R> {
    /// Creates a new [`AgyQuotaReader`] with the specified runner.
    #[must_use]
    pub fn new(config: AgyQuotaConfig, runner: R) -> Self {
        Self {
            config,
            runner,
            memory_latch: Mutex::new(HashSet::new()),
            latch_persist_failed: AtomicBool::new(false),
            version_cache: Mutex::new(HashSet::new()),
        }
    }

    /// Returns a reference to the underlying command runner (useful in tests).
    #[must_use]
    pub fn runner(&self) -> &R {
        &self.runner
    }

    fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    fn empty_response(reason: Option<String>, cached: bool) -> AgyQuotaResponse {
        AgyQuotaResponse {
            ok: true,
            available: false,
            cached,
            manual_only: true,
            can_probe: false,
            latched: false,
            cooldown_until: None,
            reason,
            providers: Vec::new(),
        }
    }

    fn blocked_response(
        reason: impl Into<String>,
        latched: bool,
        cached: bool,
    ) -> AgyQuotaResponse {
        AgyQuotaResponse {
            ok: false,
            available: false,
            cached,
            manual_only: true,
            can_probe: false,
            latched,
            cooldown_until: None,
            reason: Some(reason.into()),
            providers: Vec::new(),
        }
    }

    /// Fail-closed check for `config.json[agyCliQuotaEnabled]`.
    fn check_config_enabled(&self) -> Result<(), &'static str> {
        if !self.config.plugin_dir.exists() {
            return Ok(());
        }
        let Ok(guard) = SafePathGuard::new(&self.config.plugin_dir) else {
            return Err("config_unsafe");
        };
        let cfg_path = Path::new("config.json");
        match guard.read_regular_limited(cfg_path, 256 * 1024) {
            Ok(bytes) => {
                let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
                    return Err("config_invalid");
                };
                let Some(obj) = val.as_object() else {
                    return Err("config_invalid");
                };
                match obj.get("agyCliQuotaEnabled") {
                    None => Ok(()),
                    Some(Value::Bool(true)) => Ok(()),
                    Some(Value::Bool(false)) => Err("disabled_by_config"),
                    Some(_) => Err("config_invalid"),
                }
            }
            Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("config_unsafe"),
        }
    }

    fn resolve_instances(&self) -> Vec<AgyInstance> {
        let Ok(guard) = SafePathGuard::new(&self.config.user_data_dir) else {
            return Vec::new();
        };
        let Ok(bytes) = guard.read_regular_limited(Path::new("settings.json"), 2 * 1024 * 1024)
        else {
            return Vec::new();
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
            return Vec::new();
        };
        let raw_map = parsed
            .get("providerInstances")
            .and_then(Value::as_object)
            .or_else(|| parsed.get("providers").and_then(Value::as_object));
        let Some(map) = raw_map else {
            return Vec::new();
        };

        let mut out = Vec::new();
        for (instance_id, entry) in map {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let driver = obj
                .get("driver")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if driver != "antigravity" {
                continue;
            }
            if obj.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let cfg = obj.get("config").and_then(Value::as_object);
            let auth_method = obj
                .get("authMethod")
                .or_else(|| cfg.and_then(|c| c.get("authMethod")))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if auth_method == "gemini-api-key" || auth_method == "agent-platform" {
                continue;
            }
            let key = sha256_hex(instance_id.as_bytes());
            let profile_dir = self
                .config
                .user_data_dir
                .join("providers")
                .join("antigravity")
                .join(key);
            let binary_path = cfg
                .and_then(|c| c.get("binaryPath"))
                .or_else(|| obj.get("binaryPath"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let display_name = obj
                .get("displayName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(64).collect())
                .unwrap_or_else(|| "AGY".to_owned());
            out.push(AgyInstance {
                instance_id: instance_id.clone(),
                display_name,
                binary_path,
                profile_dir,
            });
        }
        out
    }

    fn resolve_managed_binary(&self, explicit_binary: Option<&str>) -> Option<ManagedBinary> {
        let guard = SafePathGuard::new(&self.config.tools_dir).ok()?;
        let arch_rel = PathBuf::from("antigravity-acp")
            .join(format!("{}-{}", self.config.platform, self.config.arch));
        let active_bytes = guard
            .read_regular_limited(arch_rel.join("active.json"), 64 * 1024)
            .ok()?;
        let active_val: Value = serde_json::from_slice(&active_bytes).ok()?;
        let release_id = active_val.get("releaseId").and_then(Value::as_str)?;
        if release_id.len() != 64
            || !release_id
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }

        let version_rel = arch_rel.join("versions").join(release_id);
        let complete_bytes = guard
            .read_regular_limited(version_rel.join(".install-complete.json"), 64 * 1024)
            .ok()?;
        let record_val: Value = serde_json::from_slice(&complete_bytes).ok()?;
        if record_val.get("releaseId").and_then(Value::as_str) != Some(release_id) {
            return None;
        }
        let exec_name = record_val
            .get("executable")
            .and_then(|e| e.get("name"))
            .and_then(Value::as_str)?;
        if exec_name.is_empty()
            || exec_name == "."
            || exec_name == ".."
            || exec_name.contains('/')
            || exec_name.contains('\\')
            || exec_name.contains('\0')
        {
            return None;
        }

        let bin_rel = version_rel.join(exec_name);
        let bin_path = guard.assert_no_symlink_segments(&bin_rel, false).ok()?;
        let meta = fs::symlink_metadata(&bin_path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        if (meta.mode() & 0o111) == 0 {
            return None;
        }
        if let Some(expected_bytes) = record_val
            .get("executable")
            .and_then(|e| e.get("bytes"))
            .and_then(Value::as_u64)
            && expected_bytes > 0
            && meta.len() != expected_bytes
        {
            return None;
        }

        let real_path = fs::canonicalize(&bin_path).ok()?;
        if let Some(exp) = explicit_binary {
            let exp_path = Path::new(exp);
            if !exp_path.is_absolute() {
                return None;
            }
            let checked = guard.assert_no_symlink_segments(exp_path, false).ok()?;
            if fs::canonicalize(&checked).ok()? != real_path {
                return None;
            }
        }

        let canonical_key = binary_canonical_key(&real_path, &meta);
        let mut rec_buf = Vec::with_capacity(active_bytes.len() + 1 + complete_bytes.len());
        rec_buf.extend_from_slice(&active_bytes);
        rec_buf.push(0);
        rec_buf.extend_from_slice(&complete_bytes);
        let record_key = sha256_hex(&rec_buf);

        let release_version = record_val
            .get("version")
            .or_else(|| record_val.get("releaseVersion"))
            .or_else(|| record_val.get("executable").and_then(|e| e.get("version")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        Some(ManagedBinary {
            bin_path,
            real_path,
            canonical_key,
            record_key,
            release_version,
        })
    }

    fn open_run_guard(&self, create: bool) -> T3Result<Option<SafePathGuard>> {
        let run_dir = self.config.plugin_dir.join("run");
        if !run_dir.exists() {
            if !create {
                return Ok(None);
            }
            fs::create_dir_all(&run_dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700));
            }
        }
        let meta = fs::symlink_metadata(&run_dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(T3Error::SymlinkEscape { path: run_dir });
        }
        Ok(Some(SafePathGuard::new(&run_dir)?))
    }

    fn read_state_file(
        run_guard: &SafePathGuard,
    ) -> T3Result<BTreeMap<String, PersistedAgyRecord>> {
        match run_guard.read_regular_limited(Path::new(AGY_STATE_FILE), 1024 * 1024) {
            Ok(bytes) => {
                let parsed: PersistedAgyStateFile = serde_json::from_slice(&bytes)
                    .map_err(|_| T3Error::Protocol("invalid_quota_state".to_owned()))?;
                if parsed.version != 1 {
                    return Err(T3Error::Protocol("invalid_quota_state".to_owned()));
                }
                Ok(parsed.instances)
            }
            Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e),
        }
    }

    fn write_state_file(
        run_guard: &SafePathGuard,
        instances: &BTreeMap<String, PersistedAgyRecord>,
    ) -> T3Result<()> {
        let payload = PersistedAgyStateFile {
            version: 1,
            instances: instances.clone(),
        };
        let mut bytes = serde_json::to_vec(&payload)
            .map_err(|e| T3Error::Protocol(format!("serialize agy state failed: {e}")))?;
        bytes.push(b'\n');
        run_guard.atomic_write_0600(Path::new(AGY_STATE_FILE), &bytes)
    }

    fn read_latch_keys(&self, run_guard: Option<&SafePathGuard>) -> T3Result<HashSet<String>> {
        let mut keys = self
            .memory_latch
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        if let Some(guard) = run_guard {
            match guard.read_regular_limited(Path::new(AGY_LATCH_FILE), 128 * 1024) {
                Ok(bytes) => {
                    let parsed: PersistedLatchFile = serde_json::from_slice(&bytes)
                        .map_err(|_| T3Error::Protocol("invalid_quota_latch".to_owned()))?;
                    if parsed.version != 1 {
                        return Err(T3Error::Protocol("invalid_quota_latch".to_owned()));
                    }
                    for k in parsed.latched {
                        keys.insert(k);
                    }
                }
                Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(keys)
    }

    fn is_binary_latched(
        &self,
        run_guard: Option<&SafePathGuard>,
        binary: &ManagedBinary,
    ) -> T3Result<bool> {
        let keys = self.read_latch_keys(run_guard)?;
        let real_str = binary.real_path.to_string_lossy();
        let hit = keys.contains(&binary.canonical_key) || keys.contains(real_str.as_ref());
        if hit && let Ok(mut mem) = self.memory_latch.lock() {
            mem.insert(binary.canonical_key.clone());
            mem.insert(real_str.into_owned());
        }
        Ok(hit)
    }

    fn persist_latch(&self, run_guard: &SafePathGuard, binary: &ManagedBinary) -> T3Result<()> {
        let real_str = binary.real_path.to_string_lossy().into_owned();
        if let Ok(mut mem) = self.memory_latch.lock() {
            mem.insert(binary.canonical_key.clone());
            mem.insert(real_str.clone());
        }
        let write_result: T3Result<()> = (|| {
            let mut all = self.read_latch_keys(Some(run_guard))?;
            all.insert(binary.canonical_key.clone());
            all.insert(real_str);
            let mut sorted: Vec<String> = all.into_iter().collect();
            sorted.sort();
            let payload = PersistedLatchFile {
                version: 1,
                latched: sorted,
            };
            let mut bytes = serde_json::to_vec(&payload)
                .map_err(|e| T3Error::Protocol(format!("serialize agy latch failed: {e}")))?;
            bytes.push(b'\n');
            run_guard.atomic_write_0600(Path::new(AGY_LATCH_FILE), &bytes)
        })();
        if let Err(err) = write_result {
            self.latch_persist_failed.store(true, Ordering::Release);
            return Err(T3Error::Other(format!("latch_persist_failed: {err}")));
        }
        Ok(())
    }

    /// Re-verifies config enablement, managed binary identity, profile directory safety,
    /// and latch state immediately before every CLI subprocess spawn.
    fn verify_ready_to_spawn(
        &self,
        run_guard: &SafePathGuard,
        instance: &AgyInstance,
        binary: &ManagedBinary,
    ) -> T3Result<bool> {
        if self.latch_persist_failed.load(Ordering::Acquire) {
            return Err(T3Error::Other("latch_persist_failed".to_owned()));
        }
        if self.check_config_enabled().is_err() {
            return Ok(false);
        }
        let Ok(ud_guard) = SafePathGuard::new(&self.config.user_data_dir) else {
            return Ok(false);
        };
        if ud_guard
            .assert_no_symlink_segments(&instance.profile_dir, false)
            .is_err()
        {
            return Ok(false);
        }
        let recheck_bin = self.resolve_managed_binary(instance.binary_path.as_deref());
        let still_same = recheck_bin.as_ref().is_some_and(|b| {
            b.canonical_key == binary.canonical_key && b.record_key == binary.record_key
        });
        if !still_same {
            return Ok(false);
        }
        if self.is_binary_latched(Some(run_guard), binary)? {
            return Ok(false);
        }
        Ok(true)
    }

    fn probe_instance(
        &self,
        run_guard: &SafePathGuard,
        instance: &AgyInstance,
        binary: &ManagedBinary,
        state_key: &str,
    ) -> T3Result<()> {
        let _lock = crate::acquire_node_dir_lock(run_guard, AGY_LOCK_FILE, ".agy-quota-lock-")?;
        let mut records = Self::read_state_file(run_guard)?;
        let prev = records.get(state_key).cloned();
        let now = self.now_ms();
        if prev.as_ref().is_some_and(|r| now < r.next_probe_at)
            || !self.verify_ready_to_spawn(run_guard, instance, binary)?
        {
            return Ok(());
        }

        // Reject known-old release version before spawning.
        if let Some(rel_ver) = &binary.release_version
            && compare_semver(rel_ver, MIN_USAGE_CLI_VERSION) == Some(std::cmp::Ordering::Less)
        {
            return Ok(());
        }

        let env = build_usage_cli_env(
            &self.config.base_env,
            &instance.profile_dir,
            &self.config.user_data_dir,
        )?;

        // Persist error backoff BEFORE spawning so an interrupted probe cannot busy-loop.
        records.insert(
            state_key.to_owned(),
            PersistedAgyRecord {
                usage_limits: prev.as_ref().and_then(|r| r.usage_limits.clone()),
                next_probe_at: now.saturating_add(self.config.error_backoff_ms),
                owner: Some(format!("pid-{}", std::process::id())),
            },
        );
        Self::write_state_file(run_guard, &records)?;

        let version_key = format!("{}:{}", binary.canonical_key, binary.record_key);
        let version_already_ok = self
            .version_cache
            .lock()
            .map(|g| g.contains(&version_key))
            .unwrap_or(false);

        let mut model_turn = false;
        let mut signed_out = false;
        let mut next_usage_limits = prev.as_ref().and_then(|r| r.usage_limits.clone());
        let mut succeeded = false;

        // L1: Strict version gate (`--version >= 1.1.11`).
        let mut version_ok = version_already_ok;
        if !version_ok {
            if !self.verify_ready_to_spawn(run_guard, instance, binary)? {
                next_usage_limits = None;
            } else {
                let ver_out = self.runner.run(&AgyCliInvocation {
                    bin_path: binary.bin_path.clone(),
                    args: vec!["--version".to_owned()],
                    env: env.clone(),
                    timeout: Duration::from_secs(5),
                    max_bytes: MAX_VERSION_OUTPUT_BYTES,
                    stdin_closed: true,
                })?;
                if ver_out.model_turn_detected
                    || output_shows_model_turn(&ver_out.stdout)
                    || output_shows_model_turn(&ver_out.stderr)
                {
                    model_turn = true;
                    self.persist_latch(run_guard, binary)?;
                }
                if ver_out.signed_out_detected
                    || output_looks_signed_out(&ver_out.stdout)
                    || output_looks_signed_out(&ver_out.stderr)
                {
                    signed_out = true;
                }
                if !model_turn
                    && !signed_out
                    && !ver_out.timed_out
                    && !ver_out.overflowed
                    && ver_out.exit_code == Some(0)
                    && let Some(parsed) = parse_strict_cli_version_output(&ver_out.stdout)
                    && compare_semver(&parsed.raw, MIN_USAGE_CLI_VERSION)
                        != Some(std::cmp::Ordering::Less)
                {
                    version_ok = true;
                    if let Ok(mut vc) = self.version_cache.lock() {
                        vc.insert(version_key);
                    }
                } else {
                    next_usage_limits = None;
                }
            }
        }

        // Re-verify config enablement, managed binary identity, and latch right before `/usage`.
        if version_ok && !model_turn && !signed_out {
            if self.verify_ready_to_spawn(run_guard, instance, binary)? {
                let requested_at = self.now_ms();
                let usage_out = self.runner.run(&AgyCliInvocation {
                    bin_path: binary.bin_path.clone(),
                    args: vec![
                        "-p".to_owned(),
                        "/usage".to_owned(),
                        "--output-format".to_owned(),
                        "json".to_owned(),
                        "--print-timeout".to_owned(),
                        "20s".to_owned(),
                        "--log-file".to_owned(),
                        "/dev/null".to_owned(),
                    ],
                    env,
                    timeout: Duration::from_secs(25),
                    max_bytes: MAX_OUTPUT_BYTES,
                    stdin_closed: true,
                })?;

                // L2: Immediate persistent latch on model-turn signals.
                if usage_out.model_turn_detected
                    || output_shows_model_turn(&usage_out.stdout)
                    || output_shows_model_turn(&usage_out.stderr)
                {
                    model_turn = true;
                    self.persist_latch(run_guard, binary)?;
                }
                // L3: Interactive sign-in kill switch -> 600s backoff.
                if usage_out.signed_out_detected
                    || output_looks_signed_out(&usage_out.stdout)
                    || output_looks_signed_out(&usage_out.stderr)
                {
                    signed_out = true;
                }

                if !model_turn
                    && !signed_out
                    && !usage_out.timed_out
                    && !usage_out.overflowed
                    && usage_out.exit_code == Some(0)
                    && self.check_config_enabled().is_ok()
                {
                    let windows = parse_agy_cli_usage_windows(&usage_out.stdout, requested_at);
                    if !windows.is_empty() {
                        next_usage_limits = Some(UsageLimits {
                            source: None,
                            checked_at: Some(crate::format_iso_utc(requested_at)),
                            windows,
                        });
                        succeeded = true;
                    }
                }
            } else {
                next_usage_limits = None;
            }
        }

        if signed_out || model_turn || self.check_config_enabled().is_err() {
            next_usage_limits = None;
        }
        let delay = if signed_out {
            self.config.signed_out_backoff_ms
        } else if succeeded {
            self.config.cache_ttl_ms
        } else {
            self.config.error_backoff_ms
        };
        records.insert(
            state_key.to_owned(),
            PersistedAgyRecord {
                usage_limits: next_usage_limits,
                next_probe_at: self.now_ms().saturating_add(delay),
                owner: None,
            },
        );
        Self::write_state_file(run_guard, &records)?;
        Ok(())
    }

    /// Reads AGY quotas. When `opts.allow_probe == false` (the default), strictly
    /// reads persisted disk cache only with ZERO child-process spawns.
    pub fn read_agy_quotas(&self, opts: AgyProbeOptions) -> AgyQuotaResponse {
        if self.latch_persist_failed.load(Ordering::Acquire) {
            return Self::blocked_response("latch_persist_failed", true, true);
        }
        if let Err(reason) = self.check_config_enabled() {
            return Self::empty_response(Some(reason.to_owned()), true);
        }
        let instances = self.resolve_instances();
        if instances.is_empty() {
            return Self::empty_response(None, true);
        }

        let Ok(base_real) = fs::canonicalize(&self.config.base_dir) else {
            return Self::empty_response(None, true);
        };
        let Ok(data_real) = fs::canonicalize(&self.config.user_data_dir) else {
            return Self::empty_response(None, true);
        };
        let Ok(run_guard_opt) = self.open_run_guard(opts.allow_probe) else {
            return Self::empty_response(None, true);
        };

        let initial_records = match run_guard_opt.as_ref() {
            Some(g) => match Self::read_state_file(g) {
                Ok(r) => r,
                Err(_) => return Self::empty_response(None, true),
            },
            None => BTreeMap::new(),
        };

        let mut candidates: Vec<(AgyInstance, ManagedBinary, String)> = Vec::new();
        let mut configured_binary_count = 0usize;
        let mut probed_any = false;

        for instance in instances {
            let Ok(ud_guard) = SafePathGuard::new(&self.config.user_data_dir) else {
                continue;
            };
            if ud_guard
                .assert_no_symlink_segments(&instance.profile_dir, false)
                .is_err()
            {
                continue;
            }
            let Some(binary) = self.resolve_managed_binary(instance.binary_path.as_deref()) else {
                continue;
            };
            configured_binary_count += 1;
            let latched = match self.is_binary_latched(run_guard_opt.as_ref(), &binary) {
                Ok(v) => v,
                Err(_) => return Self::blocked_response("latch_unsafe", true, true),
            };
            if latched {
                continue;
            }
            let key_input = serde_json::json!([
                base_real.to_string_lossy(),
                data_real.to_string_lossy(),
                instance.instance_id
            ]);
            let state_key = sha256_hex(key_input.to_string().as_bytes());

            if opts.allow_probe
                && let Some(run_guard) = run_guard_opt.as_ref()
            {
                let prev = initial_records.get(&state_key);
                let cooled = prev.is_none_or(|r| self.now_ms() >= r.next_probe_at);
                if cooled {
                    match self.probe_instance(run_guard, &instance, &binary, &state_key) {
                        Ok(()) => {
                            probed_any = true;
                        }
                        Err(T3Error::LockBusy { .. }) => {
                            // Another process (e.g. Node HUD) holds `agy-quota.lock`;
                            // skip spawning without discarding persisted cache.
                        }
                        Err(err) => {
                            let is_latch_err = self.latch_persist_failed.load(Ordering::Acquire)
                                || err.to_string().contains("latch");
                            let reason = if is_latch_err {
                                "latch_persist_failed".to_owned()
                            } else {
                                err.to_string()
                            };
                            return Self::blocked_response(reason, is_latch_err, false);
                        }
                    }
                }
            }
            candidates.push((instance, binary, state_key));
        }

        if self.latch_persist_failed.load(Ordering::Acquire) {
            return Self::blocked_response("latch_persist_failed", true, false);
        }
        if let Err(reason) = self.check_config_enabled() {
            return Self::empty_response(Some(reason.to_owned()), !probed_any);
        }

        let latest_records = match run_guard_opt.as_ref() {
            Some(g) if probed_any => Self::read_state_file(g).unwrap_or_default(),
            _ => initial_records,
        };

        let now = self.now_ms();
        let mut providers = Vec::new();
        let mut unlatched_count = 0usize;
        let mut all_cooling_down = true;
        let mut earliest_cooldown: Option<u64> = None;

        for (instance, binary, state_key) in &candidates {
            if self
                .is_binary_latched(run_guard_opt.as_ref(), binary)
                .unwrap_or(true)
            {
                continue;
            }
            unlatched_count += 1;
            let rec = latest_records.get(state_key);
            if let Some(r) = rec
                && now < r.next_probe_at
            {
                earliest_cooldown = Some(match earliest_cooldown {
                    Some(prev) => prev.min(r.next_probe_at),
                    None => r.next_probe_at,
                });
            } else {
                all_cooling_down = false;
            }
            if let Some(limits) = rec.and_then(|r| r.usage_limits.clone()) {
                providers.push(QuotaProvider {
                    instance_id: instance.instance_id.clone(),
                    driver: "antigravity".to_owned(),
                    display_name: instance.display_name.clone(),
                    plan_name: None,
                    usage_limits: limits,
                });
            }
        }

        let can_probe = unlatched_count > 0;
        let latched = configured_binary_count > 0 && unlatched_count == 0;
        let cooldown_until = if unlatched_count > 0 && all_cooling_down {
            earliest_cooldown
        } else {
            None
        };

        AgyQuotaResponse {
            ok: true,
            available: !providers.is_empty(),
            cached: !probed_any,
            manual_only: true,
            can_probe,
            latched,
            cooldown_until,
            reason: None,
            providers,
        }
    }
}

#[cfg(unix)]
fn binary_canonical_key(real_path: &Path, meta: &fs::Metadata) -> String {
    format!(
        "{}|{}:{}:{}:{}:{}",
        real_path.to_string_lossy(),
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.ctime()
    )
}

#[cfg(not(unix))]
fn binary_canonical_key(real_path: &Path, meta: &fs::Metadata) -> String {
    format!("{}|0:0:{}:0:0", real_path.to_string_lossy(), meta.len())
}

// ---------------------------------------------------------------------------
// Devin quota reader (`toml_edit` lossless parsing + HttpTransport)
// ---------------------------------------------------------------------------

/// Parsed Devin credentials from `credentials.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevinCredentials {
    /// Windsurf/Devin API key (never logged or returned to renderer).
    pub api_key: String,
    /// Validated HTTPS server origin (defaults to `https://server.codeium.com`).
    pub server_url: String,
}

/// Parses Devin `credentials.toml` losslessly via `toml_edit`.
///
/// Rejects non-HTTPS `api_server_url` or URLs containing embedded credentials.
#[must_use]
pub fn parse_devin_credentials_toml(text: &str) -> Option<DevinCredentials> {
    if text.trim().is_empty() {
        return None;
    }
    let doc = text.parse::<DocumentMut>().ok()?;
    let api_key = doc.get("windsurf_api_key")?.as_str()?.trim().to_owned();
    if api_key.is_empty() {
        return None;
    }
    let server_url = match doc.get("api_server_url") {
        None => DEVIN_DEFAULT_SERVER_URL.to_owned(),
        Some(item) => {
            let raw = item.as_str()?.trim();
            if raw.is_empty() {
                return None;
            }
            let parsed = ParsedUrl::parse(raw).ok()?;
            if parsed.scheme != "https" || parsed.has_userinfo {
                return None;
            }
            parsed.origin()
        }
    };
    Some(DevinCredentials {
        api_key,
        server_url,
    })
}

/// Normalizes a Devin `GetUserStatus` JSON response into a [`QuotaProvider`].
#[must_use]
pub fn normalize_devin_status_response(data: &Value) -> Option<QuotaProvider> {
    let user_status = data
        .get("userStatus")
        .or_else(|| data.get("user_status"))
        .unwrap_or(data);
    let plan_status = user_status
        .get("planStatus")
        .or_else(|| user_status.get("plan_status"))
        .and_then(Value::as_object)?;
    let plan_info = plan_status
        .get("planInfo")
        .or_else(|| plan_status.get("plan_info"))
        .and_then(Value::as_object);

    let plan_name = plan_info
        .and_then(|pi| pi.get("planName").or_else(|| pi.get("plan_name")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(40).collect::<String>());

    let mut windows = Vec::new();

    if let Some(used) = parse_remaining_percent_to_used(
        plan_status
            .get("weeklyQuotaRemainingPercent")
            .or_else(|| plan_status.get("weekly_quota_remaining_percent")),
    ) {
        let resets_at = plan_status
            .get("weeklyQuotaResetAtUnix")
            .or_else(|| plan_status.get("weekly_quota_reset_at_unix"))
            .and_then(parse_timestamp_ms_value)
            .map(|ms| crate::format_iso_utc(ms as u64));
        windows.push(QuotaWindow {
            id: "devin-weekly".to_owned(),
            kind: "weekly".to_owned(),
            label: "Weekly".to_owned(),
            window_duration_mins: Some(10080),
            used_percent: used,
            resets_at,
        });
    }

    let hide_daily = plan_status
        .get("hideDailyQuota")
        .or_else(|| plan_status.get("hide_daily_quota"))
        .and_then(Value::as_bool)
        == Some(true);
    if !hide_daily
        && let Some(used) = parse_remaining_percent_to_used(
            plan_status
                .get("dailyQuotaRemainingPercent")
                .or_else(|| plan_status.get("daily_quota_remaining_percent")),
        )
    {
        let resets_at = plan_status
            .get("dailyQuotaResetAtUnix")
            .or_else(|| plan_status.get("daily_quota_reset_at_unix"))
            .and_then(parse_timestamp_ms_value)
            .map(|ms| crate::format_iso_utc(ms as u64));
        windows.push(QuotaWindow {
            id: "devin-daily".to_owned(),
            kind: "daily".to_owned(),
            label: "Daily".to_owned(),
            window_duration_mins: Some(1440),
            used_percent: used,
            resets_at,
        });
    }

    if windows.is_empty()
        && let Some(monthly) = plan_info
            .and_then(|pi| {
                pi.get("monthlyPromptCredits")
                    .or_else(|| pi.get("monthly_prompt_credits"))
            })
            .and_then(parse_finite_f64)
        && monthly > 0.0
        && let Some(available) = plan_status
            .get("availablePromptCredits")
            .or_else(|| plan_status.get("available_prompt_credits"))
            .and_then(parse_finite_f64)
        && available >= 0.0
    {
        let used_pct = (((monthly - available) / monthly) * 1000.0)
            .round()
            .clamp(0.0, 1000.0)
            / 10.0;
        let resets_at = plan_status
            .get("planEnd")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        windows.push(QuotaWindow {
            id: "devin-monthly".to_owned(),
            kind: "monthly".to_owned(),
            label: "Monthly Credits".to_owned(),
            window_duration_mins: Some(43200),
            used_percent: used_pct,
            resets_at,
        });
    }

    if windows.is_empty() {
        return None;
    }

    let display_name = match &plan_name {
        Some(name) => format!("Devin · {name}"),
        None => "Devin".to_owned(),
    };
    Some(QuotaProvider {
        instance_id: "acpRegistry_devin".to_owned(),
        driver: "devin".to_owned(),
        display_name,
        plan_name,
        usage_limits: UsageLimits {
            source: None,
            checked_at: None,
            windows,
        },
    })
}

/// Response returned by single-provider quota readers (Devin / OpenCode Go).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SingleProviderQuotaResponse {
    /// Always `true`.
    pub ok: bool,
    /// Whether provider quota data is available.
    pub available: bool,
    /// Whether served from cache.
    pub cached: bool,
    /// Whether returning stale cached data after an upstream failure.
    pub stale: bool,
    /// Optional unavailable reason (`disabled`, `no_credentials`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Normalized provider entry when available.
    pub provider: Option<QuotaProvider>,
}

/// Configuration for [`DevinQuotaReader`].
#[derive(Clone)]
pub struct DevinQuotaConfig {
    /// Home directory root.
    pub home_dir: PathBuf,
    /// Optional explicit XDG data home directory (`<xdg>/devin/credentials.toml`).
    pub xdg_data_home: Option<PathBuf>,
    /// Cache TTL in milliseconds (default 120s).
    pub cache_ttl_ms: u64,
    /// Error backoff in milliseconds (default 300s).
    pub error_backoff_ms: u64,
    /// Request timeout.
    pub timeout: Duration,
    /// Whether to inspect `<home>/.t3/userdata/settings.json` for Devin enablement.
    pub check_t3_enabled: bool,
    /// Injectable clock returning epoch milliseconds.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl DevinQuotaConfig {
    /// Creates a config rooted under `home_dir`.
    #[must_use]
    pub fn with_home_dir(home_dir: impl AsRef<Path>) -> Self {
        Self {
            home_dir: home_dir.as_ref().to_path_buf(),
            xdg_data_home: None,
            cache_ttl_ms: DEVIN_CACHE_TTL_MS,
            error_backoff_ms: DEVIN_ERROR_BACKOFF_MS,
            timeout: Duration::from_secs(4),
            check_t3_enabled: true,
            clock: Arc::new(system_now_ms),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProviderCacheKey {
    credential_fingerprint: String,
    api_server_url: String,
    enabled: bool,
}

#[derive(Debug, Default)]
struct ProviderCacheState {
    key: Option<ProviderCacheKey>,
    generation: u64,
    cached_provider: Option<QuotaProvider>,
    cache_expires_at: u64,
    error_backoff_until: u64,
}

impl ProviderCacheState {
    fn invalidate_for_key(&mut self, next_key: Option<ProviderCacheKey>) {
        if self.key != next_key
            || self.cached_provider.is_some()
            || self.cache_expires_at != 0
            || self.error_backoff_until != 0
        {
            self.generation = self.generation.saturating_add(1);
            self.key = next_key;
            self.cached_provider = None;
            self.cache_expires_at = 0;
            self.error_backoff_until = 0;
        }
    }

    fn ensure_key(&mut self, key: &ProviderCacheKey) {
        if self.key.as_ref() != Some(key) {
            self.generation = self.generation.saturating_add(1);
            self.key = Some(key.clone());
            self.cached_provider = None;
            self.cache_expires_at = 0;
            self.error_backoff_until = 0;
        }
    }
}

/// Read-only Devin quota reader with 120s TTL cache and 300s error backoff.
pub struct DevinQuotaReader<T: HttpTransport> {
    config: DevinQuotaConfig,
    transport: T,
    state: Mutex<ProviderCacheState>,
}

impl<T: HttpTransport> DevinQuotaReader<T> {
    /// Creates a new [`DevinQuotaReader`].
    #[must_use]
    pub fn new(config: DevinQuotaConfig, transport: T) -> Self {
        Self {
            config,
            transport,
            state: Mutex::new(ProviderCacheState::default()),
        }
    }

    /// Returns a reference to the HTTP transport.
    #[must_use]
    pub fn transport(&self) -> &T {
        &self.transport
    }

    fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    fn credentials_anchor_and_rel(&self) -> (PathBuf, PathBuf) {
        let data_home = self
            .config
            .xdg_data_home
            .clone()
            .unwrap_or_else(|| self.config.home_dir.join(".local").join("share"));
        (data_home, PathBuf::from("devin").join("credentials.toml"))
    }

    fn is_enabled_in_t3(&self) -> bool {
        let ud = self.config.home_dir.join(".t3").join("userdata");
        let Ok(guard) = SafePathGuard::new(&ud) else {
            return true;
        };
        let Ok(bytes) = guard.read_regular_limited(Path::new("settings.json"), 2 * 1024 * 1024)
        else {
            return true;
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
            return true;
        };
        let providers = parsed
            .get("providers")
            .and_then(Value::as_object)
            .or_else(|| parsed.get("providerInstances").and_then(Value::as_object));
        let Some(map) = providers else {
            return true;
        };
        let entry = map
            .get("acpRegistry_devin")
            .or_else(|| map.get("devin"))
            .and_then(Value::as_object);
        match entry {
            None => false,
            Some(obj) => obj.get("enabled").and_then(Value::as_bool) != Some(false),
        }
    }

    /// Reads Devin quota using credential-fingerprinted, generation-guarded
    /// cache/backoff rules and [`HttpTransport`].
    pub fn read_devin_quota(&self, force: bool) -> SingleProviderQuotaResponse {
        if self.config.check_t3_enabled && !self.is_enabled_in_t3() {
            if let Ok(mut st) = self.state.lock() {
                st.invalidate_for_key(Some(ProviderCacheKey {
                    credential_fingerprint: String::new(),
                    api_server_url: String::new(),
                    enabled: false,
                }));
            }
            return SingleProviderQuotaResponse {
                ok: true,
                available: false,
                cached: false,
                stale: false,
                reason: Some("disabled".to_owned()),
                provider: None,
            };
        }

        let (anchor, rel) = self.credentials_anchor_and_rel();
        let creds = SafePathGuard::new(&anchor)
            .ok()
            .and_then(|g| g.read_regular_limited(&rel, 64 * 1024).ok())
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| parse_devin_credentials_toml(&s));

        let Some(creds) = creds else {
            if let Ok(mut st) = self.state.lock() {
                st.invalidate_for_key(None);
            }
            return SingleProviderQuotaResponse {
                ok: true,
                available: false,
                cached: false,
                stale: false,
                reason: Some("no_credentials".to_owned()),
                provider: None,
            };
        };

        let current_key = ProviderCacheKey {
            credential_fingerprint: sha256_hex(creds.api_key.as_bytes()),
            api_server_url: creds.server_url.clone(),
            enabled: true,
        };
        let ts = self.now_ms();
        let req_gen = match self.state.lock() {
            Ok(mut st) => {
                st.ensure_key(&current_key);
                if !force && ts < st.cache_expires_at {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: st.cached_provider.is_some(),
                        cached: true,
                        stale: false,
                        reason: None,
                        provider: st.cached_provider.clone(),
                    };
                }
                if !force && ts < st.error_backoff_until {
                    let stale_provider = st.cached_provider.clone();
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: stale_provider.is_some(),
                        cached: true,
                        stale: stale_provider.is_some(),
                        reason: None,
                        provider: stale_provider,
                    };
                }
                st.generation
            }
            Err(_) => {
                return SingleProviderQuotaResponse {
                    ok: true,
                    available: false,
                    cached: false,
                    stale: false,
                    reason: Some("cache_unavailable".to_owned()),
                    provider: None,
                };
            }
        };

        let endpoint = format!(
            "{}/exa.seat_management_pb.SeatManagementService/GetUserStatus",
            creds.server_url
        );
        let payload = serde_json::json!({
            "metadata": {
                "api_key": creds.api_key,
                "ide_name": "devin",
                "ide_version": "1.0.0",
                "extension_name": "devin-cli",
                "extension_version": "1.0.0"
            }
        });
        let body = serde_json::to_vec(&payload).unwrap_or_default();
        let req = HttpRequest::post_json(endpoint, body, self.config.timeout, 512 * 1024);

        match self.transport.request(&req) {
            Ok(resp) if resp.is_success() => {
                if let Ok(val) = resp.json::<Value>() {
                    let normalized = normalize_devin_status_response(&val);
                    if let Ok(mut st) = self.state.lock() {
                        if st.generation != req_gen || st.key.as_ref() != Some(&current_key) {
                            return SingleProviderQuotaResponse {
                                ok: true,
                                available: false,
                                cached: false,
                                stale: false,
                                reason: Some("credentials_changed".to_owned()),
                                provider: None,
                            };
                        }
                        st.cached_provider = normalized.clone();
                        st.cache_expires_at =
                            self.now_ms().saturating_add(self.config.cache_ttl_ms);
                        st.error_backoff_until = 0;
                    }
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: normalized.is_some(),
                        cached: false,
                        stale: false,
                        reason: None,
                        provider: normalized,
                    };
                }
            }
            _ => {}
        }

        let stale_provider = match self.state.lock() {
            Ok(mut st) => {
                if st.generation != req_gen || st.key.as_ref() != Some(&current_key) {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: false,
                        cached: false,
                        stale: false,
                        reason: Some("credentials_changed".to_owned()),
                        provider: None,
                    };
                }
                st.cache_expires_at = 0;
                st.error_backoff_until = self.now_ms().saturating_add(self.config.error_backoff_ms);
                st.cached_provider.clone()
            }
            Err(_) => None,
        };
        SingleProviderQuotaResponse {
            ok: true,
            available: stale_provider.is_some(),
            cached: stale_provider.is_some(),
            stale: stale_provider.is_some(),
            reason: None,
            provider: stale_provider,
        }
    }
}

// ---------------------------------------------------------------------------
// OpenCode Go quota reader (`auth.json` + HttpTransport)
// ---------------------------------------------------------------------------

/// Normalizes an OpenCode Go `/zen/go/v1/usage` JSON payload into a [`QuotaProvider`].
#[must_use]
pub fn normalize_opencode_go_usage_response(
    data: &Value,
    checked_at_ms: u64,
) -> Option<QuotaProvider> {
    let usage = data.get("usage").filter(|v| v.is_object()).unwrap_or(data);
    let specs: [(&str, &str, &str, &str, u64); 3] = [
        ("weekly", "opencode-go-weekly", "weekly", "Weekly", 10080),
        ("rolling", "opencode-go-5h", "5h", "5h", 300),
        (
            "monthly",
            "opencode-go-monthly",
            "monthly",
            "Monthly",
            43200,
        ),
    ];
    let mut windows = Vec::new();
    for (key, id, kind, label, mins) in specs {
        let Some(raw_win) = usage.get(key) else {
            continue;
        };
        let Some(used_percent) = parse_opencode_used_percent(raw_win) else {
            continue;
        };
        let resets_at = raw_win
            .get("resetsAt")
            .or_else(|| raw_win.get("resets_at"))
            .and_then(parse_timestamp_ms_value)
            .map(|ms| crate::format_iso_utc(ms as u64));
        windows.push(QuotaWindow {
            id: id.to_owned(),
            kind: kind.to_owned(),
            label: label.to_owned(),
            window_duration_mins: Some(mins),
            used_percent,
            resets_at,
        });
    }
    if windows.is_empty() {
        return None;
    }
    Some(QuotaProvider {
        instance_id: "opencode-go".to_owned(),
        driver: "opencode".to_owned(),
        display_name: "OpenCode Go".to_owned(),
        plan_name: Some("Go".to_owned()),
        usage_limits: UsageLimits {
            source: Some("opencode-go-api".to_owned()),
            checked_at: Some(crate::format_iso_utc(checked_at_ms)),
            windows,
        },
    })
}

fn parse_opencode_used_percent(win: &Value) -> Option<f64> {
    let obj = win.as_object()?;
    for key in ["percent", "usedPercent", "used_percent"] {
        if let Some(n) = obj.get(key).and_then(parse_finite_f64) {
            return Some((n.clamp(0.0, 100.0) * 10.0).round() / 10.0);
        }
    }
    for key in ["remainingPercent", "remaining_percent"] {
        if let Some(rem) = obj.get(key).and_then(parse_finite_f64) {
            return Some(((100.0 - rem).clamp(0.0, 100.0) * 10.0).round() / 10.0);
        }
    }
    None
}

/// Configuration for [`OpencodeGoQuotaReader`].
#[derive(Clone)]
pub struct OpencodeGoQuotaConfig {
    /// Home directory root.
    pub home_dir: PathBuf,
    /// Optional explicit XDG data home directory (`<xdg>/opencode/auth.json`).
    pub xdg_data_home: Option<PathBuf>,
    /// Optional explicit T3 userdata directory.
    pub user_data_dir: Option<PathBuf>,
    /// OpenCode Go usage endpoint URL.
    pub endpoint: String,
    /// Cache TTL in milliseconds (default 120s).
    pub cache_ttl_ms: u64,
    /// Error backoff in milliseconds (default 300s).
    pub error_backoff_ms: u64,
    /// Request timeout.
    pub timeout: Duration,
    /// Whether to inspect T3 `settings.json` for OpenCode enablement.
    pub check_t3_enabled: bool,
    /// Injectable clock returning epoch milliseconds.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl OpencodeGoQuotaConfig {
    /// Creates a config rooted under `home_dir`.
    #[must_use]
    pub fn with_home_dir(home_dir: impl AsRef<Path>) -> Self {
        Self {
            home_dir: home_dir.as_ref().to_path_buf(),
            xdg_data_home: None,
            user_data_dir: None,
            endpoint: OPENCODE_GO_USAGE_URL.to_owned(),
            cache_ttl_ms: OPENCODE_GO_CACHE_TTL_MS,
            error_backoff_ms: OPENCODE_GO_ERROR_BACKOFF_MS,
            timeout: Duration::from_secs(4),
            check_t3_enabled: true,
            clock: Arc::new(system_now_ms),
        }
    }
}

/// Read-only OpenCode Go quota reader with 120s TTL cache and 300s backoff.
pub struct OpencodeGoQuotaReader<T: HttpTransport> {
    config: OpencodeGoQuotaConfig,
    transport: T,
    state: Mutex<ProviderCacheState>,
}

impl<T: HttpTransport> OpencodeGoQuotaReader<T> {
    /// Creates a new [`OpencodeGoQuotaReader`].
    #[must_use]
    pub fn new(config: OpencodeGoQuotaConfig, transport: T) -> Self {
        Self {
            config,
            transport,
            state: Mutex::new(ProviderCacheState::default()),
        }
    }

    /// Returns a reference to the HTTP transport.
    #[must_use]
    pub fn transport(&self) -> &T {
        &self.transport
    }

    fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    fn read_api_key(&self) -> Option<String> {
        let data_home = self
            .config
            .xdg_data_home
            .clone()
            .unwrap_or_else(|| self.config.home_dir.join(".local").join("share"));
        let guard = SafePathGuard::new(&data_home).ok()?;
        let bytes = guard
            .read_regular_limited(Path::new("opencode/auth.json"), 256 * 1024)
            .ok()?;
        let parsed: Value = serde_json::from_slice(&bytes).ok()?;
        let key = parsed
            .get("opencode-go")
            .and_then(|v| v.get("key"))
            .and_then(Value::as_str)?
            .trim();
        if key.is_empty() {
            None
        } else {
            Some(key.to_owned())
        }
    }

    fn is_enabled_in_t3(&self) -> bool {
        let mut dirs = Vec::new();
        if let Some(ud) = &self.config.user_data_dir {
            dirs.push(ud.clone());
        }
        let std_ud = self.config.home_dir.join(".t3").join("userdata");
        if !dirs.iter().any(|d| d == &std_ud) {
            dirs.push(std_ud);
        }
        for ud in dirs {
            let Ok(guard) = SafePathGuard::new(&ud) else {
                continue;
            };
            let Ok(bytes) = guard.read_regular_limited(Path::new("settings.json"), 2 * 1024 * 1024)
            else {
                continue;
            };
            let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
                return true;
            };
            for field in ["providers", "providerInstances"] {
                if parsed
                    .get(field)
                    .and_then(|m| m.get("opencode"))
                    .and_then(|e| e.get("enabled"))
                    .and_then(Value::as_bool)
                    == Some(false)
                {
                    return false;
                }
            }
            return true;
        }
        true
    }

    /// Reads OpenCode Go quota via [`HttpTransport`] with credential-fingerprinted,
    /// generation-guarded cache and backoff isolation.
    pub fn read_opencode_go_quota(&self, force: bool) -> SingleProviderQuotaResponse {
        if self.config.check_t3_enabled && !self.is_enabled_in_t3() {
            if let Ok(mut st) = self.state.lock() {
                st.invalidate_for_key(Some(ProviderCacheKey {
                    credential_fingerprint: String::new(),
                    api_server_url: self.config.endpoint.clone(),
                    enabled: false,
                }));
            }
            return SingleProviderQuotaResponse {
                ok: true,
                available: false,
                cached: false,
                stale: false,
                reason: Some("disabled".to_owned()),
                provider: None,
            };
        }

        let Some(api_key) = self.read_api_key() else {
            if let Ok(mut st) = self.state.lock() {
                st.invalidate_for_key(None);
            }
            return SingleProviderQuotaResponse {
                ok: true,
                available: false,
                cached: false,
                stale: false,
                reason: Some("no_credentials".to_owned()),
                provider: None,
            };
        };

        let current_key = ProviderCacheKey {
            credential_fingerprint: sha256_hex(api_key.as_bytes()),
            api_server_url: self.config.endpoint.clone(),
            enabled: true,
        };
        let ts = self.now_ms();
        let req_gen = match self.state.lock() {
            Ok(mut st) => {
                st.ensure_key(&current_key);
                if ts < st.error_backoff_until {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: false,
                        cached: true,
                        stale: false,
                        reason: None,
                        provider: None,
                    };
                }
                if !force && ts < st.cache_expires_at {
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: st.cached_provider.is_some(),
                        cached: true,
                        stale: false,
                        reason: None,
                        provider: st.cached_provider.clone(),
                    };
                }
                st.generation
            }
            Err(_) => {
                return SingleProviderQuotaResponse {
                    ok: true,
                    available: false,
                    cached: false,
                    stale: false,
                    reason: Some("cache_unavailable".to_owned()),
                    provider: None,
                };
            }
        };

        let req = HttpRequest::get(&self.config.endpoint, self.config.timeout, 512 * 1024)
            .with_header("Authorization", format!("Bearer {api_key}"))
            .with_header("Accept", "application/json");

        match self.transport.request(&req) {
            Ok(resp) if resp.is_success() => {
                if let Ok(val) = resp.json::<Value>() {
                    let normalized = normalize_opencode_go_usage_response(&val, self.now_ms());
                    if let Ok(mut st) = self.state.lock() {
                        if st.generation != req_gen || st.key.as_ref() != Some(&current_key) {
                            return SingleProviderQuotaResponse {
                                ok: true,
                                available: false,
                                cached: false,
                                stale: false,
                                reason: Some("credentials_changed".to_owned()),
                                provider: None,
                            };
                        }
                        st.cached_provider = normalized.clone();
                        st.cache_expires_at =
                            self.now_ms().saturating_add(self.config.cache_ttl_ms);
                        st.error_backoff_until = 0;
                    }
                    return SingleProviderQuotaResponse {
                        ok: true,
                        available: normalized.is_some(),
                        cached: false,
                        stale: false,
                        reason: None,
                        provider: normalized,
                    };
                }
            }
            _ => {}
        }

        if let Ok(mut st) = self.state.lock() {
            if st.generation != req_gen || st.key.as_ref() != Some(&current_key) {
                return SingleProviderQuotaResponse {
                    ok: true,
                    available: false,
                    cached: false,
                    stale: false,
                    reason: Some("credentials_changed".to_owned()),
                    provider: None,
                };
            }
            st.cached_provider = None;
            st.cache_expires_at = 0;
            st.error_backoff_until = self.now_ms().saturating_add(self.config.error_backoff_ms);
        }
        SingleProviderQuotaResponse {
            ok: true,
            available: false,
            cached: false,
            stale: false,
            reason: None,
            provider: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Unified `quota:external` aggregator
// ---------------------------------------------------------------------------

/// Request payload aligned with `quota:external` in `src/backend.cjs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalQuotaRequest {
    /// Force-refresh Devin and OpenCode Go caches (NEVER bypasses AGY cooldown or manual gate).
    #[serde(default)]
    pub force: bool,
    /// Must be `true` to permit manual AGY CLI probing.
    #[serde(default)]
    pub manual_agy_probe: bool,
    /// Target Connect environment ID.
    pub environment_id: Option<String>,
    /// Observed Connect environment ID.
    pub observed_env_id: Option<String>,
    /// Explicit caller override to skip local AGY.
    #[serde(default)]
    pub skip_local_agy: bool,
    /// Whether native T3 already reported AGY quota for the observed environment.
    #[serde(default)]
    pub has_native_agy_quota: bool,
}

/// Aggregated response aligned with `quota:external`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalQuotaResponse {
    /// Always `true`.
    pub ok: bool,
    /// Combined quota providers (Devin + AGY + OpenCode Go).
    pub providers: Vec<QuotaProvider>,
    /// Local T3 environment UUID if present.
    pub t3_environment_id: String,
    /// Always `true`.
    pub agy_manual_only: bool,
    /// `true` when local AGY was skipped because the request targets a remote environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_skipped_remote: Option<bool>,
    /// `true` when AGY was skipped because native T3 already provides AGY quota locally.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_skipped_native: Option<bool>,
    /// `true` when an unlatched AGY binary can be manually probed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_can_probe: Option<bool>,
    /// Earliest AGY cooldown deadline in epoch ms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_cooldown_until: Option<u64>,
    /// `true` when AGY is latched off due to L2 model-turn detection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_latched: Option<bool>,
}

/// Unified external quota aggregator coordinating Devin, AGY, and OpenCode Go.
pub struct ExternalQuotaAggregator<R: AgyCommandRunner, TD: HttpTransport, TO: HttpTransport> {
    local_env_id: String,
    agy: AgyQuotaReader<R>,
    devin: DevinQuotaReader<TD>,
    opencode_go: OpencodeGoQuotaReader<TO>,
}

impl<R: AgyCommandRunner, TD: HttpTransport, TO: HttpTransport> ExternalQuotaAggregator<R, TD, TO> {
    /// Creates an aggregator with explicit local environment ID and sub-readers.
    #[must_use]
    pub fn new(
        local_env_id: impl Into<String>,
        agy: AgyQuotaReader<R>,
        devin: DevinQuotaReader<TD>,
        opencode_go: OpencodeGoQuotaReader<TO>,
    ) -> Self {
        Self {
            local_env_id: local_env_id.into(),
            agy,
            devin,
            opencode_go,
        }
    }

    /// Reads and aggregates external quotas aligned with `quota:external`.
    pub fn read_external_quotas(&self, req: &ExternalQuotaRequest) -> ExternalQuotaResponse {
        let local_env = self.local_env_id.trim();
        let target_env = req.environment_id.as_deref().unwrap_or("").trim();
        let observed = req
            .observed_env_id
            .as_deref()
            .or(req.environment_id.as_deref())
            .unwrap_or("")
            .trim();

        let is_remote_observed = !target_env.is_empty()
            && (local_env.is_empty() || !target_env.eq_ignore_ascii_case(local_env));
        let skip_local_agy = req.skip_local_agy || is_remote_observed;
        let skip_agy_for_native = !skip_local_agy
            && req.has_native_agy_quota
            && !local_env.is_empty()
            && !observed.is_empty()
            && observed.eq_ignore_ascii_case(local_env);
        let skip_agy = skip_local_agy || skip_agy_for_native;

        let opencode_env = if !target_env.is_empty() {
            target_env
        } else {
            observed
        };
        let is_opencode_remote = !opencode_env.is_empty()
            && (local_env.is_empty() || !opencode_env.eq_ignore_ascii_case(local_env));
        let skip_opencode_go = is_remote_observed || is_opencode_remote;

        let devin_res = self.devin.read_devin_quota(req.force);
        let agy_res = if skip_agy {
            None
        } else {
            Some(self.agy.read_agy_quotas(AgyProbeOptions {
                allow_probe: req.manual_agy_probe,
            }))
        };
        let opencode_res = if skip_opencode_go {
            None
        } else {
            Some(self.opencode_go.read_opencode_go_quota(req.force))
        };

        let mut providers = Vec::new();
        if devin_res.available
            && let Some(p) = devin_res.provider
        {
            providers.push(p);
        }
        if let Some(agy) = &agy_res
            && agy.available
        {
            providers.extend(agy.providers.clone());
        }
        if let Some(oc) = opencode_res
            && oc.available
            && let Some(p) = oc.provider
        {
            providers.push(p);
        }

        ExternalQuotaResponse {
            ok: true,
            providers,
            t3_environment_id: local_env.to_owned(),
            agy_manual_only: true,
            agy_skipped_remote: is_remote_observed.then_some(true),
            agy_skipped_native: skip_agy_for_native.then_some(true),
            agy_can_probe: agy_res.as_ref().and_then(|a| a.can_probe.then_some(true)),
            agy_cooldown_until: agy_res.as_ref().and_then(|a| a.cooldown_until),
            agy_latched: agy_res.as_ref().and_then(|a| a.latched.then_some(true)),
        }
    }
}

/// Reads the local T3 `environment-id` UUID file safely under `user_data_dir`.
#[must_use]
pub fn read_t3_environment_id(user_data_dir: &Path) -> String {
    static UUID_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Ok(guard) = SafePathGuard::new(user_data_dir) else {
        return String::new();
    };
    let Ok(bytes) = guard.read_regular_limited(Path::new("environment-id"), 128) else {
        return String::new();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return String::new();
    };
    let trimmed = text.trim();
    let is_uuid = UUID_RE
        .get_or_init(|| Regex::new(r"(?i)^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(trimmed));
    if is_uuid {
        trimmed.to_owned()
    } else {
        String::new()
    }
}

// ---------------------------------------------------------------------------
// Internal numeric & timestamp helpers
// ---------------------------------------------------------------------------

fn parse_finite_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.parse::<f64>().ok().filter(|f| f.is_finite())
            }
        }
        _ => None,
    }
}

fn parse_remaining_percent_to_used(val: Option<&Value>) -> Option<f64> {
    let rem = parse_finite_f64(val?)?;
    if !(0.0..=100.0).contains(&rem) {
        return None;
    }
    Some((((100.0 - rem) * 10.0).round() / 10.0).clamp(0.0, 100.0))
}

fn parse_timestamp_ms_value(val: &Value) -> Option<i64> {
    match val {
        Value::Number(n) => {
            let f = n.as_f64()?;
            if !f.is_finite() || f <= 0.0 {
                return None;
            }
            let ms = if f > 1e12 { f } else { f * 1000.0 };
            Some(ms.round() as i64)
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if trimmed.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                let f = trimmed.parse::<f64>().ok()?;
                if !f.is_finite() || f <= 0.0 {
                    return None;
                }
                let ms = if f > 1e12 { f } else { f * 1000.0 };
                return Some(ms.round() as i64);
            }
            crate::parse_iso_utc_ms(trimmed)
        }
        _ => None,
    }
}

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_transport::{HttpResponse, MockHttpTransport};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "t3-control-quota-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn setup_fake_agy_fixture(root: &Path, clock: Arc<AtomicU64>) -> T3Result<AgyQuotaConfig> {
        let base = root.join(".t3");
        let ud = base.join("userdata");
        let tools = base.join("tools");
        let plugin = base.join("hud-plugin");
        fs::create_dir_all(&ud)?;
        fs::create_dir_all(&plugin)?;

        let instance_id = "antigravity";
        let key = sha256_hex(instance_id.as_bytes());
        let profile = ud.join("providers").join("antigravity").join(key);
        fs::create_dir_all(&profile)?;

        let settings = serde_json::json!({
            "providerInstances": {
                "antigravity": {
                    "driver": "antigravity",
                    "displayName": "AGY Main",
                    "enabled": true
                }
            }
        });
        fs::write(
            ud.join("settings.json"),
            serde_json::to_vec(&settings).map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;

        let mut cfg = AgyQuotaConfig::with_base_dir(&base);
        let release_id = "a".repeat(64);
        let arch_dir = tools
            .join("antigravity-acp")
            .join(format!("{}-{}", cfg.platform, cfg.arch));
        let ver_dir = arch_dir.join("versions").join(&release_id);
        fs::create_dir_all(&ver_dir)?;

        let fake_bin = ver_dir.join("agy");
        fs::write(&fake_bin, b"#!/bin/sh\n")?;
        #[cfg(unix)]
        fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755))?;

        fs::write(
            arch_dir.join("active.json"),
            serde_json::to_vec(&serde_json::json!({ "releaseId": release_id }))
                .map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;
        fs::write(
            ver_dir.join(".install-complete.json"),
            serde_json::to_vec(&serde_json::json!({
                "releaseId": release_id,
                "version": "1.2.0",
                "executable": { "name": "agy", "bytes": 10 }
            }))
            .map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;

        cfg.base_env = BTreeMap::from([
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            (
                "AWS_SECRET_ACCESS_KEY".to_owned(),
                "must-not-leak".to_owned(),
            ),
        ]);
        cfg.clock = Arc::new(move || clock.load(Ordering::SeqCst));
        Ok(cfg)
    }

    #[test]
    fn agy_default_allow_probe_false_spawns_zero_processes() -> T3Result<()> {
        const { assert!(SUPPORTS_MANUAL_PROBE_GATE) };
        let dir = TempDir::new("agy-default")?;
        let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
        let cfg = setup_fake_agy_fixture(&dir.0, clock)?;
        let reader = AgyQuotaReader::new(cfg, MockAgyCommandRunner::new());

        let res = reader.read_agy_quotas(AgyProbeOptions::default());
        assert!(res.ok);
        assert!(res.manual_only);
        assert!(res.cached);
        assert!(res.can_probe);
        assert!(!res.latched);
        assert_eq!(reader.runner().spawn_count(), 0);
        Ok(())
    }

    #[test]
    fn agy_manual_probe_enforces_l1_l4_and_600s_cooldown() -> T3Result<()> {
        let dir = TempDir::new("agy-cooldown")?;
        let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
        let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;
        let runner = MockAgyCommandRunner::new();
        runner.push_output(AgyCliOutput {
            exit_code: Some(0),
            stdout: "antigravity cli 1.2.3\n".to_owned(),
            ..AgyCliOutput::default()
        });
        runner.push_output(AgyCliOutput {
            exit_code: Some(0),
            stdout: serde_json::json!({
                "status": "SUCCESS",
                "command": {
                    "name": "usage",
                    "data": {
                        "groups": [{
                            "id": "gemini",
                            "name": "Gemini",
                            "buckets": [
                                { "id": "gemini-5h", "window": "5h", "remaining_fraction": 0.75 },
                                { "id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.5 }
                            ]
                        }]
                    }
                }
            })
            .to_string(),
            ..AgyCliOutput::default()
        });

        let reader = AgyQuotaReader::new(cfg, runner);
        let first = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(first.available);
        assert!(!first.cached);
        assert_eq!(first.providers.len(), 1);
        assert_eq!(first.providers[0].usage_limits.windows.len(), 2);
        assert_eq!(
            first.providers[0].usage_limits.windows[0].used_percent,
            25.0
        );
        assert_eq!(
            first.cooldown_until,
            Some(1_760_000_000_000 + AGY_CACHE_TTL_MS)
        );
        assert_eq!(reader.runner().spawn_count(), 2);

        // Verify L4 minimal env & closed stdin (secret stripped, NO_BROWSER=1, GEMINI_HOME set).
        let invs = reader.runner().invocations();
        assert!(invs[1].stdin_closed);
        assert_eq!(invs[1].env.get("NO_BROWSER").map(String::as_str), Some("1"));
        assert!(!invs[1].env.contains_key("AWS_SECRET_ACCESS_KEY"));
        assert!(invs[1].env.contains_key("GEMINI_HOME"));

        // Second probe within 600s cooldown must NOT spawn again!
        clock.fetch_add(100_000, Ordering::SeqCst);
        let second = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(second.available);
        assert!(second.cached);
        assert_eq!(reader.runner().spawn_count(), 2);
        Ok(())
    }

    #[test]
    fn agy_l2_model_turn_immediately_persists_latch() -> T3Result<()> {
        let dir = TempDir::new("agy-latch")?;
        let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
        let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;
        let latch_file = cfg.plugin_dir.join("run").join(AGY_LATCH_FILE);
        let runner = MockAgyCommandRunner::new();
        runner.push_output(AgyCliOutput {
            exit_code: Some(0),
            stdout: "1.2.3\n".to_owned(),
            ..AgyCliOutput::default()
        });
        runner.push_output(AgyCliOutput {
            exit_code: Some(0),
            stdout: r#"{"num_turns":1,"conversation_id":"conv-danger"}"#.to_owned(),
            ..AgyCliOutput::default()
        });

        let reader = AgyQuotaReader::new(cfg, runner);
        let res = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(!res.available);
        assert!(res.latched);
        assert!(!res.can_probe);
        assert!(latch_file.is_file());

        // Even after cooldown expires, latched binary must never be spawned again.
        clock.fetch_add(1_000_000, Ordering::SeqCst);
        let after = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(after.latched);
        assert!(!after.can_probe);
        assert_eq!(reader.runner().spawn_count(), 2);
        Ok(())
    }

    #[test]
    fn devin_opencode_and_external_quota_aggregator_respect_native_and_remote_skips() -> T3Result<()>
    {
        let dir = TempDir::new("ext-agg")?;
        let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
        let agy_cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;

        // Devin credentials.toml
        let devin_dir = dir.0.join(".local").join("share").join("devin");
        fs::create_dir_all(&devin_dir)?;
        fs::write(
            devin_dir.join("credentials.toml"),
            "windsurf_api_key = \"devin-key-1\"\napi_server_url = \"https://server.codeium.com\"\n",
        )?;

        // OpenCode Go auth.json
        let oc_dir = dir.0.join(".local").join("share").join("opencode");
        fs::create_dir_all(&oc_dir)?;
        fs::write(
            oc_dir.join("auth.json"),
            r#"{"opencode-go":{"key":"oc-token-1"}}"#,
        )?;

        let devin_http = MockHttpTransport::new();
        devin_http.push_json(
            200,
            &serde_json::json!({
                "userStatus": {
                    "planStatus": {
                        "planInfo": { "planName": "Team" },
                        "weeklyQuotaRemainingPercent": 60,
                        "dailyQuotaRemainingPercent": 80
                    }
                }
            }),
        );

        let oc_http = MockHttpTransport::new();
        oc_http.push_json(
            200,
            &serde_json::json!({
                "usage": {
                    "weekly": { "percent": 32.5, "resetsAt": 1760500000 },
                    "rolling": { "remainingPercent": 70 }
                }
            }),
        );

        let mut devin_cfg = DevinQuotaConfig::with_home_dir(&dir.0);
        devin_cfg.check_t3_enabled = false;
        devin_cfg.clock = Arc::new({
            let c = Arc::clone(&clock);
            move || c.load(Ordering::SeqCst)
        });

        let mut oc_cfg = OpencodeGoQuotaConfig::with_home_dir(&dir.0);
        oc_cfg.check_t3_enabled = false;
        oc_cfg.clock = Arc::new({
            let c = Arc::clone(&clock);
            move || c.load(Ordering::SeqCst)
        });

        let agg = ExternalQuotaAggregator::new(
            "11111111-2222-4333-8444-555555555555",
            AgyQuotaReader::new(agy_cfg, MockAgyCommandRunner::new()),
            DevinQuotaReader::new(devin_cfg, devin_http),
            OpencodeGoQuotaReader::new(oc_cfg, oc_http),
        );

        // 1. Local with native AGY present -> skips AGY, returns Devin + OpenCode Go.
        let native_skip = agg.read_external_quotas(&ExternalQuotaRequest {
            force: false,
            manual_agy_probe: true,
            environment_id: Some("11111111-2222-4333-8444-555555555555".to_owned()),
            observed_env_id: Some("11111111-2222-4333-8444-555555555555".to_owned()),
            skip_local_agy: false,
            has_native_agy_quota: true,
        });
        assert_eq!(native_skip.agy_skipped_native, Some(true));
        assert_eq!(native_skip.providers.len(), 2);
        assert_eq!(native_skip.providers[0].driver, "devin");
        assert_eq!(
            native_skip.providers[0].usage_limits.windows[0].used_percent,
            40.0
        );
        assert_eq!(native_skip.providers[1].driver, "opencode");
        assert_eq!(
            native_skip.providers[1].usage_limits.windows[1].used_percent,
            30.0
        );

        // 2. Remote environment -> skips both local AGY and OpenCode Go.
        let remote = agg.read_external_quotas(&ExternalQuotaRequest {
            force: false,
            manual_agy_probe: true,
            environment_id: Some("99999999-2222-4333-8444-555555555555".to_owned()),
            observed_env_id: None,
            skip_local_agy: false,
            has_native_agy_quota: false,
        });
        assert_eq!(remote.agy_skipped_remote, Some(true));
        assert_eq!(remote.providers.len(), 1);
        assert_eq!(remote.providers[0].driver, "devin");
        Ok(())
    }

    #[test]
    fn devin_credentials_rejects_http_url() {
        let bad = "windsurf_api_key = \"k\"\napi_server_url = \"http://insecure.example.com\"\n";
        assert!(parse_devin_credentials_toml(bad).is_none());

        let good_default = "windsurf_api_key = \"k\"\n";
        let parsed = parse_devin_credentials_toml(good_default);
        assert!(parsed.is_some());
        if let Some(c) = parsed {
            assert_eq!(c.server_url, DEVIN_DEFAULT_SERVER_URL);
        }
    }

    #[test]
    fn agy_l1_rejects_old_version_and_l3_backs_off_600s_on_signed_out() -> T3Result<()> {
        let dir = TempDir::new("agy-l1-l3")?;
        let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
        let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;
        let runner = MockAgyCommandRunner::new();
        // L1: version 1.1.10 (< 1.1.11) must abort before running `/usage`.
        runner.push_output(AgyCliOutput {
            exit_code: Some(0),
            stdout: "agy 1.1.10\n".to_owned(),
            ..AgyCliOutput::default()
        });
        let reader = AgyQuotaReader::new(cfg, runner);
        let l1_res = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(!l1_res.available);
        assert_eq!(reader.runner().spawn_count(), 1);
        assert_eq!(
            l1_res.cooldown_until,
            Some(1_760_000_000_000 + AGY_ERROR_BACKOFF_MS)
        );

        // Advance past error backoff, return valid version >= 1.1.11, then signed-out output -> L3 600s backoff!
        clock.fetch_add(AGY_ERROR_BACKOFF_MS + 1000, Ordering::SeqCst);
        let now_l3 = clock.load(Ordering::SeqCst);
        reader.runner().push_output(AgyCliOutput {
            exit_code: Some(0),
            stdout: "agy 1.1.11\n".to_owned(),
            ..AgyCliOutput::default()
        });
        reader.runner().push_output(AgyCliOutput {
            exit_code: Some(1),
            stderr: "Authentication required. Please visit the URL to sign in.\n".to_owned(),
            ..AgyCliOutput::default()
        });
        let l3_res = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(!l3_res.available);
        assert!(!l3_res.latched);
        assert_eq!(
            l3_res.cooldown_until,
            Some(now_l3 + AGY_SIGNED_OUT_BACKOFF_MS)
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn system_agy_runner_kills_process_group_live_on_l2_and_l3_without_waiting_timeout()
    -> T3Result<()> {
        let dir = TempDir::new("agy-live-kill")?;
        let pid_file = dir.0.join("grandchild.pid");
        let runner = SystemAgyCommandRunner;

        // 1. Live L2 model-turn kill: spawns a background grandchild holding stdout open,
        //    prints `{"num_turns":1}` and sleeps 20s; runner MUST SIGKILL the entire PGID fast!
        let script_l2 = format!(
            "sleep 20 & echo $! > {}; printf '{{\"num_turns\":1}}\\n'; sleep 20",
            pid_file.display()
        );
        let started = Instant::now();
        let out_l2 = runner.run(&AgyCliInvocation {
            bin_path: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_owned(), script_l2],
            env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
            timeout: Duration::from_secs(15),
            max_bytes: MAX_OUTPUT_BYTES,
            stdin_closed: true,
        })?;
        let elapsed_l2 = started.elapsed();
        assert!(out_l2.model_turn_detected);
        assert!(!out_l2.timed_out);
        assert!(elapsed_l2 < Duration::from_secs(3));

        // Verify grandchild in the process group was also killed!
        if let Ok(raw_pid) = fs::read_to_string(&pid_file)
            && let Ok(gpid) = raw_pid.trim().parse::<i32>()
        {
            thread::sleep(Duration::from_millis(50));
            // SAFETY: signal-0 liveness probe does not deliver any signal.
            let alive = unsafe { libc::kill(gpid as libc::pid_t, 0) } == 0;
            assert!(!alive, "grandchild process in PGID must be terminated");
        }

        // 2. Live L3 signed-out kill: prints interactive sign-in prompt then sleeps 20s.
        let started_l3 = Instant::now();
        let out_l3 = runner.run(&AgyCliInvocation {
            bin_path: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".to_owned(),
                "echo 'Authentication required. Please visit the URL' >&2; sleep 20".to_owned(),
            ],
            env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
            timeout: Duration::from_secs(15),
            max_bytes: MAX_OUTPUT_BYTES,
            stdin_closed: true,
        })?;
        assert!(out_l3.signed_out_detected);
        assert!(!out_l3.timed_out);
        assert!(started_l3.elapsed() < Duration::from_secs(3));
        Ok(())
    }

    #[test]
    fn agy_persist_latch_failure_propagates_and_blocks_subsequent_probes() -> T3Result<()> {
        let dir = TempDir::new("agy-latch-fail")?;
        let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
        let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;
        let run_dir = cfg.plugin_dir.join("run");
        fs::create_dir_all(&run_dir)?;

        // Place a directory at `agy-quota-latch.json` during the `/usage` run so
        // `persist_latch` fails to write the latch file!
        struct SabotageLatchRunner {
            latch_path: PathBuf,
            calls: AtomicUsize,
        }
        impl AgyCommandRunner for SabotageLatchRunner {
            fn run(&self, _inv: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok(AgyCliOutput {
                        exit_code: Some(0),
                        stdout: "agy 1.2.3\n".to_owned(),
                        ..AgyCliOutput::default()
                    })
                } else {
                    let _ = fs::create_dir_all(&self.latch_path);
                    Ok(AgyCliOutput {
                        exit_code: Some(0),
                        stdout: r#"{"num_turns":1,"conversation_id":"danger"}"#.to_owned(),
                        ..AgyCliOutput::default()
                    })
                }
            }
        }

        let runner = SabotageLatchRunner {
            latch_path: run_dir.join(AGY_LATCH_FILE),
            calls: AtomicUsize::new(0),
        };
        let reader = AgyQuotaReader::new(cfg, runner);
        let first = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(!first.ok);
        assert!(first.latched);
        assert!(!first.can_probe);
        assert_eq!(first.reason.as_deref(), Some("latch_persist_failed"));

        // Even if the obstructing directory is removed and clock advances, memory latch +
        // persist-failure latch MUST keep blocking all future probes!
        let _ = fs::remove_dir_all(&reader.runner().latch_path);
        clock.fetch_add(1_000_000, Ordering::SeqCst);
        let second = reader.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(!second.ok);
        assert!(second.latched);
        assert!(!second.can_probe);
        assert_eq!(reader.runner().calls.load(Ordering::SeqCst), 2);
        Ok(())
    }

    #[test]
    fn agy_rechecks_config_before_usage_spawn_and_honors_node_lock() -> T3Result<()> {
        let dir = TempDir::new("agy-precheck-lock")?;
        let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
        let cfg = setup_fake_agy_fixture(&dir.0, Arc::clone(&clock))?;

        // 1. Live Node lock `run/agy-quota.lock` blocks probe with zero spawns.
        let lock_dir = cfg.plugin_dir.join("run").join(AGY_LOCK_FILE);
        fs::create_dir_all(&lock_dir)?;
        let live_marker = format!(
            "owner-{}-11111111-2222-4333-8444-555555555555",
            std::process::id()
        );
        fs::write(lock_dir.join(&live_marker), b"")?;

        let reader_locked = AgyQuotaReader::new(cfg.clone(), MockAgyCommandRunner::new());
        let locked_res = reader_locked.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert!(locked_res.ok);
        assert_eq!(reader_locked.runner().spawn_count(), 0);
        fs::remove_dir_all(&lock_dir)?;

        // 2. Disabling `agyCliQuotaEnabled` between `--version` and `/usage` aborts `/usage` spawn!
        struct DisableMidProbeRunner {
            config_json: PathBuf,
            calls: AtomicUsize,
        }
        impl AgyCommandRunner for DisableMidProbeRunner {
            fn run(&self, _inv: &AgyCliInvocation) -> T3Result<AgyCliOutput> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let _ = fs::write(&self.config_json, r#"{"agyCliQuotaEnabled":false}"#);
                Ok(AgyCliOutput {
                    exit_code: Some(0),
                    stdout: "agy 1.2.3\n".to_owned(),
                    ..AgyCliOutput::default()
                })
            }
        }
        let mid_runner = DisableMidProbeRunner {
            config_json: cfg.plugin_dir.join("config.json"),
            calls: AtomicUsize::new(0),
        };
        let reader_mid = AgyQuotaReader::new(cfg, mid_runner);
        let mid_res = reader_mid.read_agy_quotas(AgyProbeOptions { allow_probe: true });
        assert_eq!(mid_res.reason.as_deref(), Some("disabled_by_config"));
        assert_eq!(reader_mid.runner().calls.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn devin_and_opencode_prevent_cross_account_cache_pollution_and_stale_gen_races() -> T3Result<()>
    {
        use std::sync::mpsc;

        // 1. Devin: switch account -> failure MUST NOT return Account A's cached provider!
        let dir = TempDir::new("quota-fp-gen")?;
        let clock = Arc::new(AtomicU64::new(1_760_000_000_000));
        let devin_dir = dir.0.join(".local").join("share").join("devin");
        fs::create_dir_all(&devin_dir)?;
        let creds_path = devin_dir.join("credentials.toml");
        fs::write(
            &creds_path,
            "windsurf_api_key = \"acct-A\"\napi_server_url = \"https://server.codeium.com\"\n",
        )?;

        let http = MockHttpTransport::new();
        http.push_json(
            200,
            &serde_json::json!({
                "userStatus": { "planStatus": {
                    "planInfo": { "planName": "AccountA" },
                    "weeklyQuotaRemainingPercent": 90
                }}
            }),
        );
        http.push_response(500, vec![], b"upstream error".to_vec());

        let mut dcfg = DevinQuotaConfig::with_home_dir(&dir.0);
        dcfg.check_t3_enabled = false;
        dcfg.clock = Arc::new({
            let c = Arc::clone(&clock);
            move || c.load(Ordering::SeqCst)
        });
        let devin = DevinQuotaReader::new(dcfg, http);

        let r_a = devin.read_devin_quota(false);
        assert!(r_a.available);
        assert_eq!(
            r_a.provider.as_ref().and_then(|p| p.plan_name.as_deref()),
            Some("AccountA")
        );

        // Switch credentials to Account B within TTL window -> MUST NOT return Account A cache!
        fs::write(
            &creds_path,
            "windsurf_api_key = \"acct-B\"\napi_server_url = \"https://server.codeium.com\"\n",
        )?;
        let r_b_fail = devin.read_devin_quota(false);
        assert!(!r_b_fail.available);
        assert!(r_b_fail.provider.is_none());

        // 2. Concurrent generation race on Devin: slow request for Account A completes AFTER
        //    Account B has already succeeded -> old Account A response MUST be discarded!
        struct GatedDevinTransport {
            started_tx: Mutex<Option<mpsc::Sender<()>>>,
            release_rx: Mutex<Option<mpsc::Receiver<()>>>,
        }
        impl HttpTransport for GatedDevinTransport {
            fn request(&self, req: &HttpRequest) -> T3Result<HttpResponse> {
                let body_str = req
                    .body
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                if body_str.contains("acct-slow-A") {
                    if let Ok(mut tx) = self.started_tx.lock()
                        && let Some(sender) = tx.take()
                    {
                        let _ = sender.send(());
                    }
                    if let Ok(mut rx) = self.release_rx.lock()
                        && let Some(receiver) = rx.take()
                    {
                        let _ = receiver.recv();
                    }
                    let json = serde_json::json!({
                        "userStatus": { "planStatus": {
                            "planInfo": { "planName": "StaleA" },
                            "weeklyQuotaRemainingPercent": 10
                        }}
                    });
                    return Ok(HttpResponse {
                        status: 200,
                        headers: vec![],
                        body: serde_json::to_vec(&json).unwrap_or_default(),
                    });
                }
                let json = serde_json::json!({
                    "userStatus": { "planStatus": {
                        "planInfo": { "planName": "FreshB" },
                        "weeklyQuotaRemainingPercent": 80
                    }}
                });
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: serde_json::to_vec(&json).unwrap_or_default(),
                })
            }
        }

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        fs::write(&creds_path, "windsurf_api_key = \"acct-slow-A\"\n")?;

        let mut dcfg2 = DevinQuotaConfig::with_home_dir(&dir.0);
        dcfg2.check_t3_enabled = false;
        dcfg2.clock = Arc::new(move || clock.load(Ordering::SeqCst));
        let devin_race = Arc::new(DevinQuotaReader::new(
            dcfg2,
            GatedDevinTransport {
                started_tx: Mutex::new(Some(started_tx)),
                release_rx: Mutex::new(Some(release_rx)),
            },
        ));

        let d_t1 = Arc::clone(&devin_race);
        let t1 = thread::spawn(move || d_t1.read_devin_quota(false));
        let _ = started_rx.recv();

        // Switch credentials to Account B and fetch fresh Account B quota while A is in flight.
        fs::write(&creds_path, "windsurf_api_key = \"acct-fast-B\"\n")?;
        let r_b = devin_race.read_devin_quota(false);
        assert_eq!(
            r_b.provider.as_ref().and_then(|p| p.plan_name.as_deref()),
            Some("FreshB")
        );

        // Now let slow Account A finish -> must be discarded and NEVER pollute Account B cache!
        let _ = release_tx.send(());
        let r_stale_a = t1
            .join()
            .map_err(|_| T3Error::Other("race thread panicked".to_owned()))?;
        assert!(!r_stale_a.available);
        assert_eq!(r_stale_a.reason.as_deref(), Some("credentials_changed"));

        let r_b_cached = devin_race.read_devin_quota(false);
        assert!(r_b_cached.cached);
        assert_eq!(
            r_b_cached
                .provider
                .as_ref()
                .and_then(|p| p.plan_name.as_deref()),
            Some("FreshB")
        );

        // 3. OpenCode Go: switching key clears prior error backoff immediately and never leaks cache.
        let oc_dir = dir.0.join(".local").join("share").join("opencode");
        fs::create_dir_all(&oc_dir)?;
        let auth_path = oc_dir.join("auth.json");
        fs::write(&auth_path, r#"{"opencode-go":{"key":"oc-key-1"}}"#)?;

        let oc_http = MockHttpTransport::new();
        oc_http.push_response(500, vec![], b"fail-1".to_vec());
        oc_http.push_json(
            200,
            &serde_json::json!({ "usage": { "weekly": { "percent": 15.0 } } }),
        );
        let mut ocfg = OpencodeGoQuotaConfig::with_home_dir(&dir.0);
        ocfg.check_t3_enabled = false;
        let oc = OpencodeGoQuotaReader::new(ocfg, oc_http);

        let oc_fail = oc.read_opencode_go_quota(false);
        assert!(!oc_fail.available);
        // Same key is in backoff -> 0 extra HTTP requests.
        let oc_backoff = oc.read_opencode_go_quota(false);
        assert!(oc_backoff.cached);
        assert!(!oc_backoff.available);
        assert_eq!(oc.transport().recorded_requests().len(), 1);

        // Switch OpenCode key -> generation increments, backoff clears, new account fetches cleanly!
        fs::write(&auth_path, r#"{"opencode-go":{"key":"oc-key-2"}}"#)?;
        let oc_ok = oc.read_opencode_go_quota(false);
        assert!(oc_ok.available);
        assert_eq!(oc.transport().recorded_requests().len(), 2);

        // 4. Disabling Devin in T3 settings clears cache so re-enabling + failure never leaks old data.
        let ud = dir.0.join(".t3").join("userdata");
        fs::create_dir_all(&ud)?;
        fs::write(
            ud.join("settings.json"),
            r#"{"providers":{"acpRegistry_devin":{"enabled":true}}}"#,
        )?;
        fs::write(&creds_path, "windsurf_api_key = \"acct-toggle\"\n")?;
        let d_http = MockHttpTransport::new();
        d_http.push_json(
            200,
            &serde_json::json!({
                "userStatus": { "planStatus": {
                    "planInfo": { "planName": "BeforeDisable" },
                    "weeklyQuotaRemainingPercent": 50
                }}
            }),
        );
        d_http.push_response(503, vec![], b"down".to_vec());
        let d_toggle = DevinQuotaReader::new(DevinQuotaConfig::with_home_dir(&dir.0), d_http);
        assert!(d_toggle.read_devin_quota(false).available);

        fs::write(
            ud.join("settings.json"),
            r#"{"providers":{"acpRegistry_devin":{"enabled":false}}}"#,
        )?;
        let dis = d_toggle.read_devin_quota(false);
        assert!(!dis.available);
        assert_eq!(dis.reason.as_deref(), Some("disabled"));

        fs::write(
            ud.join("settings.json"),
            r#"{"providers":{"acpRegistry_devin":{"enabled":true}}}"#,
        )?;
        let after_reenable = d_toggle.read_devin_quota(false);
        assert!(!after_reenable.available);
        assert!(after_reenable.provider.is_none());
        Ok(())
    }
}
