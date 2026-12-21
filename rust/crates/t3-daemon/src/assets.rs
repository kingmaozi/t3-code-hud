//! Compile-time embedded browser UI and official plugin assets for single-binary
//! `t3-hub` distribution.
//!
//! Embeds the 6 active browser/plugin assets plus root `package.json` version via
//! `include_str!`, exposes cached SHA-256 metadata for `hub:getDrawerScript` and
//! `t3-hub version` / `t3-hub assets hash`, and provides dirfd-anchored atomic
//! export via [`SafePathGuard::atomic_write_0600`] with optional
//! [`t3_control::assemble_renderer`] assembly.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path};
use std::sync::OnceLock;
use t3_control::{BridgeInfo, ParsedUrl, assemble_renderer};
#[cfg(unix)]
use t3_core::FlockGuard;
use t3_core::{SafePathGuard, T3Error, T3Result, sha256_hex};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const ASSETS_EXPORT_LOCK_FILE: &str = ".assets-export.lock";
const MAX_BACKUP_ASSET_BYTES: u64 = 32 * 1024 * 1024;

const EMBEDDED_PACKAGE_JSON: &str = include_str!("../../../../package.json");
const EMBEDDED_RENDERER_BASE: &str = include_str!("../../../../src/renderer-ui.js");
const EMBEDDED_DRAWER_SCRIPT: &str = include_str!("../../../../src/hub-drawer-ui.js");
const EMBEDDED_MEMORY_PLUGIN_UI: &str = include_str!("../../../../plugins/t3-hub-memory/ui.js");
const EMBEDDED_MEMORY_PLUGIN_MANIFEST: &str =
    include_str!("../../../../plugins/t3-hub-memory/plugin.json");
const EMBEDDED_COMPANION_PLUGIN_UI: &str =
    include_str!("../../../../plugins/t3-hub-companion/ui.js");
const EMBEDDED_COMPANION_PLUGIN_MANIFEST: &str =
    include_str!("../../../../plugins/t3-hub-companion/plugin.json");

/// Metadata describing a single embedded or exported UI asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedAssetInfo {
    /// Relative destination filename under the HUD plugin directory.
    pub name: String,
    /// Original source path in the repository (or generation descriptor).
    pub source_path: String,
    /// Exact UTF-8 byte length.
    pub bytes: usize,
    /// Lowercase SHA-256 hex digest (64 chars).
    pub sha256: String,
}

/// Optional assembly settings passed to [`export_embedded_assets`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssembleExportOptions {
    /// Optional release version override stamped into `renderer-ui.js` and
    /// `hud-release.json` (defaults to [`embedded_version()`]).
    pub version: Option<String>,
    /// Optional loopback sidecar bridge metadata embedded into `renderer-ui.js`.
    pub bridge: Option<BridgeInfo>,
}

/// Result summary returned by [`export_embedded_assets`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedAssetsReport {
    /// Canonical destination directory where files were atomically written.
    pub dest_dir: String,
    /// Release version associated with the export.
    pub version: String,
    /// Whether `renderer-ui.js` and `hud-release.json` were assembled and written.
    pub assembled: bool,
    /// Metadata for every file written to `dest_dir`.
    pub files: Vec<EmbeddedAssetInfo>,
}

/// Returns the HUD release version embedded from root `package.json`.
#[must_use]
pub fn embedded_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            serde_json::from_str::<Value>(EMBEDDED_PACKAGE_JSON)
                .ok()
                .and_then(|v| {
                    v.get("version")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| is_valid_release_version(s))
                        .map(ToOwned::to_owned)
                })
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
        })
        .as_str()
}

/// Returns the embedded `src/hub-drawer-ui.js` browser drawer script.
#[must_use]
pub const fn embedded_drawer_script() -> &'static str {
    EMBEDDED_DRAWER_SCRIPT
}

/// Returns the cached lowercase SHA-256 hex digest of [`embedded_drawer_script`].
#[must_use]
pub fn embedded_drawer_script_sha256() -> &'static str {
    static DIGEST: OnceLock<String> = OnceLock::new();
    DIGEST
        .get_or_init(|| sha256_hex(EMBEDDED_DRAWER_SCRIPT.as_bytes()))
        .as_str()
}

/// Returns the embedded `src/renderer-ui.js` base renderer script (`renderer-base.js`).
#[must_use]
pub const fn embedded_renderer_base() -> &'static str {
    EMBEDDED_RENDERER_BASE
}

/// Returns the embedded `plugins/t3-hub-memory/ui.js` official plugin UI script.
#[must_use]
pub const fn embedded_memory_plugin_ui() -> &'static str {
    EMBEDDED_MEMORY_PLUGIN_UI
}

/// Returns the embedded `plugins/t3-hub-memory/plugin.json` official plugin manifest.
#[must_use]
pub const fn embedded_memory_plugin_manifest() -> &'static str {
    EMBEDDED_MEMORY_PLUGIN_MANIFEST
}

/// Returns the embedded `plugins/t3-hub-companion/ui.js` official plugin UI script.
#[must_use]
pub const fn embedded_companion_plugin_ui() -> &'static str {
    EMBEDDED_COMPANION_PLUGIN_UI
}

/// Returns the embedded `plugins/t3-hub-companion/plugin.json` official plugin manifest.
#[must_use]
pub const fn embedded_companion_plugin_manifest() -> &'static str {
    EMBEDDED_COMPANION_PLUGIN_MANIFEST
}

/// Returns cached byte-length and SHA-256 summaries for all 6 embedded UI/plugin assets.
#[must_use]
pub fn embedded_assets_summary() -> Vec<EmbeddedAssetInfo> {
    static SUMMARY: OnceLock<Vec<EmbeddedAssetInfo>> = OnceLock::new();
    SUMMARY
        .get_or_init(|| {
            embedded_entries()
                .iter()
                .map(|&(name, source_path, content)| EmbeddedAssetInfo {
                    name: name.to_owned(),
                    source_path: source_path.to_owned(),
                    bytes: content.len(),
                    sha256: sha256_hex(content.as_bytes()),
                })
                .collect()
        })
        .clone()
}

/// Atomically exports all embedded UI/plugin assets into `dest_dir` using a
/// dirfd-anchored [`SafePathGuard::open_or_create_dir_no_follow`], an exclusive
/// directory [`FlockGuard`], full in-memory staging + SHA-256 verification, and
/// transactional rollback so concurrent or mid-flight failing exports never
/// leave mixed asset versions on disk.
///
/// When `assemble_opts` is `Some`, also assembles `renderer-ui.js` via
/// [`t3_control::assemble_renderer`] and writes `hud-release.json` with the
/// effective release version so [`t3_control::read_installed_version`] can
/// verify the installation directly.
pub fn export_embedded_assets(
    dest_dir: &Path,
    assemble_opts: Option<&AssembleExportOptions>,
) -> T3Result<ExportedAssetsReport> {
    let effective_version = match assemble_opts.and_then(|o| o.version.as_deref()) {
        Some(raw) => {
            let trimmed = raw.trim();
            if !is_valid_release_version(trimmed) {
                return Err(T3Error::Protocol(format!(
                    "invalid release version for asset export: {raw}"
                )));
            }
            trimmed.to_owned()
        }
        None => embedded_version().to_owned(),
    };

    if let Some(bridge) = assemble_opts.and_then(|o| o.bridge.as_ref()) {
        validate_loopback_bridge(bridge)?;
    }

    let (staged, assembled) = build_and_validate_staged_assets(&effective_version, assemble_opts)?;
    let guard = ensure_export_dest_dir(dest_dir)?;

    #[cfg(unix)]
    let _export_lock = FlockGuard::lock_exclusive_in_guard(&guard, ASSETS_EXPORT_LOCK_FILE)?;

    let files = publish_staged_assets_with_rollback(&guard, &staged, |g, entry| {
        g.atomic_write_0600(Path::new(&entry.name), &entry.bytes)
    })?;

    Ok(ExportedAssetsReport {
        dest_dir: guard.anchor().to_string_lossy().into_owned(),
        version: effective_version,
        assembled,
        files,
    })
}

struct StagedAsset {
    name: String,
    source_path: String,
    bytes: Vec<u8>,
    sha256: String,
}

enum OriginalAsset {
    Missing,
    Existing { bytes: Vec<u8>, mode: u32 },
}

fn build_and_validate_staged_assets(
    effective_version: &str,
    assemble_opts: Option<&AssembleExportOptions>,
) -> T3Result<(Vec<StagedAsset>, bool)> {
    let mut staged = Vec::with_capacity(if assemble_opts.is_some() { 8 } else { 6 });

    for (name, source_path, content) in embedded_entries() {
        let bytes = content.as_bytes().to_vec();
        let sha256 = sha256_hex(&bytes);
        staged.push(StagedAsset {
            name: name.to_owned(),
            source_path: source_path.to_owned(),
            bytes,
            sha256,
        });
    }

    let assembled = if let Some(opts) = assemble_opts {
        let renderer_code = assemble_renderer(
            EMBEDDED_RENDERER_BASE,
            EMBEDDED_DRAWER_SCRIPT,
            Some(effective_version),
            opts.bridge.as_ref(),
        );
        let renderer_bytes = renderer_code.into_bytes();
        let renderer_sha256 = sha256_hex(&renderer_bytes);
        staged.push(StagedAsset {
            name: "renderer-ui.js".to_owned(),
            source_path: "assembled:renderer-base.js+hub-drawer-ui.js".to_owned(),
            bytes: renderer_bytes,
            sha256: renderer_sha256,
        });

        let release_json = format!("{}\n", json!({ "version": effective_version }));
        let parsed_release: Value = serde_json::from_str(&release_json).map_err(|err| {
            T3Error::Protocol(format!(
                "failed to validate generated hud-release.json: {err}"
            ))
        })?;
        if parsed_release.get("version").and_then(Value::as_str) != Some(effective_version) {
            return Err(T3Error::Protocol(
                "generated hud-release.json version mismatch".to_owned(),
            ));
        }
        let release_bytes = release_json.into_bytes();
        let release_sha256 = sha256_hex(&release_bytes);
        staged.push(StagedAsset {
            name: "hud-release.json".to_owned(),
            source_path: "generated:hud-release.json".to_owned(),
            bytes: release_bytes,
            sha256: release_sha256,
        });
        true
    } else {
        false
    };

    let mut seen_names = HashSet::with_capacity(staged.len());
    for entry in &staged {
        if !seen_names.insert(entry.name.as_str()) {
            return Err(T3Error::Protocol(format!(
                "duplicate staged asset entry: {}",
                entry.name
            )));
        }
        if entry.bytes.is_empty() {
            return Err(T3Error::Protocol(format!(
                "staged asset {} must not be empty",
                entry.name
            )));
        }
        let valid_sha = entry.sha256.len() == 64
            && entry
                .sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && sha256_hex(&entry.bytes) == entry.sha256;
        if !valid_sha {
            return Err(T3Error::Protocol(format!(
                "staged asset {} failed SHA-256 verification",
                entry.name
            )));
        }
    }

    Ok((staged, assembled))
}

fn backup_existing_asset(guard: &SafePathGuard, rel_path: &Path) -> T3Result<OriginalAsset> {
    let file = match guard.open_regular_nofollow(rel_path) {
        Ok(f) => f,
        Err(T3Error::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(OriginalAsset::Missing);
        }
        Err(err) => return Err(err),
    };

    let display_path = guard.anchor().join(rel_path);
    let meta = file.metadata()?;
    if meta.len() > MAX_BACKUP_ASSET_BYTES {
        return Err(T3Error::FileTooLarge {
            path: display_path,
            actual: meta.len(),
            limit: MAX_BACKUP_ASSET_BYTES,
        });
    }

    #[cfg(unix)]
    let mode = meta.permissions().mode() & 0o777;
    #[cfg(not(unix))]
    let mode = 0o600;

    let initial_cap = usize::try_from(meta.len().min(1024 * 1024)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(initial_cap);
    let mut limited = file.take(MAX_BACKUP_ASSET_BYTES.saturating_add(1));
    limited.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BACKUP_ASSET_BYTES {
        return Err(T3Error::FileTooLarge {
            path: display_path,
            actual: bytes.len() as u64,
            limit: MAX_BACKUP_ASSET_BYTES,
        });
    }

    Ok(OriginalAsset::Existing { bytes, mode })
}

fn publish_staged_assets_with_rollback<F>(
    guard: &SafePathGuard,
    staged: &[StagedAsset],
    mut write_entry: F,
) -> T3Result<Vec<EmbeddedAssetInfo>>
where
    F: FnMut(&SafePathGuard, &StagedAsset) -> T3Result<()>,
{
    let mut backups = Vec::with_capacity(staged.len());
    for entry in staged {
        backups.push(backup_existing_asset(guard, Path::new(&entry.name))?);
    }

    for (committed, entry) in staged.iter().enumerate() {
        if let Err(write_err) = write_entry(guard, entry) {
            let mut rollback_errors = Vec::new();
            for rb_idx in (0..committed).rev() {
                let target = Path::new(&staged[rb_idx].name);
                let rb_res = match &backups[rb_idx] {
                    OriginalAsset::Existing { bytes, mode } => {
                        guard.write_atomic_private(target, bytes, *mode)
                    }
                    OriginalAsset::Missing => guard.remove_file_safe(target),
                };
                if let Err(rb_err) = rb_res {
                    rollback_errors.push(format!("{}: {rb_err}", staged[rb_idx].name));
                }
            }
            if rollback_errors.is_empty() {
                return Err(write_err);
            }
            return Err(T3Error::Other(format!(
                "asset export failed ({write_err}); rollback errors: {}",
                rollback_errors.join("; ")
            )));
        }
    }

    Ok(staged
        .iter()
        .map(|entry| EmbeddedAssetInfo {
            name: entry.name.clone(),
            source_path: entry.source_path.clone(),
            bytes: entry.bytes.len(),
            sha256: entry.sha256.clone(),
        })
        .collect())
}

const fn embedded_entries() -> [(&'static str, &'static str, &'static str); 6] {
    [
        (
            "renderer-base.js",
            "src/renderer-ui.js",
            EMBEDDED_RENDERER_BASE,
        ),
        (
            "hub-drawer-ui.js",
            "src/hub-drawer-ui.js",
            EMBEDDED_DRAWER_SCRIPT,
        ),
        (
            "plugins/t3-hub-memory/ui.js",
            "plugins/t3-hub-memory/ui.js",
            EMBEDDED_MEMORY_PLUGIN_UI,
        ),
        (
            "plugins/t3-hub-memory/plugin.json",
            "plugins/t3-hub-memory/plugin.json",
            EMBEDDED_MEMORY_PLUGIN_MANIFEST,
        ),
        (
            "plugins/t3-hub-companion/plugin.json",
            "plugins/t3-hub-companion/plugin.json",
            EMBEDDED_COMPANION_PLUGIN_MANIFEST,
        ),
        (
            "plugins/t3-hub-companion/ui.js",
            "plugins/t3-hub-companion/ui.js",
            EMBEDDED_COMPANION_PLUGIN_UI,
        ),
    ]
}

fn is_valid_release_version(version: &str) -> bool {
    let (core, suffix) = match version.find(['-', '+']) {
        Some(idx) => (&version[..idx], Some(&version[idx + 1..])),
        None => (version, None),
    };
    let mut parts = core.split('.');
    let valid_core = parts.next().is_some_and(is_ascii_digits)
        && parts.next().is_some_and(is_ascii_digits)
        && parts.next().is_some_and(is_ascii_digits)
        && parts.next().is_none();
    if !valid_core {
        return false;
    }
    match suffix {
        None => true,
        Some(rest) => {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
        }
    }
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn validate_loopback_bridge(bridge: &BridgeInfo) -> T3Result<()> {
    let token = bridge.token.trim();
    if token.is_empty() || token.bytes().any(|b| b <= 0x1F || b == 0x7F) {
        return Err(T3Error::Protocol(
            "invalid bridge token: must be non-empty without control characters".to_owned(),
        ));
    }
    let parsed = ParsedUrl::parse(&bridge.url)?;
    let is_loopback = matches!(parsed.host.as_str(), "127.0.0.1" | "localhost" | "[::1]");
    if parsed.scheme != "http"
        || !is_loopback
        || parsed.has_userinfo
        || parsed.path_and_query != "/"
    {
        return Err(T3Error::Protocol(format!(
            "invalid bridge URL (must be http://127.0.0.1:<port> loopback origin): {}",
            bridge.url
        )));
    }
    Ok(())
}

fn ensure_export_dest_dir(dest_dir: &Path) -> T3Result<SafePathGuard> {
    if dest_dir.as_os_str().is_empty() {
        return Err(T3Error::InvalidProjectScope(
            "export destination directory must not be empty".to_owned(),
        ));
    }
    if dest_dir.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(T3Error::InvalidProjectScope(
            "export destination path must not contain NUL bytes".to_owned(),
        ));
    }

    for comp in dest_dir.components() {
        if matches!(comp, Component::ParentDir | Component::Prefix(_)) {
            return Err(T3Error::PathOutsideRoot {
                path: dest_dir.to_path_buf(),
                root: dest_dir.to_path_buf(),
            });
        }
    }

    let abs_dest = if dest_dir.is_absolute() {
        dest_dir.to_path_buf()
    } else {
        fs::canonicalize(std::env::current_dir()?)?.join(dest_dir)
    };

    SafePathGuard::open_or_create_dir_no_follow(&abs_dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_control::read_installed_version;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3d-assets-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn embedded_assets_are_non_empty_with_stable_sha256_and_valid_manifest() -> T3Result<()> {
        assert!(!embedded_version().is_empty());
        assert!(is_valid_release_version(embedded_version()));
        assert!(!embedded_renderer_base().trim().is_empty());
        assert!(!embedded_drawer_script().trim().is_empty());
        assert!(!embedded_memory_plugin_ui().trim().is_empty());
        assert!(!embedded_memory_plugin_manifest().trim().is_empty());

        let manifest: Value = serde_json::from_str(embedded_memory_plugin_manifest())
            .map_err(|err| T3Error::Protocol(format!("invalid embedded plugin.json: {err}")))?;
        assert_eq!(manifest["id"], "t3-hub-memory");
        assert_eq!(manifest["official"], true);

        let first = embedded_assets_summary();
        let second = embedded_assets_summary();
        assert_eq!(first.len(), 6);
        assert_eq!(first, second);

        for item in &first {
            assert!(item.bytes > 0, "asset {} must be non-empty", item.name);
            assert_eq!(
                item.sha256.len(),
                64,
                "asset {} sha256 must be 64 hex chars",
                item.name
            );
            assert!(
                item.sha256
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            );
        }

        let drawer_info = first
            .iter()
            .find(|a| a.name == "hub-drawer-ui.js")
            .ok_or_else(|| T3Error::Other("missing hub-drawer-ui.js summary".to_owned()))?;
        assert_eq!(drawer_info.sha256, embedded_drawer_script_sha256());
        assert_eq!(drawer_info.bytes, embedded_drawer_script().len());
        Ok(())
    }

    #[test]
    fn export_embedded_assets_writes_atomically_and_assembles_verifiable_release() -> T3Result<()> {
        let dir = TestDir::new("export")?;

        // 1. Raw export without assembly writes exactly 6 files with 0600 permissions.
        let raw_dest = dir.0.join("raw-out");
        let raw_report = export_embedded_assets(&raw_dest, None)?;
        assert!(!raw_report.assembled);
        assert_eq!(raw_report.version, embedded_version());
        assert_eq!(raw_report.files.len(), 6);
        assert!(!raw_dest.join("renderer-ui.js").exists());
        assert!(!raw_dest.join("hud-release.json").exists());
        assert_eq!(
            fs::read_to_string(raw_dest.join("renderer-base.js"))?,
            embedded_renderer_base()
        );
        assert_eq!(
            fs::read_to_string(raw_dest.join("hub-drawer-ui.js"))?,
            embedded_drawer_script()
        );
        assert_eq!(
            fs::read_to_string(raw_dest.join("plugins/t3-hub-memory/ui.js"))?,
            embedded_memory_plugin_ui()
        );
        assert_eq!(
            fs::read_to_string(raw_dest.join("plugins/t3-hub-memory/plugin.json"))?,
            embedded_memory_plugin_manifest()
        );
        assert_eq!(
            fs::read_to_string(raw_dest.join("plugins/t3-hub-companion/plugin.json"))?,
            embedded_companion_plugin_manifest()
        );
        assert_eq!(
            fs::read_to_string(raw_dest.join("plugins/t3-hub-companion/ui.js"))?,
            embedded_companion_plugin_ui()
        );

        #[cfg(unix)]
        {
            let mode = fs::metadata(raw_dest.join("hub-drawer-ui.js"))?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 2. Assembled export writes 8 files including renderer-ui.js & hud-release.json.
        let asm_dest = dir.0.join("assembled-out");
        let report = export_embedded_assets(
            &asm_dest,
            Some(&AssembleExportOptions {
                version: Some("9.8.7".to_owned()),
                bridge: Some(BridgeInfo {
                    url: "http://127.0.0.1:43210".to_owned(),
                    token: "abcdef0123456789".to_owned(),
                }),
            }),
        )?;
        assert!(report.assembled);
        assert_eq!(report.version, "9.8.7");
        assert_eq!(report.files.len(), 8);

        assert_eq!(read_installed_version(&asm_dest).as_deref(), Some("9.8.7"));

        let assembled_js = fs::read_to_string(asm_dest.join("renderer-ui.js"))?;
        assert!(assembled_js.contains("window.__t3HubDrawerEmbedded = true;"));
        assert!(assembled_js.contains(r#"window.__t3HudReleaseVersion = "9.8.7";"#));
        assert!(assembled_js.contains("window.__t3HubSidecarBridge = "));
        assert!(assembled_js.contains("http://127.0.0.1:43210"));
        assert!(assembled_js.contains("/* __T3_HUB_DRAWER_EMBED_START__ */"));
        assert!(assembled_js.contains("/* __T3_HUB_DRAWER_EMBED_END__ */"));

        // Verify SHA-256 recorded in report matches actual on-disk bytes.
        for file in &report.files {
            let disk_bytes = fs::read(asm_dest.join(&file.name))?;
            assert_eq!(disk_bytes.len(), file.bytes);
            assert_eq!(sha256_hex(&disk_bytes), file.sha256);
        }

        Ok(())
    }

    #[test]
    fn export_embedded_assets_rejects_traversal_symlinks_and_non_loopback_bridge() -> T3Result<()> {
        let dir = TestDir::new("reject")?;

        // Parent traversal rejected.
        let traversal = dir.0.join("sub/../escape");
        assert!(export_embedded_assets(&traversal, None).is_err());

        // Non-loopback bridge rejected before writing any files.
        let bad_bridge_dest = dir.0.join("bad-bridge");
        let bad_bridge = export_embedded_assets(
            &bad_bridge_dest,
            Some(&AssembleExportOptions {
                version: None,
                bridge: Some(BridgeInfo {
                    url: "https://evil.example.com".to_owned(),
                    token: "tok".to_owned(),
                }),
            }),
        );
        assert!(bad_bridge.is_err());
        assert!(!bad_bridge_dest.join("renderer-base.js").exists());

        // Symlink destination rejected on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let real_dir = dir.0.join("real");
            fs::create_dir_all(&real_dir)?;
            let sym_dir = dir.0.join("sym-dest");
            symlink(&real_dir, &sym_dir)?;
            let sym_res = export_embedded_assets(&sym_dir, None);
            assert!(matches!(sym_res, Err(T3Error::SymlinkEscape { .. })));
            assert!(!real_dir.join("renderer-base.js").exists());
        }

        Ok(())
    }

    #[test]
    fn export_rolls_back_all_replaced_and_newly_created_files_on_mid_flight_failure() -> T3Result<()>
    {
        let dir = TestDir::new("rollback")?;

        // Scenario A: Existing v1 installation (all 6 files exist) — failure on final file
        // (`hud-release.json`) must restore every previously replaced file back to exact v1 bytes.
        let dest_existing = dir.0.join("existing-v1");
        let v1_opts = AssembleExportOptions {
            version: Some("1.0.0".to_owned()),
            bridge: Some(BridgeInfo {
                url: "http://127.0.0.1:41001".to_owned(),
                token: "v1token0123456789".to_owned(),
            }),
        };
        let v1_report = export_embedded_assets(&dest_existing, Some(&v1_opts))?;
        let mut v1_snapshots = Vec::with_capacity(v1_report.files.len());
        for info in &v1_report.files {
            v1_snapshots.push((info.name.clone(), fs::read(dest_existing.join(&info.name))?));
        }

        let v2_opts = AssembleExportOptions {
            version: Some("2.0.0".to_owned()),
            bridge: Some(BridgeInfo {
                url: "http://127.0.0.1:42002".to_owned(),
                token: "v2token9876543210".to_owned(),
            }),
        };
        let (v2_staged, assembled) = build_and_validate_staged_assets("2.0.0", Some(&v2_opts))?;
        assert!(assembled);
        assert_eq!(v2_staged.len(), 8);

        let guard = ensure_export_dest_dir(&dest_existing)?;
        let err = publish_staged_assets_with_rollback(&guard, &v2_staged, |g, entry| {
            if entry.name == "hud-release.json" {
                return Err(T3Error::Io(io::Error::other(
                    "injected mid-export disk failure",
                )));
            }
            g.atomic_write_0600(Path::new(&entry.name), &entry.bytes)
        });
        assert!(err.is_err());

        for (name, expected_bytes) in &v1_snapshots {
            let actual_bytes = fs::read(dest_existing.join(name))?;
            assert_eq!(
                &actual_bytes, expected_bytes,
                "file {name} must be rolled back to v1 bytes"
            );
        }
        assert_eq!(
            read_installed_version(&dest_existing).as_deref(),
            Some("1.0.0")
        );

        // Scenario B: Partial prior state (only `renderer-base.js` existed) — failure on
        // `hud-release.json` must restore `renderer-base.js` and delete every newly created file.
        let dest_partial = dir.0.join("partial-v1");
        let guard_partial = ensure_export_dest_dir(&dest_partial)?;
        let sentinel = b"// sentinel-v1-renderer-base\n";
        guard_partial.atomic_write_0600(Path::new("renderer-base.js"), sentinel)?;

        let partial_err =
            publish_staged_assets_with_rollback(&guard_partial, &v2_staged, |g, entry| {
                if entry.name == "hud-release.json" {
                    return Err(T3Error::Io(io::Error::other(
                        "injected mid-export failure on partial dir",
                    )));
                }
                g.atomic_write_0600(Path::new(&entry.name), &entry.bytes)
            });
        assert!(partial_err.is_err());
        assert_eq!(fs::read(dest_partial.join("renderer-base.js"))?, sentinel);
        for removed_name in [
            "hub-drawer-ui.js",
            "plugins/t3-hub-memory/ui.js",
            "plugins/t3-hub-memory/plugin.json",
            "plugins/t3-hub-companion/plugin.json",
            "plugins/t3-hub-companion/ui.js",
            "renderer-ui.js",
            "hud-release.json",
        ] {
            assert!(
                !dest_partial.join(removed_name).exists(),
                "newly created file {removed_name} must be removed on rollback"
            );
        }

        // Scenario C: Conflicting target (directory where `hud-release.json` belongs) fails
        // before mutating any pre-existing file.
        let dest_conflict = dir.0.join("conflict-dir");
        let guard_conflict = ensure_export_dest_dir(&dest_conflict)?;
        guard_conflict.atomic_write_0600(Path::new("renderer-base.js"), sentinel)?;
        fs::create_dir(dest_conflict.join("hud-release.json"))?;
        let conflict_res = export_embedded_assets(&dest_conflict, Some(&v2_opts));
        assert!(conflict_res.is_err());
        assert_eq!(fs::read(dest_conflict.join("renderer-base.js"))?, sentinel);
        assert!(!dest_conflict.join("hub-drawer-ui.js").exists());

        Ok(())
    }

    #[test]
    fn concurrent_exports_serialize_under_lock_without_mixed_versions() -> T3Result<()> {
        let dir = TestDir::new("concurrent")?;
        let dest = dir.0.join("shared-export");

        let mut handles = Vec::new();
        for worker_idx in 0..6u16 {
            let dest_clone = dest.clone();
            handles.push(std::thread::spawn(move || -> T3Result<()> {
                let version = format!("3.0.{worker_idx}");
                let port = 43200 + worker_idx;
                let opts = AssembleExportOptions {
                    version: Some(version.clone()),
                    bridge: Some(BridgeInfo {
                        url: format!("http://127.0.0.1:{port}"),
                        token: format!("concurrent-tok-{worker_idx:02}-0123456789"),
                    }),
                };
                for _ in 0..3 {
                    let report = export_embedded_assets(&dest_clone, Some(&opts))?;
                    assert_eq!(report.version, version);
                    assert_eq!(report.files.len(), 8);
                }
                Ok(())
            }));
        }

        for handle in handles {
            let res = handle
                .join()
                .map_err(|_| T3Error::Other("concurrent export thread panicked".to_owned()))?;
            res?;
        }

        // Final on-disk `hud-release.json` and `renderer-ui.js` MUST belong to the exact same version & bridge port.
        let final_version = read_installed_version(&dest).ok_or_else(|| {
            T3Error::Other("missing hud-release.json after concurrent export".to_owned())
        })?;
        let suffix = final_version
            .strip_prefix("3.0.")
            .ok_or_else(|| T3Error::Other(format!("unexpected version: {final_version}")))?;
        let worker_idx: u16 = suffix
            .parse()
            .map_err(|err| T3Error::Other(format!("invalid version suffix {suffix}: {err}")))?;
        assert!(worker_idx < 6);

        let expected_port = 43200 + worker_idx;
        let expected_ver_stamp = format!(r#"window.__t3HudReleaseVersion = "{final_version}";"#);
        let expected_bridge_url = format!("http://127.0.0.1:{expected_port}");
        let renderer_ui = fs::read_to_string(dest.join("renderer-ui.js"))?;
        assert!(
            renderer_ui.contains(&expected_ver_stamp),
            "renderer-ui.js version stamp mismatched hud-release.json ({final_version})"
        );
        assert!(
            renderer_ui.contains(&expected_bridge_url),
            "renderer-ui.js bridge URL mismatched hud-release.json ({final_version})"
        );

        for (name, _, content) in embedded_entries() {
            assert_eq!(fs::read_to_string(dest.join(name))?, content);
        }

        Ok(())
    }

    #[test]
    fn export_embedded_assets_includes_companion_plugin_manifest_and_ui() -> T3Result<()> {
        let summary = embedded_assets_summary();
        assert_eq!(summary.len(), 6);
        assert!(
            summary
                .iter()
                .any(|item| item.name == "plugins/t3-hub-companion/plugin.json")
        );
        assert!(
            summary
                .iter()
                .any(|item| item.name == "plugins/t3-hub-companion/ui.js")
        );

        let dir = TestDir::new("companion-export")?;
        let dest = dir.0.join("out");
        let report = export_embedded_assets(&dest, None)?;
        assert_eq!(report.files.len(), 6);
        let manifest_str = fs::read_to_string(dest.join("plugins/t3-hub-companion/plugin.json"))?;
        let ui_str = fs::read_to_string(dest.join("plugins/t3-hub-companion/ui.js"))?;
        assert!(!manifest_str.trim().is_empty());
        assert!(!ui_str.trim().is_empty());
        assert_eq!(manifest_str, embedded_companion_plugin_manifest());
        assert_eq!(ui_str, embedded_companion_plugin_ui());
        let parsed: Value = serde_json::from_str(&manifest_str)
            .map_err(|e| T3Error::Protocol(format!("invalid companion plugin.json: {e}")))?;
        assert_eq!(parsed["id"], "t3-hub-companion");
        assert_eq!(parsed["official"], true);
        Ok(())
    }
}
