use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use t3_core::{SafePathGuard, T3Error, T3Result, sha256_hex};

use super::agy::AgyQuotaReader;
use super::types::{
    AGY_CACHE_TTL_MS, AGY_ERROR_BACKOFF_MS, AGY_LATCH_FILE, AGY_SIGNED_OUT_BACKOFF_MS,
    AGY_STATE_FILE, AgyCommandRunner, UsageLimits, system_now_ms,
};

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
    /// Maximum RPC wait before returning the cache and polling in the renderer.
    pub manual_wait: std::time::Duration,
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
            manual_wait: std::time::Duration::from_millis(3500),
            cache_ttl_ms: AGY_CACHE_TTL_MS,
            error_backoff_ms: AGY_ERROR_BACKOFF_MS,
            signed_out_backoff_ms: AGY_SIGNED_OUT_BACKOFF_MS,
            clock: Arc::new(system_now_ms),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct AgyInstance {
    pub(super) instance_id: String,
    pub(super) display_name: String,
    pub(super) binary_path: Option<String>,
    pub(super) profile_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub(super) struct ManagedBinary {
    pub(super) bin_path: PathBuf,
    pub(super) real_path: PathBuf,
    pub(super) canonical_key: String,
    pub(super) record_key: String,
    pub(super) release_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PersistedAgyRecord {
    pub(super) usage_limits: Option<UsageLimits>,
    pub(super) next_probe_at: u64,
    pub(super) owner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedAgyStateFile {
    pub(super) version: u32,
    pub(super) instances: BTreeMap<String, PersistedAgyRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedLatchFile {
    pub(super) version: u32,
    pub(super) latched: Vec<String>,
}

impl<R: AgyCommandRunner> AgyQuotaReader<R> {
    pub(super) fn resolve_instances(&self) -> Vec<AgyInstance> {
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

    pub(super) fn resolve_managed_binary(
        &self,
        explicit_binary: Option<&str>,
    ) -> Option<ManagedBinary> {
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

    pub(super) fn open_run_guard(&self, create: bool) -> T3Result<Option<SafePathGuard>> {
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

    pub(super) fn read_state_file(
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

    pub(super) fn write_state_file(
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

    pub(super) fn read_latch_keys(
        &self,
        run_guard: Option<&SafePathGuard>,
    ) -> T3Result<HashSet<String>> {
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

    pub(super) fn is_binary_latched(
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

    pub(super) fn persist_latch(
        &self,
        run_guard: &SafePathGuard,
        binary: &ManagedBinary,
    ) -> T3Result<()> {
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
