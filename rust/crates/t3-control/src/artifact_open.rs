//! Desktop artifact opening & application discovery with strict trusted-app
//! validation and pluggable [`ArtifactOpener`] for zero-popup unit testing.
//!
//! Aligned with `src/hub-artifact-access.cjs`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::Mutex;
use t3_core::{T3Error, T3Result};

const MAX_LISTED_APPS: usize = 20;

/// Application entry returned by `artifact:listApps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactAppInfo {
    /// Human-readable application display name (basename without `.app`).
    pub name: String,
    /// Canonical absolute `.app` bundle path inside a trusted macOS application root.
    pub path: String,
    /// Whether this app is the default handler for the target artifact.
    pub is_default: bool,
}

/// Structured response returned by `artifact:listApps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactAppsResponse {
    /// Always `true` on success.
    pub ok: bool,
    /// Always `"apps"`.
    pub kind: String,
    /// Verified absolute path of the target artifact.
    pub path: String,
    /// Whether the artifact is classified as a dangerous executable.
    pub is_executable: bool,
    /// Up to 20 trusted applications that can open this artifact.
    pub apps: Vec<ArtifactAppInfo>,
}

/// Trait abstracting desktop OS launch actions so tests never spawn real UI apps.
pub trait ArtifactOpener: Send + Sync + std::fmt::Debug {
    /// Lists up to 20 trusted applications that can open `target`.
    fn list_apps(
        &self,
        target: &Path,
        is_dir: bool,
        home_dir: &Path,
    ) -> T3Result<Vec<ArtifactAppInfo>>;

    /// Opens `target` with its system default handler.
    fn open_default(&self, target: &Path) -> T3Result<()>;

    /// Opens `target` with an already-validated `.app` bundle at `app_path`.
    fn open_with(&self, target: &Path, app_path: &Path) -> T3Result<()>;

    /// Reveals `target` in Finder / file manager without executing it.
    fn reveal(&self, target: &Path) -> T3Result<()>;

    /// Optionally prompts the user to pick an application bundle (`Ok(None)` if cancelled/unsupported).
    fn choose_app(&self, home_dir: &Path) -> T3Result<Option<PathBuf>>;
}

/// Production [`ArtifactOpener`] using macOS `/usr/bin/open` (never invoking a shell).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemArtifactOpener;

impl ArtifactOpener for SystemArtifactOpener {
    fn list_apps(
        &self,
        target: &Path,
        is_dir: bool,
        home_dir: &Path,
    ) -> T3Result<Vec<ArtifactAppInfo>> {
        let _ = (target, is_dir);
        #[cfg(target_os = "macos")]
        if let Some(apps) = query_open_handlers(target, home_dir) {
            return Ok(apps);
        }
        // Directory discovery has no evidence about the system default.
        let mut candidates = discover_trusted_apps(home_dir);
        rank_apps(&mut candidates);
        Ok(candidates)
    }

    fn open_default(&self, target: &Path) -> T3Result<()> {
        run_open_binary(&[target.as_os_str()])
    }

    fn open_with(&self, target: &Path, app_path: &Path) -> T3Result<()> {
        run_open_binary(&[
            std::ffi::OsStr::new("-a"),
            app_path.as_os_str(),
            target.as_os_str(),
        ])
    }

    fn reveal(&self, target: &Path) -> T3Result<()> {
        run_open_binary(&[std::ffi::OsStr::new("-R"), target.as_os_str()])
    }

    fn choose_app(&self, home_dir: &Path) -> T3Result<Option<PathBuf>> {
        #[cfg(target_os = "macos")]
        {
            let output = Command::new("/usr/bin/osascript")
                .args(["-e", "POSIX path of (choose application as alias)"])
                .output()?;
            parse_app_choice(
                output.status.success(),
                &output.stdout,
                &output.stderr,
                home_dir,
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = home_dir;
            Ok(None)
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_app_choice(
    success: bool,
    stdout: &[u8],
    stderr: &[u8],
    home_dir: &Path,
) -> T3Result<Option<PathBuf>> {
    if !success {
        if String::from_utf8_lossy(stderr).contains("(-128)") {
            return Ok(None);
        }
        return Err(T3Error::Other("Application picker failed".into()));
    }
    let raw = std::str::from_utf8(stdout)
        .map_err(|_| T3Error::Other("Invalid application path".into()))?
        .trim();
    if raw.is_empty() {
        return Ok(None);
    }
    validate_allowed_app_path(raw, home_dir)
        .map(Some)
        .ok_or_else(|| T3Error::Other("Untrusted application path".into()))
}

fn rank_apps(apps: &mut Vec<ArtifactAppInfo>) {
    apps.sort_by_cached_key(|app| (!app.is_default, app.name.to_ascii_lowercase()));
    apps.truncate(MAX_LISTED_APPS);
}

#[cfg(target_os = "macos")]
fn query_open_handlers(target: &Path, home: &Path) -> Option<Vec<ArtifactAppInfo>> {
    // NSWorkspace queries LaunchServices. Keep the file path out of the script.
    const SCRIPT: &str = r#"
        ObjC.import("AppKit");
        function run(argv) {
            const url = $.NSURL.fileURLWithPath(argv[0]);
            const ws = $.NSWorkspace.sharedWorkspace;
            const preferred = ws.URLForApplicationToOpenURL(url);
            const apps = ws.URLsForApplicationsToOpenURL(url);
            const paths = [];
            for (let i = 0; i < apps.count; ++i)
                paths.push(ObjC.unwrap(apps.objectAtIndex(i).path));
            return JSON.stringify({ paths: paths, preferred: preferred.isNil() ? null : ObjC.unwrap(preferred.path) });
        }"#;
    let output = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", SCRIPT])
        .arg(target)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_open_handlers(&output.stdout, home)
}

#[cfg(any(target_os = "macos", test))]
fn parse_open_handlers(bytes: &[u8], home: &Path) -> Option<Vec<ArtifactAppInfo>> {
    #[derive(Deserialize)]
    struct Handlers {
        paths: Vec<String>,
        preferred: Option<String>,
    }
    let handlers: Handlers = serde_json::from_slice(bytes).ok()?;
    let preferred = handlers
        .preferred
        .as_deref()
        .and_then(|raw| validate_allowed_app_path(raw, home));
    let paths: BTreeSet<_> = handlers
        .paths
        .iter()
        .filter_map(|raw| validate_allowed_app_path(raw, home))
        .chain(preferred.iter().cloned())
        .collect();
    let mut apps: Vec<_> = paths
        .into_iter()
        .filter_map(|path| {
            Some(ArtifactAppInfo {
                is_default: Some(&path) == preferred.as_ref(),
                name: path.file_stem()?.to_str()?.to_owned(),
                path: path.to_str()?.to_owned(),
            })
        })
        .collect();
    rank_apps(&mut apps);
    (!apps.is_empty()).then_some(apps)
}

fn run_open_binary(args: &[&std::ffi::OsStr]) -> T3Result<()> {
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("/usr/bin/open")
            .args(args)
            .status()
            .map_err(T3Error::Io)?;
        if status.success() {
            Ok(())
        } else {
            Err(T3Error::Other(format!(
                "/usr/bin/open exited with status {:?}",
                status.code()
            )))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        Err(T3Error::Other(
            "desktop artifact opening is only supported on macOS".to_owned(),
        ))
    }
}

/// Recorded call observed by [`MockArtifactOpener`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockArtifactOpenerCall {
    /// `list_apps(target, is_dir)`.
    ListApps {
        /// Target artifact path.
        target: PathBuf,
        /// Whether target was a directory.
        is_dir: bool,
    },
    /// `open_default(target)`.
    OpenDefault {
        /// Target artifact path.
        target: PathBuf,
    },
    /// `open_with(target, app_path)`.
    OpenWith {
        /// Target artifact path.
        target: PathBuf,
        /// Verified `.app` bundle path.
        app_path: PathBuf,
    },
    /// `reveal(target)`.
    Reveal {
        /// Target artifact path.
        target: PathBuf,
    },
    /// `choose_app()`.
    ChooseApp,
}

#[derive(Debug, Default)]
struct MockArtifactOpenerState {
    calls: Vec<MockArtifactOpenerCall>,
    apps: Vec<ArtifactAppInfo>,
    chosen_app: Option<PathBuf>,
    fail_error: Option<String>,
}

/// In-memory [`ArtifactOpener`] for zero-popup unit tests.
#[derive(Debug, Default)]
pub struct MockArtifactOpener {
    state: Mutex<MockArtifactOpenerState>,
}

impl MockArtifactOpener {
    /// Creates a new empty mock opener.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures the list returned by `list_apps`.
    pub fn set_apps(&self, apps: Vec<ArtifactAppInfo>) {
        if let Ok(mut st) = self.state.lock() {
            st.apps = apps;
        }
    }

    /// Configures the path returned by `choose_app`.
    pub fn set_chosen_app(&self, chosen: Option<PathBuf>) {
        if let Ok(mut st) = self.state.lock() {
            st.chosen_app = chosen;
        }
    }

    /// Forces subsequent opener calls to return an error.
    pub fn set_fail_error(&self, err: Option<String>) {
        if let Ok(mut st) = self.state.lock() {
            st.fail_error = err;
        }
    }

    /// Returns a snapshot of all recorded calls.
    #[must_use]
    pub fn calls(&self) -> Vec<MockArtifactOpenerCall> {
        self.state
            .lock()
            .map(|st| st.calls.clone())
            .unwrap_or_default()
    }
}

impl ArtifactOpener for MockArtifactOpener {
    fn list_apps(
        &self,
        target: &Path,
        is_dir: bool,
        _home_dir: &Path,
    ) -> T3Result<Vec<ArtifactAppInfo>> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| T3Error::Other("MockArtifactOpener mutex poisoned".to_owned()))?;
        st.calls.push(MockArtifactOpenerCall::ListApps {
            target: target.to_path_buf(),
            is_dir,
        });
        if let Some(err) = &st.fail_error {
            return Err(T3Error::Other(err.clone()));
        }
        Ok(st.apps.clone())
    }

    fn open_default(&self, target: &Path) -> T3Result<()> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| T3Error::Other("MockArtifactOpener mutex poisoned".to_owned()))?;
        st.calls.push(MockArtifactOpenerCall::OpenDefault {
            target: target.to_path_buf(),
        });
        if let Some(err) = &st.fail_error {
            return Err(T3Error::Other(err.clone()));
        }
        Ok(())
    }

    fn open_with(&self, target: &Path, app_path: &Path) -> T3Result<()> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| T3Error::Other("MockArtifactOpener mutex poisoned".to_owned()))?;
        st.calls.push(MockArtifactOpenerCall::OpenWith {
            target: target.to_path_buf(),
            app_path: app_path.to_path_buf(),
        });
        if let Some(err) = &st.fail_error {
            return Err(T3Error::Other(err.clone()));
        }
        Ok(())
    }

    fn reveal(&self, target: &Path) -> T3Result<()> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| T3Error::Other("MockArtifactOpener mutex poisoned".to_owned()))?;
        st.calls.push(MockArtifactOpenerCall::Reveal {
            target: target.to_path_buf(),
        });
        if let Some(err) = &st.fail_error {
            return Err(T3Error::Other(err.clone()));
        }
        Ok(())
    }

    fn choose_app(&self, _home_dir: &Path) -> T3Result<Option<PathBuf>> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| T3Error::Other("MockArtifactOpener mutex poisoned".to_owned()))?;
        st.calls.push(MockArtifactOpenerCall::ChooseApp);
        if let Some(err) = &st.fail_error {
            return Err(T3Error::Other(err.clone()));
        }
        Ok(st.chosen_app.clone())
    }
}

/// Trusted macOS application root directories permitted for `artifact:openWith`.
#[must_use]
pub fn trusted_app_roots(home_dir: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Library/CoreServices"),
        home_dir.join("Applications"),
    ]
}

/// Validates that `raw_app_path` is an absolute, NUL-free, `..`-free, symlink-free
/// existing `.app` bundle directory inside one of [`trusted_app_roots`].
#[must_use]
pub fn validate_allowed_app_path(raw_app_path: &str, home_dir: &Path) -> Option<PathBuf> {
    let trimmed = raw_app_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return None;
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let ext = path.extension().and_then(|e| e.to_str())?;
    if !ext.eq_ignore_ascii_case("app") {
        return None;
    }

    let lmeta = fs::symlink_metadata(path).ok()?;
    if lmeta.file_type().is_symlink() || !lmeta.is_dir() {
        return None;
    }

    // Reject any symlink segment along the app path except standard macOS `/var` or `/tmp` aliases.
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::Normal(seg) => {
                cur.push(seg);
                let st = fs::symlink_metadata(&cur).ok()?;
                if st.file_type().is_symlink() {
                    let allowed_alias =
                        cfg!(target_os = "macos") && matches!(cur.to_str(), Some("/tmp" | "/var"));
                    if !allowed_alias {
                        return None;
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => return None,
        }
    }

    let canonical = fs::canonicalize(path).ok()?;
    let inside_trusted = trusted_app_roots(home_dir).iter().any(|root| {
        let Ok(canon_root) = fs::canonicalize(root) else {
            return false;
        };
        canonical != canon_root && canonical.starts_with(&canon_root)
    });
    if !inside_trusted {
        return None;
    }
    Some(canonical)
}

fn discover_trusted_apps(home_dir: &Path) -> Vec<ArtifactAppInfo> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for root in trusted_app_roots(home_dir) {
        let Ok(rd) = fs::read_dir(&root) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(raw) = p.to_str() else {
                continue;
            };
            let Some(valid) = validate_allowed_app_path(raw, home_dir) else {
                continue;
            };
            let path_str = valid.to_string_lossy().into_owned();
            if !seen.insert(path_str.clone()) {
                continue;
            }
            let Some(stem) = valid.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.is_empty() {
                continue;
            }
            out.push(ArtifactAppInfo {
                name: stem.to_owned(),
                path: path_str,
                is_default: false,
            });
        }
    }
    out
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
            let dir = std::env::temp_dir()
                .join(format!("t3-art-open-{label}-{}-{n}", std::process::id()));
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

    #[test]
    fn validate_allowed_app_path_accepts_trusted_and_rejects_untrusted_or_symlink() -> T3Result<()>
    {
        let dir = TempDir::new("apps")?;
        let app_dir = dir.0.join("Applications").join("MyEditor.app");
        fs::create_dir_all(&app_dir)?;
        let validated = validate_allowed_app_path(&app_dir.to_string_lossy(), &dir.0);
        assert_eq!(validated, Some(fs::canonicalize(&app_dir)?));

        // Untrusted directory outside ~/Applications must be rejected.
        let untrusted = dir.0.join("Downloads").join("Evil.app");
        fs::create_dir_all(&untrusted)?;
        assert_eq!(
            validate_allowed_app_path(&untrusted.to_string_lossy(), &dir.0),
            None
        );

        // Non-.app file or traversal must be rejected.
        let not_app = dir.0.join("Applications").join("tool.sh");
        fs::write(&not_app, "#!/bin/sh\n")?;
        assert_eq!(
            validate_allowed_app_path(&not_app.to_string_lossy(), &dir.0),
            None
        );
        assert_eq!(
            validate_allowed_app_path(
                &format!("{}/Applications/../Downloads/Evil.app", dir.0.display()),
                &dir.0
            ),
            None
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_app = dir.0.join("Applications").join("Link.app");
            symlink(&untrusted, &sym_app)?;
            assert_eq!(
                validate_allowed_app_path(&sym_app.to_string_lossy(), &dir.0),
                None
            );
        }
        Ok(())
    }

    #[test]
    fn picker_and_handler_results_validate_paths_and_keep_real_default() -> T3Result<()> {
        let dir = TempDir::new("handlers")?;
        let root = dir.0.join("Applications");
        let app = root.join("Zed Editor.app");
        fs::create_dir_all(&app)?;
        let stdout = format!("{}/\n", app.display());
        assert_eq!(
            parse_app_choice(true, stdout.as_bytes(), b"", &dir.0)?,
            Some(app.clone())
        );
        assert_eq!(
            parse_app_choice(false, b"", b"cancelled (-128)", &dir.0)?,
            None
        );
        assert!(parse_app_choice(false, b"", b"error (-1700)", &dir.0).is_err());
        assert!(parse_app_choice(true, b"/untrusted/Injected.app", b"", &dir.0).is_err());
        let mut paths = vec![app.clone(), app.clone(), dir.0.join("Untrusted.app")];
        for i in 0..25 {
            let path = root.join(format!("A{i}.app"));
            fs::create_dir_all(&path)?;
            paths.push(path);
        }
        let bytes = serde_json::json!({"paths": paths, "preferred": app}).to_string();
        let apps = parse_open_handlers(bytes.as_bytes(), &dir.0).unwrap_or_default();
        assert_eq!(apps.len(), MAX_LISTED_APPS);
        assert_eq!(apps[0].name, "Zed Editor");
        assert!(apps[0].is_default);
        assert!(
            apps[1..]
                .iter()
                .all(|a| !a.is_default && a.name.starts_with('A'))
        );
        assert!(parse_open_handlers(br#"{"paths":[]}"#, &dir.0).is_none());
        Ok(())
    }
}
