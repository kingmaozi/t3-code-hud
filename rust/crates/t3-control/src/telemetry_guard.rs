//! Official telemetry opt-out guard with native macOS `sysctl(KERN_PROCARGS2)`
//! process environment inspection (zero Python subprocess fork).
//!
//! Aligned with `src/hub-telemetry-guard.cjs`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use t3_core::{SafePathGuard, T3Error, T3Result};

/// Environment variables injected into T3 launches to opt out of official telemetry.
pub const OPT_OUT_ENV: [(&str, &str); 3] = [
    ("T3CODE_TELEMETRY_ENABLED", "false"),
    ("T3CODE_OTEL_SDK_DISABLED", "true"),
    ("OTEL_SDK_DISABLED", "true"),
];

/// Allowlisted environment keys extracted from a target process.
pub const PROCESS_ENV_ALLOWLIST: [&str; 4] = [
    "T3CODE_TELEMETRY_ENABLED",
    "T3CODE_OTEL_SDK_DISABLED",
    "OTEL_SDK_DISABLED",
    "T3CODE_HOME",
];

/// Launch receipt filename under `<plugin_dir>/run/`.
pub const LAUNCH_RECEIPT_FILE: &str = "official-telemetry-launch.json";
/// macOS enterprise policy path checked for forced telemetry lock-off.
pub const DEFAULT_POLICY_PATH: &str = "/Library/Application Support/T3Code/policy.json";

const CONFIG_KEY_MAIN: &str = "disableOfficialTelemetry";
const CONFIG_KEY_SYNC: &str = "syncShellProfileTelemetryOptOut";
const PROFILE_BEGIN: &str = "# >>> t3-hub official-telemetry-opt-out >>>";
const PROFILE_END: &str = "# <<< t3-hub official-telemetry-opt-out <<<";
const PROFILE_JOIN: &str = "# HUD added the preceding line break";
const PRODUCT_EXPORT: &str = "export T3CODE_TELEMETRY_ENABLED=false";

/// Evaluated telemetry opt-out flags derived from process environment variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOptOutFlags {
    /// `T3CODE_TELEMETRY_ENABLED == "false"`.
    pub product_off: bool,
    /// `T3CODE_OTEL_SDK_DISABLED` truthy, or unset/neutral with `OTEL_SDK_DISABLED == "true"`.
    pub otel_off: bool,
}

/// Evaluates `productOff` and `otelOff` from an environment map matching `optOutFlags`.
#[must_use]
pub fn opt_out_flags(env: &BTreeMap<String, String>) -> TelemetryOptOutFlags {
    let norm = |name: &str| -> String {
        env.get(name)
            .map(|v| v.trim().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let t3_otel = norm("T3CODE_OTEL_SDK_DISABLED");
    let t3_otel_true = matches!(t3_otel.as_str(), "true" | "yes" | "on" | "1" | "y");
    let t3_otel_false = matches!(t3_otel.as_str(), "false" | "no" | "off" | "0" | "n");
    let otel_off = t3_otel_true || (!t3_otel_false && norm("OTEL_SDK_DISABLED") == "true");
    let product_off = norm("T3CODE_TELEMETRY_ENABLED") == "false";
    TelemetryOptOutFlags {
        product_off,
        otel_off,
    }
}

/// Parsed process executable path and filtered environment block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProcessEnv {
    /// Executable path extracted from `KERN_PROCARGS2` or `/proc/<pid>/exe`.
    pub exec_path: Option<String>,
    /// Filtered `KEY=VALUE` entries matching the allowlist.
    pub env: BTreeMap<String, String>,
    /// Total count of valid `KEY=VALUE` environment entries observed in the process.
    pub env_count: usize,
}

fn is_valid_env_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Parses a macOS `sysctl(KERN_PROCARGS2)` binary buffer strictly separating
/// `argc`, `exec_path`, 64-bit alignment padding, `argc` `argv` strings, and
/// NUL-delimited `envp` entries.
///
/// Returns `None` on truncation, invalid `argc`, non-zero alignment padding,
/// or absence of real `KEY=VALUE` environment entries.
#[must_use]
pub fn parse_kern_procargs2_buffer(raw: &[u8], allowlist: &[&str]) -> Option<ParsedProcessEnv> {
    if raw.len() < 6 {
        return None;
    }
    let argc = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    if !(1..=65536).contains(&argc) {
        return None;
    }

    let exec_rel_end = raw[4..].iter().position(|&b| b == 0)?;
    if exec_rel_end == 0 {
        return None;
    }
    let end_exec = 4 + exec_rel_end;
    let exec_path = String::from_utf8_lossy(&raw[4..end_exec]).into_owned();

    // XNU aligns the executable path (including its NUL terminator) to 8 bytes (64-bit pointer).
    let exec_with_nul = (end_exec - 4) + 1;
    let aligned_exec = exec_with_nul.div_ceil(8) * 8;
    let mut pos = 4 + aligned_exec;
    if pos >= raw.len() {
        return None;
    }
    if raw[end_exec + 1..pos].iter().any(|&b| b != 0) {
        return None;
    }

    // Consume exactly `argc` NUL-terminated argv strings (never inspect argv as env).
    for _ in 0..argc {
        let rel_nul = raw[pos..].iter().position(|&b| b == 0)?;
        pos += rel_nul + 1;
    }

    let mut env = BTreeMap::new();
    let mut env_count = 0usize;
    while pos < raw.len() {
        if raw[pos] == 0 {
            // Padding or applev separator marks the end of envp.
            break;
        }
        let rel_nul = raw[pos..].iter().position(|&b| b == 0)?;
        let entry_bytes = &raw[pos..pos + rel_nul];
        pos += rel_nul + 1;

        let entry = String::from_utf8_lossy(entry_bytes);
        if let Some((key, val)) = entry.split_once('=')
            && is_valid_env_key(key)
        {
            env_count += 1;
            if allowlist.contains(&key) {
                env.insert(key.to_owned(), val.to_owned());
            }
        }
    }

    if pos >= raw.len() || env_count == 0 {
        return None;
    }

    Some(ParsedProcessEnv {
        exec_path: Some(exec_path),
        env,
        env_count,
    })
}

/// Parses a NUL-delimited `/proc/<pid>/environ` buffer requiring a trailing NUL.
#[must_use]
pub fn parse_nul_environ_buffer(raw: &[u8], allowlist: &[&str]) -> Option<ParsedProcessEnv> {
    if raw.is_empty() || raw.last() != Some(&0) {
        return None;
    }
    let mut env = BTreeMap::new();
    let mut env_count = 0usize;
    let mut pos = 0usize;
    while pos < raw.len() {
        let rel_nul = raw[pos..].iter().position(|&b| b == 0)?;
        if rel_nul == 0 {
            pos += 1;
            continue;
        }
        let entry = String::from_utf8_lossy(&raw[pos..pos + rel_nul]);
        pos += rel_nul + 1;
        if let Some((key, val)) = entry.split_once('=')
            && is_valid_env_key(key)
        {
            env_count += 1;
            if allowlist.contains(&key) {
                env.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    if env_count == 0 {
        return None;
    }
    Some(ParsedProcessEnv {
        exec_path: None,
        env,
        env_count,
    })
}

/// Reads the raw `KERN_PROCARGS2` buffer for `pid` directly from the macOS XNU kernel
/// via `libc::sysctl` (zero subprocess forks).
#[cfg(target_os = "macos")]
pub fn read_macos_procargs2_raw(pid: i32) -> T3Result<Vec<u8>> {
    if pid <= 0 {
        return Err(T3Error::Protocol(format!("invalid pid: {pid}")));
    }
    let mut mib: [libc::c_int; 3] = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    let mut size: libc::size_t = 0;

    // SAFETY: `mib` is a valid 3-element `CTL_KERN / KERN_PROCARGS2 / pid` array,
    // `oldp` is null to query the required buffer length, and `oldlenp` points to
    // initialized writable `size_t` storage.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size < 6 {
        return Err(T3Error::Io(std::io::Error::last_os_error()));
    }

    let mut buf_len = size.saturating_add(65536);
    for _ in 0..3 {
        let mut buf = vec![0u8; buf_len];
        let mut out_len: libc::size_t = buf_len;
        // SAFETY: `mib` is valid for 3 `c_int` elements, `buf` points to `buf_len`
        // writable bytes, and `out_len` holds `buf_len` on entry and receives the
        // kernel-written byte count on return.
        let rc2 = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast::<libc::c_void>(),
                &mut out_len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc2 == 0 && out_len < buf_len && out_len >= 6 {
            buf.truncate(out_len);
            return Ok(buf);
        }
        buf_len = buf_len.saturating_mul(2);
    }

    Err(T3Error::Other(format!(
        "sysctl KERN_PROCARGS2 did not stabilize for pid {pid}"
    )))
}

/// Non-macOS graceful fallback for `KERN_PROCARGS2`.
#[cfg(not(target_os = "macos"))]
pub fn read_macos_procargs2_raw(_pid: i32) -> T3Result<Vec<u8>> {
    Err(T3Error::Other(
        "KERN_PROCARGS2 sysctl is only supported on macOS".to_owned(),
    ))
}

/// Verified snapshot of a live process's environment and start identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessEnvInfo {
    /// Process ID.
    pub pid: i32,
    /// Stable process start timestamp token (`lstart`).
    pub started: String,
    /// Executable path if available.
    pub exec_path: Option<String>,
    /// Filtered environment variables.
    pub env: BTreeMap<String, String>,
}

/// Trait abstracting OS process environment inspection so unit tests never touch live PIDs.
pub trait ProcessEnvInspector: Send + Sync {
    /// Returns a stable start-time token for `pid` (`None` if process is not alive).
    fn process_start_token(&self, pid: i32) -> Option<String>;

    /// Reads and filters `pid`'s environment variables according to `allowlist`.
    fn inspect_process_env(
        &self,
        pid: i32,
        allowlist: &[&str],
    ) -> T3Result<Option<ParsedProcessEnv>>;
}

/// Production [`ProcessEnvInspector`] using native macOS `sysctl(KERN_PROCARGS2)`
/// (or `/proc/<pid>/environ` on Linux) with zero Python subprocesses.
#[derive(Debug, Default, Clone)]
pub struct NativeProcessEnvInspector;

impl ProcessEnvInspector for NativeProcessEnvInspector {
    fn process_start_token(&self, pid: i32) -> Option<String> {
        if pid <= 0 {
            return None;
        }
        let output = Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "lstart="])
            .env("LC_ALL", "C")
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if text.is_empty() { None } else { Some(text) }
    }

    fn inspect_process_env(
        &self,
        pid: i32,
        allowlist: &[&str],
    ) -> T3Result<Option<ParsedProcessEnv>> {
        if pid <= 0 {
            return Ok(None);
        }
        #[cfg(target_os = "macos")]
        {
            let raw = match read_macos_procargs2_raw(pid) {
                Ok(b) => b,
                Err(_) => return Ok(None),
            };
            Ok(parse_kern_procargs2_buffer(&raw, allowlist))
        }
        #[cfg(target_os = "linux")]
        {
            let Ok(raw) = fs::read(format!("/proc/{pid}/environ")) else {
                return Ok(None);
            };
            let mut parsed = match parse_nul_environ_buffer(&raw, allowlist) {
                Some(p) => p,
                None => return Ok(None),
            };
            parsed.exec_path = fs::read_link(format!("/proc/{pid}/exe"))
                .ok()
                .map(|p| p.to_string_lossy().into_owned());
            return Ok(Some(parsed));
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = allowlist;
            Ok(None)
        }
    }
}

#[derive(Debug, Clone)]
struct MockProcessRecord {
    started: String,
    exec_path: Option<String>,
    env: BTreeMap<String, String>,
}

/// In-memory [`ProcessEnvInspector`] for deterministic unit tests.
#[derive(Debug, Default)]
pub struct MockProcessEnvInspector {
    records: Mutex<HashMap<i32, MockProcessRecord>>,
}

impl MockProcessEnvInspector {
    /// Creates an empty mock inspector.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a mock process entry.
    pub fn insert(
        &self,
        pid: i32,
        started: impl Into<String>,
        exec_path: Option<String>,
        env: BTreeMap<String, String>,
    ) {
        if let Ok(mut map) = self.records.lock() {
            map.insert(
                pid,
                MockProcessRecord {
                    started: started.into(),
                    exec_path,
                    env,
                },
            );
        }
    }
}

impl ProcessEnvInspector for MockProcessEnvInspector {
    fn process_start_token(&self, pid: i32) -> Option<String> {
        self.records
            .lock()
            .ok()
            .and_then(|map| map.get(&pid).map(|r| r.started.clone()))
    }

    fn inspect_process_env(
        &self,
        pid: i32,
        allowlist: &[&str],
    ) -> T3Result<Option<ParsedProcessEnv>> {
        let map = self
            .records
            .lock()
            .map_err(|_| T3Error::Other("MockProcessEnvInspector mutex poisoned".to_owned()))?;
        let Some(rec) = map.get(&pid) else {
            return Ok(None);
        };
        if rec.env.is_empty() {
            return Ok(None);
        }
        let filtered: BTreeMap<String, String> = rec
            .env
            .iter()
            .filter(|(k, _)| allowlist.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Ok(Some(ParsedProcessEnv {
            exec_path: rec.exec_path.clone(),
            env: filtered,
            env_count: rec.env.len(),
        }))
    }
}

/// Persisted `official-telemetry-launch.json` receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryLaunchReceipt {
    /// Observed desktop process PID.
    pub pid: i32,
    /// Stable start token (`lstart`) matching the running process.
    pub started: String,
    /// Whether HUD injected opt-out variables when launching T3.
    pub injected: bool,
    /// Always `true` once live environment observation succeeded.
    pub observed: bool,
    /// Whether `T3CODE_TELEMETRY_ENABLED=false` was observed.
    pub product_off: bool,
    /// Whether OTEL SDK opt-out was observed.
    pub otel_off: bool,
}

/// Result of preparing launch environment variables for T3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryLaunchPlan {
    /// Resulting environment map.
    pub env: BTreeMap<String, String>,
    /// Whether opt-out variables were injected.
    pub injected: bool,
}

/// Observed telemetry opt-out status for a running PID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedTelemetry {
    /// Process ID.
    pub pid: i32,
    /// Evaluated opt-out flags.
    pub flags: TelemetryOptOutFlags,
}

/// Configured official telemetry settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryConfigSettings {
    /// Whether HUD injects official telemetry opt-out flags on launch.
    pub disable_official_telemetry: bool,
    /// Whether HUD syncs the managed `.zshrc` opt-out block.
    pub sync_shell_profile_telemetry_opt_out: bool,
}

/// Runtime verification status for the currently running T3 process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryRuntimeStatus {
    /// One of `"not-running"`, `"unverified"`, `"applied"`, `"partial"`, `"not-enabled"`.
    pub state: String,
    /// Whether HUD injected opt-out flags on launch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub injected: Option<bool>,
    /// Whether product telemetry opt-out was verified.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_off: Option<bool>,
    /// Whether OTEL SDK opt-out was verified.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub otel_off: Option<bool>,
    /// Whether T3 must be restarted for desired settings to take effect.
    pub restart_required: bool,
}

/// Aggregated status returned by [`TelemetryGuardService::status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryGuardStatus {
    /// Always `true`.
    pub ok: bool,
    /// Active settings.
    pub config: TelemetryConfigSettings,
    /// `true` if `config.json` could not be parsed and fallback defaults were used.
    pub configuration_error: bool,
    /// Shell profile state: `"managed"`, `"manual"`, `"unconfigured"`, or `"unreadable"`.
    pub profile: String,
    /// Policy file state: `"missing"`, `"locked-off"`, `"not-enforced"`, `"invalid"`, `"unreadable"`.
    pub policy: String,
    /// Runtime verification state.
    pub runtime: TelemetryRuntimeStatus,
}

/// Configuration for [`TelemetryGuardService`].
#[derive(Debug, Clone)]
pub struct TelemetryGuardConfig {
    /// HUD plugin directory (`~/.t3/hud-plugin`).
    pub plugin_dir: PathBuf,
    /// Shell profile path (e.g. `<home>/.zshrc`).
    pub profile_file: PathBuf,
    /// Policy file path (default `/Library/Application Support/T3Code/policy.json`).
    pub policy_path: PathBuf,
}

impl TelemetryGuardConfig {
    /// Creates an isolated config rooted under `home_dir`.
    #[must_use]
    pub fn with_home_dir(home_dir: impl AsRef<Path>) -> Self {
        let home = home_dir.as_ref();
        Self {
            plugin_dir: home.join(".t3").join("hud-plugin"),
            profile_file: home.join(".zshrc"),
            policy_path: PathBuf::from(DEFAULT_POLICY_PATH),
        }
    }
}

/// Official Telemetry Guard service.
pub struct TelemetryGuardService<I: ProcessEnvInspector> {
    config: TelemetryGuardConfig,
    inspector: I,
}

impl<I: ProcessEnvInspector> TelemetryGuardService<I> {
    /// Creates a new [`TelemetryGuardService`] with the specified process inspector.
    #[must_use]
    pub fn new(config: TelemetryGuardConfig, inspector: I) -> Self {
        Self { config, inspector }
    }

    /// Reads `config.json` settings, falling back to `disableOfficialTelemetry = true` on missing/invalid config.
    #[must_use]
    pub fn read_settings(&self) -> (TelemetryConfigSettings, bool, Option<bool>) {
        let Ok(guard) = SafePathGuard::new(&self.config.plugin_dir) else {
            return (default_settings(true), false, None);
        };
        match guard.read_regular_limited(Path::new("config.json"), 256 * 1024) {
            Ok(bytes) => {
                let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
                    return (default_settings(true), true, None);
                };
                let raw_bool = map.get(CONFIG_KEY_MAIN).and_then(Value::as_bool);
                let enabled = raw_bool != Some(false);
                (default_settings(enabled), false, raw_bool)
            }
            Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                (default_settings(true), false, None)
            }
            Err(_) => (default_settings(true), true, None),
        }
    }

    /// Prepares the T3 launch environment according to saved telemetry settings.
    #[must_use]
    pub fn build_telemetry_launch(
        &self,
        base_env: &BTreeMap<String, String>,
    ) -> TelemetryLaunchPlan {
        let (settings, _, _) = self.read_settings();
        let injected = settings.disable_official_telemetry;
        let mut env = base_env.clone();
        if injected {
            for (k, v) in OPT_OUT_ENV {
                env.insert(k.to_owned(), v.to_owned());
            }
        }
        TelemetryLaunchPlan { env, injected }
    }

    /// Safely reads allowlisted environment variables for `pid`, double-checking
    /// process start token before and after inspection to guard against PID reuse.
    pub fn read_process_env(
        &self,
        pid: i32,
        expected_exec_path: Option<&str>,
    ) -> Option<ProcessEnvInfo> {
        if pid <= 0 {
            return None;
        }
        let start_before = self.inspector.process_start_token(pid)?;
        let parsed = self
            .inspector
            .inspect_process_env(pid, &PROCESS_ENV_ALLOWLIST)
            .ok()??;
        if parsed.env_count == 0 {
            return None;
        }
        let start_after = self.inspector.process_start_token(pid)?;
        if start_after != start_before {
            return None;
        }
        if let Some(expected) = expected_exec_path
            && !paths_match(parsed.exec_path.as_deref(), expected)
        {
            return None;
        }
        Some(ProcessEnvInfo {
            pid,
            started: start_before,
            exec_path: parsed.exec_path,
            env: parsed.env,
        })
    }

    /// Observes live telemetry opt-out flags for `pid`.
    #[must_use]
    pub fn observe_process_telemetry(
        &self,
        pid: i32,
        expected_exec_path: Option<&str>,
    ) -> Option<ObservedTelemetry> {
        let info = self.read_process_env(pid, expected_exec_path)?;
        Some(ObservedTelemetry {
            pid,
            flags: opt_out_flags(&info.env),
        })
    }

    /// Atomically writes `official-telemetry-launch.json` (`0600`) under `<plugin_dir>/run/`.
    pub fn record_telemetry_launch(
        &self,
        pid: i32,
        started: &str,
        injected: bool,
        observed: &ObservedTelemetry,
    ) -> T3Result<()> {
        if started.is_empty() || observed.pid != pid {
            return Err(T3Error::Protocol(
                "invalid telemetry launch observation".to_owned(),
            ));
        }
        let run_dir = self.config.plugin_dir.join("run");
        if !run_dir.exists() {
            fs::create_dir_all(&run_dir)?;
        }
        let guard = SafePathGuard::new(&run_dir)?;
        let receipt = TelemetryLaunchReceipt {
            pid,
            started: started.to_owned(),
            injected,
            observed: true,
            product_off: observed.flags.product_off,
            otel_off: observed.flags.otel_off,
        };
        let mut bytes = serde_json::to_vec(&receipt)
            .map_err(|e| T3Error::Protocol(format!("serialize receipt failed: {e}")))?;
        bytes.push(b'\n');
        guard.atomic_write_0600(Path::new(LAUNCH_RECEIPT_FILE), &bytes)
    }

    /// Reads `official-telemetry-launch.json` safely without following symlinks.
    #[must_use]
    pub fn read_launch_receipt(&self) -> Option<TelemetryLaunchReceipt> {
        let run_dir = self.config.plugin_dir.join("run");
        let guard = SafePathGuard::new(&run_dir).ok()?;
        let bytes = guard
            .read_regular_limited(Path::new(LAUNCH_RECEIPT_FILE), 64 * 1024)
            .ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Reads the enterprise policy file state.
    #[must_use]
    pub fn read_policy(&self) -> &'static str {
        let path = &self.config.policy_path;
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return "missing",
            Err(_) => return "unreadable",
        };
        if !meta.is_file() {
            return "unreadable";
        }
        let Ok(text) = fs::read_to_string(path) else {
            return "unreadable";
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            return "invalid";
        };
        let Some(obj) = val.as_object() else {
            return "invalid";
        };
        match obj.get("limits") {
            None => "not-enforced",
            Some(Value::Object(limits)) => match limits.get("telemetry") {
                None => "not-enforced",
                Some(Value::Bool(false)) => "locked-off",
                Some(Value::Bool(true)) => "not-enforced",
                Some(_) => "invalid",
            },
            Some(_) => "invalid",
        }
    }

    /// Evaluates full telemetry guard status for optional running `pid`.
    #[must_use]
    pub fn status(&self, pid: Option<i32>) -> TelemetryGuardStatus {
        let (config, configuration_error, raw_bool) = self.read_settings();
        let profile = inspect_profile_state(&self.config.profile_file);
        let policy = self.read_policy().to_owned();
        let runtime =
            self.runtime_status(pid, config.disable_official_telemetry, raw_bool.is_some());
        TelemetryGuardStatus {
            ok: true,
            config,
            configuration_error,
            profile,
            policy,
            runtime,
        }
    }

    /// Updates `disableOfficialTelemetry` in `config.json` and returns refreshed status.
    pub fn update(
        &self,
        disable_official_telemetry: bool,
        pid: Option<i32>,
    ) -> T3Result<TelemetryGuardStatus> {
        crate::update_plugin_config_field(&self.config.plugin_dir, |obj| {
            obj.insert(
                CONFIG_KEY_MAIN.to_owned(),
                Value::Bool(disable_official_telemetry),
            );
            obj.insert(
                CONFIG_KEY_SYNC.to_owned(),
                Value::Bool(disable_official_telemetry),
            );
        })?;
        Ok(self.status(pid))
    }

    fn runtime_status(
        &self,
        pid: Option<i32>,
        desired: bool,
        configured: bool,
    ) -> TelemetryRuntimeStatus {
        let Some(pid) = pid.filter(|&p| p > 0) else {
            return TelemetryRuntimeStatus {
                state: "not-running".to_owned(),
                injected: None,
                product_off: None,
                otel_off: None,
                restart_required: false,
            };
        };
        let started = self.inspector.process_start_token(pid);
        let receipt = self.read_launch_receipt();
        let Some(r) = receipt else {
            return TelemetryRuntimeStatus {
                state: "unverified".to_owned(),
                injected: None,
                product_off: None,
                otel_off: None,
                restart_required: desired || configured,
            };
        };
        if started.as_deref() != Some(r.started.as_str()) || r.pid != pid || !r.observed {
            return TelemetryRuntimeStatus {
                state: "unverified".to_owned(),
                injected: None,
                product_off: None,
                otel_off: None,
                restart_required: desired || configured,
            };
        }
        let state = if r.product_off && r.otel_off {
            "applied"
        } else if r.product_off || r.otel_off {
            "partial"
        } else {
            "not-enabled"
        };
        let restart_required = r.injected != desired || (desired && state != "applied");
        TelemetryRuntimeStatus {
            state: state.to_owned(),
            injected: Some(r.injected),
            product_off: Some(r.product_off),
            otel_off: Some(r.otel_off),
            restart_required,
        }
    }
}

fn default_settings(enabled: bool) -> TelemetryConfigSettings {
    TelemetryConfigSettings {
        disable_official_telemetry: enabled,
        sync_shell_profile_telemetry_opt_out: enabled,
    }
}

fn paths_match(observed: Option<&str>, expected: &str) -> bool {
    let Some(obs) = observed else {
        return false;
    };
    if obs == expected {
        return true;
    }
    match (fs::canonicalize(obs), fs::canonicalize(expected)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn inspect_profile_state(profile_file: &Path) -> String {
    static MANUAL_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let content = match fs::read_to_string(profile_file) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return "unconfigured".to_owned(),
        Err(_) => return "unreadable".to_owned(),
    };
    let has_begin = content
        .lines()
        .any(|l| l.trim_end_matches('\r') == PROFILE_BEGIN);
    let has_end = content
        .lines()
        .any(|l| l.trim_end_matches('\r') == PROFILE_END);
    if has_begin && has_end {
        if content.contains(PRODUCT_EXPORT) || content.contains(PROFILE_JOIN) {
            return "managed".to_owned();
        }
        return "unreadable".to_owned();
    }
    if has_begin || has_end {
        return "unreadable".to_owned();
    }
    let is_manual = MANUAL_RE
        .get_or_init(|| {
            Regex::new(
                r#"(?m)^[ \t]*export[ \t]+T3CODE_TELEMETRY_ENABLED=(?:false|"false"|'false')(?:[ \t]+#.*)?[ \t]*\r?$"#,
            )
            .ok()
        })
        .as_ref()
        .is_some_and(|re| re.is_match(&content));
    if is_manual {
        "manual".to_owned()
    } else {
        "unconfigured".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "t3-control-telem-{label}-{}-{n}",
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

    fn build_procargs2_fixture(exec_path: &str, argv: &[&str], envp: &[&str]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(argv.len() as i32).to_le_bytes());
        buf.extend_from_slice(exec_path.as_bytes());
        buf.push(0);
        // Align exec_path + NUL to 8-byte boundary relative to offset 4.
        let exec_with_nul = exec_path.len() + 1;
        let pad = (8 - (exec_with_nul % 8)) % 8;
        buf.extend(std::iter::repeat_n(0u8, pad));
        for a in argv {
            buf.extend_from_slice(a.as_bytes());
            buf.push(0);
        }
        for e in envp {
            buf.extend_from_slice(e.as_bytes());
            buf.push(0);
        }
        buf.push(0); // end of envp marker
        buf.extend_from_slice(b"executable_path=/app\0");
        buf
    }

    #[test]
    fn parse_kern_procargs2_separates_argv_from_envp_and_enforces_allowlist() -> T3Result<()> {
        // Put a spoofed KEY=VALUE inside argv to ensure argv is NEVER treated as envp!
        let raw = build_procargs2_fixture(
            "/Applications/T3 Code.app/Contents/MacOS/T3 Code",
            &["T3 Code", "T3CODE_TELEMETRY_ENABLED=false"],
            &[
                "PATH=/usr/bin:/bin",
                "AWS_SECRET_KEY=secret-ignored",
                "T3CODE_TELEMETRY_ENABLED=true",
                "OTEL_SDK_DISABLED=true",
            ],
        );

        let parsed = parse_kern_procargs2_buffer(&raw, &PROCESS_ENV_ALLOWLIST)
            .ok_or_else(|| T3Error::Protocol("expected valid procargs2".to_owned()))?;
        assert_eq!(
            parsed.exec_path.as_deref(),
            Some("/Applications/T3 Code.app/Contents/MacOS/T3 Code")
        );
        assert_eq!(parsed.env_count, 4);
        assert_eq!(
            parsed
                .env
                .get("T3CODE_TELEMETRY_ENABLED")
                .map(String::as_str),
            Some("true")
        );
        assert_eq!(
            parsed.env.get("OTEL_SDK_DISABLED").map(String::as_str),
            Some("true")
        );
        assert!(!parsed.env.contains_key("AWS_SECRET_KEY"));

        // Truncated buffer without trailing NUL must return None.
        let truncated = &raw[..raw.len() - 25];
        assert!(parse_kern_procargs2_buffer(truncated, &PROCESS_ENV_ALLOWLIST).is_none());
        Ok(())
    }

    #[test]
    fn telemetry_guard_receipt_and_status_with_mock_inspector() -> T3Result<()> {
        let dir = TempDir::new("guard")?;
        let mut cfg = TelemetryGuardConfig::with_home_dir(&dir.0);
        cfg.policy_path = dir.0.join("policy.json");

        let inspector = MockProcessEnvInspector::new();
        inspector.insert(
            4242,
            "Mon Nov 17 10:00:00 2026",
            Some("/Applications/T3 Code.app/Contents/MacOS/T3 Code".to_owned()),
            BTreeMap::from([
                ("T3CODE_TELEMETRY_ENABLED".to_owned(), "false".to_owned()),
                ("T3CODE_OTEL_SDK_DISABLED".to_owned(), "true".to_owned()),
                ("OTEL_SDK_DISABLED".to_owned(), "true".to_owned()),
            ]),
        );

        let svc = TelemetryGuardService::new(cfg, inspector);
        let plan = svc.build_telemetry_launch(&BTreeMap::new());
        assert!(plan.injected);
        assert_eq!(
            plan.env.get("T3CODE_TELEMETRY_ENABLED").map(String::as_str),
            Some("false")
        );

        let observed = svc
            .observe_process_telemetry(4242, None)
            .ok_or_else(|| T3Error::Protocol("expected observed telemetry".to_owned()))?;
        assert!(observed.flags.product_off);
        assert!(observed.flags.otel_off);

        svc.record_telemetry_launch(4242, "Mon Nov 17 10:00:00 2026", true, &observed)?;
        let st = svc.status(Some(4242));
        assert!(st.ok);
        assert_eq!(st.runtime.state, "applied");
        assert!(!st.runtime.restart_required);

        // Flip config off -> running process now requires restart.
        let updated = svc.update(false, Some(4242))?;
        assert!(!updated.config.disable_official_telemetry);
        assert!(updated.runtime.restart_required);
        Ok(())
    }

    #[test]
    fn concurrent_telemetry_and_updater_config_writes_preserve_both_fields() -> T3Result<()> {
        use std::sync::Arc;
        use std::thread;

        let dir = TempDir::new("config-lock")?;
        let plugin_dir = dir.0.join(".t3").join("hud-plugin");
        fs::create_dir_all(&plugin_dir)?;
        fs::write(
            plugin_dir.join("config.json"),
            "{\"customUserFlag\": \"keep-me\"}\n",
        )?;

        let cfg = TelemetryGuardConfig::with_home_dir(&dir.0);
        let svc = Arc::new(TelemetryGuardService::new(
            cfg,
            MockProcessEnvInspector::new(),
        ));
        let pdir = Arc::new(plugin_dir.clone());

        let svc_t = Arc::clone(&svc);
        let t1 = thread::spawn(move || -> T3Result<()> {
            for i in 0..24 {
                svc_t.update(i % 2 == 0, None)?;
            }
            svc_t.update(false, None)?;
            Ok(())
        });

        let pdir_t = Arc::clone(&pdir);
        let t2 = thread::spawn(move || -> T3Result<()> {
            for i in 0..24 {
                crate::updater::write_auto_hot_update_enabled(&pdir_t, i % 2 == 1)?;
            }
            crate::updater::write_auto_hot_update_enabled(&pdir_t, false)?;
            Ok(())
        });

        t1.join()
            .map_err(|_| T3Error::Other("telemetry config thread panicked".to_owned()))??;
        t2.join()
            .map_err(|_| T3Error::Other("updater config thread panicked".to_owned()))??;

        let raw = fs::read_to_string(plugin_dir.join("config.json"))?;
        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|e| T3Error::Protocol(format!("config.json corrupted: {e}")))?;
        assert_eq!(
            parsed.get("customUserFlag").and_then(Value::as_str),
            Some("keep-me")
        );
        assert_eq!(
            parsed
                .get("disableOfficialTelemetry")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            parsed.get("autoHotUpdate").and_then(Value::as_bool),
            Some(false)
        );
        Ok(())
    }
}
