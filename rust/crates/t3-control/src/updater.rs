//! Hot updater: semver gating, strict bundle whitelist validation, redirect-host
//! guard, SHA-256 verification, renderer assembly, atomic activation, and journal
//! rollback recovery.
//!
//! Aligned with `src/hub-update.cjs` and `src/hud-release.cjs`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use t3_core::{SafePathGuard, T3Error, T3Result, sha256_hex};

use crate::http_transport::{HttpRequest, HttpTransport, ParsedUrl};

#[path = "updater_r2.rs"]
pub(crate) mod updater_r2;
use updater_r2::Feed;

/// GitHub repository slug for HUD releases.
pub const REPOSITORY: &str = "kingmaozi/t3-code-hud";
/// GitHub Releases base URL.
pub const RELEASES_BASE_URL: &str = "https://github.com/kingmaozi/t3-code-hud/releases";
/// GitHub Latest Release API URL.
pub const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/kingmaozi/t3-code-hud/releases/latest";
/// Release asset filename carrying the hot-update bundle JSON.
pub const ASSET_NAME: &str = "t3-hub-update.json";
/// Maximum allowed download size for `t3-hub-update.json` (4 MiB).
pub const MAX_ASSET_BYTES: usize = 4 * 1024 * 1024;
/// Default background check cache TTL (6 hours).
pub const DEFAULT_BACKGROUND_CACHE_MS: u64 = 6 * 60 * 60 * 1000;

/// Strict redirect hostname allowlist for GitHub release asset downloads.
pub const REDIRECT_HOSTS: [&str; 2] = [
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];

/// Required hot-update target files (all 4 MUST be present in every valid bundle).
pub const HOT_SOURCES: [(&str, &str); 4] = [
    ("hud-release.cjs", "src/hud-release.cjs"),
    ("hub-bridge.cjs", "src/hub-bridge.cjs"),
    ("rust-daemon-bridge.cjs", "src/rust-daemon-bridge.cjs"),
    ("renderer-base.js", "src/renderer-ui.js"),
];

/// Optional hot-update target files permitted in a valid bundle.
pub const OPTIONAL_HOT_SOURCES: [(&str, &str); 12] = [
    ("bootstrap.cjs", "src/bootstrap.cjs"),
    ("main-hook.cjs", "src/main-hook.cjs"),
    ("preload-bridge.cjs", "src/preload-bridge.cjs"),
    ("hud-cdp-host.cjs", "src/hud-cdp-host.cjs"),
    ("hud-runtime.cjs", "src/hud-runtime.cjs"),
    ("hud-config.cjs", "src/hud-config.cjs"),
    ("hud-health.cjs", "src/hud-health.cjs"),
    ("rust-memory-bridge.cjs", "src/rust-memory-bridge.cjs"),
    ("hub-drawer-ui.js", "src/hub-drawer-ui.js"),
    (
        "plugins/t3-hub-memory/plugin.json",
        "plugins/t3-hub-memory/plugin.json",
    ),
    (
        "plugins/t3-hub-memory/backend.cjs",
        "plugins/t3-hub-memory/backend.cjs",
    ),
    ("plugins/t3-hub-memory/ui.js", "plugins/t3-hub-memory/ui.js"),
];

/// Optional legacy transitional hot-update target files permitted during smooth upgrades.
pub const TRANSITIONAL_HOT_SOURCES: [(&str, &str); 2] = [
    ("hub-update.cjs", "src/hub-update.cjs"),
    ("backend.cjs", "src/backend.cjs"),
];

const DRAWER_START: &str = ";/* __T3_HUB_DRAWER_EMBED_START__ */";
const DRAWER_END: &str = "/* __T3_HUB_DRAWER_EMBED_END__ */";
const PENDING_JOURNAL_FILE: &str = "hud-update-pending.json";
const AUTO_ATTEMPT_FILE: &str = "hud-auto-update-attempted.json";
/// Cross-process directory lock aligned with `src/hub-update.cjs:582` (`run/hud-update.lock`).
pub const UPDATE_LOCK_FILE: &str = "hud-update.lock";
const MAX_AUTO_ATTEMPT_VERSIONS: usize = 32;

/// Structured error code for hot-update operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UpdateErrorCode {
    /// Bundle, digest, redirect host, or release metadata failed validation.
    UpdateInvalid,
    /// Release endpoint or download is temporarily unavailable.
    UpdateUnavailable,
    /// Running HUD cannot accept hot reload.
    HudUnavailable,
    /// Another update or install lock is active.
    UpdateBusy,
    /// Installed or available version changed before apply.
    UpdateChanged,
    /// Activation failed and previous files were restored.
    UpdateFailed,
    /// Recovery rollback failed; local backup and journal preserved.
    UpdateRollbackFailed,
    /// Automatic hot updates are disabled by config.
    AutoUpdateDisabled,
    /// Automatic hot update was already attempted for this version.
    AutoUpdateAlreadyAttempted,
}

impl UpdateErrorCode {
    /// Returns the uppercase wire error code string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpdateInvalid => "UPDATE_INVALID",
            Self::UpdateUnavailable => "UPDATE_UNAVAILABLE",
            Self::HudUnavailable => "HUD_UNAVAILABLE",
            Self::UpdateBusy => "UPDATE_BUSY",
            Self::UpdateChanged => "UPDATE_CHANGED",
            Self::UpdateFailed => "UPDATE_FAILED",
            Self::UpdateRollbackFailed => "UPDATE_ROLLBACK_FAILED",
            Self::AutoUpdateDisabled => "AUTO_UPDATE_DISABLED",
            Self::AutoUpdateAlreadyAttempted => "AUTO_UPDATE_ALREADY_ATTEMPTED",
        }
    }
}

/// Structured updater error carrying a wire [`UpdateErrorCode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFailure {
    /// Machine-readable error code.
    pub code: UpdateErrorCode,
    /// Human-readable error message.
    pub message: String,
}

impl UpdateFailure {
    fn new(code: UpdateErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid() -> Self {
        Self::new(
            UpdateErrorCode::UpdateInvalid,
            "HUD update package failed validation.",
        )
    }

    fn unavailable() -> Self {
        Self::new(
            UpdateErrorCode::HudUnavailable,
            "The running HUD is unavailable for a hot update.",
        )
    }

    fn rollback_failed() -> Self {
        Self::new(
            UpdateErrorCode::UpdateRollbackFailed,
            "HUD recovery needs attention. A local backup was kept.",
        )
    }
}

impl From<UpdateFailure> for T3Error {
    fn from(err: UpdateFailure) -> Self {
        T3Error::Protocol(format!("{}: {}", err.code.as_str(), err.message))
    }
}

/// Checks whether `version` is a strict stable semver (`MAJOR.MINOR.PATCH`, no prerelease).
#[must_use]
pub fn is_stable(version: &str) -> bool {
    static STABLE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    STABLE_RE
        .get_or_init(|| Regex::new(r"^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(version))
}

/// Returns `true` when stable `version` is strictly newer than stable `current`.
#[must_use]
pub fn is_newer(version: &str, current: &str) -> bool {
    if !is_stable(version) || !is_stable(current) {
        return false;
    }
    let parse = |s: &str| -> Option<(u64, u64, u64)> {
        let mut parts = s.split('.');
        let a = parts.next()?.parse::<u64>().ok()?;
        let b = parts.next()?.parse::<u64>().ok()?;
        let c = parts.next()?.parse::<u64>().ok()?;
        Some((a, b, c))
    };
    match (parse(version), parse(current)) {
        (Some(v), Some(c)) => v > c,
        _ => false,
    }
}

/// Returns `true` if `name` is in the `HOT_SOURCES`, `OPTIONAL_HOT_SOURCES`,
/// or `TRANSITIONAL_HOT_SOURCES` whitelist.
#[must_use]
pub fn is_allowed_hot_source(name: &str) -> bool {
    HOT_SOURCES.iter().any(|(k, _)| *k == name)
        || OPTIONAL_HOT_SOURCES.iter().any(|(k, _)| *k == name)
        || TRANSITIONAL_HOT_SOURCES.iter().any(|(k, _)| *k == name)
}

fn is_allowed_journal_target(name: &str) -> bool {
    is_allowed_hot_source(name) || name == "renderer-ui.js" || name == "hud-release.json"
}

/// Hot-update bundle JSON schema v1 (`t3-hub-update.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateBundle {
    /// Must be `1`.
    pub schema: u32,
    /// Stable semver matching the expected release version.
    pub version: String,
    /// Map of whitelisted target relative filename -> UTF-8 source text.
    pub files: BTreeMap<String, String>,
}

/// Validates a hot-update [`UpdateBundle`] strictly against schema, version,
/// filename whitelist, required core files, non-empty content, and JSON validity.
pub fn validate_bundle(bundle: &UpdateBundle, expected_version: &str) -> T3Result<()> {
    if bundle.schema != 1 || !is_stable(expected_version) || bundle.version != expected_version {
        return Err(UpdateFailure::invalid().into());
    }
    for name in bundle.files.keys() {
        if !is_allowed_hot_source(name) {
            return Err(UpdateFailure::invalid().into());
        }
    }
    for (req_name, _) in HOT_SOURCES {
        if !bundle.files.contains_key(req_name) {
            return Err(UpdateFailure::invalid().into());
        }
    }
    for (name, code) in &bundle.files {
        if code.trim().is_empty() {
            return Err(UpdateFailure::invalid().into());
        }
        if name.ends_with(".json") {
            let parsed: Value =
                serde_json::from_str(code).map_err(|_| T3Error::from(UpdateFailure::invalid()))?;
            if !parsed.is_object() {
                return Err(UpdateFailure::invalid().into());
            }
        }
    }
    Ok(())
}

/// Sidecar bridge metadata embedded into assembled `renderer-ui.js`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeInfo {
    /// Loopback HTTP origin (`http://127.0.0.1:<port>`).
    pub url: String,
    /// Hex bearer token.
    pub token: String,
}

fn normalize_release_version(version: &str) -> Option<String> {
    static VER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let ok = VER_RE
        .get_or_init(|| Regex::new(r"^\d+\.\d+\.\d+(?:[+-][0-9A-Za-z.+-]+)?$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(version));
    ok.then(|| version.to_owned())
}

fn stamped_version(code: &str) -> Option<String> {
    static HEADERS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static VER_HEADER_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let headers = HEADERS_RE
        .get_or_init(|| {
            Regex::new(
                r"^(?:\s*window\.(?:__t3HudReleaseVersion|__t3HubSidecarBridge|__t3HubDrawerEmbedded)\s*=[^\r\n]*(?:\r?\n|$))+",
            )
            .ok()
        })
        .as_ref()?
        .find(code)?
        .as_str();
    let caps = VER_HEADER_RE
        .get_or_init(|| {
            Regex::new(
                r#"(?m)^\s*window\.__t3HudReleaseVersion\s*=\s*["']([^"'\r\n]+)["']\s*;?\s*$"#,
            )
            .ok()
        })
        .as_ref()?
        .captures(headers)?;
    normalize_release_version(caps.get(1)?.as_str())
}

fn bridge_header(bridge: Option<&BridgeInfo>) -> String {
    let Some(b) = bridge else {
        return String::new();
    };
    if b.token.trim().is_empty() {
        return String::new();
    }
    let Ok(url) = ParsedUrl::parse(&b.url) else {
        return String::new();
    };
    let loopback = matches!(url.host.as_str(), "127.0.0.1" | "localhost" | "[::1]");
    if url.scheme == "http" && loopback && !url.has_userinfo && url.path_and_query == "/" {
        let json = serde_json::json!({ "url": url.origin(), "token": b.token });
        return format!("window.__t3HubSidecarBridge = {json};\n");
    }
    String::new()
}

/// Assembles `renderer-ui.js` from `renderer-base.js`, `hub-drawer-ui.js`,
/// version stamp, and loopback bridge header (matching `src/hud-release.cjs`).
#[must_use]
pub fn assemble_renderer(
    base: &str,
    drawer: &str,
    version: Option<&str>,
    bridge: Option<&BridgeInfo>,
) -> String {
    static HEADERS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let release_version = match version {
        Some(v) => normalize_release_version(v),
        None => stamped_version(base),
    };
    let mut code = match HEADERS_RE
        .get_or_init(|| {
            Regex::new(
                r"^(?:\s*window\.(?:__t3HudReleaseVersion|__t3HubSidecarBridge|__t3HubDrawerEmbedded)\s*=[^\r\n]*(?:\r?\n|$))+",
            )
            .ok()
        })
        .as_ref()
    {
        Some(re) => re.replace(base, "").into_owned(),
        None => base.to_owned(),
    };

    let marker = format!("\n{DRAWER_START}\n");
    if let Some(prev_idx) = code.rfind(&marker)
        && code.trim_end().ends_with(DRAWER_END)
    {
        code.truncate(prev_idx + 1);
    }

    let release_line = match release_version {
        Some(ver) => format!(
            "window.__t3HudReleaseVersion = {};\n",
            serde_json::to_string(&ver).unwrap_or_else(|_| format!("\"{ver}\""))
        ),
        None => String::new(),
    };
    let nl = if code.ends_with('\n') { "" } else { "\n" };
    format!(
        "{}window.__t3HubDrawerEmbedded = true;\n{}{code}{nl}{DRAWER_START}\n{drawer}\n{DRAWER_END}\n",
        bridge_header(bridge),
        release_line
    )
}

/// Reads the installed HUD release version from `hud-release.json` or stamped renderer files.
#[must_use]
pub fn read_installed_version(plugin_dir: &Path) -> Option<String> {
    let guard = SafePathGuard::new(plugin_dir).ok()?;
    let meta_rel = Path::new("hud-release.json");
    match guard.read_regular_limited(meta_rel, 64 * 1024) {
        Ok(bytes) => {
            let val: Value = serde_json::from_slice(&bytes).ok()?;
            return normalize_release_version(val.get("version")?.as_str()?);
        }
        Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            // Check for dangling symlink (reject if present).
            if fs::symlink_metadata(plugin_dir.join(meta_rel)).is_ok() {
                return None;
            }
        }
        Err(_) => return None,
    }
    for name in ["renderer-base.js", "renderer-ui.js"] {
        if let Ok(bytes) = guard.read_regular_limited(Path::new(name), 4 * 1024 * 1024)
            && let Ok(code) = String::from_utf8(bytes)
            && let Some(ver) = stamped_version(&code)
        {
            return Some(ver);
        }
    }
    None
}

/// Reads `autoHotUpdate` from `<plugin_dir>/config.json` (fail-closed on symlink/corrupt,
/// defaults to `true` when file or key is absent).
#[must_use]
pub fn read_auto_hot_update_enabled(plugin_dir: &Path) -> bool {
    let Ok(guard) = SafePathGuard::new(plugin_dir) else {
        return false;
    };
    match guard.read_regular_limited(Path::new("config.json"), 256 * 1024) {
        Ok(bytes) => {
            let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
                return false;
            };
            match map.get("autoHotUpdate") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => false,
            }
        }
        Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// Atomically updates `autoHotUpdate` in `<plugin_dir>/config.json` under the
/// shared `.config-write.lock` exclusive file lock.
pub fn write_auto_hot_update_enabled(plugin_dir: &Path, enabled: bool) -> T3Result<()> {
    crate::update_plugin_config_field(plugin_dir, |obj| {
        obj.insert("autoHotUpdate".to_owned(), Value::Bool(enabled));
    })
}

/// Downloads bytes via [`HttpTransport`] while manually enforcing [`REDIRECT_HOSTS`]
/// (HTTPS only, no port, no userinfo, max 4 hops, max size).
pub fn download_with_redirect_guard<T: HttpTransport>(
    transport: &T,
    address: &str,
    max_bytes: usize,
    accept: &str,
    allow_redirect: bool,
    timeout: Duration,
) -> Result<Vec<u8>, UpdateFailure> {
    let mut current_url = ParsedUrl::parse(address).map_err(|_| UpdateFailure::invalid())?;
    for _hop in 0..4 {
        let req = HttpRequest::get(current_url.to_url_string(), timeout, max_bytes)
            .with_header("Accept", accept)
            .with_header("User-Agent", "T3-Code-HUD-Updater");
        let resp = transport.request(&req).map_err(|_| {
            UpdateFailure::new(
                UpdateErrorCode::UpdateUnavailable,
                "HUD release download is unavailable.",
            )
        })?;

        if (300..400).contains(&resp.status) {
            let Some(location) = resp.header("location") else {
                return Err(UpdateFailure::invalid());
            };
            if !allow_redirect {
                return Err(UpdateFailure::invalid());
            }
            let next_url = current_url
                .resolve_location(location)
                .map_err(|_| UpdateFailure::invalid())?;
            if next_url.scheme != "https"
                || next_url.port.is_some()
                || next_url.has_userinfo
                || !REDIRECT_HOSTS.contains(&next_url.host.as_str())
            {
                return Err(UpdateFailure::invalid());
            }
            current_url = next_url;
            continue;
        }

        if !resp.is_success() {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateUnavailable,
                "HUD release download is unavailable.",
            ));
        }
        if resp.body.len() > max_bytes {
            return Err(UpdateFailure::invalid());
        }
        return Ok(resp.body);
    }
    Err(UpdateFailure::invalid())
}

/// Verified release asset metadata extracted from GitHub Releases API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAssetInfo {
    /// Expected download URL.
    pub url: String,
    /// Expected lowercase SHA-256 hex digest (64 chars).
    pub digest: String,
    /// Expected exact byte size.
    pub size: usize,
}

/// Release check outcome state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateCheckStatus {
    /// An interrupted update journal exists and must be recovered.
    Recoverable,
    /// Installed version is up to date.
    Current,
    /// A newer compatible hot-update bundle is available.
    Available,
    /// A newer release exists but lacks a valid hot-update asset.
    Unsupported,
}

/// Result returned by [`HudUpdater::check`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_native_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_command: Option<String>,
    /// Whether the check succeeded.
    pub ok: bool,
    /// Status variant when `ok == true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<UpdateCheckStatus>,
    /// Installed HUD version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_version: Option<String>,
    /// Available release version (or interrupted version for `recoverable`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_version: Option<String>,
    /// Release HTML URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    /// Whether served from background check cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached: Option<bool>,
    /// Error code when `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<UpdateErrorCode>,
    /// Error message when `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Result returned by [`HudUpdater::apply`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateApplyResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_native_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_command: Option<String>,
    /// Whether activation succeeded.
    pub ok: bool,
    /// `"updated"` or `"current"` on success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Active HUD version after apply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_version: Option<String>,
    /// Error code when `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<UpdateErrorCode>,
    /// Error message when `ok == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Backup metadata recorded per file in the activation recovery journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFileMeta {
    /// Lowercase SHA-256 hex digest of original file bytes.
    pub hash: String,
    /// Original Unix permission bits (`0..=0o777`).
    pub mode: u32,
}

/// Persisted crash-recovery journal written before publishing hot-update files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateJournal {
    /// Backup directory basename under `<plugin_dir>/backups/`.
    pub backup: String,
    /// Previous installed HUD version before activation began.
    pub version: String,
    /// Map of target filename -> original file metadata (`None` if newly added).
    pub files: BTreeMap<String, Option<BackupFileMeta>>,
}

/// Loads and strictly validates `run/hud-update-pending.json` if present.
pub fn load_journal(run_guard: &SafePathGuard) -> Result<Option<UpdateJournal>, UpdateFailure> {
    static BACKUP_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let bytes = match run_guard.read_regular_limited(Path::new(PENDING_JOURNAL_FILE), 256 * 1024) {
        Ok(b) => b,
        Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UpdateFailure::rollback_failed()),
    };
    let journal: UpdateJournal =
        serde_json::from_slice(&bytes).map_err(|_| UpdateFailure::rollback_failed())?;

    let backup_ok = BACKUP_RE
        .get_or_init(|| Regex::new(r"^hud-update-[A-Za-z0-9_-]{6,32}$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(&journal.backup));
    if !backup_ok || !is_stable(&journal.version) {
        return Err(UpdateFailure::rollback_failed());
    }

    let base_required = [
        "hud-release.cjs",
        "renderer-base.js",
        "renderer-ui.js",
        "hud-release.json",
    ];
    for req in base_required {
        if !journal.files.contains_key(req) {
            return Err(UpdateFailure::rollback_failed());
        }
    }
    let has_modern_pair = journal.files.contains_key("hub-bridge.cjs")
        && journal.files.contains_key("rust-daemon-bridge.cjs");
    let has_legacy_pair =
        journal.files.contains_key("hub-update.cjs") && journal.files.contains_key("backend.cjs");
    if !has_modern_pair && !has_legacy_pair {
        return Err(UpdateFailure::rollback_failed());
    }
    for (name, meta_opt) in &journal.files {
        if !is_allowed_journal_target(name) {
            return Err(UpdateFailure::rollback_failed());
        }
        if let Some(meta) = meta_opt
            && (meta.hash.len() != 64
                || !meta
                    .hash
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                || meta.mode > 0o777)
        {
            return Err(UpdateFailure::rollback_failed());
        }
    }
    Ok(Some(journal))
}

/// Local IPC for signed updates only. Feed requests always use the separate
/// HTTPS transport. Do not follow redirects or forward runtime tokens to a proxy.
pub struct HudRuntimeTransport(pub PathBuf);

impl HttpTransport for HudRuntimeTransport {
    fn request(&self, req: &HttpRequest) -> T3Result<crate::HttpResponse> {
        use std::io::{Read, Write};
        use std::net::{Ipv4Addr, SocketAddr, TcpStream};
        if !updater_r2::custom_feed_configured(&self.0)? {
            return crate::CurlStdinTransport::default().request(req);
        }
        let url = ParsedUrl::parse(&req.url)?;
        let port = url.port.ok_or_else(UpdateFailure::unavailable)?;
        let route = url.path_and_query.as_str();
        if url.scheme != "http"
            || url.host != "127.0.0.1"
            || url.has_userinfo
            || req.allow_redirects
            || !matches!(
                (req.method, route),
                (crate::HttpMethod::Get, "/admin/status")
                    | (
                        crate::HttpMethod::Post,
                        "/reload" | "/admin/reload-ui" | "/rpc"
                    )
            )
        {
            return Err(UpdateFailure::unavailable().into());
        }
        let token = req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("X-T3-Hud-Token"))
            .map(|(_, v)| v)
            .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(UpdateFailure::unavailable)?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut stream = TcpStream::connect_timeout(&addr, req.timeout)?;
        stream.set_write_timeout(Some(req.timeout))?;
        let body = req.body.as_deref().unwrap_or_default();
        // HTTP/1.0 requests avoid chunked encoding on the Node admin endpoint.
        write!(
            stream,
            "{} {route} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nX-T3-Hud-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            req.method.as_str(),
            body.len()
        )?;
        stream.write_all(body)?;
        let deadline = std::time::Instant::now() + req.timeout;
        let limit = req.max_bytes.saturating_add(64 * 1024);
        let mut raw = Vec::new();
        let mut buf = [0; 8192];
        loop {
            stream.set_read_timeout(Some(
                deadline.saturating_duration_since(std::time::Instant::now()),
            ))?;
            let n = stream.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if raw.len() + n > limit {
                return Err(UpdateFailure::unavailable().into());
            }
            raw.extend_from_slice(&buf[..n]);
        }
        crate::parse_curl_include_response(&raw, req.max_bytes)
    }
}

/// Trait abstracting the running HUD reload controller so tests never hit live IPC.
pub trait UpdaterRuntime: Send + Sync {
    /// Returns loopback bridge metadata for `assemble_renderer`.
    fn bridge(&self) -> Option<BridgeInfo>;
    /// Verifies the running HUD is ready for atomic hot update.
    fn ready(&self) -> T3Result<()>;
    /// Triggers bridge + main reload and optionally asserts the running backend SHA-256 hash.
    fn reload(&self, expected_backend_hash: Option<&str>) -> T3Result<()>;
}

/// Fail-closed [`UpdaterRuntime`] used when no live HUD reload controller is wired.
///
/// Both `ready()` and `reload()` fail with [`UpdateErrorCode::HudUnavailable`],
/// guaranteeing [`HudUpdater::apply`] refuses to write any files before a real
/// reload controller is connected.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableUpdaterRuntime;

impl UpdaterRuntime for UnavailableUpdaterRuntime {
    fn bridge(&self) -> Option<BridgeInfo> {
        None
    }

    fn ready(&self) -> T3Result<()> {
        Err(UpdateFailure::unavailable().into())
    }

    fn reload(&self, _expected_backend_hash: Option<&str>) -> T3Result<()> {
        Err(UpdateFailure::unavailable().into())
    }
}

/// In-memory [`UpdaterRuntime`] for deterministic unit testing of activation & rollback.
#[derive(Debug, Default)]
pub struct MockUpdaterRuntime {
    bridge: Option<BridgeInfo>,
    fail_ready: Mutex<bool>,
    fail_next_reloads: Mutex<usize>,
    reloaded_hashes: Mutex<Vec<Option<String>>>,
}

impl MockUpdaterRuntime {
    /// Creates a healthy mock runtime.
    #[must_use]
    pub fn new(bridge: Option<BridgeInfo>) -> Self {
        Self {
            bridge,
            fail_ready: Mutex::new(false),
            fail_next_reloads: Mutex::new(0),
            reloaded_hashes: Mutex::new(Vec::new()),
        }
    }

    /// Configures the next `count` calls to `reload()` to fail (simulating bad update / rollback).
    pub fn set_fail_next_reloads(&self, count: usize) {
        if let Ok(mut guard) = self.fail_next_reloads.lock() {
            *guard = count;
        }
    }

    /// Returns all `expected_backend_hash` values passed to `reload()`.
    #[must_use]
    pub fn reloaded_hashes(&self) -> Vec<Option<String>> {
        self.reloaded_hashes
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

impl UpdaterRuntime for MockUpdaterRuntime {
    fn bridge(&self) -> Option<BridgeInfo> {
        self.bridge.clone()
    }

    fn ready(&self) -> T3Result<()> {
        if self.fail_ready.lock().map(|g| *g).unwrap_or(false) {
            return Err(UpdateFailure::unavailable().into());
        }
        Ok(())
    }

    fn reload(&self, expected_backend_hash: Option<&str>) -> T3Result<()> {
        if let Ok(mut list) = self.reloaded_hashes.lock() {
            list.push(expected_backend_hash.map(ToOwned::to_owned));
        }
        if let Ok(mut rem) = self.fail_next_reloads.lock()
            && *rem > 0
        {
            *rem -= 1;
            return Err(UpdateFailure::unavailable().into());
        }
        Ok(())
    }
}

/// Restores original HUD files verified by SHA-256 from a pending [`UpdateJournal`].
pub fn recover_update(
    plugin_dir: &Path,
    run_guard: &SafePathGuard,
    journal: &UpdateJournal,
    runtime: &dyn UpdaterRuntime,
) -> Result<(), UpdateFailure> {
    let plugin_guard =
        SafePathGuard::new(plugin_dir).map_err(|_| UpdateFailure::rollback_failed())?;
    let backup_rel = PathBuf::from("backups").join(&journal.backup);
    #[cfg(unix)]
    plugin_guard
        .open_verified_dir(&backup_rel, false)
        .map_err(|_| UpdateFailure::rollback_failed())?;
    #[cfg(not(unix))]
    plugin_guard
        .assert_no_symlink_segments(&backup_rel, false)
        .map_err(|_| UpdateFailure::rollback_failed())?;

    type VerifiedOriginal = (String, Option<(Vec<u8>, u32)>);
    let mut verified_originals: Vec<VerifiedOriginal> = Vec::new();
    for (name, meta_opt) in &journal.files {
        match meta_opt {
            Some(meta) => {
                let data = plugin_guard
                    .read_regular_limited(backup_rel.join(name), MAX_ASSET_BYTES as u64)
                    .map_err(|_| UpdateFailure::rollback_failed())?;
                if sha256_hex(&data) != meta.hash {
                    return Err(UpdateFailure::rollback_failed());
                }
                verified_originals.push((name.clone(), Some((data, meta.mode))));
            }
            None => verified_originals.push((name.clone(), None)),
        }
    }

    for (name, orig_opt) in verified_originals {
        match orig_opt {
            Some((data, mode)) => {
                plugin_guard
                    .write_atomic_private(Path::new(&name), &data, mode)
                    .map_err(|_| UpdateFailure::rollback_failed())?;
            }
            None => match plugin_guard.remove_file_safe(Path::new(&name)) {
                Ok(()) => {}
                Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(UpdateFailure::rollback_failed()),
            },
        }
    }

    let expected_hash = journal
        .files
        .get("hub-bridge.cjs")
        .and_then(Option::as_ref)
        .or_else(|| {
            journal
                .files
                .get("hub-update.cjs")
                .and_then(Option::as_ref)
                .and_then(|_| journal.files.get("backend.cjs").and_then(Option::as_ref))
        })
        .map(|m| m.hash.as_str());

    runtime
        .reload(expected_hash)
        .map_err(|_| UpdateFailure::rollback_failed())?;
    run_guard
        .remove_file_safe(Path::new(PENDING_JOURNAL_FILE))
        .map_err(|_| UpdateFailure::rollback_failed())?;
    Ok(())
}

/// Configuration for [`HudUpdater`].
#[derive(Clone)]
pub struct HudUpdaterConfig {
    /// Installed HUD plugin directory (`~/.t3/hud-plugin`).
    pub plugin_dir: PathBuf,
    /// Hub data root for staged native packages.
    pub hub_dir: PathBuf,
    /// Fixed at startup so a hot update cannot raise the native compatibility floor.
    pub installed_native_version: Option<String>,
    /// Optional external installer lock path (`~/.t3/hud-install.lock`).
    pub install_lock: PathBuf,
    /// Latest release API endpoint URL (defaults to [`LATEST_RELEASE_API_URL`]).
    pub latest_api_url: String,
    /// Background check cache window in ms.
    pub background_cache_ms: u64,
    /// Injectable clock returning epoch ms.
    pub clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl HudUpdaterConfig {
    /// Creates a config rooted at `plugin_dir`.
    #[must_use]
    pub fn with_plugin_dir(plugin_dir: impl AsRef<Path>) -> Self {
        let dir = plugin_dir.as_ref().to_path_buf();
        let install_lock = dir.parent().unwrap_or(&dir).join("hud-install.lock");
        Self {
            hub_dir: dir.parent().unwrap_or(&dir).join("hub"),
            installed_native_version: read_installed_version(&dir),
            plugin_dir: dir,
            install_lock,
            latest_api_url: LATEST_RELEASE_API_URL.to_owned(),
            background_cache_ms: DEFAULT_BACKGROUND_CACHE_MS,
            clock: Arc::new(system_now_ms),
        }
    }
}

#[derive(Debug, Clone)]
struct CachedCheck {
    feed: Option<Feed>,
    checked_at: u64,
    current_version: String,
    result: UpdateCheckResult,
}

#[derive(Debug, Clone)]
struct ReleaseLookup {
    mode: Option<String>,
    min_native_version: Option<String>,
    status: UpdateCheckStatus,
    current_version: String,
    available_version: Option<String>,
    release_url: Option<String>,
    asset: Option<ReleaseAssetInfo>,
}

/// Hot-update state machine generic over [`HttpTransport`].
pub struct HudUpdater<T: HttpTransport> {
    config: HudUpdaterConfig,
    transport: T,
    cached_check: Mutex<Option<CachedCheck>>,
}

impl<T: HttpTransport> HudUpdater<T> {
    /// Creates a new [`HudUpdater`].
    #[must_use]
    pub fn new(config: HudUpdaterConfig, transport: T) -> Self {
        Self {
            config,
            transport,
            cached_check: Mutex::new(None),
        }
    }

    fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    fn invalidate_cache(&self) {
        if let Ok(mut g) = self.cached_check.lock() {
            *g = None;
        }
    }

    fn run_guard(&self) -> Result<SafePathGuard, UpdateFailure> {
        let run_dir = self.config.plugin_dir.join("run");
        if !run_dir.is_dir() {
            return Err(UpdateFailure::unavailable());
        }
        SafePathGuard::new(&run_dir).map_err(|_| UpdateFailure::unavailable())
    }

    fn lookup_release(
        &self,
        current_version: &str,
        feed: Option<&Feed>,
    ) -> Result<ReleaseLookup, UpdateFailure> {
        if let Some(feed) = feed {
            return feed.lookup(
                &self.transport,
                current_version,
                self.config.installed_native_version.as_deref(),
            );
        }
        let bytes = download_with_redirect_guard(
            &self.transport,
            &self.config.latest_api_url,
            1024 * 1024,
            "application/vnd.github+json",
            false,
            Duration::from_secs(5),
        )?;
        let release: Value =
            serde_json::from_slice(&bytes).map_err(|_| UpdateFailure::invalid())?;
        let version = release
            .get("tag_name")
            .and_then(Value::as_str)
            .and_then(|t| t.strip_prefix('v'))
            .unwrap_or("");
        if !is_stable(version)
            || release.get("draft").and_then(Value::as_bool) != Some(false)
            || release.get("prerelease").and_then(Value::as_bool) != Some(false)
        {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateUnavailable,
                "A stable HUD release is unavailable.",
            ));
        }
        if !is_newer(version, current_version) {
            return Ok(ReleaseLookup {
                mode: None,
                min_native_version: None,
                status: UpdateCheckStatus::Current,
                current_version: current_version.to_owned(),
                available_version: None,
                release_url: None,
                asset: None,
            });
        }

        let release_url = format!("{RELEASES_BASE_URL}/tag/v{version}");
        let expected_asset_url = format!("{RELEASES_BASE_URL}/download/v{version}/{ASSET_NAME}");
        let asset_entry = release
            .get("assets")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|item| item.get("name").and_then(Value::as_str) == Some(ASSET_NAME))
            });

        let asset = asset_entry.and_then(|item| {
            if item.get("state").and_then(Value::as_str) != Some("uploaded") {
                return None;
            }
            if item.get("browser_download_url").and_then(Value::as_str)
                != Some(expected_asset_url.as_str())
            {
                return None;
            }
            let digest_raw = item.get("digest").and_then(Value::as_str)?;
            let hex = digest_raw.strip_prefix("sha256:")?;
            if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return None;
            }
            let size = usize::try_from(item.get("size").and_then(Value::as_u64)?).ok()?;
            if size == 0 || size > MAX_ASSET_BYTES {
                return None;
            }
            Some(ReleaseAssetInfo {
                url: expected_asset_url.clone(),
                digest: hex.to_owned(),
                size,
            })
        });

        let status = if asset.is_some() {
            UpdateCheckStatus::Available
        } else {
            UpdateCheckStatus::Unsupported
        };
        Ok(ReleaseLookup {
            mode: None,
            min_native_version: None,
            status,
            current_version: current_version.to_owned(),
            available_version: Some(version.to_owned()),
            release_url: Some(release_url),
            asset,
        })
    }

    /// Checks update state (`recoverable`, `current`, `available`, or `unsupported`).
    pub fn check(&self, background: bool) -> UpdateCheckResult {
        match self.check_inner(background) {
            Ok(res) => res,
            Err(err) => UpdateCheckResult {
                ok: false,
                status: None,
                current_version: None,
                available_version: None,
                release_url: None,
                cached: None,
                code: Some(err.code),
                error: Some(err.message),
                ..Default::default()
            },
        }
    }

    fn check_inner(&self, background: bool) -> Result<UpdateCheckResult, UpdateFailure> {
        if fs::symlink_metadata(&self.config.install_lock).is_ok() {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateBusy,
                "Another HUD update is in progress.",
            ));
        }

        if let Ok(run_guard) = self.run_guard() {
            match crate::inspect_node_dir_lock(&run_guard, UPDATE_LOCK_FILE) {
                Ok(Some(owner)) if owner.alive => {
                    return Err(UpdateFailure::new(
                        UpdateErrorCode::UpdateBusy,
                        "Another HUD update is in progress.",
                    ));
                }
                Ok(_) => {}
                Err(_) => return Err(UpdateFailure::rollback_failed()),
            }
            if let Some(interrupted) = load_journal(&run_guard)? {
                self.invalidate_cache();
                return Ok(UpdateCheckResult {
                    ok: true,
                    status: Some(UpdateCheckStatus::Recoverable),
                    current_version: Some(interrupted.version.clone()),
                    available_version: Some(interrupted.version),
                    release_url: None,
                    cached: None,
                    code: None,
                    error: None,
                    ..Default::default()
                });
            }
        }

        let current_version = read_installed_version(&self.config.plugin_dir)
            .ok_or_else(UpdateFailure::unavailable)?;
        if !is_stable(&current_version) {
            return Err(UpdateFailure::unavailable());
        }

        let feed = Feed::read(&self.config.plugin_dir)?;
        let now = self.now_ms();
        if background
            && self.config.background_cache_ms > 0
            && let Ok(guard) = self.cached_check.lock()
            && let Some(cached) = guard.as_ref()
            && cached.feed == feed
            && cached.current_version == current_version
            && now >= cached.checked_at
            && (now - cached.checked_at) < self.config.background_cache_ms
        {
            let mut out = cached.result.clone();
            out.cached = Some(true);
            return Ok(out);
        }

        let lookup = self.lookup_release(&current_version, feed.as_ref())?;
        let result = UpdateCheckResult {
            ok: true,
            mode: lookup.mode,
            channel: feed.as_ref().map(|f| f.channel.clone()),
            min_native_version: lookup.min_native_version,
            status: Some(lookup.status),
            current_version: Some(lookup.current_version),
            available_version: lookup.available_version,
            release_url: lookup.release_url,
            cached: None,
            code: None,
            error: None,
            ..Default::default()
        };
        if let Ok(mut guard) = self.cached_check.lock() {
            *guard = Some(CachedCheck {
                feed,
                checked_at: self.now_ms(),
                current_version,
                result: result.clone(),
            });
        }
        Ok(result)
    }

    /// Downloads, verifies SHA-256 & bundle whitelist, backs up, activates atomically,
    /// reloads HUD runtime, and automatically rolls back via journal on failure.
    pub fn apply(
        &self,
        expected_version: &str,
        auto: bool,
        runtime: &dyn UpdaterRuntime,
    ) -> UpdateApplyResult {
        match self.apply_inner(expected_version, auto, runtime) {
            Ok(res) => res,
            Err(err) => UpdateApplyResult {
                ok: false,
                status: None,
                current_version: None,
                code: Some(err.code),
                error: Some(err.message),
                ..Default::default()
            },
        }
    }

    fn apply_inner(
        &self,
        expected_version: &str,
        auto: bool,
        runtime: &dyn UpdaterRuntime,
    ) -> Result<UpdateApplyResult, UpdateFailure> {
        if !is_stable(expected_version) {
            return Err(UpdateFailure::invalid());
        }
        let run_guard = self.run_guard()?;
        let _lock = crate::acquire_node_dir_lock(&run_guard, UPDATE_LOCK_FILE, ".hud-lock-")
            .map_err(|err| match err {
                T3Error::LockBusy { .. } => UpdateFailure::new(
                    UpdateErrorCode::UpdateBusy,
                    "Another HUD update is in progress.",
                ),
                _ => UpdateFailure::rollback_failed(),
            })?;

        if fs::symlink_metadata(&self.config.install_lock).is_ok() {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateBusy,
                "Another HUD update is in progress.",
            ));
        }

        self.invalidate_cache();

        if auto {
            if !read_auto_hot_update_enabled(&self.config.plugin_dir) {
                return Err(UpdateFailure::new(
                    UpdateErrorCode::AutoUpdateDisabled,
                    "Automatic hot updates are disabled.",
                ));
            }
            let attempted = read_auto_attempts(&run_guard)?;
            if attempted.contains_key(expected_version) {
                return Err(UpdateFailure::new(
                    UpdateErrorCode::AutoUpdateAlreadyAttempted,
                    "Automatic hot update was already attempted for this version.",
                ));
            }
            if load_journal(&run_guard)?.is_some() {
                return Err(UpdateFailure::new(
                    UpdateErrorCode::UpdateBusy,
                    "An interrupted HUD update requires manual recovery.",
                ));
            }
        } else if let Some(interrupted) = load_journal(&run_guard)? {
            recover_update(&self.config.plugin_dir, &run_guard, &interrupted, runtime)?;
        }

        // GitHub only supports hot reload. A signed feed may select offline staging.
        let feed = Feed::read(&self.config.plugin_dir)?;
        if feed.is_none() {
            runtime.ready().map_err(|_| UpdateFailure::unavailable())?;
        }

        let current = read_installed_version(&self.config.plugin_dir)
            .ok_or_else(UpdateFailure::unavailable)?;
        if !is_stable(&current) {
            return Err(UpdateFailure::unavailable());
        }
        if current == expected_version {
            clear_auto_attempts(&run_guard);
            return Ok(UpdateApplyResult {
                ok: true,
                status: Some("current".to_owned()),
                current_version: Some(current),
                channel: feed.map(|f| f.channel),
                code: None,
                error: None,
                ..Default::default()
            });
        }
        if !is_newer(expected_version, &current) {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateChanged,
                "The installed HUD version has changed.",
            ));
        }

        let lookup = self.lookup_release(&current, feed.as_ref())?;
        let Some(asset) = lookup.asset else {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateChanged,
                "The available HUD release changed. Check for updates again.",
            ));
        };
        if lookup.status != UpdateCheckStatus::Available
            || lookup.available_version.as_deref() != Some(expected_version)
        {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateChanged,
                "The available HUD release changed. Check for updates again.",
            ));
        }

        let staged = lookup.mode.as_deref() == Some("staged");
        if feed.is_some() && !staged {
            runtime.ready().map_err(|_| UpdateFailure::unavailable())?;
        }
        if auto {
            if !read_auto_hot_update_enabled(&self.config.plugin_dir) {
                return Err(UpdateFailure::new(
                    UpdateErrorCode::AutoUpdateDisabled,
                    "Automatic hot updates are disabled.",
                ));
            }
            write_auto_attempt(&run_guard, expected_version, self.now_ms())?;
        }

        let bytes = if let Some(source) = &feed {
            source.download(
                &self.transport,
                &asset.url,
                asset.size,
                Duration::from_secs(if staged { 120 } else { 25 }),
            )?
        } else {
            download_with_redirect_guard(
                &self.transport,
                &asset.url,
                asset.size,
                "application/octet-stream",
                true,
                Duration::from_secs(25),
            )?
        };
        if bytes.len() != asset.size || sha256_hex(&bytes) != asset.digest {
            return Err(UpdateFailure::invalid());
        }

        if Feed::read(&self.config.plugin_dir)? != feed {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateChanged,
                "Update source changed.",
            ));
        }

        if auto && !read_auto_hot_update_enabled(&self.config.plugin_dir) {
            return Err(UpdateFailure::new(
                UpdateErrorCode::AutoUpdateDisabled,
                "Automatic hot updates are disabled.",
            ));
        }

        if staged && let Some(source) = &feed {
            return source.stage(
                &self.config.hub_dir,
                &bytes,
                &asset.digest,
                expected_version,
                current,
                lookup.min_native_version,
            );
        }
        let bundle: UpdateBundle =
            serde_json::from_slice(&bytes).map_err(|_| UpdateFailure::invalid())?;
        validate_bundle(&bundle, expected_version).map_err(|_| UpdateFailure::invalid())?;
        let mut res = self.activate_bundle(&bundle, &run_guard, runtime, &current)?;
        res.mode = lookup.mode;
        res.channel = feed.map(|f| f.channel);
        res.min_native_version = lookup.min_native_version;
        clear_auto_attempts(&run_guard);
        self.invalidate_cache();
        Ok(res)
    }

    fn activate_bundle(
        &self,
        bundle: &UpdateBundle,
        run_guard: &SafePathGuard,
        runtime: &dyn UpdaterRuntime,
        current_version: &str,
    ) -> Result<UpdateApplyResult, UpdateFailure> {
        runtime.ready().map_err(|_| UpdateFailure::unavailable())?;
        let plugin_guard = SafePathGuard::new(&self.config.plugin_dir)
            .map_err(|_| UpdateFailure::unavailable())?;

        let drawer_code = if let Some(d) = bundle.files.get("hub-drawer-ui.js") {
            d.clone()
        } else {
            let bytes = plugin_guard
                .read_regular_limited(Path::new("hub-drawer-ui.js"), MAX_ASSET_BYTES as u64)
                .map_err(|_| UpdateFailure::unavailable())?;
            String::from_utf8(bytes).map_err(|_| UpdateFailure::unavailable())?
        };
        let Some(base_code) = bundle.files.get("renderer-base.js") else {
            return Err(UpdateFailure::invalid());
        };
        let bridge = runtime.bridge();
        let renderer = assemble_renderer(
            base_code,
            &drawer_code,
            Some(&bundle.version),
            bridge.as_ref(),
        );

        let mut target_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for (name, content) in &bundle.files {
            target_files.insert(name.clone(), content.as_bytes().to_vec());
        }
        target_files.insert("renderer-ui.js".to_owned(), renderer.into_bytes());
        target_files.insert(
            "hud-release.json".to_owned(),
            format!("{}\n", serde_json::json!({ "version": bundle.version })).into_bytes(),
        );

        // Anchor backup directories strictly via `plugin_guard` dirfd (`O_DIRECTORY | O_NOFOLLOW`)
        // so a symlinked `backups/` directory can never redirect writes outside `plugin_dir`.
        #[cfg(unix)]
        plugin_guard
            .open_verified_dir(Path::new("backups"), true)
            .map_err(|_| {
                UpdateFailure::new(
                    UpdateErrorCode::UpdateFailed,
                    "HUD backup directory is unavailable.",
                )
            })?;
        #[cfg(not(unix))]
        {
            plugin_guard
                .assert_no_symlink_segments(Path::new("backups"), true)
                .map_err(|_| {
                    UpdateFailure::new(
                        UpdateErrorCode::UpdateFailed,
                        "HUD backup directory is unavailable.",
                    )
                })?;
        }
        let backup_name = next_backup_dir_name();
        let backup_rel = PathBuf::from("backups").join(&backup_name);
        #[cfg(unix)]
        plugin_guard
            .open_verified_dir(&backup_rel, true)
            .map_err(|_| {
                UpdateFailure::new(
                    UpdateErrorCode::UpdateFailed,
                    "Failed to create HUD backup directory.",
                )
            })?;
        #[cfg(not(unix))]
        {
            fs::create_dir_all(plugin_guard.anchor().join(&backup_rel)).map_err(|_| {
                UpdateFailure::new(
                    UpdateErrorCode::UpdateFailed,
                    "Failed to create HUD backup directory.",
                )
            })?;
            plugin_guard
                .assert_no_symlink_segments(&backup_rel, false)
                .map_err(|_| {
                    UpdateFailure::new(
                        UpdateErrorCode::UpdateFailed,
                        "Failed to anchor HUD backup directory.",
                    )
                })?;
        }

        let mut journal_files: BTreeMap<String, Option<BackupFileMeta>> = BTreeMap::new();
        for name in target_files.keys() {
            match plugin_guard.open_regular_nofollow(Path::new(name)) {
                Ok(file) => {
                    let mode = read_open_file_mode(&file);
                    drop(file);
                    let orig_bytes = plugin_guard
                        .read_regular_limited(Path::new(name), MAX_ASSET_BYTES as u64)
                        .map_err(|_| {
                            UpdateFailure::new(
                                UpdateErrorCode::UpdateFailed,
                                "An installed HUD file is not a regular file.",
                            )
                        })?;
                    plugin_guard
                        .atomic_write_0600(backup_rel.join(name), &orig_bytes)
                        .map_err(|_| {
                            UpdateFailure::new(
                                UpdateErrorCode::UpdateFailed,
                                "Failed to write backup file.",
                            )
                        })?;
                    journal_files.insert(
                        name.clone(),
                        Some(BackupFileMeta {
                            hash: sha256_hex(&orig_bytes),
                            mode,
                        }),
                    );
                }
                Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                    journal_files.insert(name.clone(), None);
                }
                Err(_) => {
                    return Err(UpdateFailure::new(
                        UpdateErrorCode::UpdateFailed,
                        "An installed HUD file is not a regular file.",
                    ));
                }
            }
        }

        let journal = UpdateJournal {
            backup: backup_name,
            version: current_version.to_owned(),
            files: journal_files,
        };
        let journal_bytes = serde_json::to_vec(&journal).map_err(|_| {
            UpdateFailure::new(
                UpdateErrorCode::UpdateFailed,
                "Failed to serialize update journal.",
            )
        })?;
        run_guard
            .atomic_write_0600(Path::new(PENDING_JOURNAL_FILE), &journal_bytes)
            .map_err(|_| {
                UpdateFailure::new(
                    UpdateErrorCode::UpdateFailed,
                    "Failed to persist update journal.",
                )
            })?;

        let publish_result: Result<(), UpdateFailure> = (|| {
            for (name, bytes) in &target_files {
                plugin_guard
                    .atomic_write_0600(Path::new(name), bytes)
                    .map_err(|_| {
                        UpdateFailure::new(
                            UpdateErrorCode::UpdateFailed,
                            "Failed to publish updated HUD file.",
                        )
                    })?;
            }
            let bridge_hash = target_files.get("hub-bridge.cjs").map(|b| sha256_hex(b));
            runtime
                .reload(bridge_hash.as_deref())
                .map_err(|_| UpdateFailure::unavailable())?;
            run_guard
                .remove_file_safe(Path::new(PENDING_JOURNAL_FILE))
                .map_err(|_| {
                    UpdateFailure::new(
                        UpdateErrorCode::UpdateFailed,
                        "Failed to clear pending update journal.",
                    )
                })?;
            Ok(())
        })();

        match publish_result {
            Ok(()) => Ok(UpdateApplyResult {
                ok: true,
                status: Some("updated".to_owned()),
                current_version: Some(bundle.version.clone()),
                code: None,
                error: None,
                ..Default::default()
            }),
            Err(_) => {
                recover_update(&self.config.plugin_dir, run_guard, &journal, runtime)?;
                Err(UpdateFailure::new(
                    UpdateErrorCode::UpdateFailed,
                    "The running HUD did not accept the update. Its previous files were kept.",
                ))
            }
        }
    }
}

fn read_auto_attempts(run_guard: &SafePathGuard) -> Result<HashMap<String, u64>, UpdateFailure> {
    let bytes = match run_guard.read_regular_limited(Path::new(AUTO_ATTEMPT_FILE), 64 * 1024) {
        Ok(b) => b,
        Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HashMap::new());
        }
        Err(_) => return Err(UpdateFailure::unavailable()),
    };
    let mut versions = HashMap::new();
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(versions);
    };
    if let Some(map) = val.get("versions").and_then(Value::as_object) {
        for (ver, ts) in map {
            if is_stable(ver) {
                versions.insert(ver.clone(), ts.as_u64().unwrap_or(0));
            }
        }
    }
    if let Some(ver) = val.get("version").and_then(Value::as_str)
        && is_stable(ver)
        && !versions.contains_key(ver)
    {
        let ts = val.get("attemptedAt").and_then(Value::as_u64).unwrap_or(0);
        versions.insert(ver.to_owned(), ts);
    }
    Ok(versions)
}

fn write_auto_attempt(
    run_guard: &SafePathGuard,
    expected_version: &str,
    attempted_at: u64,
) -> Result<(), UpdateFailure> {
    let mut prev = read_auto_attempts(run_guard)?;
    prev.insert(expected_version.to_owned(), attempted_at);
    let mut entries: Vec<(String, u64)> = prev.into_iter().collect();
    if entries.len() > MAX_AUTO_ATTEMPT_VERSIONS {
        entries.sort_by(|a, b| {
            let a_cur = a.0 == expected_version;
            let b_cur = b.0 == expected_version;
            b_cur.cmp(&a_cur).then_with(|| b.1.cmp(&a.1))
        });
        entries.truncate(MAX_AUTO_ATTEMPT_VERSIONS);
    }
    let versions: BTreeMap<String, u64> = entries.into_iter().collect();
    let payload = serde_json::json!({
        "version": expected_version,
        "attemptedAt": attempted_at,
        "versions": versions,
    });
    let mut bytes = serde_json::to_vec(&payload).map_err(|_| UpdateFailure::unavailable())?;
    bytes.push(b'\n');
    run_guard
        .atomic_write_0600(Path::new(AUTO_ATTEMPT_FILE), &bytes)
        .map_err(|_| UpdateFailure::unavailable())
}

fn clear_auto_attempts(run_guard: &SafePathGuard) {
    let _ = run_guard.remove_file_safe(Path::new(AUTO_ATTEMPT_FILE));
}

fn next_backup_dir_name() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let seed = format!("{}-{}-{n}", std::process::id(), system_now_ms());
    let hex = sha256_hex(seed.as_bytes());
    let short = hex.get(..6).unwrap_or("000000");
    format!("hud-update-{short}")
}

#[cfg(unix)]
fn read_open_file_mode(file: &fs::File) -> u32 {
    file.metadata().map(|m| m.mode() & 0o777).unwrap_or(0o600)
}

#[cfg(not(unix))]
fn read_open_file_mode(_file: &fs::File) -> u32 {
    0o600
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
    use crate::http_transport::MockHttpTransport;
    use std::sync::atomic::AtomicUsize;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "t3-control-updater-{label}-{}-{n}",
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

    fn seed_installed_plugin(plugin_dir: &Path, version: &str) -> T3Result<()> {
        fs::create_dir_all(plugin_dir.join("run"))?;
        fs::write(plugin_dir.join("config.json"), br#"{"updateFeedUrl":""}"#)?;
        fs::write(plugin_dir.join("hud-release.cjs"), "module.exports = {};\n")?;
        fs::write(plugin_dir.join("hub-bridge.cjs"), "// bridge v1\n")?;
        fs::write(
            plugin_dir.join("rust-daemon-bridge.cjs"),
            "module.exports = {};\n",
        )?;
        fs::write(plugin_dir.join("renderer-base.js"), "// base v1\n")?;
        fs::write(plugin_dir.join("hub-drawer-ui.js"), "// drawer v1\n")?;
        fs::write(plugin_dir.join("renderer-ui.js"), "// assembled v1\n")?;
        fs::write(
            plugin_dir.join("hud-release.json"),
            format!("{{\"version\":\"{version}\"}}\n"),
        )?;
        Ok(())
    }

    fn make_valid_bundle(version: &str) -> UpdateBundle {
        let mut files = BTreeMap::new();
        files.insert("hud-release.cjs".to_owned(), "// release v2\n".to_owned());
        files.insert("hub-bridge.cjs".to_owned(), "// bridge v2\n".to_owned());
        files.insert(
            "rust-daemon-bridge.cjs".to_owned(),
            "// rust bridge v2\n".to_owned(),
        );
        files.insert("renderer-base.js".to_owned(), "// base v2\n".to_owned());
        files.insert("hub-drawer-ui.js".to_owned(), "// drawer v2\n".to_owned());
        UpdateBundle {
            schema: 1,
            version: version.to_owned(),
            files,
        }
    }

    #[test]
    fn validate_bundle_rejects_out_of_whitelist_files_and_bad_json() -> T3Result<()> {
        let mut bad = make_valid_bundle("2.0.0");
        bad.files
            .insert("../escape.js".to_owned(), "evil()".to_owned());
        assert!(validate_bundle(&bad, "2.0.0").is_err());

        let mut bad_json = make_valid_bundle("2.0.0");
        bad_json.files.insert(
            "plugins/t3-hub-memory/plugin.json".to_owned(),
            "not-json".to_owned(),
        );
        assert!(validate_bundle(&bad_json, "2.0.0").is_err());

        let good = make_valid_bundle("2.0.0");
        validate_bundle(&good, "2.0.0")?;
        Ok(())
    }

    #[test]
    fn redirect_guard_rejects_disallowed_hosts_and_accepts_github_cdn() -> T3Result<()> {
        // Disallowed redirect host must be rejected.
        let bad_http = MockHttpTransport::new();
        bad_http.push_response(
            302,
            vec![(
                "Location".to_owned(),
                "https://evil.example.com/payload.json".to_owned(),
            )],
            Vec::new(),
        );
        let err = download_with_redirect_guard(
            &bad_http,
            "https://github.com/kingmaozi/t3-code-hud/releases/download/v2.0.0/t3-hub-update.json",
            1024,
            "application/octet-stream",
            true,
            Duration::from_secs(5),
        );
        assert!(matches!(
            err,
            Err(UpdateFailure {
                code: UpdateErrorCode::UpdateInvalid,
                ..
            })
        ));

        // Allowed GitHub CDN host succeeds.
        let good_http = MockHttpTransport::new();
        good_http.push_response(
            302,
            vec![(
                "Location".to_owned(),
                "https://objects.githubusercontent.com/asset/123".to_owned(),
            )],
            Vec::new(),
        );
        good_http.push_response(200, vec![], b"{\"ok\":true}".to_vec());
        let data = download_with_redirect_guard(
            &good_http,
            "https://github.com/kingmaozi/t3-code-hud/releases/download/v2.0.0/t3-hub-update.json",
            1024,
            "application/octet-stream",
            true,
            Duration::from_secs(5),
        )?;
        assert_eq!(data, b"{\"ok\":true}");
        Ok(())
    }

    #[test]
    fn apply_rejects_wrong_sha256_and_recovers_via_journal_on_reload_failure() -> T3Result<()> {
        let dir = TempDir::new("apply-recover")?;
        let plugin_dir = dir.0.join("hud-plugin");
        seed_installed_plugin(&plugin_dir, "1.0.0")?;

        let bundle = make_valid_bundle("1.1.0");
        let bundle_bytes =
            serde_json::to_vec(&bundle).map_err(|e| T3Error::Protocol(e.to_string()))?;
        let bundle_sha = sha256_hex(&bundle_bytes);
        let asset_url =
            "https://github.com/kingmaozi/t3-code-hud/releases/download/v1.1.0/t3-hub-update.json";

        // 1. Wrong SHA-256 digest in downloaded bytes -> rejected with UPDATE_INVALID.
        let http_bad_sha = MockHttpTransport::new();
        let release_json = serde_json::json!({
            "tag_name": "v1.1.0",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": ASSET_NAME,
                "state": "uploaded",
                "browser_download_url": asset_url,
                "digest": format!("sha256:{bundle_sha}"),
                "size": bundle_bytes.len()
            }]
        });
        http_bad_sha.push_json(200, &release_json);
        let mut tampered = bundle_bytes.clone();
        if let Some(first) = tampered.first_mut() {
            *first = b' ';
        }
        http_bad_sha.push_response(200, vec![], tampered);

        let updater_bad =
            HudUpdater::new(HudUpdaterConfig::with_plugin_dir(&plugin_dir), http_bad_sha);
        let runtime = MockUpdaterRuntime::new(None);
        let bad_res = updater_bad.apply("1.1.0", false, &runtime);
        assert!(!bad_res.ok);
        assert_eq!(bad_res.code, Some(UpdateErrorCode::UpdateInvalid));
        assert_eq!(
            read_installed_version(&plugin_dir).as_deref(),
            Some("1.0.0")
        );

        // 2. Reload fails during activation -> automatic journal rollback restores v1.0.0!
        let http_rollback = MockHttpTransport::new();
        http_rollback.push_json(200, &release_json);
        http_rollback.push_response(200, vec![], bundle_bytes.clone());

        let updater_rb = HudUpdater::new(
            HudUpdaterConfig::with_plugin_dir(&plugin_dir),
            http_rollback,
        );
        let failing_rt = MockUpdaterRuntime::new(None);
        failing_rt.set_fail_next_reloads(1); // fail activation reload, succeed rollback reload
        let rb_res = updater_rb.apply("1.1.0", false, &failing_rt);
        assert!(!rb_res.ok);
        assert_eq!(rb_res.code, Some(UpdateErrorCode::UpdateFailed));
        assert_eq!(
            read_installed_version(&plugin_dir).as_deref(),
            Some("1.0.0")
        );
        assert_eq!(
            fs::read_to_string(plugin_dir.join("hub-bridge.cjs"))?,
            "// bridge v1\n"
        );
        assert!(!plugin_dir.join("run").join(PENDING_JOURNAL_FILE).exists());

        // 3. When both activation and rollback reload fail, journal remains and check() reports Recoverable!
        let http_stuck = MockHttpTransport::new();
        http_stuck.push_json(200, &release_json);
        http_stuck.push_response(200, vec![], bundle_bytes);
        let updater_stuck =
            HudUpdater::new(HudUpdaterConfig::with_plugin_dir(&plugin_dir), http_stuck);
        let stuck_rt = MockUpdaterRuntime::new(None);
        stuck_rt.set_fail_next_reloads(2);
        let stuck_res = updater_stuck.apply("1.1.0", false, &stuck_rt);
        assert!(!stuck_res.ok);
        assert_eq!(stuck_res.code, Some(UpdateErrorCode::UpdateRollbackFailed));
        assert!(plugin_dir.join("run").join(PENDING_JOURNAL_FILE).exists());

        let check_rec = updater_stuck.check(false);
        assert!(check_rec.ok);
        assert_eq!(check_rec.status, Some(UpdateCheckStatus::Recoverable));
        assert_eq!(check_rec.current_version.as_deref(), Some("1.0.0"));
        Ok(())
    }

    #[test]
    fn installer_defaults_preserve_existing_auto_update_choices() -> T3Result<()> {
        let dir = TempDir::new("install-config")?;
        let patch = serde_json::Map::from_iter([("defaultLang".into(), Value::from("en"))]);
        let config = dir.0.join("config.json");
        crate::update_hud_config_patch(&dir.0, &patch)?;
        assert_eq!(crate::read_plugin_config(&dir.0)?["autoHotUpdate"], true);
        for value in [Value::Bool(false), Value::Null, Value::from("true")] {
            let existing = serde_json::json!({"autoHotUpdate":value, "other":42});
            fs::write(&config, existing.to_string())?;
            crate::update_hud_config_patch(&dir.0, &patch)?;
            let saved = crate::read_plugin_config(&dir.0)?;
            assert_eq!(saved["autoHotUpdate"], value);
            assert_eq!(saved["other"], 42);
        }
        Ok(())
    }

    #[test]
    fn check_status_and_auto_hot_update_config_roundtrip() -> T3Result<()> {
        let dir = TempDir::new("config")?;
        let plugin_dir = dir.0.join("hud-plugin");
        seed_installed_plugin(&plugin_dir, "1.0.0")?;

        assert!(read_auto_hot_update_enabled(&plugin_dir));
        write_auto_hot_update_enabled(&plugin_dir, false)?;
        assert!(!read_auto_hot_update_enabled(&plugin_dir));
        write_auto_hot_update_enabled(&plugin_dir, true)?;
        assert!(read_auto_hot_update_enabled(&plugin_dir));

        let http = MockHttpTransport::new();
        http.push_json(
            200,
            &serde_json::json!({
                "tag_name": "v1.2.0",
                "draft": false,
                "prerelease": false,
                "assets": []
            }),
        );
        let updater = HudUpdater::new(HudUpdaterConfig::with_plugin_dir(&plugin_dir), http);
        let check = updater.check(false);
        assert!(check.ok);
        assert_eq!(check.status, Some(UpdateCheckStatus::Unsupported));
        assert_eq!(check.available_version.as_deref(), Some("1.2.0"));
        Ok(())
    }

    #[test]
    fn assemble_renderer_is_idempotent_and_embeds_loopback_bridge_only() {
        let base = "window.__t3HudReleaseVersion = \"1.0.0\";\nconsole.log('base');\n";
        let drawer = "console.log('drawer');";
        let bridge = BridgeInfo {
            url: "http://127.0.0.1:41234/".to_owned(),
            token: "a".repeat(64),
        };
        let once = assemble_renderer(base, drawer, Some("1.2.0"), Some(&bridge));
        assert!(once.contains("window.__t3HubSidecarBridge"));
        assert!(once.contains("window.__t3HudReleaseVersion = \"1.2.0\";"));
        assert!(once.contains(DRAWER_START));
        assert!(once.contains(DRAWER_END));

        let twice = assemble_renderer(&once, drawer, Some("1.2.0"), Some(&bridge));
        assert_eq!(once, twice);

        // Non-loopback bridge URL must be ignored.
        let remote_bridge = BridgeInfo {
            url: "http://10.0.0.5:41234/".to_owned(),
            token: "b".repeat(64),
        };
        let no_remote = assemble_renderer(base, drawer, Some("1.2.0"), Some(&remote_bridge));
        assert!(!no_remote.contains("__t3HubSidecarBridge"));
    }

    #[test]
    fn unavailable_runtime_fails_closed_before_writing_any_disk_files() -> T3Result<()> {
        let dir = TempDir::new("unavail-rt")?;
        let plugin_dir = dir.0.join("hud-plugin");
        seed_installed_plugin(&plugin_dir, "1.0.0")?;

        let http = MockHttpTransport::new();
        let updater = HudUpdater::new(HudUpdaterConfig::with_plugin_dir(&plugin_dir), http);
        let rt = UnavailableUpdaterRuntime;
        assert!(rt.ready().is_err());
        assert!(rt.reload(Some("deadbeef")).is_err());

        let res = updater.apply("1.1.0", true, &rt);
        assert!(!res.ok);
        assert_eq!(res.code, Some(UpdateErrorCode::HudUnavailable));
        assert!(!plugin_dir.join("backups").exists());
        assert!(!plugin_dir.join("run").join(PENDING_JOURNAL_FILE).exists());
        assert!(!plugin_dir.join("run").join(AUTO_ATTEMPT_FILE).exists());
        assert_eq!(
            fs::read_to_string(plugin_dir.join("hub-bridge.cjs"))?,
            "// bridge v1\n"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_backups_dir_rejected_and_recover_propagates_delete_failure() -> T3Result<()> {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("backup-symlink")?;
        let plugin_dir = dir.0.join("hud-plugin");
        seed_installed_plugin(&plugin_dir, "1.0.0")?;
        let outside = dir.0.join("outside-backups");
        fs::create_dir_all(&outside)?;
        symlink(&outside, plugin_dir.join("backups"))?;

        let bundle = make_valid_bundle("1.1.0");
        let bundle_bytes =
            serde_json::to_vec(&bundle).map_err(|e| T3Error::Protocol(e.to_string()))?;
        let bundle_sha = sha256_hex(&bundle_bytes);
        let asset_url =
            "https://github.com/kingmaozi/t3-code-hud/releases/download/v1.1.0/t3-hub-update.json";
        let release_json = serde_json::json!({
            "tag_name": "v1.1.0",
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": ASSET_NAME,
                "state": "uploaded",
                "browser_download_url": asset_url,
                "digest": format!("sha256:{bundle_sha}"),
                "size": bundle_bytes.len()
            }]
        });

        let http = MockHttpTransport::new();
        http.push_json(200, &release_json);
        http.push_response(200, vec![], bundle_bytes);
        let updater = HudUpdater::new(HudUpdaterConfig::with_plugin_dir(&plugin_dir), http);
        let rt = MockUpdaterRuntime::new(None);
        let res = updater.apply("1.1.0", false, &rt);
        assert!(!res.ok);
        assert_eq!(res.code, Some(UpdateErrorCode::UpdateFailed));
        assert_eq!(fs::read_dir(&outside)?.count(), 0);

        // Now test recover_update propagating removal failure for a previously-absent file
        // replaced by a directory (not NotFound) and preserving the pending journal!
        let dir2 = TempDir::new("recover-del-fail")?;
        let pdir2 = dir2.0.join("hud-plugin");
        seed_installed_plugin(&pdir2, "1.0.0")?;
        let backup_name = "hud-update-abcdef";
        let backup_path = pdir2.join("backups").join(backup_name);
        fs::create_dir_all(&backup_path)?;

        let mut jfiles = BTreeMap::new();
        for name in [
            "hud-release.cjs",
            "hub-bridge.cjs",
            "rust-daemon-bridge.cjs",
            "renderer-base.js",
            "renderer-ui.js",
            "hud-release.json",
        ] {
            let content = fs::read(pdir2.join(name))?;
            fs::write(backup_path.join(name), &content)?;
            jfiles.insert(
                name.to_owned(),
                Some(BackupFileMeta {
                    hash: sha256_hex(&content),
                    mode: 0o600,
                }),
            );
        }
        // Mark an optional newly-added target as originally absent (`None`), then place a
        // directory at its path so `remove_file_safe` fails with IsADirectory!
        jfiles.insert("hud-config.cjs".to_owned(), None);
        fs::create_dir_all(pdir2.join("hud-config.cjs"))?;

        let journal = UpdateJournal {
            backup: backup_name.to_owned(),
            version: "1.0.0".to_owned(),
            files: jfiles,
        };
        let run_guard = SafePathGuard::new(pdir2.join("run"))?;
        run_guard.atomic_write_0600(
            Path::new(PENDING_JOURNAL_FILE),
            &serde_json::to_vec(&journal).map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;

        let rec = recover_update(&pdir2, &run_guard, &journal, &MockUpdaterRuntime::new(None));
        assert!(matches!(
            rec,
            Err(UpdateFailure {
                code: UpdateErrorCode::UpdateRollbackFailed,
                ..
            })
        ));
        assert!(pdir2.join("run").join(PENDING_JOURNAL_FILE).is_file());
        Ok(())
    }

    #[test]
    fn updater_honors_node_hud_update_lock_and_reclaims_stale_pid() -> T3Result<()> {
        let dir = TempDir::new("node-lock")?;
        let plugin_dir = dir.0.join("hud-plugin");
        seed_installed_plugin(&plugin_dir, "1.0.0")?;

        // Live PID in Node's `run/hud-update.lock` blocks both check() and apply().
        let lock_dir = plugin_dir.join("run").join(UPDATE_LOCK_FILE);
        fs::create_dir_all(&lock_dir)?;
        let live_marker = format!(
            "owner-{}-11111111-2222-4333-8444-555555555555",
            std::process::id()
        );
        fs::write(lock_dir.join(&live_marker), b"")?;

        let updater = HudUpdater::new(
            HudUpdaterConfig::with_plugin_dir(&plugin_dir),
            MockHttpTransport::new(),
        );
        let check_busy = updater.check(false);
        assert!(!check_busy.ok);
        assert_eq!(check_busy.code, Some(UpdateErrorCode::UpdateBusy));

        let apply_busy = updater.apply("1.1.0", false, &MockUpdaterRuntime::new(None));
        assert!(!apply_busy.ok);
        assert_eq!(apply_busy.code, Some(UpdateErrorCode::UpdateBusy));

        // Replace live marker with a dead PID -> apply() reclaims the stale lock cleanly!
        fs::remove_file(lock_dir.join(&live_marker))?;
        let dead_marker = "owner-999999999-11111111-2222-4333-8444-555555555555";
        fs::write(lock_dir.join(dead_marker), b"")?;

        let apply_current = updater.apply("1.0.0", false, &MockUpdaterRuntime::new(None));
        assert!(apply_current.ok);
        assert_eq!(apply_current.status.as_deref(), Some("current"));
        assert!(!lock_dir.exists());
        Ok(())
    }

    #[test]
    fn validate_bundle_and_journal_support_transitional_sources() -> T3Result<()> {
        let mut bundle = make_valid_bundle("2.1.0");
        bundle.files.insert(
            "hub-update.cjs".to_owned(),
            "// transition shim\n".to_owned(),
        );
        bundle.files.insert(
            "backend.cjs".to_owned(),
            "// transition backend\n".to_owned(),
        );
        validate_bundle(&bundle, "2.1.0")?;

        // Legacy journal containing `hub-update.cjs` + `backend.cjs` loads cleanly.
        let dir = TempDir::new("legacy-journal")?;
        let run_dir = dir.0.join("run");
        fs::create_dir_all(&run_dir)?;
        let run_guard = SafePathGuard::new(&run_dir)?;
        let mut jfiles = BTreeMap::new();
        for name in [
            "hud-release.cjs",
            "hub-update.cjs",
            "backend.cjs",
            "renderer-base.js",
            "renderer-ui.js",
            "hud-release.json",
        ] {
            jfiles.insert(
                name.to_owned(),
                Some(BackupFileMeta {
                    hash: sha256_hex(name.as_bytes()),
                    mode: 0o600,
                }),
            );
        }
        let journal = UpdateJournal {
            backup: "hud-update-abc123".to_owned(),
            version: "1.4.0".to_owned(),
            files: jfiles,
        };
        run_guard.atomic_write_0600(
            Path::new(PENDING_JOURNAL_FILE),
            &serde_json::to_vec(&journal).map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;
        let loaded = load_journal(&run_guard).map_err(T3Error::from)?;
        assert_eq!(loaded, Some(journal));
        Ok(())
    }
}
