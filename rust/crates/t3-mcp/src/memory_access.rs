//! Unified project memory agent-access switch (`<hub_dir>/memory-access.json`)
//! and local T3 host MCP onboarding (`memory:agentAccess:get/set`, `memory:setup`,
//! `t3-hub memory setup`, `t3-hub memory access`).
//!
//! Strictly reuses [`crate::server::read_memory_access`] as the single source of
//! truth and [`crate::host_sync::sync_host_config`] for lossless host config
//! updates, preserving conflicting custom entries and marking unknown or
//! incompatible instances explicitly `pending`.

use crate::host_sync::McpServerSpec;
use crate::memory_access_targets::{
    DiscoveredTarget, SettingsRead, TargetKind, apply_opencode_target, apply_standard_target,
    inspect_opencode_target, inspect_standard_target, is_enabled_json_router,
    read_trusted_settings, resolve_host_target,
};
use crate::server::{MemoryAccessStatus, read_memory_access};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result};

const MEMORY_ACCESS_FILE: &str = "memory-access.json";
const MEMORY_ACCESS_LOCK: &str = ".memory-access.lock";
const MEMORY_ACCESS_VERSION: u64 = 1;

/// Configuration for [`MemoryAccessManager`].
#[derive(Debug, Clone)]
pub struct MemoryAccessConfig {
    /// User home directory (`$HOME`).
    pub home_dir: PathBuf,
    /// T3 Hub data directory (`~/.t3/hub`).
    pub hub_dir: PathBuf,
    /// T3 Code userdata directory (`~/.t3/userdata` or `T3CODE_HOME`).
    pub t3_userdata_dir: PathBuf,
    /// Managed MCP router executable path (`~/.t3/bin/t3-mcp-router`).
    pub router_bin: PathBuf,
}

impl MemoryAccessConfig {
    /// Creates a config anchored under `home_dir` with optional explicit overrides.
    #[must_use]
    pub fn new(
        home_dir: impl AsRef<Path>,
        hub_dir: Option<PathBuf>,
        t3_userdata_dir: Option<PathBuf>,
    ) -> Self {
        let home = home_dir.as_ref().to_path_buf();
        let t3_base = home.join(".t3");
        let hub = hub_dir.unwrap_or_else(|| t3_base.join("hub"));
        let userdata = t3_userdata_dir.unwrap_or_else(|| t3_base.join("userdata"));
        let router_bin = t3_base.join("bin").join("t3-mcp-router");
        Self {
            home_dir: home,
            hub_dir: hub,
            t3_userdata_dir: userdata,
            router_bin,
        }
    }
}

/// Per-instance onboarding status item in `setupSummary.providers` / `hosts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAccessStatus {
    /// T3 provider instance identifier.
    pub instance_id: String,
    /// Safe display label.
    pub display_name: String,
    /// Raw provider driver name.
    pub driver: String,
    /// Normalized host family (`codex`, `claude`, `muse`, `devin`, `antigravity`, `opencode`, `unknown`).
    pub host: String,
    /// One of `configured`, `missing`, `conflict`, `unsupported`, `unknown`, `pending`.
    pub status: String,
    /// Machine-readable diagnostic reason.
    pub reason: String,
    /// Target config path if resolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Always `"unverified"` because file state does not prove live session load.
    pub runtime: String,
    /// Whether a custom config directory was detected for this provider.
    pub custom_config_dir: bool,
}

/// Aggregated setup summary consumed by the Memory drawer UI and CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupSummary {
    /// Count of configured instances.
    pub configured: usize,
    /// Count of missing instances.
    pub missing: usize,
    /// Count of conflicting custom entries preserved untouched.
    pub conflict: usize,
    /// Count of unsupported provider drivers.
    pub unsupported: usize,
    /// Count of instances whose config could not be read safely.
    pub unknown: usize,
    /// Count of instances explicitly marked `pending`.
    pub pending: usize,
    /// Per-provider status list.
    pub providers: Vec<ProviderAccessStatus>,
    /// Always `"unverified"`.
    pub runtime: String,
    /// RFC-3339 UTC timestamp.
    pub checked_at: String,
}

/// Atomically writes `<hub_dir>/memory-access.json` under an exclusive `FlockGuard`
/// and verifies readback via [`read_memory_access`].
pub fn write_memory_access(hub_dir: &Path, enabled: bool) -> T3Result<MemoryAccessStatus> {
    match fs::symlink_metadata(hub_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(T3Error::SymlinkEscape {
                path: hub_dir.to_path_buf(),
            });
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(T3Error::InvalidProjectScope(format!(
                "hub directory is not a directory: {}",
                hub_dir.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(hub_dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(hub_dir, fs::Permissions::from_mode(0o700));
            }
        }
        Err(e) => return Err(T3Error::Io(e)),
    }

    let guard = SafePathGuard::new(hub_dir)?;
    let _lock = FlockGuard::lock_exclusive_in_guard(&guard, Path::new(MEMORY_ACCESS_LOCK))?;
    let payload = json!({
        "version": MEMORY_ACCESS_VERSION,
        "enabled": enabled,
    });
    let mut encoded = serde_json::to_vec_pretty(&payload)
        .map_err(|e| T3Error::Protocol(format!("serialize memory-access.json failed: {e}")))?;
    encoded.push(b'\n');
    guard.atomic_write_0600(Path::new(MEMORY_ACCESS_FILE), &encoded)?;

    let after = read_memory_access(hub_dir);
    if !after.ok || !after.persisted || after.enabled != enabled {
        return Err(T3Error::Protocol(
            "memory-access.json readback verification failed".to_owned(),
        ));
    }
    Ok(after)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HubStatus {
    Configured,
    Conflict,
}

#[derive(Default)]
struct MagpieOwnership {
    hosts: HashSet<String>,
    hub_status: HashMap<String, HubStatus>,
}

/// Missing Magpie configuration means independent hosts. An unreadable library
/// has unknown ownership and cannot authorize a direct host write.
fn magpie_hosts(home: &Path, spec: &McpServerSpec) -> Option<MagpieOwnership> {
    let mut ownership = MagpieOwnership::default();
    let guard = SafePathGuard::open_existing_dir_no_follow(home).ok()?;
    let bytes = match guard.read_regular_limited(
        ".config/magpie/library.json",
        crate::memory_access_targets::MAX_SETTINGS_BYTES,
    ) {
        Ok(bytes) => bytes,
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Some(ownership),
        Err(_) => return None,
    };
    let library: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(entries) = library.as_object()?.get("mcp").filter(|v| !v.is_null()) {
        for entry in entries.as_array()? {
            let Some(agents) = entry.as_object()?.get("agents").filter(|v| !v.is_null()) else {
                continue;
            };
            let hub = entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(|name| {
                    name.eq_ignore_ascii_case("t3_hub") || name.eq_ignore_ascii_case("t3-hub")
                });
            let status = if hub && is_enabled_json_router(entry, home, spec) {
                HubStatus::Configured
            } else {
                HubStatus::Conflict
            };
            for agent in agents.as_array()? {
                let mut host = agent.as_str()?.trim().to_ascii_lowercase();
                if host == "claudeagent" {
                    host = "claude".to_owned();
                }
                ownership.hosts.insert(host.clone());
                if hub {
                    ownership
                        .hub_status
                        .entry(host)
                        .and_modify(|s| *s = HubStatus::Conflict)
                        .or_insert(status);
                }
            }
        }
    }
    Some(ownership)
}

/// Unified manager for `memory:agentAccess:get/set`, `memory:setup`,
/// `t3-hub memory access`, and `t3-hub memory setup`.
#[derive(Debug, Clone)]
pub struct MemoryAccessManager {
    config: MemoryAccessConfig,
}

impl MemoryAccessManager {
    /// Creates a new [`MemoryAccessManager`].
    #[must_use]
    pub fn new(config: MemoryAccessConfig) -> Self {
        Self { config }
    }

    /// Reads current memory access state and read-only host setup summary (`memory:agentAccess:get`).
    #[must_use]
    pub fn get_agent_access(&self) -> Value {
        let access = read_memory_access(&self.config.hub_dir);
        let summary = self.inspect_setup_summary();
        let (registered, pending) = partition_ids(&summary.providers);
        json!({
            "ok": access.ok,
            "enabled": if access.ok { Value::Bool(access.enabled) } else { Value::Null },
            "state": access.state,
            "persisted": access.persisted,
            "legacyDefault": access.legacy_default,
            "path": self.config.hub_dir.join(MEMORY_ACCESS_FILE).to_string_lossy(),
            "registered": registered,
            "pending": pending,
            "hosts": summary.providers,
            "connections": summary.providers,
            "setupSummary": summary,
        })
    }

    /// Persists `enabled` in `<hub_dir>/memory-access.json`. When `enabled == true`,
    /// also reconciles supported local T3 host MCP configs (`memory:agentAccess:set`).
    #[must_use]
    pub fn set_agent_access(&self, enabled: bool) -> Value {
        let saved = match write_memory_access(&self.config.hub_dir, enabled) {
            Ok(st) => st,
            Err(err) => {
                let summary = self.inspect_setup_summary();
                return json!({
                    "ok": false,
                    "error": err.to_string(),
                    "state": "unknown",
                    "setupSummary": summary,
                });
            }
        };
        if !enabled {
            let summary = self.inspect_setup_summary();
            let (registered, pending) = partition_ids(&summary.providers);
            return json!({
                "ok": true,
                "enabled": false,
                "state": saved.state,
                "persisted": saved.persisted,
                "path": self.config.hub_dir.join(MEMORY_ACCESS_FILE).to_string_lossy(),
                "registered": registered,
                "pending": pending,
                "hosts": summary.providers,
                "connections": summary.providers,
                "setupSummary": summary,
            });
        }
        let (setup_ok, summary) = self.reconcile_targets();
        let (registered, pending) = partition_ids(&summary.providers);
        json!({
            "ok": true,
            "enabled": true,
            "state": saved.state,
            "persisted": saved.persisted,
            "setupOk": setup_ok,
            "path": self.config.hub_dir.join(MEMORY_ACCESS_FILE).to_string_lossy(),
            "registered": registered,
            "pending": pending,
            "hosts": summary.providers,
            "connections": summary.providers,
            "setupSummary": summary,
        })
    }

    /// Enables memory access and registers `t3_hub` MCP on all supported local T3
    /// provider instances (`memory:setup` / `t3-hub memory setup`).
    #[must_use]
    pub fn setup(&self) -> Value {
        let saved = match write_memory_access(&self.config.hub_dir, true) {
            Ok(st) => st,
            Err(err) => {
                let summary = self.inspect_setup_summary();
                return json!({
                    "ok": false,
                    "error": err.to_string(),
                    "state": "unknown",
                    "setupSummary": summary,
                });
            }
        };
        let (setup_ok, summary) = self.reconcile_targets();
        let (registered, pending) = partition_ids(&summary.providers);
        json!({
            "ok": setup_ok,
            "enabled": true,
            "state": saved.state,
            "persisted": saved.persisted,
            "setupOk": setup_ok,
            "path": self.config.hub_dir.join(MEMORY_ACCESS_FILE).to_string_lossy(),
            "registered": registered,
            "pending": pending,
            "hosts": summary.providers,
            "connections": summary.providers,
            "setupSummary": summary,
        })
    }

    /// Performs a read-only inspection of all local T3 provider instances.
    #[must_use]
    pub fn inspect_setup_summary(&self) -> SetupSummary {
        let (providers, _) = self.evaluate_targets(false);
        build_setup_summary(providers)
    }

    fn reconcile_targets(&self) -> (bool, SetupSummary) {
        let (providers, settings_ok) = self.evaluate_targets(true);
        let summary = build_setup_summary(providers);
        let all_clean = settings_ok
            && summary.missing == 0
            && summary.conflict == 0
            && summary.unknown == 0
            && summary.pending == 0
            && summary.unsupported == 0;
        (all_clean, summary)
    }

    fn evaluate_targets(&self, apply_writes: bool) -> (Vec<ProviderAccessStatus>, bool) {
        let settings = read_trusted_settings(&self.config.t3_userdata_dir);
        let spec = McpServerSpec::new(
            self.config.router_bin.to_string_lossy().into_owned(),
            vec!["--memory-only".to_owned()],
        );

        match settings {
            SettingsRead::Missing => (
                vec![ProviderAccessStatus {
                    instance_id: "t3".to_owned(),
                    display_name: "T3 Code".to_owned(),
                    driver: "t3".to_owned(),
                    host: "unknown".to_owned(),
                    status: "pending".to_owned(),
                    reason: "settings_missing".to_owned(),
                    file: Some(
                        self.config
                            .t3_userdata_dir
                            .join("settings.json")
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    runtime: "unverified".to_owned(),
                    custom_config_dir: false,
                }],
                false,
            ),
            SettingsRead::Invalid(reason) => (
                vec![ProviderAccessStatus {
                    instance_id: "t3".to_owned(),
                    display_name: "T3 Code".to_owned(),
                    driver: "t3".to_owned(),
                    host: "unknown".to_owned(),
                    status: "unknown".to_owned(),
                    reason,
                    file: Some(
                        self.config
                            .t3_userdata_dir
                            .join("settings.json")
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    runtime: "unverified".to_owned(),
                    custom_config_dir: false,
                }],
                false,
            ),
            SettingsRead::Ok(targets) => {
                let ownership = magpie_hosts(&self.config.home_dir, &spec);
                let mut out = Vec::with_capacity(targets.len());
                for target in targets {
                    out.push(self.process_target(&target, &spec, apply_writes, ownership.as_ref()));
                }
                (out, true)
            }
        }
    }

    fn process_target(
        &self,
        target: &DiscoveredTarget,
        spec: &McpServerSpec,
        apply_writes: bool,
        ownership: Option<&MagpieOwnership>,
    ) -> ProviderAccessStatus {
        if let Some(pre_status) = &target.preset_status {
            return ProviderAccessStatus {
                instance_id: target.instance_id.clone(),
                display_name: target.display_name.clone(),
                driver: target.driver.clone(),
                host: target.host.clone().unwrap_or_else(|| "unknown".to_owned()),
                status: pre_status.clone(),
                reason: target
                    .preset_reason
                    .clone()
                    .unwrap_or_else(|| "provider_invalid".to_owned()),
                file: None,
                runtime: "unverified".to_owned(),
                custom_config_dir: false,
            };
        }

        let Some(host) = target.host.as_deref() else {
            return ProviderAccessStatus {
                instance_id: target.instance_id.clone(),
                display_name: target.display_name.clone(),
                driver: target.driver.clone(),
                host: "unknown".to_owned(),
                status: "pending".to_owned(),
                reason: if target.driver.is_empty() {
                    "driver_missing".to_owned()
                } else {
                    "unsupported_driver".to_owned()
                },
                file: None,
                runtime: "unverified".to_owned(),
                custom_config_dir: false,
            };
        };

        // Ownership controls writes independently of whether the native entry works.
        let managed = ownership.is_some_and(|m| m.hosts.contains(host));
        let inspect_only = ownership.is_none() || managed;
        let apply_writes = apply_writes && !inspect_only;
        let resolved = match resolve_host_target(
            &self.config.home_dir,
            &self.config.t3_userdata_dir,
            host,
            target,
            inspect_only,
        ) {
            Ok(r) => r,
            Err((status, reason, file, custom_dir)) => {
                return ProviderAccessStatus {
                    instance_id: target.instance_id.clone(),
                    display_name: target.display_name.clone(),
                    driver: target.driver.clone(),
                    host: host.to_owned(),
                    status: status.to_owned(),
                    reason: reason.to_owned(),
                    file: file.map(|p| p.to_string_lossy().into_owned()),
                    runtime: "unverified".to_owned(),
                    custom_config_dir: custom_dir,
                };
            }
        };

        let file_str = resolved.config_path.to_string_lossy().into_owned();
        let (status, reason) = match resolved.kind {
            TargetKind::Standard(format) => {
                if apply_writes {
                    apply_standard_target(
                        &resolved.anchor_dir,
                        &resolved.config_path,
                        format,
                        spec,
                        host == "antigravity",
                    )
                } else {
                    inspect_standard_target(
                        &resolved.anchor_dir,
                        &resolved.config_path,
                        format,
                        spec,
                        &self.config.home_dir,
                    )
                }
            }
            TargetKind::OpenCodeJson => {
                if apply_writes {
                    apply_opencode_target(&resolved.anchor_dir, &resolved.config_path, spec)
                } else {
                    inspect_opencode_target(&resolved.anchor_dir, &resolved.config_path, spec)
                }
            }
        };

        let (status, reason) = if managed && status != "configured" {
            let configured = status == "missing"
                && ownership.and_then(|m| m.hub_status.get(host)) == Some(&HubStatus::Configured);
            (
                if configured { "configured" } else { "pending" },
                "managed_by_magpie".to_owned(),
            )
        } else if ownership.is_none() && status == "missing" {
            if host == "codex" {
                ("pending", "managed_by_magpie".to_owned())
            } else {
                ("unknown", "magpie_ownership_unknown".to_owned())
            }
        } else {
            (status, reason)
        };

        ProviderAccessStatus {
            instance_id: target.instance_id.clone(),
            display_name: target.display_name.clone(),
            driver: target.driver.clone(),
            host: host.to_owned(),
            status: status.to_owned(),
            reason,
            file: Some(file_str),
            runtime: "unverified".to_owned(),
            custom_config_dir: resolved.custom_config_dir,
        }
    }
}

fn partition_ids(providers: &[ProviderAccessStatus]) -> (Vec<String>, Vec<String>) {
    let mut registered = Vec::new();
    let mut pending = Vec::new();
    for p in providers {
        if p.status == "configured" {
            registered.push(p.instance_id.clone());
        } else {
            pending.push(p.instance_id.clone());
        }
    }
    (registered, pending)
}

fn build_setup_summary(providers: Vec<ProviderAccessStatus>) -> SetupSummary {
    let count = |st: &str| providers.iter().filter(|p| p.status == st).count();
    SetupSummary {
        configured: count("configured"),
        missing: count("missing"),
        conflict: count("conflict"),
        unsupported: count("unsupported"),
        unknown: count("unknown"),
        pending: count("pending"),
        providers,
        runtime: "unverified".to_owned(),
        checked_at: now_iso_utc(),
    }
}

pub(crate) fn now_iso_utc() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let total_secs = ms / 1000;
    let millis = ms % 1000;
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
                .join(format!("t3-mem-access-{label}-{}-{n}", std::process::id()));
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
    fn ownership_and_unknown_enablement_prevent_host_writes() -> T3Result<()> {
        let dir = TempDir::new("ownership")?;
        let home = &dir.0;
        for sub in [".t3/userdata", ".config/magpie", ".codex", ".config/muse"] {
            fs::create_dir_all(home.join(sub))?;
        }
        let settings = home.join(".t3/userdata/settings.json");
        let library = home.join(".config/magpie/library.json");
        fs::write(&library, r#"{"mcp":[{"agents":["CoDeX"]}]}"#)?;
        let manager = MemoryAccessManager::new(MemoryAccessConfig::new(home, None, None));
        for enabled in [None, Some(json!("yes")), Some(Value::Null)] {
            let mut data = json!({"providerInstances":{
                "a":{"driver":"codex","enabled":true},
                "b":{"driver":"muse"},
                "c":{"driver":"claudeAgent","enabled":true,"config":{"enabled":false}}
            }, "defaultModelSelection":{"instanceId":"b"}, "fallbackModelSelection":{"instanceId":"c"}});
            if let Some(v) = enabled {
                data["providerInstances"]["b"]["enabled"] = v;
            }
            fs::write(&settings, data.to_string())?;
            let result = manager.setup();
            assert_eq!(result["hosts"][0]["reason"], "managed_by_magpie");
            for i in [1, 2] {
                assert_eq!(result["hosts"][i]["status"], "unknown");
                assert_eq!(result["hosts"][i]["reason"], "enabled_state_unknown");
            }
            for path in [
                ".codex/config.toml",
                ".config/muse/settings.json",
                ".claude.json",
            ] {
                assert!(!home.join(path).exists());
            }
        }
        fs::write(library, "invalid")?;
        let unknown = manager.setup();
        assert_eq!(unknown["hosts"][0]["status"], "pending");
        assert_eq!(unknown["hosts"][0]["reason"], "managed_by_magpie");
        assert!(!home.join(".codex/config.toml").exists());
        Ok(())
    }

    #[test]
    fn magpie_checks_existing_hosts_even_when_ownership_is_unknown() -> T3Result<()> {
        let dir = TempDir::new("magpie-native")?;
        let home = &dir.0;
        for sub in [".t3/userdata", ".config/magpie", ".codex"] {
            fs::create_dir_all(home.join(sub))?;
        }
        fs::write(home.join(".t3/userdata/settings.json"), json!({"providerInstances":{
            "claudeAgent":{"driver":"claudeAgent","enabled":true,"environment":{"CLAUDE_CONFIG_DIR":""}},
            "codex":{"driver":"codex","enabled":true}
        }}).to_string())?;
        let config = MemoryAccessConfig::new(home, None, None);
        let claude = home.join(".claude.json");
        let codex = home.join(".codex/config.toml");
        let library = home.join(".config/magpie/library.json");
        let json =
            json!({"mcpServers":{"t3_hub":{"command":config.router_bin,"args":[]}}}).to_string();
        let toml = format!(
            "# preserve\n[mcp_servers.t3_hub]\ncommand = '{}'\nargs = []\n",
            config.router_bin.display()
        );
        let manager = MemoryAccessManager::new(config);
        fs::write(&claude, &json)?;
        fs::write(&codex, &toml)?;
        for raw in [
            r#"{"mcp":[{"agents":["claude","codex"]}]}"#,
            "{broken",
            r#"{"mcp":[{"agents":[42]}]}"#,
        ] {
            fs::write(&library, raw)?;
            for result in [manager.get_agent_access(), manager.setup()] {
                assert_eq!(result["setupSummary"]["configured"], 2);
                assert_eq!(result["pending"], json!([]));
                assert_eq!(result["hosts"][0]["reason"], "router_memory_only");
            }
            assert_eq!(fs::read_to_string(&claude)?, json);
            assert_eq!(fs::read_to_string(&codex)?, toml);
            assert_eq!(fs::read_to_string(&library)?, raw);
        }
        fs::remove_file(&claude)?;
        fs::remove_file(&codex)?;
        let result = manager.setup();
        assert_eq!(result["hosts"][0]["status"], "unknown");
        assert_eq!(result["hosts"][0]["reason"], "magpie_ownership_unknown");
        assert_eq!(result["hosts"][1]["status"], "pending");
        assert_eq!(result["hosts"][1]["reason"], "managed_by_magpie");
        assert!(!claude.exists() && !codex.exists());
        Ok(())
    }

    #[test]
    fn magpie_only_fills_missing_hosts_from_one_enabled_router() -> T3Result<()> {
        let dir = TempDir::new("magpie-source")?;
        let home = &dir.0;
        for sub in [".t3/userdata", ".config/magpie"] {
            fs::create_dir_all(home.join(sub))?;
        }
        fs::write(
            home.join(".t3/userdata/settings.json"),
            r#"{"providerInstances":{"codex":{"driver":"codex","enabled":true}}}"#,
        )?;
        let config = MemoryAccessConfig::new(home, None, None);
        let codex = home.join(".codex/config.toml");
        let library = home.join(".config/magpie/library.json");
        let entry =
            json!({"name":"t3_hub","agents":["CoDeX"],"command":config.router_bin,"args":[]});
        let manager = MemoryAccessManager::new(config);
        let check = |entries: Value, expected: &str| -> T3Result<()> {
            let raw = json!({"mcp":entries}).to_string();
            fs::write(&library, &raw)?;
            for result in [manager.get_agent_access(), manager.setup()] {
                assert_eq!(result["hosts"][0]["status"], expected, "{raw}");
                assert_eq!(result["hosts"][0]["reason"], "managed_by_magpie");
            }
            assert_eq!(fs::read_to_string(&library)?, raw);
            Ok(())
        };
        check(json!([entry]), "configured")?;
        assert!(!home.join(".codex").exists());
        fs::create_dir(home.join(".codex"))?;
        check(json!([entry]), "configured")?;
        check(
            json!([{"name":"t3-hub","agents":["codex"],"command":"/bin/sh",
            "args":["-c",r#"exec "$HOME/.t3/bin/t3-mcp-router" --memory-only"#]}]),
            "configured",
        )?;
        check(
            json!([{"name":"t3_hub","agents":["codex"],"command":"node",
            "args":["~/.t3/bin/t3-mcp-router","--memory-only"]}]),
            "configured",
        )?;
        check(json!([{"name":"other","agents":["codex"]}]), "pending")?;
        check(json!([entry, entry]), "pending")?;
        for (key, value) in [
            ("disabled", json!(true)),
            ("enabled", json!(false)),
            ("disabled", json!("false")),
            ("command", json!("/custom/t3-mcp-router")),
            ("args", json!(["--custom"])),
        ] {
            let mut invalid = entry.clone();
            invalid[key] = value;
            check(json!([invalid]), "pending")?;
        }
        assert!(!codex.exists());
        let custom = "[mcp_servers.t3_hub]\ncommand = '/custom/binary'\n";
        fs::write(&codex, custom)?;
        check(json!([entry]), "pending")?;
        assert_eq!(fs::read_to_string(codex)?, custom);
        Ok(())
    }

    #[test]
    fn agy_requires_existing_other_mcp_and_claude_uses_instance_directory() -> T3Result<()> {
        let dir = TempDir::new("profiles")?;
        let home = &dir.0;
        let userdata = home.join(".t3/userdata");
        let agy = userdata
            .join("providers/antigravity")
            .join(t3_core::sha256_hex(b"agy"))
            .join("config");
        fs::create_dir_all(&agy)?;
        let config = agy.join("mcp_config.json");
        fs::create_dir_all(home.join("instance"))?;
        fs::write(userdata.join("settings.json"), json!({"providerInstances":{
            "agy":{"driver":"antigravity","enabled":true},
            "claude":{"driver":"claudeAgent","enabled":true,"environment":[{"name":"CLAUDE_CONFIG_DIR","value":"~/instance"}]}
        }}).to_string())?;
        let manager = MemoryAccessManager::new(MemoryAccessConfig::new(home, None, None));
        for data in [None, Some("{}"), Some(r#"{"mcpServers":{"t3_hub":{}}}"#)] {
            if let Some(raw) = data {
                fs::write(&config, raw)?;
            }
            let result = manager.setup();
            assert_eq!(result["hosts"][0]["status"], "pending");
            assert_eq!(
                result["hosts"][0]["reason"],
                "agy_native_helper_compatibility"
            );
            assert_eq!(fs::read_to_string(&config).ok().as_deref(), data);
            assert_eq!(result["hosts"][1]["customConfigDir"], true);
            assert!(home.join("instance/.claude.json").is_file());
            assert!(!home.join(".claude.json").exists());
        }
        fs::write(
            &config,
            r#"{"mcpServers":{"existing":{"command":"example"}}}"#,
        )?;
        assert_eq!(manager.setup()["hosts"][0]["status"], "configured");
        let contents = fs::read_to_string(config)?;
        assert!(contents.contains("existing") && contents.contains("t3_hub"));
        Ok(())
    }

    #[test]
    fn memory_setup_registers_supported_hosts_preserves_conflicts_and_marks_unknown_pending()
    -> T3Result<()> {
        let dir = TempDir::new("setup")?;
        let home = &dir.0;
        let userdata = home.join(".t3").join("userdata");
        fs::create_dir_all(&userdata)?;
        fs::create_dir_all(home.join(".codex"))?;
        fs::create_dir_all(home.join(".config").join("muse"))?;

        fs::write(
            home.join(".codex").join("config.toml"),
            "# keep my comment\nmodel = \"gpt-6.2\"\n\n[mcp_servers.other]\ncommand = \"/usr/local/bin/other\"\n",
        )?;
        fs::write(
            home.join(".config").join("muse").join("settings.json"),
            r#"{"mcpServers":{"t3_hub":{"command":"/opt/custom/my-hub","args":["--custom"]}}}"#,
        )?;
        fs::write(
            userdata.join("settings.json"),
            serde_json::to_string_pretty(&json!({
                "providerInstances": {
                    "codex": { "enabled": true, "driver": "codex", "displayName": "Codex" },
                    "muse": { "enabled": true, "driver": "muse", "displayName": "Muse" },
                    "mystery": { "enabled": true, "driver": "futureDriver", "displayName": "Mystery" }
                }
            }))
            .map_err(|e| T3Error::Protocol(e.to_string()))?,
        )?;

        let mgr = MemoryAccessManager::new(MemoryAccessConfig::new(home, None, None));
        let res = mgr.setup();
        assert_eq!(res["enabled"], true);
        assert_eq!(res["state"], "enabled");
        assert_eq!(res["ok"], false);
        assert_eq!(res["setupSummary"]["configured"], 1);
        assert_eq!(res["setupSummary"]["conflict"], 1);
        assert_eq!(res["setupSummary"]["pending"], 1);

        let codex_toml = fs::read_to_string(home.join(".codex").join("config.toml"))?;
        assert!(codex_toml.contains("# keep my comment"));
        assert!(codex_toml.contains("model = \"gpt-6.2\""));
        assert!(codex_toml.contains("t3_hub"));
        assert!(codex_toml.contains("--memory-only"));

        let muse_json =
            fs::read_to_string(home.join(".config").join("muse").join("settings.json"))?;
        assert!(muse_json.contains("/opt/custom/my-hub"));

        let disabled = mgr.set_agent_access(false);
        assert_eq!(disabled["ok"], true);
        assert_eq!(disabled["enabled"], false);
        let status = read_memory_access(&home.join(".t3").join("hub"));
        assert!(status.ok);
        assert!(!status.enabled);
        assert!(status.persisted);
        Ok(())
    }
}
