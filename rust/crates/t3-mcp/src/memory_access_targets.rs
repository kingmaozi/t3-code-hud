//! Provider discovery and per-host MCP configuration inspect/apply helpers
//! used by [`crate::memory_access::MemoryAccessManager`].

use crate::host_sync::{HostConfigFormat, McpServerSpec, SyncOutcome, sync_host_config};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use t3_core::{SafePathGuard, T3Error, sha256_hex};

pub(crate) const MAX_SETTINGS_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) enum TargetKind {
    Standard(HostConfigFormat),
    OpenCodeJson,
}

pub(crate) struct ResolvedTarget {
    pub(crate) anchor_dir: PathBuf,
    pub(crate) config_path: PathBuf,
    pub(crate) kind: TargetKind,
    pub(crate) custom_config_dir: bool,
}

pub(crate) struct DiscoveredTarget {
    pub(crate) instance_id: String,
    pub(crate) display_name: String,
    pub(crate) driver: String,
    pub(crate) host: Option<String>,
    pub(crate) config: Map<String, Value>,
    environment: Option<Value>,
    pub(crate) preset_status: Option<String>,
    pub(crate) preset_reason: Option<String>,
}

pub(crate) enum SettingsRead {
    Missing,
    Invalid(String),
    Ok(Vec<DiscoveredTarget>),
}

pub(crate) fn resolve_driver_host(
    driver: &str,
    instance_id: &str,
    cfg: &Map<String, Value>,
) -> Option<String> {
    match driver.trim().to_ascii_lowercase().as_str() {
        "codex" => Some("codex".to_owned()),
        "muse" => Some("muse".to_owned()),
        "antigravity" => Some("antigravity".to_owned()),
        "opencode" => Some("opencode".to_owned()),
        "devin" => Some("devin".to_owned()),
        "claudeagent" | "claude" => Some("claude".to_owned()),
        "acpregistry" => {
            let agent_id = cfg
                .get("agentId")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if agent_id == "devin" || instance_id.eq_ignore_ascii_case("acpregistry_devin") {
                Some("devin".to_owned())
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(crate) fn read_trusted_settings(userdata_dir: &Path) -> SettingsRead {
    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(userdata_dir) else {
        return SettingsRead::Missing;
    };
    let bytes = match guard.read_regular_limited(Path::new("settings.json"), MAX_SETTINGS_BYTES) {
        Ok(b) => b,
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return SettingsRead::Missing;
        }
        Err(_) => return SettingsRead::Invalid("settings_unsafe".to_owned()),
    };
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return SettingsRead::Invalid("settings_invalid".to_owned());
    };
    let Some(instances) = root.get("providerInstances").and_then(Value::as_object) else {
        return SettingsRead::Invalid("provider_map_invalid".to_owned());
    };

    let mut selected_ids = Vec::new();
    for sel_key in ["defaultModelSelection", "fallbackModelSelection"] {
        if let Some(id) = root
            .get(sel_key)
            .and_then(|v| v.get("instanceId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            selected_ids.push(id.to_owned());
        }
    }

    let mut by_id: BTreeMap<String, DiscoveredTarget> = BTreeMap::new();
    for (inst_id, val) in instances {
        let is_selected = selected_ids.iter().any(|s| s == inst_id);
        let Some(obj) = val.as_object() else {
            if is_selected {
                by_id.insert(
                    inst_id.clone(),
                    DiscoveredTarget {
                        instance_id: inst_id.clone(),
                        display_name: "T3 Agent".to_owned(),
                        driver: "unknown".to_owned(),
                        host: None,
                        config: Map::new(),
                        environment: None,
                        preset_status: Some("unknown".to_owned()),
                        preset_reason: Some("provider_invalid".to_owned()),
                    },
                );
            }
            continue;
        };
        let display_name = obj
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(inst_id)
            .to_owned();
        let driver = obj
            .get("driver")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        let cfg = obj
            .get("config")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let host = resolve_driver_host(&driver, inst_id, &cfg);
        let enabled_val = obj.get("enabled").and_then(Value::as_bool);
        let claude = host.as_deref() == Some("claude");
        let disabled = enabled_val == Some(false);
        let unknown =
            enabled_val.is_none() || (claude && cfg.get("enabled") == Some(&Value::Bool(false)));
        if (disabled || unknown) && !is_selected {
            continue;
        }
        let reason = if unknown {
            Some("enabled_state_unknown")
        } else if disabled {
            Some("selected_provider_disabled")
        } else if claude && obj.get("config").is_some_and(|v| !v.is_object()) {
            Some("claude_home_invalid")
        } else {
            None
        };
        by_id.insert(
            inst_id.clone(),
            DiscoveredTarget {
                instance_id: inst_id.clone(),
                display_name,
                driver,
                host,
                config: cfg,
                environment: obj.get("environment").cloned(),
                preset_status: reason.map(|_| "unknown".to_owned()),
                preset_reason: reason.map(str::to_owned),
            },
        );
    }

    for sel_id in selected_ids {
        if by_id.contains_key(&sel_id) || instances.contains_key(&sel_id) {
            continue;
        }
        let known = matches!(sel_id.as_str(), "codex" | "claudeAgent");
        by_id.insert(
            sel_id.clone(),
            DiscoveredTarget {
                instance_id: sel_id.clone(),
                driver: if known { sel_id.clone() } else { String::new() },
                host: resolve_driver_host(&sel_id, &sel_id, &Map::new()),
                display_name: sel_id,
                config: Map::new(),
                environment: None,
                preset_status: Some(if known { "unknown" } else { "pending" }.to_owned()),
                preset_reason: Some(
                    if known {
                        "enabled_state_unknown"
                    } else {
                        "unknown_default_provider"
                    }
                    .to_owned(),
                ),
            },
        );
    }

    SettingsRead::Ok(by_id.into_values().collect())
}

type TargetError = (&'static str, &'static str, Option<PathBuf>, bool);

fn resolve_claude_home(
    home: &Path,
    target: &DiscoveredTarget,
    process_dir: Option<&str>,
) -> Result<ResolvedTarget, TargetError> {
    let invalid = ("unknown", "claude_home_invalid", None, true);
    let mut raw = match target.config.get("homePath") {
        Some(value) => {
            Some(value.as_str().ok_or(invalid.clone())?.trim()).filter(|s| !s.is_empty())
        }
        None => None,
    };
    if raw.is_none() {
        match target.environment.as_ref() {
            Some(Value::Object(env)) => {
                if let Some(value) = env.get("CLAUDE_CONFIG_DIR") {
                    raw = Some(value.as_str().ok_or(invalid.clone())?.trim());
                }
            }
            Some(Value::Array(entries)) => {
                for entry in entries {
                    let item = entry.as_object().ok_or(invalid.clone())?;
                    if item.get("name").and_then(Value::as_str) == Some("CLAUDE_CONFIG_DIR") {
                        raw = Some(
                            item.get("value")
                                .and_then(Value::as_str)
                                .ok_or(invalid.clone())?
                                .trim(),
                        );
                    }
                }
            }
            Some(_) => return Err(invalid),
            None => {}
        }
    }
    // An explicit empty instance variable clears the inherited environment.
    let custom = raw.or(process_dir.map(str::trim)).filter(|s| !s.is_empty());
    let dir = custom.map_or_else(|| home.to_owned(), |s| expand_tilde(s, home));
    if !dir.is_absolute() || dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(("unknown", "claude_home_not_absolute", None, true));
    }
    if !dir.starts_with(home) {
        return Err(("unknown", "claude_home_outside_home", None, true));
    }
    let file = dir.join(".claude.json");
    match SafePathGuard::open_existing_dir_no_follow(&dir) {
        Ok(_) => Ok(ResolvedTarget {
            anchor_dir: dir,
            config_path: file,
            kind: TargetKind::Standard(HostConfigFormat::Json),
            custom_config_dir: custom.is_some(),
        }),
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Err((
            "pending",
            "claude_home_not_ready",
            Some(file),
            custom.is_some(),
        )),
        Err(_) => Err(("unknown", "claude_home_unsafe", None, custom.is_some())),
    }
}

pub(crate) fn resolve_host_target(
    home_dir: &Path,
    t3_userdata_dir: &Path,
    host: &str,
    target: &DiscoveredTarget,
    inspect_only: bool,
) -> Result<ResolvedTarget, TargetError> {
    let config_home = home_dir.join(".config");
    match host {
        "codex" => {
            let mut codex_home = home_dir.join(".codex");
            let mut custom = false;
            if let Some(raw_home) = target.config.get("homePath") {
                custom = true;
                let Some(s) = raw_home.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(("unknown", "codex_home_invalid", None, true));
                };
                let expanded = expand_tilde(s, home_dir);
                if !expanded.is_absolute()
                    || expanded
                        .components()
                        .any(|c| matches!(c, Component::ParentDir))
                {
                    return Err(("unknown", "codex_home_not_absolute", None, true));
                }
                if !is_inside_home(home_dir, &expanded) {
                    return Err(("unknown", "codex_home_outside_home", None, true));
                }
                codex_home = expanded;
            }
            // Magpie can own Codex before it has materialized even the .codex directory.
            // Inspect from the trusted home so missing and unsafe paths stay distinct.
            if !inspect_only && !dir_exists_no_symlink(&codex_home) {
                return Err((
                    "pending",
                    "target_directory_missing",
                    Some(codex_home.join("config.toml")),
                    custom,
                ));
            }
            Ok(ResolvedTarget {
                anchor_dir: if inspect_only {
                    home_dir.to_owned()
                } else {
                    codex_home.clone()
                },
                config_path: codex_home.join("config.toml"),
                kind: TargetKind::Standard(HostConfigFormat::Toml),
                custom_config_dir: custom,
            })
        }
        "claude" => {
            let process_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
            resolve_claude_home(home_dir, target, process_dir.as_deref())
        }
        "muse" => {
            let muse_dir = config_home.join("muse");
            if !dir_exists_no_symlink(&muse_dir) {
                return Err((
                    "pending",
                    "target_directory_missing",
                    Some(muse_dir.join("settings.json")),
                    false,
                ));
            }
            Ok(ResolvedTarget {
                anchor_dir: muse_dir.clone(),
                config_path: muse_dir.join("settings.json"),
                kind: TargetKind::Standard(HostConfigFormat::Json),
                custom_config_dir: false,
            })
        }
        "devin" => {
            let devin_dir = config_home.join("devin");
            if !dir_exists_no_symlink(&devin_dir) {
                return Err((
                    "pending",
                    "target_directory_missing",
                    Some(devin_dir.join("mcp_config.json")),
                    false,
                ));
            }
            Ok(ResolvedTarget {
                anchor_dir: devin_dir.clone(),
                config_path: devin_dir.join("mcp_config.json"),
                kind: TargetKind::Standard(HostConfigFormat::Json),
                custom_config_dir: false,
            })
        }
        "antigravity" => {
            let profile_id = sha256_hex(target.instance_id.as_bytes());
            let cfg_dir = t3_userdata_dir
                .join("providers")
                .join("antigravity")
                .join(profile_id)
                .join("config");
            let path = cfg_dir.join("mcp_config.json");
            let pending = (
                "pending",
                "agy_native_helper_compatibility",
                Some(path.clone()),
                false,
            );
            let bytes = match SafePathGuard::open_existing_dir_no_follow(&cfg_dir)
                .and_then(|guard| guard.read_regular_limited(&path, MAX_SETTINGS_BYTES))
            {
                Ok(bytes) => bytes,
                Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Err(pending),
                Err(_) => return Err(("unknown", "agy_profile_unsafe", Some(path), false)),
            };
            if bytes.iter().all(u8::is_ascii_whitespace) {
                return Err(pending);
            }
            let Ok(Value::Object(root)) = serde_json::from_slice(&bytes) else {
                return Err(("unknown", "json_invalid", Some(path), false));
            };
            if !crate::host_sync::has_other_mcp(&root) {
                return Err(pending);
            }
            Ok(ResolvedTarget {
                anchor_dir: cfg_dir.clone(),
                config_path: cfg_dir.join("mcp_config.json"),
                kind: TargetKind::Standard(HostConfigFormat::Json),
                custom_config_dir: false,
            })
        }
        "opencode" => {
            let oc_dir = config_home.join("opencode");
            let json_file = oc_dir.join("opencode.json");
            let jsonc_file = oc_dir.join("opencode.jsonc");
            if !json_file.exists() && jsonc_file.exists() {
                return Err(("pending", "opencode_jsonc_manual", Some(jsonc_file), false));
            }
            if !dir_exists_no_symlink(&oc_dir) {
                return Err((
                    "pending",
                    "target_directory_missing",
                    Some(json_file),
                    false,
                ));
            }
            Ok(ResolvedTarget {
                anchor_dir: oc_dir,
                config_path: json_file,
                kind: TargetKind::OpenCodeJson,
                custom_config_dir: false,
            })
        }
        _ => Err(("pending", "unsupported_driver", None, false)),
    }
}

pub(crate) fn apply_standard_target(
    anchor_dir: &Path,
    config_path: &Path,
    format: HostConfigFormat,
    spec: &McpServerSpec,
    require_other_mcp: bool,
) -> (&'static str, String) {
    let result = if require_other_mcp {
        crate::host_sync::sync_json_host_inner(anchor_dir, config_path, spec, true, || {})
    } else {
        sync_host_config(anchor_dir, config_path, format, spec)
    };
    match result {
        Ok(SyncOutcome::Conflict { reason }) if reason == "agy_native_helper_compatibility" => {
            ("pending", reason)
        }
        Ok(SyncOutcome::Inserted) => ("configured", "registered".to_owned()),
        Ok(SyncOutcome::Updated) => ("configured", "updated".to_owned()),
        Ok(SyncOutcome::Unchanged) => ("configured", "router_memory_only".to_owned()),
        Ok(SyncOutcome::Conflict { reason }) => ("conflict", sanitize_reason(&reason)),
        Ok(SyncOutcome::Removed | SyncOutcome::AlreadyAbsent) => {
            ("missing", "entry_missing".to_owned())
        }
        Err(err) => ("unknown", sanitize_reason(&err.to_string())),
    }
}

// Match the configured router itself, including the portable wrappers emitted by Hub.
// A basename alone cannot distinguish a custom command or an unrelated shell script.
fn router_invocation(command: &str, args: &[&str], home: &Path, spec: &McpServerSpec) -> bool {
    let is_router = |path: &str| {
        let expected = Path::new(&spec.command);
        Path::new(path) == expected
            || ["~/", "$HOME/", "${HOME}/"].iter().any(|prefix| {
                path.strip_prefix(prefix)
                    .is_some_and(|rest| home.join(rest) == expected)
            })
    };
    let valid_args = |args: &[&str]| matches!(args, [] | ["--memory-only"]);
    if is_router(command) {
        return valid_args(args);
    }
    let base = Path::new(command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    match (base.to_ascii_lowercase().as_str(), args) {
        ("node" | "nodejs" | "node.exe" | "nodejs.exe", [router, rest @ ..]) => {
            is_router(router) && valid_args(rest)
        }
        ("sh", ["-c", script]) => {
            let script = script.trim();
            if script.contains([';', '&', '|', '`', '\r', '\n']) || script.contains("$(") {
                return false;
            }
            let script = script
                .strip_prefix("exec")
                .filter(|s| s.starts_with(char::is_whitespace))
                .map_or(script, str::trim_start);
            let bin = script
                .strip_suffix("--memory-only")
                .filter(|s| s.ends_with(char::is_whitespace))
                .map_or(script, str::trim_end);
            let path = bin
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| bin.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .or_else(|| (!bin.contains(char::is_whitespace)).then_some(bin));
            path.is_some_and(is_router)
        }
        _ => false,
    }
}

pub(crate) fn is_enabled_json_router(entry: &Value, home: &Path, spec: &McpServerSpec) -> bool {
    let Some(command) = entry.get("command").and_then(Value::as_str) else {
        return false;
    };
    let args = match entry.get("args") {
        None => Some(Vec::new()),
        Some(Value::Array(args)) => args.iter().map(Value::as_str).collect::<Option<Vec<_>>>(),
        _ => None,
    };
    entry.get("enabled").is_none_or(|v| v == true)
        && entry.get("disabled").is_none_or(|v| v == false)
        && args.is_some_and(|args| router_invocation(command, &args, home, spec))
}

pub(crate) fn inspect_standard_target(
    anchor_dir: &Path,
    config_path: &Path,
    format: HostConfigFormat,
    spec: &McpServerSpec,
    home: &Path,
) -> (&'static str, String) {
    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(anchor_dir) else {
        return ("unknown", "target_directory_unsafe".to_owned());
    };
    let bytes = match guard.read_regular_limited(config_path, MAX_SETTINGS_BYTES) {
        Ok(b) => b,
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return ("missing", "entry_missing".to_owned());
        }
        Err(_) => return ("unknown", "target_unreadable".to_owned()),
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return ("unknown", "config_not_utf8".to_owned());
    };

    match format {
        HostConfigFormat::Toml => {
            let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
                return ("unknown", "toml_invalid".to_owned());
            };
            let Some(root) = doc.get("mcp_servers") else {
                return ("missing", "entry_missing".to_owned());
            };
            let Some(servers) = root.as_table_like() else {
                return ("unknown", "mcp_servers_invalid".to_owned());
            };
            if servers.contains_key(&spec.server_name) && servers.contains_key("t3-hub") {
                return ("conflict", "duplicate_hub_entries".to_owned());
            }
            let Some(entry) = servers
                .get(&spec.server_name)
                .or_else(|| servers.get("t3-hub"))
            else {
                return ("missing", "entry_missing".to_owned());
            };
            let cmd = entry
                .get("command")
                .and_then(toml_edit::Item::as_str)
                .unwrap_or("");
            let args = match entry.get("args") {
                None => Some(Vec::new()),
                Some(args) => args.as_array().and_then(|values| {
                    values
                        .iter()
                        .map(toml_edit::Value::as_str)
                        .collect::<Option<Vec<_>>>()
                }),
            };
            if entry
                .get("enabled")
                .is_none_or(|v| v.as_bool() == Some(true))
                && entry
                    .get("disabled")
                    .is_none_or(|v| v.as_bool() == Some(false))
                && args.is_some_and(|args| router_invocation(cmd, &args, home, spec))
            {
                ("configured", "router_memory_only".to_owned())
            } else {
                ("conflict", "hub_entry_custom".to_owned())
            }
        }
        HostConfigFormat::Json => {
            if text.trim().is_empty() {
                return ("missing", "entry_missing".to_owned());
            }
            let Ok(Value::Object(root)) = serde_json::from_str::<Value>(text) else {
                return ("unknown", "json_invalid".to_owned());
            };
            let Some(raw) = root.get("mcpServers") else {
                return ("missing", "entry_missing".to_owned());
            };
            let Some(servers) = raw.as_object() else {
                return ("unknown", "mcp_servers_invalid".to_owned());
            };
            if servers.contains_key(&spec.server_name) && servers.contains_key("t3-hub") {
                return ("conflict", "duplicate_hub_entries".to_owned());
            }
            let Some(entry) = servers
                .get(&spec.server_name)
                .or_else(|| servers.get("t3-hub"))
            else {
                return ("missing", "entry_missing".to_owned());
            };
            if is_enabled_json_router(entry, home, spec) {
                ("configured", "router_memory_only".to_owned())
            } else {
                ("conflict", "hub_entry_custom".to_owned())
            }
        }
    }
}

pub(crate) fn inspect_opencode_target(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
) -> (&'static str, String) {
    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(anchor_dir) else {
        return ("unknown", "target_directory_unsafe".to_owned());
    };
    let bytes = match guard.read_regular_limited(config_path, MAX_SETTINGS_BYTES) {
        Ok(b) => b,
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return ("missing", "entry_missing".to_owned());
        }
        Err(_) => return ("unknown", "target_unreadable".to_owned()),
    };
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return ("unknown", "json_invalid".to_owned());
    };
    let Some(mcp) = root.get("mcp").and_then(Value::as_object) else {
        return ("missing", "entry_missing".to_owned());
    };
    let Some(entry) = mcp.get(&spec.server_name).or_else(|| mcp.get("t3-hub")) else {
        return ("missing", "entry_missing".to_owned());
    };
    let first_cmd = entry
        .get("command")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or("");
    if looks_like_hub_command(first_cmd, &spec.command) {
        ("configured", "router_memory_only".to_owned())
    } else {
        ("conflict", "hub_entry_custom".to_owned())
    }
}

pub(crate) fn apply_opencode_target(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
) -> (&'static str, String) {
    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(anchor_dir) else {
        return ("unknown", "target_directory_unsafe".to_owned());
    };
    let mut root: Map<String, Value> =
        match guard.read_regular_limited(config_path, MAX_SETTINGS_BYTES) {
            Ok(b) if !b.is_empty() => match serde_json::from_slice::<Value>(&b) {
                Ok(Value::Object(m)) => m,
                _ => return ("unknown", "json_invalid".to_owned()),
            },
            Ok(_) => Map::new(),
            Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => Map::new(),
            Err(_) => return ("unknown", "target_unreadable".to_owned()),
        };

    if !root.contains_key("mcp") {
        root.insert("mcp".to_owned(), Value::Object(Map::new()));
    }
    let Some(mcp) = root.get_mut("mcp").and_then(Value::as_object_mut) else {
        return ("conflict", "mcp_servers_invalid".to_owned());
    };
    if let Some(existing) = mcp.get(&spec.server_name).or_else(|| mcp.get("t3-hub")) {
        let first_cmd = existing
            .get("command")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("");
        if !looks_like_hub_command(first_cmd, &spec.command) {
            return ("conflict", "hub_entry_custom".to_owned());
        }
    }

    let mut cmd = vec![Value::String(spec.command.clone())];
    cmd.extend(spec.args.iter().cloned().map(Value::String));
    mcp.insert(
        spec.server_name.clone(),
        json!({
            "type": "local",
            "command": cmd,
            "enabled": true,
        }),
    );

    let Ok(mut rendered) = serde_json::to_vec_pretty(&Value::Object(root)) else {
        return ("unknown", "serialize_failed".to_owned());
    };
    rendered.push(b'\n');
    match guard.atomic_write_0600(config_path, &rendered) {
        Ok(()) => ("configured", "registered".to_owned()),
        Err(err) => ("unknown", sanitize_reason(&err.to_string())),
    }
}

fn looks_like_hub_command(existing: &str, expected: &str) -> bool {
    let trimmed = existing.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == expected {
        return true;
    }
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    matches!(base, "t3-mcp-router" | "t3-hub" | "sh")
}

fn dir_exists_no_symlink(dir: &Path) -> bool {
    SafePathGuard::open_existing_dir_no_follow(dir).is_ok()
}

fn expand_tilde(raw: &str, home_dir: &Path) -> PathBuf {
    if raw == "~" {
        home_dir.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home_dir.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn is_inside_home(home_dir: &Path, candidate: &Path) -> bool {
    let h = fs::canonicalize(home_dir).unwrap_or_else(|_| home_dir.to_path_buf());
    let c = fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    c == h || c.starts_with(&h)
}

pub(crate) fn sanitize_reason(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_owned()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_home_priority_clear_and_unsafe_paths() -> Result<(), Box<dyn std::error::Error>> {
        let home = fs::canonicalize(std::env::temp_dir())?
            .join(format!("t3-claude-home-{}", std::process::id()));
        fs::create_dir_all(&home)?;
        for d in ["process", "instance", "custom"] {
            fs::create_dir_all(home.join(d))?;
        }
        let mut target = DiscoveredTarget {
            instance_id: "c".into(),
            display_name: "Claude".into(),
            driver: "claude".into(),
            host: Some("claude".into()),
            config: Map::new(),
            environment: None,
            preset_status: None,
            preset_reason: None,
        };
        let resolve = |target: &DiscoveredTarget| {
            resolve_claude_home(&home, target, Some("~/process"))
                .ok()
                .map(|r| r.anchor_dir)
        };
        assert_eq!(resolve(&target), Some(home.join("process")));
        target.environment = Some(json!({"CLAUDE_CONFIG_DIR":""}));
        assert_eq!(resolve(&target), Some(home.clone()));
        target.environment = Some(json!({"CLAUDE_CONFIG_DIR":"~/instance"}));
        assert_eq!(resolve(&target), Some(home.join("instance")));
        target.config.insert("homePath".into(), json!("~/custom"));
        assert_eq!(resolve(&target), Some(home.join("custom")));
        for raw in ["~/../escape", "/outside", "relative"] {
            target.config.insert("homePath".into(), json!(raw));
            assert!(resolve(&target).is_none());
        }
        fs::remove_dir_all(home)?;
        Ok(())
    }
}
