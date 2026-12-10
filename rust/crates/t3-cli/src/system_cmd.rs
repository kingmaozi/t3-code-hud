//! System control-plane CLI subcommands:
//! - `t3-hub telemetry <status|reconcile|set> [--home <dir>] [--plugin-dir <dir>] [--pid <pid>] [--enabled <true|false>] [--json]`
//! - `t3-hub guardian [--mode=<plist-changed|upgrade-handoff|status|enable|disable>] [--hub-dir <dir>] [--plugin-dir <dir>] [--home <dir>] [--json]`

use crate::ops_cmd::{
    default_home_dir, next_val, parse_bool_flag, print_json_and_code, resolve_plugin_dir,
    resolve_userdata_dir,
};
use serde_json::{Value, json};
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};
use t3_control::{
    DEFAULT_POLICY_PATH, GuardianConfig, GuardianManager, NativeProcessEnvInspector, SystemLaunchd,
    TelemetryGuardConfig, TelemetryGuardService,
};

/// Runs `t3-hub telemetry <status|reconcile|set> [--home <dir>] [--plugin-dir <dir>] [--enabled <true|false>] [--json]`.
pub fn run_telemetry_cmd(args: &[String]) -> ExitCode {
    match execute_telemetry(args) {
        Ok(Some(val)) => print_json_and_code(&val),
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("t3-hub telemetry: {err}");
            ExitCode::from(2)
        }
    }
}

pub(crate) fn execute_telemetry(args: &[String]) -> Result<Option<Value>, String> {
    let Some(subcmd) = args.first().map(String::as_str) else {
        return Err("missing subcommand (expected status|reconcile|set)".to_owned());
    };
    if matches!(subcmd, "--help" | "-h") {
        println!(
            "Usage: t3-hub telemetry <status|reconcile|set> [--home <dir>] [--plugin-dir <dir>] [--pid <pid>] [--enabled <true|false>] [--json]"
        );
        return Ok(None);
    }
    if !matches!(subcmd, "status" | "reconcile" | "set") {
        return Err(format!(
            "unknown subcommand: {subcmd} (expected status|reconcile|set)"
        ));
    }

    let rest = &args[1..];
    let mut home_dir: Option<PathBuf> = None;
    let mut plugin_dir: Option<PathBuf> = None;
    let mut policy_path: Option<PathBuf> = None;
    let mut pid: Option<i32> = None;
    let mut enabled: Option<bool> = None;

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if let Some(v) = arg.strip_prefix("--home=") {
            home_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--plugin-dir=") {
            plugin_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--enabled=") {
            enabled = Some(parse_bool_flag(v, "--enabled")?);
        } else if let Some(v) = arg.strip_prefix("--disable-official-telemetry=") {
            enabled = Some(parse_bool_flag(v, "--disable-official-telemetry")?);
        } else if let Some(v) = arg.strip_prefix("--pid=") {
            pid = Some(
                v.parse::<i32>()
                    .map_err(|_| format!("invalid --pid: {v}"))?,
            );
        } else {
            match arg {
                "--home" | "--home-dir" => {
                    home_dir = Some(PathBuf::from(next_val(rest, &mut i, arg)?));
                }
                "--plugin-dir" => {
                    plugin_dir = Some(PathBuf::from(next_val(rest, &mut i, "--plugin-dir")?));
                }
                "--policy-path" => {
                    policy_path = Some(PathBuf::from(next_val(rest, &mut i, "--policy-path")?));
                }
                "--pid" => {
                    let raw = next_val(rest, &mut i, "--pid")?;
                    pid = Some(
                        raw.parse::<i32>()
                            .map_err(|_| format!("invalid --pid: {raw}"))?,
                    );
                }
                "--enabled" | "--disable-official-telemetry" => {
                    let raw = next_val(rest, &mut i, arg)?;
                    enabled = Some(parse_bool_flag(&raw, arg)?);
                }
                "--json" => {}
                "--help" | "-h" => {
                    println!(
                        "Usage: t3-hub telemetry <status|reconcile|set> [--home <dir>] [--plugin-dir <dir>] [--pid <pid>] [--enabled <true|false>] [--json]"
                    );
                    return Ok(None);
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        i += 1;
    }

    let home = home_dir.clone().unwrap_or_else(default_home_dir);
    let resolved_plugin_dir = resolve_plugin_dir(plugin_dir, home_dir.as_ref());
    let svc = TelemetryGuardService::new(
        TelemetryGuardConfig {
            plugin_dir: resolved_plugin_dir,
            profile_file: home.join(".zshrc"),
            policy_path: policy_path.unwrap_or_else(|| PathBuf::from(DEFAULT_POLICY_PATH)),
        },
        NativeProcessEnvInspector,
    );

    let result = match subcmd {
        "status" => Ok(svc.status(pid)),
        "reconcile" => svc.reconcile(pid),
        "set" => {
            let Some(val) = enabled else {
                return Err("telemetry set requires --enabled <true|false>".to_owned());
            };
            svc.update(val, pid)
        }
        _ => unreachable!("validated above"),
    };

    match result {
        Ok(status) => serde_json::to_value(status)
            .map(Some)
            .map_err(|e| format!("failed to serialize telemetry status: {e}")),
        Err(err) => Ok(Some(json!({
            "ok": false,
            "code": "TELEMETRY_GUARD_ERROR",
            "error": err.to_string(),
        }))),
    }
}

/// Runs `t3-hub guardian --mode=<plist-changed|upgrade-handoff|status|enable|disable> ...`.
pub fn run_guardian_cmd(args: &[String]) -> ExitCode {
    match execute_guardian(args) {
        Ok(Some(val)) => print_json_and_code(&val),
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("t3-hub guardian: {err}");
            ExitCode::from(2)
        }
    }
}

pub(crate) fn execute_guardian(args: &[String]) -> Result<Option<Value>, String> {
    let mut mode: Option<String> = None;
    let mut home_dir: Option<PathBuf> = None;
    let mut hub_dir: Option<PathBuf> = None;
    let mut plugin_dir: Option<PathBuf> = None;
    let mut userdata_dir: Option<PathBuf> = None;
    let mut app_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(v) = arg.strip_prefix("--mode=") {
            mode = Some(v.to_owned());
        } else if let Some(v) = arg.strip_prefix("--home=") {
            home_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--hub-dir=") {
            hub_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--plugin-dir=") {
            plugin_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--t3-userdata-dir=") {
            userdata_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--app-path=") {
            app_path = Some(PathBuf::from(v));
        } else if arg.starts_with("--prev-pid=") {
            // Accepted for compatibility with LaunchAgent handoff flags.
        } else {
            match arg {
                "--mode" => mode = Some(next_val(args, &mut i, "--mode")?),
                "--home" | "--home-dir" => {
                    home_dir = Some(PathBuf::from(next_val(args, &mut i, arg)?));
                }
                "--hub-dir" => hub_dir = Some(PathBuf::from(next_val(args, &mut i, "--hub-dir")?)),
                "--plugin-dir" => {
                    plugin_dir = Some(PathBuf::from(next_val(args, &mut i, "--plugin-dir")?));
                }
                "--t3-userdata-dir" => {
                    userdata_dir =
                        Some(PathBuf::from(next_val(args, &mut i, "--t3-userdata-dir")?));
                }
                "--app-path" => {
                    app_path = Some(PathBuf::from(next_val(args, &mut i, "--app-path")?));
                }
                "--prev-pid" => {
                    let _ = next_val(args, &mut i, "--prev-pid")?;
                }
                "--json" => {}
                "--help" | "-h" => {
                    println!(
                        "Usage: t3-hub guardian --mode=<plist-changed|upgrade-handoff|status|enable|disable> [--hub-dir <dir>] [--plugin-dir <dir>] [--home <dir>] [--json]"
                    );
                    return Ok(None);
                }
                pos @ ("status" | "enable" | "disable" | "plist-changed" | "upgrade-handoff")
                    if mode.is_none() =>
                {
                    mode = Some(pos.to_owned());
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        i += 1;
    }

    let mode = mode.ok_or_else(|| {
        "missing required --mode=<plist-changed|upgrade-handoff|status|enable|disable>".to_owned()
    })?;
    let home = home_dir.clone().unwrap_or_else(default_home_dir);
    let _hub_dir = hub_dir.unwrap_or_else(|| home.join(".t3").join("hub"));
    let resolved_plugin_dir = resolve_plugin_dir(plugin_dir, home_dir.as_ref());
    let resolved_userdata = resolve_userdata_dir(userdata_dir, &home);

    let mut cfg = GuardianConfig::with_home_dir(&home, current_uid());
    cfg.plugin_dir = resolved_plugin_dir;
    cfg.env_app_path = app_path.or_else(|| {
        env::var_os("T3_APP_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    let mgr = GuardianManager::new(cfg, SystemLaunchd);

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    match mode.as_str() {
        "status" => match mgr.get_status() {
            Ok(st) => serde_json::to_value(st)
                .map(Some)
                .map_err(|e| format!("failed to serialize guardian status: {e}")),
            Err(err) => Ok(Some(json!({
                "ok": false,
                "code": "GUARDIAN_ERROR",
                "error": err.to_string(),
            }))),
        },
        "enable" | "disable" => match mgr.set_enabled(mode == "enable") {
            Ok(st) => serde_json::to_value(st)
                .map(Some)
                .map_err(|e| format!("failed to serialize guardian status: {e}")),
            Err(err) => Ok(Some(json!({
                "ok": false,
                "code": "GUARDIAN_ERROR",
                "error": err.to_string(),
            }))),
        },
        "plist-changed" | "upgrade-handoff" => {
            match mgr.run_live_handoff(&mode, &resolved_userdata, now_ms) {
                Ok(report) => serde_json::to_value(report)
                    .map(Some)
                    .map_err(|e| format!("failed to serialize guardian handoff report: {e}")),
                Err(err) => Ok(Some(json!({
                    "ok": false,
                    "mode": mode,
                    "code": "GUARDIAN_HANDOFF_ERROR",
                    "error": err.to_string(),
                }))),
            }
        }
        other => Err(format!(
            "invalid --mode={other} (expected plist-changed|upgrade-handoff|status|enable|disable)"
        )),
    }
}

fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: `getuid()` has no preconditions and always succeeds.
        unsafe { libc::getuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_core::{T3Error, T3Result};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3-cli-sys-{label}-{}-{n}", std::process::id()));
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
    fn cli_telemetry_and_guardian_handoff_work_end_to_end() -> T3Result<()> {
        let dir = TempDir::new("sys")?;
        let home = dir.0.to_string_lossy().into_owned();
        let plugin = dir.0.join(".t3").join("hud-plugin");

        let tel_on = execute_telemetry(&s(&[
            "set",
            "--home",
            &home,
            "--plugin-dir",
            &plugin.to_string_lossy(),
            "--enabled",
            "true",
            "--json",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing telemetry set".to_owned()))?;
        assert_eq!(tel_on["ok"], true);
        assert_eq!(tel_on["profile"], "managed");
        assert!(
            fs::read_to_string(dir.0.join(".zshrc"))?.contains("T3CODE_TELEMETRY_ENABLED=false")
        );

        let tel_rec = execute_telemetry(&s(&[
            "reconcile",
            "--home",
            &home,
            "--plugin-dir",
            &plugin.to_string_lossy(),
            "--json",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing telemetry reconcile".to_owned()))?;
        assert_eq!(tel_rec["ok"], true);
        assert_eq!(tel_rec["profile"], "managed");

        let tel_off = execute_telemetry(&s(&[
            "set",
            "--home",
            &home,
            "--plugin-dir",
            &plugin.to_string_lossy(),
            "--enabled",
            "false",
            "--json",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing telemetry off".to_owned()))?;
        assert_eq!(tel_off["profile"], "unconfigured");

        let nonexistent_app = dir.0.join("NoSuchT3.app");
        for mode in ["plist-changed", "upgrade-handoff"] {
            let out = execute_guardian(&s(&[
                &format!("--mode={mode}"),
                "--home",
                &home,
                "--plugin-dir",
                &plugin.to_string_lossy(),
                "--app-path",
                &nonexistent_app.to_string_lossy(),
                "--json",
            ]))
            .map_err(T3Error::Protocol)?
            .ok_or_else(|| T3Error::Protocol("missing guardian output".to_owned()))?;
            assert_eq!(out["ok"], true);
            assert_eq!(out["mode"], mode);
            assert_eq!(out["action"], "not_running");
            assert_eq!(out["decision"], "not_running");
        }
        Ok(())
    }
}
