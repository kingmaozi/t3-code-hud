//! Control plane for T3 Hub:
//! - [`http_transport`]: secret-safe `curl --config -` stdin transport and mock transport
//! - [`task_board`]: header plan ring (`board:get`/`update`/`clear`) and zero-trust artifact access
//! - [`quota`]: manual-only AGY 4-layer guardrail, Devin, OpenCode Go, and `quota:external` aggregator
//! - [`telemetry_guard`]: official telemetry opt-out guard with native macOS `sysctl(KERN_PROCARGS2)`
//! - [`guardian`]: upgrade anti-drop guardian with compile-time [`LaunchdBackend`] isolation
//! - [`updater`]: hot-update bundle validation, redirect guard, SHA-256 verification, atomic activation & journal recovery
//! - [`retention`]: whitelist-only bounded backup/archive retention pruning

pub mod artifact_open;
pub mod guardian;
pub mod http_transport;
pub mod provider_resources;
mod provider_resources_edit;
mod provider_resources_scan;
pub mod quota;
pub mod retention;
pub mod sync;
pub mod task_board;
pub mod telemetry_guard;
pub mod updater;

pub use artifact_open::{
    ArtifactAppInfo, ArtifactAppsResponse, ArtifactOpener, MockArtifactOpener,
    MockArtifactOpenerCall, SystemArtifactOpener, trusted_app_roots, validate_allowed_app_path,
};

pub use guardian::{
    COLD_BOOT_MAX_AGE_SEC, COOLDOWN_FAILURE_WINDOW_MS, COOLDOWN_MAX_FAILURES,
    COOLDOWN_MIN_INTERVAL_MS, GUARDIAN_STATE_FILE, GuardianConfig, GuardianHandoffReport,
    GuardianManager, GuardianState, GuardianStatus, HandoffDecision, HandoffObservation,
    LAUNCH_AGENT_LABEL, LaunchdBackend, MockLaunchd, MockLaunchdCall, PlistSpec, SystemLaunchd,
    build_launch_agent_plist, classify_launchctl_bootout, has_active_t3_work, parse_etime_seconds,
};
pub use http_transport::{
    CurlInvocation, CurlStdinTransport, HttpMethod, HttpRequest, HttpResponse, HttpTransport,
    MockHttpTransport, ParsedUrl, build_curl_invocation, parse_curl_include_response,
};
pub use provider_resources::{
    ProviderResourceItem, ProviderResourcesConfig, ProviderResourcesManager,
};
pub use quota::{
    AGY_CACHE_TTL_MS, AGY_ERROR_BACKOFF_MS, AGY_LATCH_FILE, AGY_LOCK_FILE,
    AGY_SIGNED_OUT_BACKOFF_MS, AGY_STATE_FILE, AgyCliInvocation, AgyCliOutput, AgyCommandRunner,
    AgyProbeOptions, AgyQuotaConfig, AgyQuotaReader, AgyQuotaResponse, DEVIN_CACHE_TTL_MS,
    DEVIN_DEFAULT_SERVER_URL, DEVIN_ERROR_BACKOFF_MS, DevinCredentials, DevinQuotaConfig,
    DevinQuotaReader, ExternalQuotaAggregator, ExternalQuotaRequest, ExternalQuotaResponse,
    MIN_USAGE_CLI_VERSION, MUSE_CACHE_TTL_MS, MUSE_ERROR_BACKOFF_MS, MockAgyCommandRunner,
    MockMuseCommandRunner, MuseCliInvocation, MuseCliOutput, MuseCommandRunner, MuseQuotaConfig,
    MuseQuotaReader, OPENCODE_GO_CACHE_TTL_MS, OPENCODE_GO_ERROR_BACKOFF_MS, OPENCODE_GO_USAGE_URL,
    OpencodeGoQuotaConfig, OpencodeGoQuotaReader, QuotaProvider, QuotaWindow,
    SUPPORTS_MANUAL_PROBE_GATE, Semver, SingleProviderQuotaResponse, SystemAgyCommandRunner,
    SystemMuseCommandRunner, UsageLimits, build_usage_cli_env, compare_semver,
    normalize_devin_status_response, normalize_muse_usage_response,
    normalize_opencode_go_usage_response, output_looks_signed_out, output_shows_model_turn,
    parse_agy_cli_usage_windows, parse_devin_credentials_toml, parse_semver,
    parse_strict_cli_version_output, read_t3_environment_id,
};
pub use retention::{
    DEFAULT_KEEP_RECENT, DEFAULT_MAX_AGE_DAYS, RetentionBucketResult, RetentionPolicy,
    RetentionReport, run_retention_prune, run_retention_prune_with_cancel,
};
pub use task_board::{
    ArtifactAccessRequest, ArtifactAccessResponse, ArtifactAccessService, ArtifactEntityEntry,
    ArtifactIdentity, ArtifactOperation, ArtifactScopeResult, BoardArtifact, BoardClearRequest,
    BoardClearResult, BoardQuery, BoardSnapshot, BoardUpdateRequest, BoardUpdateResult,
    MAX_AGY_PLAN_BYTES, MAX_ARTIFACT_PREVIEW_BYTES, MAX_PLAN_BYTES, PLAN_CONFLICT_CODE,
    PlanProgress, PlanStep, PlanStepInput, StepStatus, SubagentSummary, TASK_BOARD_LOCK_FILE,
    TaskBoard, TaskBoardConfig, TaskBoardLockGuard, acquire_task_board_lock,
    capture_artifact_identity, compute_progress, is_dangerous_executable, is_plan_conflict,
    normalize_step_status, parse_task_md, plan_file_key, plan_record_revision, plan_revision,
    plan_write_lock_sqlite_name, validate_plan_input,
};
pub use telemetry_guard::{
    DEFAULT_POLICY_PATH, LAUNCH_RECEIPT_FILE, MockProcessEnvInspector, NativeProcessEnvInspector,
    OPT_OUT_ENV, ObservedTelemetry, PROCESS_ENV_ALLOWLIST, ParsedProcessEnv, ProcessEnvInfo,
    ProcessEnvInspector, TelemetryConfigSettings, TelemetryGuardConfig, TelemetryGuardService,
    TelemetryGuardStatus, TelemetryLaunchPlan, TelemetryLaunchReceipt, TelemetryOptOutFlags,
    TelemetryRuntimeStatus, opt_out_flags, parse_kern_procargs2_buffer, parse_nul_environ_buffer,
    read_macos_procargs2_raw, sync_shell_profile_file,
};
pub use updater::updater_r2::custom_feed_configured;
pub use updater::{
    ASSET_NAME, BackupFileMeta, BridgeInfo, DEFAULT_BACKGROUND_CACHE_MS, HOT_SOURCES, HudUpdater,
    HudUpdaterConfig, LATEST_RELEASE_API_URL, MAX_ASSET_BYTES, MockUpdaterRuntime,
    OPTIONAL_HOT_SOURCES, REDIRECT_HOSTS, RELEASES_BASE_URL, REPOSITORY, ReleaseAssetInfo,
    TRANSITIONAL_HOT_SOURCES, UPDATE_LOCK_FILE, UnavailableUpdaterRuntime, UpdateApplyResult,
    UpdateBundle, UpdateCheckResult, UpdateCheckStatus, UpdateErrorCode, UpdateFailure,
    UpdateJournal, UpdaterRuntime, assemble_renderer, download_with_redirect_guard,
    is_allowed_hot_source, is_newer, is_stable, load_journal, read_auto_hot_update_enabled,
    read_installed_version, recover_update, validate_bundle, write_auto_hot_update_enabled,
};

use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result, sha256_hex};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

const PLUGIN_CONFIG_LOCK_FILE: &str = ".config-write.lock";

/// Reads `<plugin_dir>/config.json` safely (`O_NOFOLLOW`, rejecting symlinks and
/// non-object JSON), returning an empty JSON map when the file does not exist.
pub fn read_plugin_config(plugin_dir: &Path) -> T3Result<Map<String, Value>> {
    match fs::symlink_metadata(plugin_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(T3Error::SymlinkEscape {
                path: plugin_dir.to_path_buf(),
            });
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(T3Error::InvalidProjectScope(format!(
                "plugin directory is not a directory: {}",
                plugin_dir.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(T3Error::Io(e)),
    }
    let guard = SafePathGuard::new(plugin_dir)?;
    match guard.read_regular_limited(Path::new("config.json"), 256 * 1024) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(T3Error::Protocol(
                "config.json is not a valid JSON object".to_owned(),
            )),
        },
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(e),
    }
}

/// Serialized read-modify-write helper for `<plugin_dir>/config.json`.
///
/// Acquires an exclusive `FlockGuard` on `.config-write.lock` inside the
/// dirfd-anchored `plugin_dir`, reads the existing JSON object (or starts empty
/// on `NotFound`), applies `mutator` to update only its owned fields, and
/// atomically writes back with `0600` permissions + `fsync`.
pub fn update_plugin_config_field(
    plugin_dir: &Path,
    mutator: impl FnOnce(&mut Map<String, Value>),
) -> T3Result<()> {
    update_plugin_config_with_hook(plugin_dir, mutator, |_cur, _next| {
        Ok(None::<Box<dyn FnOnce() -> T3Result<()>>>)
    })?;
    Ok(())
}

/// Serialized read-modify-write helper for `<plugin_dir>/config.json` with a
/// `before_save` hook executed inside `.config-write.lock`.
///
/// If `before_save` returns an error, `config.json` is left untouched. If writing
/// `config.json` fails after `before_save` succeeded and returned a rollback closure,
/// the rollback closure is executed before propagating the error.
pub fn update_plugin_config_with_hook<R>(
    plugin_dir: &Path,
    mutator: impl FnOnce(&mut Map<String, Value>),
    before_save: impl FnOnce(&Map<String, Value>, &Map<String, Value>) -> T3Result<Option<R>>,
) -> T3Result<Map<String, Value>>
where
    R: FnOnce() -> T3Result<()>,
{
    if let Ok(meta) = fs::symlink_metadata(plugin_dir) {
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape {
                path: plugin_dir.to_path_buf(),
            });
        }
    } else {
        fs::create_dir_all(plugin_dir)?;
    }
    let guard = SafePathGuard::new(plugin_dir)?;
    let _lock = FlockGuard::lock_exclusive_in_guard(&guard, Path::new(PLUGIN_CONFIG_LOCK_FILE))?;
    let current: Map<String, Value> =
        match guard.read_regular_limited(Path::new("config.json"), 256 * 1024) {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(Value::Object(m)) => m,
                _ => {
                    return Err(T3Error::Protocol(
                        "config.json is not a valid JSON object".to_owned(),
                    ));
                }
            },
            Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Map::new(),
            Err(e) => return Err(e),
        };
    let mut next = current.clone();
    mutator(&mut next);
    let rollback = before_save(&current, &next)?;
    if next != current {
        let mut encoded = serde_json::to_vec_pretty(&Value::Object(next.clone()))
            .map_err(|e| T3Error::Protocol(format!("serialize config.json failed: {e}")))?;
        encoded.push(b'\n');
        if let Err(write_err) = guard.atomic_write_0600(Path::new("config.json"), &encoded) {
            if let Some(rb) = rollback {
                let _ = rb();
            }
            return Err(write_err);
        }
    }
    Ok(next)
}

/// Builds the normalized HUD config JSON object (`defaultLang`, `userLang`,
/// `langUpdatedAt`, `autoHotUpdate`, `disableOfficialTelemetry`, plus raw `config`).
#[must_use]
pub fn format_hud_config_response(raw: &Map<String, Value>) -> Value {
    let default_lang = match raw.get("defaultLang").and_then(Value::as_str) {
        Some("en") => "en",
        _ => "zh",
    };
    let mut out = Map::new();
    out.insert("ok".to_owned(), Value::Bool(true));
    out.insert(
        "defaultLang".to_owned(),
        Value::String(default_lang.to_owned()),
    );
    match raw.get("userLang") {
        Some(Value::String(s)) if matches!(s.as_str(), "en" | "zh" | "auto") => {
            out.insert("userLang".to_owned(), Value::String(s.clone()));
        }
        Some(Value::Null) => {
            out.insert("userLang".to_owned(), Value::Null);
        }
        _ => {}
    }
    if let Some(ts) = raw
        .get("langUpdatedAt")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().filter(|f| *f > 0.0).map(|f| f.round() as u64))
        })
        .filter(|&v| v > 0)
    {
        out.insert("langUpdatedAt".to_owned(), Value::from(ts));
    }
    let auto_hot_update = match raw.get("autoHotUpdate") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => false,
    };
    out.insert("autoHotUpdate".to_owned(), Value::Bool(auto_hot_update));
    let disable_official_telemetry =
        raw.get("disableOfficialTelemetry").and_then(Value::as_bool) != Some(false);
    out.insert(
        "disableOfficialTelemetry".to_owned(),
        Value::Bool(disable_official_telemetry),
    );
    out.insert("config".to_owned(), Value::Object(raw.clone()));
    Value::Object(out)
}

/// Applies a validated HUD config patch under the single `.config-write.lock` lock
/// and returns the updated config map.
pub fn update_hud_config_patch(
    plugin_dir: &Path,
    patch: &Map<String, Value>,
) -> T3Result<Map<String, Value>> {
    updater::updater_r2::validate_patch(patch)?;
    // Validate known fields strictly before acquiring lock or writing.
    if let Some(val) = patch.get("defaultLang")
        && !matches!(val.as_str(), Some("zh" | "en"))
    {
        return Err(T3Error::Protocol(
            "defaultLang must be 'zh' or 'en'".to_owned(),
        ));
    }
    if let Some(val) = patch.get("userLang")
        && !(val.is_null() || matches!(val.as_str(), Some("zh" | "en" | "auto")))
    {
        return Err(T3Error::Protocol(
            "userLang must be 'zh', 'en', 'auto', or null".to_owned(),
        ));
    }
    if let Some(val) = patch.get("langUpdatedAt") {
        let valid = val.as_u64().is_some_and(|n| n > 0)
            || val.as_f64().is_some_and(|f| f.is_finite() && f > 0.0);
        if !valid {
            return Err(T3Error::Protocol(
                "langUpdatedAt must be a positive number".to_owned(),
            ));
        }
    }
    if let Some(val) = patch.get("autoHotUpdate")
        && !val.is_boolean()
    {
        return Err(T3Error::Protocol(
            "autoHotUpdate must be boolean".to_owned(),
        ));
    }
    if let Some(val) = patch.get("disableOfficialTelemetry")
        && !val.is_boolean()
    {
        return Err(T3Error::Protocol(
            "disableOfficialTelemetry must be boolean".to_owned(),
        ));
    }

    update_plugin_config_with_hook(
        plugin_dir,
        |obj| {
            for (key, _) in updater::updater_r2::CONFIG_FIELDS {
                if let Some(value) = patch.get(key) {
                    obj.insert(key.to_owned(), value.clone());
                }
            }
            obj.entry("defaultLang".to_owned())
                .or_insert_with(|| Value::String("zh".to_owned()));
            if let Some(v) = patch.get("defaultLang").and_then(Value::as_str) {
                obj.insert("defaultLang".to_owned(), Value::String(v.to_owned()));
                // The installer sets defaultLang on every install. Seed its other
                // default in the same locked write, preserving any explicit choice.
                obj.entry("autoHotUpdate").or_insert(Value::Bool(true));
            }
            if let Some(v) = patch.get("userLang") {
                obj.insert("userLang".to_owned(), v.clone());
            }
            if let Some(v) = patch.get("langUpdatedAt")
                && let Some(ts) = v.as_u64().or_else(|| {
                    v.as_f64()
                        .filter(|f| f.is_finite() && *f > 0.0)
                        .map(|f| f.round() as u64)
                })
            {
                obj.insert("langUpdatedAt".to_owned(), Value::from(ts));
            }
            if let Some(b) = patch.get("autoHotUpdate").and_then(Value::as_bool) {
                obj.insert("autoHotUpdate".to_owned(), Value::Bool(b));
            }
            if let Some(b) = patch
                .get("disableOfficialTelemetry")
                .and_then(Value::as_bool)
            {
                obj.insert("disableOfficialTelemetry".to_owned(), Value::Bool(b));
                obj.insert("syncShellProfileTelemetryOptOut".to_owned(), Value::Bool(b));
            }
        },
        |_cur, _next| Ok(None::<Box<dyn FnOnce() -> T3Result<()>>>),
    )
}

/// Observed state of a Node-compatible PID directory lock (e.g. `agy-quota.lock`,
/// `hud-update.lock`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeDirLockOwner {
    /// Owner marker filename inside the lock directory (`None` if empty dir).
    pub name: Option<String>,
    /// Whether the recorded PID is currently alive.
    pub alive: bool,
}

/// RAII guard for a Node-compatible directory lock (`<run_dir>/<lock_name>/owner-<pid>-<uuid>`).
#[derive(Debug)]
pub(crate) struct NodeDirLockGuard {
    lock_dir: PathBuf,
    owner_name: String,
}

impl Drop for NodeDirLockGuard {
    fn drop(&mut self) {
        let marker = self.lock_dir.join(&self.owner_name);
        let _ = fs::remove_file(&marker);
        let _ = fs::remove_dir(&self.lock_dir);
    }
}

fn parse_node_lock_owner_pid(name: &str) -> Option<i32> {
    let rest = name.strip_prefix("owner-")?;
    let (pid_str, uuid_str) = rest.split_once('-')?;
    if pid_str.is_empty()
        || pid_str.len() > 10
        || pid_str.starts_with('0')
        || !pid_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if uuid_str.len() != 36
        || !uuid_str
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
    {
        return None;
    }
    let pid = pid_str.parse::<i32>().ok()?;
    if pid < 1 {
        return None;
    }
    Some(pid)
}

fn format_lock_owner_name() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let hex = sha256_hex(format!("{pid}:{nanos}:{seq}").as_bytes());
    let a = hex.get(0..8).unwrap_or("00000000");
    let b = hex.get(8..12).unwrap_or("0000");
    let c = hex.get(12..15).unwrap_or("000");
    let d = hex.get(15..18).unwrap_or("000");
    let e = hex.get(18..30).unwrap_or("000000000000");
    format!("owner-{pid}-{a}-{b}-4{c}-8{d}-{e}")
}

#[cfg(unix)]
fn pid_is_alive(pid: i32) -> T3Result<bool> {
    // SAFETY: `libc::kill(pid, 0)` performs a signal-0 existence/permission probe
    // without delivering any signal to `pid`.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        Some(libc::EPERM) => Ok(true),
        _ => Err(T3Error::Io(err)),
    }
}

#[cfg(not(unix))]
fn pid_is_alive(_pid: i32) -> T3Result<bool> {
    Ok(true)
}

/// Inspects a Node-compatible PID directory lock inside `run_guard`.
///
/// Mirrors `lockOwner()` in `src/hub-agy-quota.cjs:972` and `src/hub-update.cjs:428`.
pub(crate) fn inspect_node_dir_lock(
    run_guard: &SafePathGuard,
    lock_name: &str,
) -> T3Result<Option<NodeDirLockOwner>> {
    let lock_rel = Path::new(lock_name);
    let lock_path = run_guard.assert_no_symlink_segments(lock_rel, true)?;
    let meta = match fs::symlink_metadata(&lock_path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(T3Error::Io(e)),
    };
    if meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape { path: lock_path });
    }
    if !meta.is_dir() {
        return Err(T3Error::Protocol(format!("invalid_lock: {lock_name}")));
    }

    let entries = match fs::read_dir(&lock_path) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(T3Error::Io(e)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    if names.is_empty() {
        return Ok(Some(NodeDirLockOwner {
            name: None,
            alive: false,
        }));
    }
    if names.len() != 1 {
        return Err(T3Error::Protocol(format!("invalid_lock: {lock_name}")));
    }
    let owner_name = names.remove(0);
    let Some(pid) = parse_node_lock_owner_pid(&owner_name) else {
        return Err(T3Error::Protocol(format!("invalid_lock: {lock_name}")));
    };
    let marker_rel = lock_rel.join(&owner_name);
    let marker_path = run_guard.assert_no_symlink_segments(&marker_rel, true)?;
    match fs::symlink_metadata(&marker_path) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape { path: marker_path });
            }
            if !m.is_file() {
                return Err(T3Error::Protocol(format!("invalid_lock: {lock_name}")));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(T3Error::Io(e)),
    }
    let alive = pid_is_alive(pid)?;
    Ok(Some(NodeDirLockOwner {
        name: Some(owner_name),
        alive,
    }))
}

struct TempDirCleanup(Option<PathBuf>);

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        if let Some(dir) = &self.0 {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Acquires a Node-compatible directory lock (`<run_dir>/<lock_name>/owner-<pid>-<uuid>`)
/// with stale-PID reclamation, symlink checks, and atomic `rename`.
///
/// Mirrors `takeQuotaLock()` in `src/hub-agy-quota.cjs:1000` and `takeLock()` in
/// `src/hub-update.cjs:446`.
pub(crate) fn acquire_node_dir_lock(
    run_guard: &SafePathGuard,
    lock_name: &str,
    tmp_prefix: &str,
) -> T3Result<NodeDirLockGuard> {
    let lock_path = run_guard.assert_no_symlink_segments(Path::new(lock_name), true)?;
    let owner_name = format_lock_owner_name();

    // Create a unique private candidate directory under the anchored run directory.
    let mut candidate_opt = None;
    for attempt in 0..16u32 {
        let suffix = sha256_hex(
            format!(
                "{}:{}:{attempt}",
                std::process::id(),
                format_lock_owner_name()
            )
            .as_bytes(),
        );
        let short = suffix.get(..12).unwrap_or("000000000000");
        let cand_name = format!("{tmp_prefix}{short}");
        let cand_path = run_guard.anchor().join(&cand_name);
        match fs::create_dir(&cand_path) {
            Ok(()) => {
                #[cfg(unix)]
                let _ = fs::set_permissions(&cand_path, fs::Permissions::from_mode(0o700));
                candidate_opt = Some(cand_path);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(T3Error::Io(e)),
        }
    }
    let Some(candidate) = candidate_opt else {
        return Err(T3Error::LockBusy { path: lock_path });
    };
    let mut cleanup = TempDirCleanup(Some(candidate.clone()));

    let marker_path = candidate.join(&owner_name);
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            opts.mode(0o600);
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        opts.open(&marker_path)?;
    }

    for _attempt in 0..3 {
        match fs::rename(&candidate, &lock_path) {
            Ok(()) => {
                cleanup.0 = None;
                return Ok(NodeDirLockGuard {
                    lock_dir: lock_path,
                    owner_name,
                });
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::AlreadyExists
                        | io::ErrorKind::DirectoryNotEmpty
                        | io::ErrorKind::NotADirectory
                ) || e.raw_os_error() == Some(libc::EEXIST)
                    || e.raw_os_error() == Some(libc::ENOTEMPTY)
                    || e.raw_os_error() == Some(libc::ENOTDIR) => {}
            Err(e) => return Err(T3Error::Io(e)),
        }

        let owner = inspect_node_dir_lock(run_guard, lock_name)?;
        if owner.as_ref().is_some_and(|o| o.alive) {
            return Err(T3Error::LockBusy { path: lock_path });
        }
        if let Some(stale_name) = owner.and_then(|o| o.name) {
            let stale_rel = Path::new(lock_name).join(&stale_name);
            match run_guard.remove_file_safe(&stale_rel) {
                Ok(()) => {}
                Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        match fs::remove_dir(&lock_path) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) || e.raw_os_error() == Some(libc::ENOTEMPTY) => {}
            Err(e) => return Err(T3Error::Io(e)),
        }
    }

    Err(T3Error::LockBusy { path: lock_path })
}

/// Formats an epoch millisecond timestamp as `YYYY-MM-DDTHH:MM:SS.mmmZ` using
/// Howard Hinnant's civil-from-days algorithm (zero external datetime crate).
pub(crate) fn format_iso_utc(epoch_ms: u64) -> String {
    let total_secs = epoch_ms / 1000;
    let millis = epoch_ms % 1000;
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Parses an RFC-3339 / ISO-8601 UTC or offset timestamp into epoch milliseconds.
pub(crate) fn parse_iso_utc_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't'))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let minute: u32 = s.get(14..16)?.parse().ok()?;
    let second: u32 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    if day > days_in_month(year, month) {
        return None;
    }

    let mut rest = s.get(19..)?;
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len == 0 {
            return None;
        }
        let frac = &after_dot[..digits_len];
        let mut ms_val: i64 = 0;
        for idx in 0..3 {
            let d = frac
                .as_bytes()
                .get(idx)
                .map(|b| i64::from(b - b'0'))
                .unwrap_or(0);
            ms_val = ms_val * 10 + d;
        }
        millis = ms_val;
        rest = &after_dot[digits_len..];
    }

    let offset_secs: i64 = if rest == "Z" || rest == "z" {
        0
    } else if rest.starts_with('+') || rest.starts_with('-') {
        let sign: i64 = if rest.starts_with('-') { -1 } else { 1 };
        let tz = &rest[1..];
        let (hh_str, mm_str) = if tz.len() == 5 && tz.as_bytes().get(2) == Some(&b':') {
            (&tz[0..2], &tz[3..5])
        } else if tz.len() == 4 {
            (&tz[0..2], &tz[2..4])
        } else {
            return None;
        };
        let hh: i64 = hh_str.parse().ok()?;
        let mm: i64 = mm_str.parse().ok()?;
        if hh > 23 || mm > 59 {
            return None;
        }
        sign * (hh * 3600 + mm * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?
        .checked_sub(offset_secs)?;
    secs.checked_mul(1000)?.checked_add(millis)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_utc_roundtrip_and_invalid_calendar_rejection() {
        let ts: u64 = 1_760_000_000_123;
        let iso = format_iso_utc(ts);
        assert_eq!(parse_iso_utc_ms(&iso), Some(ts as i64));
        assert_eq!(
            parse_iso_utc_ms("2026-11-17T08:30:00+08:00"),
            parse_iso_utc_ms("2026-11-17T00:30:00Z")
        );
        // Feb 30 must be rejected.
        assert_eq!(parse_iso_utc_ms("2026-02-30T00:00:00Z"), None);
    }
}
