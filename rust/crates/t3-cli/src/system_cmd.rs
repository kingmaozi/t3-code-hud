//! System control-plane CLI subcommands:
//! - `t3-hub telemetry <status|reconcile|set> [--home <dir>] [--plugin-dir <dir>] [--pid <pid>] [--enabled <true|false>] [--json]`
//! - `t3-hub guardian [--mode=<auto-follow|plist-changed|upgrade-handoff|status|enable|disable>] [--deadline-ms <ms>] [--hub-dir <dir>] [--plugin-dir <dir>] [--home <dir>] [--json]`
//! - `t3-hub maintenance prune [--t3-dir <dir>] [--keep <n>] [--max-age-days <d>] [--dry-run] [--json]`

use crate::ops_cmd::{
    default_home_dir, next_val, parse_bool_flag, print_json_and_code, resolve_plugin_dir,
};
use serde_json::{Value, json};
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};
use t3_control::{
    DEFAULT_POLICY_PATH, GuardianConfig, GuardianManager, NativeProcessEnvInspector,
    RetentionPolicy, SystemLaunchd, TelemetryGuardConfig, TelemetryGuardService,
    run_retention_prune,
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

/// Runs `t3-hub guardian --mode=<auto-follow|plist-changed|upgrade-handoff|status|enable|disable> ...`.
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
    let mut prev_pid = None;
    let mut deadline_ms = None;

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
        } else if let Some(v) = arg.strip_prefix("--prev-pid=") {
            prev_pid = Some(parse_prev_pid(v)?);
        } else if let Some(v) = arg.strip_prefix("--deadline-ms=") {
            deadline_ms = Some(parse_deadline_ms(v)?);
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
                    prev_pid = Some(parse_prev_pid(&next_val(args, &mut i, "--prev-pid")?)?);
                }
                "--deadline-ms" => {
                    deadline_ms = Some(parse_deadline_ms(&next_val(args, &mut i, arg)?)?);
                }
                "--json" => {}
                "--help" | "-h" => {
                    println!(
                        "Usage: t3-hub guardian --mode=<auto-follow|plist-changed|upgrade-handoff|status|enable|disable> [--prev-pid <pid>] [--deadline-ms <ms>] [--app-path <app>] [--t3-userdata-dir <dir>] [--hub-dir <dir>] [--plugin-dir <dir>] [--home <dir>] [--json]"
                    );
                    return Ok(None);
                }
                pos @ ("status" | "enable" | "disable" | "auto-follow" | "plist-changed"
                | "upgrade-handoff")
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
        "missing required --mode=<auto-follow|plist-changed|upgrade-handoff|status|enable|disable>".to_owned()
    })?;
    let home = home_dir.clone().unwrap_or_else(default_home_dir);
    let _hub_dir = hub_dir.unwrap_or_else(|| home.join(".t3").join("hub"));
    let resolved_plugin_dir = resolve_plugin_dir(plugin_dir, home_dir.as_ref());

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
        "auto-follow" | "plist-changed" | "upgrade-handoff" => {
            match mgr.run_polling_handoff_with_deadline(
                &mode,
                userdata_dir.as_deref(),
                prev_pid,
                now_ms,
                deadline_ms,
            ) {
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
            "invalid --mode={other} (expected auto-follow|plist-changed|upgrade-handoff|status|enable|disable)"
        )),
    }
}

fn parse_deadline_ms(raw: &str) -> Result<u64, String> {
    raw.parse::<u64>()
        .map_err(|_| "expected a non-negative integer for --deadline-ms (u64)".to_owned())
}

fn parse_prev_pid(raw: &str) -> Result<i32, String> {
    raw.parse::<i32>()
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| "expected a positive --prev-pid".to_owned())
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

fn next_strict_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    let Some(val) = args.get(*idx) else {
        return Err(format!("missing value for {flag}"));
    };
    if val.trim().is_empty() {
        return Err(format!("empty value for {flag}"));
    }
    if val.starts_with('-') {
        return Err(format!(
            "missing value for {flag}: got option-like token \"{val}\" instead of value (use ./{val} or {flag}={val})"
        ));
    }
    Ok(val.clone())
}

fn non_empty_inline(raw: &str, flag: &str) -> Result<String, String> {
    if raw.trim().is_empty() {
        return Err(format!("empty value for {flag}"));
    }
    if raw.starts_with("--") || raw == "-h" {
        return Err(format!(
            "invalid value for {flag}: got flag \"{raw}\" instead of value"
        ));
    }
    Ok(raw.to_owned())
}

fn parse_max_age_days(raw: &str) -> Result<u64, String> {
    let days = raw
        .parse::<u64>()
        .map_err(|_| format!("invalid --max-age-days: {raw}"))?;
    days.checked_mul(86_400)
        .ok_or_else(|| format!("--max-age-days overflow: {raw}"))?;
    Ok(days)
}

fn format_maintenance_summary(val: &Value) -> String {
    let dry_run = val
        .pointer("/policy/dryRun")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let scanned = val.get("totalScanned").and_then(Value::as_u64).unwrap_or(0);
    let kept = val.get("totalKept").and_then(Value::as_u64).unwrap_or(0);
    let symlinks = val
        .get("totalSkippedSymlinks")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if dry_run {
        let would_prune = val
            .get("totalWouldPrune")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let would_free_bytes = val
            .get("totalWouldFreeBytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        format!(
            "t3-hub maintenance prune (dry-run): scanned={scanned} kept={kept} would_prune={would_prune} would_free_bytes={would_free_bytes} skipped_symlinks={symlinks}"
        )
    } else {
        let pruned = val.get("totalPruned").and_then(Value::as_u64).unwrap_or(0);
        let freed_bytes = val
            .get("totalFreedBytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        format!(
            "t3-hub maintenance prune (prune): scanned={scanned} kept={kept} pruned={pruned} freed_bytes={freed_bytes} skipped_symlinks={symlinks}"
        )
    }
}

/// Runs `t3-hub maintenance prune [--t3-dir <dir>] [--keep <n>] [--max-age-days <d>] [--dry-run] [--json]`.
pub fn run_maintenance_cmd(args: &[String]) -> ExitCode {
    match execute_maintenance(args) {
        Ok(Some((val, true))) => print_json_and_code(&val),
        Ok(Some((val, false))) => {
            if val.get("ok").and_then(Value::as_bool) == Some(false) {
                let msg = val
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("maintenance prune failed");
                eprintln!("t3-hub maintenance prune: {msg}");
                return ExitCode::from(1);
            }
            println!("{}", format_maintenance_summary(&val));
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("t3-hub maintenance: {err}");
            ExitCode::from(2)
        }
    }
}

pub(crate) fn execute_maintenance(args: &[String]) -> Result<Option<(Value, bool)>, String> {
    let Some(subcmd) = args.first().map(String::as_str) else {
        return Err("missing subcommand (expected prune)".to_owned());
    };
    if matches!(subcmd, "--help" | "-h") {
        println!(
            "Usage: t3-hub maintenance prune [--t3-dir <dir>] [--keep <n>] [--max-age-days <d>] [--dry-run] [--json]"
        );
        return Ok(None);
    }
    if subcmd != "prune" {
        return Err(format!("unknown subcommand: {subcmd} (expected prune)"));
    }

    let rest = &args[1..];
    let mut t3_dir: Option<PathBuf> = None;
    let mut policy = RetentionPolicy::default();
    let mut json_output = false;

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if let Some(v) = arg.strip_prefix("--t3-dir=") {
            t3_dir = Some(PathBuf::from(non_empty_inline(v, "--t3-dir")?));
        } else if let Some(v) = arg.strip_prefix("--keep=") {
            let raw = non_empty_inline(v, "--keep")?;
            policy.keep_recent = raw
                .parse::<usize>()
                .map_err(|_| format!("invalid --keep: {raw}"))?;
        } else if let Some(v) = arg.strip_prefix("--max-age-days=") {
            let raw = non_empty_inline(v, "--max-age-days")?;
            policy.max_age_days = parse_max_age_days(&raw)?;
        } else {
            match arg {
                "--t3-dir" => {
                    t3_dir = Some(PathBuf::from(next_strict_val(rest, &mut i, "--t3-dir")?));
                }
                "--keep" => {
                    let raw = next_strict_val(rest, &mut i, "--keep")?;
                    policy.keep_recent = raw
                        .parse::<usize>()
                        .map_err(|_| format!("invalid --keep: {raw}"))?;
                }
                "--max-age-days" => {
                    let raw = next_strict_val(rest, &mut i, "--max-age-days")?;
                    policy.max_age_days = parse_max_age_days(&raw)?;
                }
                "--dry-run" => {
                    policy.dry_run = true;
                }
                "--json" => {
                    json_output = true;
                }
                "--help" | "-h" => {
                    println!(
                        "Usage: t3-hub maintenance prune [--t3-dir <dir>] [--keep <n>] [--max-age-days <d>] [--dry-run] [--json]"
                    );
                    return Ok(None);
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        i += 1;
    }

    let resolved_t3_dir = t3_dir.unwrap_or_else(|| default_home_dir().join(".t3"));
    match run_retention_prune(&resolved_t3_dir, &policy, None) {
        Ok(report) => serde_json::to_value(report)
            .map(|val| Some((val, json_output)))
            .map_err(|e| format!("failed to serialize retention report: {e}")),
        Err(err) => Ok(Some((
            json!({
                "ok": false,
                "code": "RETENTION_PRUNE_ERROR",
                "error": err.to_string(),
            }),
            json_output,
        ))),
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
        for mode in ["auto-follow", "plist-changed", "upgrade-handoff"] {
            let out = execute_guardian(&s(&[
                &format!("--mode={mode}"),
                "--deadline-ms=0",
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

    #[test]
    fn guardian_prev_pid_accepts_both_forms_and_rejects_invalid_pids() -> T3Result<()> {
        let dir = TempDir::new("prev-pid")?;
        for flags in [vec!["--prev-pid=42"], vec!["--prev-pid", "42"]] {
            let mut args = s(&[
                "upgrade-handoff",
                "--deadline-ms=0",
                "--home",
                &dir.0.to_string_lossy(),
                "--app-path",
                &dir.0.join("missing.app").to_string_lossy(),
            ]);
            args.extend(s(&flags));
            let report = execute_guardian(&args).map_err(T3Error::Protocol)?;
            assert!(report.is_some_and(|v| v["action"] == "not_running"));
        }
        for flag in [
            "--prev-pid=0",
            "--prev-pid=-1",
            "--prev-pid=invalid",
            "--prev-pid=2147483648",
        ] {
            assert!(execute_guardian(&s(&["upgrade-handoff", flag])).is_err());
        }
        Ok(())
    }

    #[test]
    fn guardian_deadline_accepts_both_forms_and_rejects_invalid_values() -> T3Result<()> {
        let dir = TempDir::new("deadline-ms")?;
        for flags in [vec!["--deadline-ms=0"], vec!["--deadline-ms", "1"]] {
            let mut args = s(&[
                "plist-changed",
                "--home",
                &dir.0.to_string_lossy(),
                "--app-path",
                &dir.0.join("missing.app").to_string_lossy(),
            ]);
            args.extend(s(&flags));
            let report = execute_guardian(&args).map_err(T3Error::Protocol)?;
            assert!(report.is_some_and(|v| v["action"] == "not_running"));
        }
        assert_eq!(parse_deadline_ms("18446744073709551615"), Ok(u64::MAX));
        for flags in [
            vec!["--deadline-ms"],
            vec!["--deadline-ms="],
            vec!["--deadline-ms", "-1"],
            vec!["--deadline-ms=no"],
            vec!["--deadline-ms=1.5"],
            vec!["--deadline-ms=18446744073709551616"],
        ] {
            let mut args = s(&["plist-changed"]);
            args.extend(s(&flags));
            assert!(execute_guardian(&args).is_err_and(|err| err.contains("--deadline-ms")));
        }
        Ok(())
    }

    #[test]
    fn cli_maintenance_prune_validates_args_and_runs_isolated_dry_run() -> T3Result<()> {
        // Missing subcommand, unknown subcommand, swallowed/short flags, overflow, bad ints -> Err.
        assert!(execute_maintenance(&s(&[])).is_err());
        assert!(execute_maintenance(&s(&["nope"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--t3-dir"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--t3-dir", "--dry-run"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--t3-dir", "-x"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--keep", "--json"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--keep", "abc"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--max-age-days", "-1"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--max-age-days", "213503982334602"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--max-age-days=213503982334602"])).is_err());
        assert!(execute_maintenance(&s(&["prune", "--unknown"])).is_err());

        let dir = TempDir::new("maint")?;
        let t3_dir = dir.0.join(".t3");
        fs::create_dir_all(t3_dir.join("hub").join("backups"))?;
        fs::write(t3_dir.join("hub").join("backups").join("a.bak"), b"ok")?;

        let (val, is_json) = execute_maintenance(&s(&[
            "prune",
            "--t3-dir",
            &t3_dir.to_string_lossy(),
            "--keep",
            "5",
            "--max-age-days",
            "7",
            "--dry-run",
            "--json",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing maintenance report".to_owned()))?;
        assert!(is_json);
        assert_eq!(val["ok"], true);
        assert_eq!(val["policy"]["keepRecent"], 5);
        assert_eq!(val["policy"]["maxAgeDays"], 7);
        assert_eq!(val["policy"]["dryRun"], true);
        assert_eq!(val["totalScanned"], 1);
        assert_eq!(val["totalKept"], 1);
        assert_eq!(val["totalWouldPrune"], 0);
        assert_eq!(val["totalPruned"], 0);
        assert_eq!(val["totalWouldFreeBytes"], 0);
        assert_eq!(val["totalFreedBytes"], 0);
        let dry_summary = format_maintenance_summary(&val);
        assert!(dry_summary.contains("would_prune=0"));
        assert!(dry_summary.contains("would_free_bytes=0"));

        let (real_val, _) = execute_maintenance(&s(&[
            "prune",
            "--t3-dir",
            &t3_dir.to_string_lossy(),
            "--keep",
            "5",
            "--max-age-days",
            "7",
        ]))
        .map_err(T3Error::Protocol)?
        .ok_or_else(|| T3Error::Protocol("missing real maintenance report".to_owned()))?;
        let real_summary = format_maintenance_summary(&real_val);
        assert!(real_summary.contains("pruned=0"));
        assert!(real_summary.contains("freed_bytes=0"));
        Ok(())
    }
}
