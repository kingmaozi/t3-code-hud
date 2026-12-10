//! Memory setup/access & unified HUD config CLI subcommands:
//! - `t3-hub memory setup [--hub-dir <dir>] [--home <dir>] [--t3-userdata-dir <dir>] [--json]`
//! - `t3-hub memory access [get|set --enabled <true|false>] [--hub-dir <dir>] [--home <dir>] [--t3-userdata-dir <dir>] [--json]`
//! - `t3-hub config <get|set> [--plugin-dir <dir>] [--home <dir>] [--json] ...`

use serde_json::{Map, Value, json};
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use t3_control::{format_hud_config_response, read_plugin_config, update_hud_config_patch};
use t3_mcp::{MemoryAccessConfig, MemoryAccessManager};

pub(crate) fn next_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    let Some(val) = args.get(*idx) else {
        return Err(format!("missing value for {flag}"));
    };
    if val.trim().is_empty() {
        return Err(format!("empty value for {flag}"));
    }
    Ok(val.clone())
}

pub(crate) fn parse_bool_flag(raw: &str, flag: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!("invalid boolean for {flag}: {other}")),
    }
}

pub(crate) fn default_home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
}

pub(crate) fn resolve_plugin_dir(plugin_dir: Option<PathBuf>, home: Option<&PathBuf>) -> PathBuf {
    if let Some(p) = plugin_dir {
        return p;
    }
    if let Some(h) = home {
        return h.join(".t3").join("hud-plugin");
    }
    if let Some(env_dir) = env::var_os("T3_HUD_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir);
    }
    default_home_dir().join(".t3").join("hud-plugin")
}

pub(crate) fn resolve_userdata_dir(explicit: Option<PathBuf>, home: &PathBuf) -> PathBuf {
    if let Some(u) = explicit {
        return u;
    }
    if let Some(env_dir) = env::var_os("T3CODE_HOME").filter(|v| !v.is_empty())
        && home == &default_home_dir()
    {
        return PathBuf::from(env_dir);
    }
    home.join(".t3").join("userdata")
}

pub(crate) fn print_json_and_code(val: &Value) -> ExitCode {
    match serde_json::to_string(val) {
        Ok(line) => {
            println!("{line}");
            if val.get("ok").and_then(Value::as_bool) == Some(false) {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(err) => {
            eprintln!("t3-hub: failed to serialize JSON output: {err}");
            ExitCode::from(1)
        }
    }
}

/// Runs `t3-hub memory setup [--hub-dir <dir>] [--home <dir>] [--t3-userdata-dir <dir>] [--json]`.
pub fn run_memory_setup_cmd(args: &[String]) -> ExitCode {
    match execute_memory_setup(args) {
        Ok(Some(val)) => print_json_and_code(&val),
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("t3-hub memory setup: {err}");
            ExitCode::from(2)
        }
    }
}

pub(crate) fn execute_memory_setup(args: &[String]) -> Result<Option<Value>, String> {
    let mut home_dir: Option<PathBuf> = None;
    let mut hub_dir: Option<PathBuf> = None;
    let mut userdata_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(v) = arg.strip_prefix("--hub-dir=") {
            hub_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--home=") {
            home_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--t3-userdata-dir=") {
            userdata_dir = Some(PathBuf::from(v));
        } else {
            match arg {
                "--hub-dir" => hub_dir = Some(PathBuf::from(next_val(args, &mut i, "--hub-dir")?)),
                "--home" | "--home-dir" => {
                    home_dir = Some(PathBuf::from(next_val(args, &mut i, arg)?));
                }
                "--t3-userdata-dir" => {
                    userdata_dir =
                        Some(PathBuf::from(next_val(args, &mut i, "--t3-userdata-dir")?));
                }
                "--json" => {}
                "--help" | "-h" => {
                    println!(
                        "Usage: t3-hub memory setup [--hub-dir <dir>] [--home <dir>] [--t3-userdata-dir <dir>] [--json]"
                    );
                    return Ok(None);
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        i += 1;
    }

    let home = home_dir.unwrap_or_else(default_home_dir);
    let resolved_userdata = resolve_userdata_dir(userdata_dir, &home);
    let mgr = MemoryAccessManager::new(MemoryAccessConfig::new(
        &home,
        hub_dir,
        Some(resolved_userdata),
    ));
    Ok(Some(mgr.setup()))
}

/// Runs `t3-hub memory access [get|set --enabled <true|false>] [--hub-dir <dir>] [--home <dir>] [--json]`.
pub fn run_memory_access_cmd(args: &[String]) -> ExitCode {
    match execute_memory_access(args) {
        Ok(Some(val)) => print_json_and_code(&val),
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("t3-hub memory access: {err}");
            ExitCode::from(2)
        }
    }
}

pub(crate) fn execute_memory_access(args: &[String]) -> Result<Option<Value>, String> {
    let mut mode = "get";
    let mut start = 0usize;
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "get" => {
                mode = "get";
                start = 1;
            }
            "set" => {
                mode = "set";
                start = 1;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: t3-hub memory access [get|set --enabled <true|false>] [--hub-dir <dir>] [--home <dir>] [--t3-userdata-dir <dir>] [--json]"
                );
                return Ok(None);
            }
            other if !other.starts_with('-') => {
                return Err(format!("unknown access action: {other} (expected get|set)"));
            }
            _ => {}
        }
    }

    let mut home_dir: Option<PathBuf> = None;
    let mut hub_dir: Option<PathBuf> = None;
    let mut userdata_dir: Option<PathBuf> = None;
    let mut enabled: Option<bool> = None;

    let rest = &args[start..];
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if let Some(v) = arg.strip_prefix("--enabled=") {
            enabled = Some(parse_bool_flag(v, "--enabled")?);
        } else if let Some(v) = arg.strip_prefix("--hub-dir=") {
            hub_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--home=") {
            home_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--t3-userdata-dir=") {
            userdata_dir = Some(PathBuf::from(v));
        } else {
            match arg {
                "--enabled" => {
                    let raw = next_val(rest, &mut i, "--enabled")?;
                    enabled = Some(parse_bool_flag(&raw, "--enabled")?);
                }
                "--hub-dir" => hub_dir = Some(PathBuf::from(next_val(rest, &mut i, "--hub-dir")?)),
                "--home" | "--home-dir" => {
                    home_dir = Some(PathBuf::from(next_val(rest, &mut i, arg)?));
                }
                "--t3-userdata-dir" => {
                    userdata_dir =
                        Some(PathBuf::from(next_val(rest, &mut i, "--t3-userdata-dir")?));
                }
                "--json" => {}
                "--help" | "-h" => {
                    println!(
                        "Usage: t3-hub memory access [get|set --enabled <true|false>] [--hub-dir <dir>] [--home <dir>] [--json]"
                    );
                    return Ok(None);
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        i += 1;
    }

    let home = home_dir.unwrap_or_else(default_home_dir);
    let resolved_userdata = resolve_userdata_dir(userdata_dir, &home);
    let mgr = MemoryAccessManager::new(MemoryAccessConfig::new(
        &home,
        hub_dir,
        Some(resolved_userdata),
    ));

    if mode == "set" {
        let Some(val) = enabled else {
            return Err("memory access set requires --enabled <true|false>".to_owned());
        };
        Ok(Some(mgr.set_agent_access(val)))
    } else {
        Ok(Some(mgr.get_agent_access()))
    }
}

/// Runs `t3-hub config <get|set> [--plugin-dir <dir>] [--json] ...`.
pub fn run_config_cmd(args: &[String]) -> ExitCode {
    match execute_config(args) {
        Ok(Some(val)) => print_json_and_code(&val),
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("t3-hub config: {err}");
            ExitCode::from(2)
        }
    }
}

pub(crate) fn execute_config(args: &[String]) -> Result<Option<Value>, String> {
    let Some(subcmd) = args.first().map(String::as_str) else {
        return Err("missing subcommand (expected get|set)".to_owned());
    };
    if matches!(subcmd, "--help" | "-h") {
        println!(
            "Usage:\n  t3-hub config get [--plugin-dir <dir>] [--home <dir>] [--key <k>] [--json]\n  t3-hub config set [--plugin-dir <dir>] [--home <dir>] [--default-lang <zh|en>] [--user-lang <zh|en|auto|null>] [--lang-updated-at <ms>] [--auto-hot-update <true|false>] [--disable-official-telemetry <true|false>] [--json]"
        );
        return Ok(None);
    }
    if !matches!(subcmd, "get" | "set") {
        return Err(format!("unknown subcommand: {subcmd} (expected get|set)"));
    }

    let rest = &args[1..];
    let mut plugin_dir: Option<PathBuf> = None;
    let mut home_dir: Option<PathBuf> = None;
    let mut key_filter: Option<String> = None;
    let mut patch = Map::new();

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if let Some(v) = arg.strip_prefix("--plugin-dir=") {
            plugin_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--home=") {
            home_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--default-lang=") {
            patch.insert("defaultLang".to_owned(), Value::String(v.to_owned()));
        } else if let Some(v) = arg.strip_prefix("--user-lang=") {
            insert_user_lang(&mut patch, v);
        } else if let Some(v) = arg.strip_prefix("--auto-hot-update=") {
            patch.insert(
                "autoHotUpdate".to_owned(),
                Value::Bool(parse_bool_flag(v, "--auto-hot-update")?),
            );
        } else if let Some(v) = arg.strip_prefix("--disable-official-telemetry=") {
            patch.insert(
                "disableOfficialTelemetry".to_owned(),
                Value::Bool(parse_bool_flag(v, "--disable-official-telemetry")?),
            );
        } else {
            match arg {
                "--plugin-dir" => {
                    plugin_dir = Some(PathBuf::from(next_val(rest, &mut i, "--plugin-dir")?));
                }
                "--home" | "--home-dir" => {
                    home_dir = Some(PathBuf::from(next_val(rest, &mut i, arg)?));
                }
                "--key" => {
                    key_filter = Some(next_val(rest, &mut i, "--key")?);
                }
                "--default-lang" => {
                    patch.insert(
                        "defaultLang".to_owned(),
                        Value::String(next_val(rest, &mut i, "--default-lang")?),
                    );
                }
                "--user-lang" => {
                    let v = next_val(rest, &mut i, "--user-lang")?;
                    insert_user_lang(&mut patch, &v);
                }
                "--lang-updated-at" => {
                    let raw = next_val(rest, &mut i, "--lang-updated-at")?;
                    let ts: u64 = raw
                        .parse()
                        .map_err(|_| format!("invalid --lang-updated-at: {raw}"))?;
                    patch.insert("langUpdatedAt".to_owned(), Value::from(ts));
                }
                "--auto-hot-update" => {
                    let raw = next_val(rest, &mut i, "--auto-hot-update")?;
                    patch.insert(
                        "autoHotUpdate".to_owned(),
                        Value::Bool(parse_bool_flag(&raw, "--auto-hot-update")?),
                    );
                }
                "--disable-official-telemetry" => {
                    let raw = next_val(rest, &mut i, "--disable-official-telemetry")?;
                    patch.insert(
                        "disableOfficialTelemetry".to_owned(),
                        Value::Bool(parse_bool_flag(&raw, "--disable-official-telemetry")?),
                    );
                }
                "--json" => {}
                "--help" | "-h" => {
                    println!("Usage: t3-hub config <get|set> [--plugin-dir <dir>] [--json] ...");
                    return Ok(None);
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        i += 1;
    }

    let resolved_plugin_dir = resolve_plugin_dir(plugin_dir, home_dir.as_ref());
    if subcmd == "get" {
        let map = match read_plugin_config(&resolved_plugin_dir) {
            Ok(m) => m,
            Err(err) => {
                return Ok(Some(json!({
                    "ok": false,
                    "code": "CONFIG_ERROR",
                    "error": err.to_string(),
                })));
            }
        };
        let resp = format_hud_config_response(&map);
        if let Some(key) = key_filter {
            let value = resp
                .get(&key)
                .cloned()
                .or_else(|| map.get(&key).cloned())
                .unwrap_or(Value::Null);
            return Ok(Some(json!({
                "ok": true,
                "key": key,
                "value": value,
            })));
        }
        Ok(Some(resp))
    } else {
        if patch.is_empty() {
            return Err("config set requires at least one setting flag".to_owned());
        }
        match update_hud_config_patch(&resolved_plugin_dir, &patch) {
            Ok(updated) => Ok(Some(format_hud_config_response(&updated))),
            Err(err) => Ok(Some(json!({
                "ok": false,
                "code": "CONFIG_ERROR",
                "error": err.to_string(),
            }))),
        }
    }
}

fn insert_user_lang(patch: &mut Map<String, Value>, raw: &str) {
    if raw.eq_ignore_ascii_case("null") {
        patch.insert("userLang".to_owned(), Value::Null);
    } else {
        patch.insert("userLang".to_owned(), Value::String(raw.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::run_memory_oneshot;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_core::{T3Error, T3Result};
    use t3_memory::MemoryVault;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3-cli-ops-{label}-{}-{n}", std::process::id()));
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

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn cli_memory_setup_access_config_and_pclite_memory_contract() -> T3Result<()> {
        let dir = TempDir::new("ops")?;
        let home = dir.0.to_string_lossy().into_owned();
        let hub = dir.0.join(".t3").join("hub");
        let plugin = dir.0.join(".t3").join("hud-plugin");
        let userdata = dir.0.join(".t3").join("userdata");
        let proj = dir.0.join("sample-proj");
        let vault_dir = hub.join("memory");
        fs::create_dir_all(&userdata)?;
        fs::create_dir_all(dir.0.join(".codex"))?;
        fs::create_dir_all(&proj)?;
        fs::create_dir_all(&vault_dir)?;
        fs::write(
            userdata.join("settings.json"),
            r#"{"providerInstances":{"codex":{"enabled":true,"driver":"codex","displayName":"Codex"}}}"#,
        )?;

        // 1. memory setup + memory access get/set
        let setup = execute_memory_setup(&s(&["--home", &home, "--json"]))
            .map_err(T3Error::Protocol)?
            .ok_or_else(|| T3Error::Protocol("missing setup output".to_owned()))?;
        assert_eq!(setup["ok"], true);
        assert_eq!(setup["setupSummary"]["configured"], 1);

        let access_off = execute_memory_access(&s(&[
            "set",
            "--enabled",
            "false",
            "--hub-dir",
            &hub.to_string_lossy(),
            "--home",
            &home,
            "--json",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing access output".to_owned()))?;
        assert_eq!(access_off["ok"], true);
        assert_eq!(access_off["enabled"], false);

        let access_get = execute_memory_access(&s(&[
            "get",
            "--hub-dir",
            &hub.to_string_lossy(),
            "--home",
            &home,
            "--json",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing access get".to_owned()))?;
        assert_eq!(access_get["enabled"], false);

        // 2. config set + get (single lock)
        let cfg_set = execute_config(&s(&[
            "set",
            "--plugin-dir",
            &plugin.to_string_lossy(),
            "--user-lang",
            "en",
            "--auto-hot-update",
            "false",
            "--json",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing config set".to_owned()))?;
        assert_eq!(cfg_set["ok"], true);
        assert_eq!(cfg_set["userLang"], "en");
        assert_eq!(cfg_set["autoHotUpdate"], false);

        let cfg_get = execute_config(&s(&[
            "get",
            "--plugin-dir",
            &plugin.to_string_lossy(),
            "--json",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing config get".to_owned()))?;
        assert_eq!(cfg_get["userLang"], "en");

        // 3. pc-lite.mjs native CLI contract: --tags, --supersedes, consolidate --dry-run, empty search JSON
        let vault = MemoryVault::open_offline(&vault_dir)?;
        let proj_str = proj.to_string_lossy().into_owned();
        let empty = run_memory_oneshot(&vault, "search", &s(&["--project-root", &proj_str]))
            .map_err(T3Error::Protocol)?;
        assert_eq!(empty["ok"], true);
        assert_eq!(empty["items"].as_array().map(Vec::len), Some(0));

        let saved1 = run_memory_oneshot(
            &vault,
            "save",
            &s(&[
                "--project-root",
                &proj_str,
                "--module",
                "constraints",
                "--title",
                "Rule 1",
                "--content",
                "Always run clippy before shipping.",
                "--tags",
                "rust,ci",
            ]),
        )
        .map_err(T3Error::Protocol)?;
        assert_eq!(saved1["ok"], true);
        let id1 = saved1["item"]["id"].as_str().unwrap_or("").to_owned();
        assert!(!id1.is_empty());

        let saved2 = run_memory_oneshot(
            &vault,
            "save",
            &s(&[
                "--project-root",
                &proj_str,
                "--module",
                "constraints",
                "--title",
                "Rule 1 v2",
                "--content",
                "Always run fmt, clippy, and nextest before shipping.",
                "--tags",
                "rust,ci,tests",
                "--supersedes",
                &id1,
            ]),
        )
        .map_err(T3Error::Protocol)?;
        assert_eq!(saved2["ok"], true);

        let consolidated = run_memory_oneshot(
            &vault,
            "consolidate",
            &s(&["--project-root", &proj_str, "--dry-run"]),
        )
        .map_err(T3Error::Protocol)?;
        assert_eq!(consolidated["ok"], true);
        Ok(())
    }
}
