//! CLI subcommand `t3-hub sync` bridging [`t3_control::sync::run_sync`].

use crate::adapter::default_hub_dir;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use t3_control::sync::{SyncOptions, SyncReport, run_sync};

#[derive(Debug, PartialEq, Eq)]
enum SyncCliArgs {
    Help,
    Run { opts: SyncOptions, json: bool },
}

fn next_non_empty_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    let Some(val) = args.get(*idx) else {
        return Err(format!("missing value for {flag}"));
    };
    if val.trim().is_empty() {
        return Err(format!("empty value for {flag}"));
    }
    if val.starts_with("--") || val == "-h" {
        return Err(format!(
            "missing value for {flag}: got flag \"{val}\" instead of value"
        ));
    }
    Ok(val.clone())
}

fn split_flag_value<'a>(arg: &'a str, prefix: &str) -> Option<Result<&'a str, String>> {
    let val = arg.strip_prefix(prefix)?;
    if val.trim().is_empty() {
        let flag = prefix.trim_end_matches('=');
        return Some(Err(format!("empty value for {flag}")));
    }
    Some(Ok(val))
}

fn parse_sync_args(args: &[String]) -> Result<SyncCliArgs, String> {
    let mut check_only = false;
    let mut adopt_custom = false;
    let mut force = false;
    let mut json = false;
    let mut home_dir: Option<PathBuf> = None;
    let mut hub_dir: Option<PathBuf> = None;
    let mut t3_userdata_dir: Option<PathBuf> = None;
    let mut project_root: Option<PathBuf> = None;
    let mut extra_skills: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(res) = split_flag_value(arg, "--home=") {
            home_dir = Some(PathBuf::from(res?));
        } else if let Some(res) = split_flag_value(arg, "--hub-dir=") {
            hub_dir = Some(PathBuf::from(res?));
        } else if let Some(res) = split_flag_value(arg, "--t3-userdata-dir=") {
            t3_userdata_dir = Some(PathBuf::from(res?));
        } else if let Some(res) = split_flag_value(arg, "--project-root=") {
            project_root = Some(PathBuf::from(res?));
        } else if let Some(res) = split_flag_value(arg, "--extra-skill=") {
            extra_skills.push(PathBuf::from(res?));
        } else {
            match arg {
                "--check" => check_only = true,
                "--adopt-custom" => adopt_custom = true,
                "--force" => force = true,
                "--json" => json = true,
                "--home" => {
                    home_dir = Some(PathBuf::from(next_non_empty_arg(args, &mut i, "--home")?));
                }
                "--hub-dir" => {
                    hub_dir = Some(PathBuf::from(next_non_empty_arg(
                        args,
                        &mut i,
                        "--hub-dir",
                    )?));
                }
                "--t3-userdata-dir" => {
                    t3_userdata_dir = Some(PathBuf::from(next_non_empty_arg(
                        args,
                        &mut i,
                        "--t3-userdata-dir",
                    )?));
                }
                "--project-root" => {
                    project_root = Some(PathBuf::from(next_non_empty_arg(
                        args,
                        &mut i,
                        "--project-root",
                    )?));
                }
                "--extra-skill" => {
                    extra_skills.push(PathBuf::from(next_non_empty_arg(
                        args,
                        &mut i,
                        "--extra-skill",
                    )?));
                }
                "--help" | "-h" => return Ok(SyncCliArgs::Help),
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        i += 1;
    }

    if adopt_custom && force {
        return Err("--adopt-custom and --force are mutually exclusive".to_owned());
    }

    let explicit_home = home_dir.is_some();
    let resolved_home = match home_dir {
        Some(dir) => dir,
        None => env::var("HOME")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| {
                "unable to determine home directory; pass --home <dir> or set HOME".to_owned()
            })?,
    };

    let resolved_hub = match hub_dir {
        Some(dir) => dir,
        None if explicit_home => resolved_home.join(".t3").join("hub"),
        None => default_hub_dir(),
    };

    let mut opts = SyncOptions::new(resolved_home, resolved_hub)
        .with_check_only(check_only)
        .with_adopt_custom(adopt_custom)
        .with_force(force);
    if let Some(dir) = t3_userdata_dir {
        opts = opts.with_t3_userdata_dir(dir);
    }
    if let Some(root) = project_root {
        opts = opts.with_project_root(root);
    }
    if !extra_skills.is_empty() {
        opts = opts.with_extra_skill_paths(extra_skills);
    }

    Ok(SyncCliArgs::Run { opts, json })
}

fn print_sync_help() {
    println!(
        "Usage: t3-hub sync [--check] [--adopt-custom | --force] [--json] [--home <dir>] [--hub-dir <dir>] [--t3-userdata-dir <dir>] [--project-root <dir>] [--extra-skill <path>]"
    );
    println!();
    println!("Options:");
    println!("  --check                 Read-only drift detection (exit 1 if drifted, 0 if clean)");
    println!(
        "  --adopt-custom          Save consistent manual edits to missing *.custom.md templates"
    );
    println!("  --force                 Overwrite manual edits to managed blocks");
    println!("  --json                  Output pretty-printed JSON SyncReport");
    println!("  --home <dir>            Override user home directory");
    println!("  --hub-dir <dir>         Override T3 Hub directory (default: <home>/.t3/hub)");
    println!("  --t3-userdata-dir <dir> Override T3 Code userdata directory");
    println!("  --project-root <dir>    Sync optional project subagents and <project>/AGENTS.md");
    println!("  --extra-skill <path>    Additional routing SKILL.md target path (repeatable)");
    println!("  -h, --help              Show this help text");
}

fn print_sync_summary(report: &SyncReport) {
    if report.check_only {
        if report.drifted {
            println!(
                "t3-hub sync --check: drifted (drifted={}, unchanged={}, skipped={})",
                report.drifted_count, report.unchanged_count, report.skipped_unmanaged_count
            );
            for target in report.targets.iter().filter(|t| t.drifted) {
                let reason = target.detail.as_deref().unwrap_or("drifted");
                println!("  [drifted:{reason}] {}", target.path.display());
            }
        } else {
            println!(
                "t3-hub sync --check: ok (unchanged={}, skipped={})",
                report.unchanged_count, report.skipped_unmanaged_count
            );
        }
    } else {
        println!(
            "t3-hub sync: ok (created={}, updated={}, removed={}, unchanged={}, skipped={})",
            report.created_count,
            report.updated_count,
            report.removed_count,
            report.unchanged_count,
            report.skipped_unmanaged_count
        );
    }
}

/// Entrypoint for `t3-hub sync`.
pub fn run_sync_cmd(args: &[String]) -> ExitCode {
    let parsed = match parse_sync_args(args) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("t3-hub sync: {err}");
            return ExitCode::from(2);
        }
    };

    let (opts, json) = match parsed {
        SyncCliArgs::Help => {
            print_sync_help();
            return ExitCode::SUCCESS;
        }
        SyncCliArgs::Run { opts, json } => (opts, json),
    };

    match run_sync(&opts) {
        Ok(report) => {
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(text) => println!("{text}"),
                    Err(err) => {
                        eprintln!("t3-hub sync: failed to serialize report: {err}");
                        return ExitCode::from(1);
                    }
                }
            } else {
                print_sync_summary(&report);
            }

            if report.check_only && report.drifted {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(err) => {
            if json {
                let message = err.to_string();
                let error = serde_json::from_str::<serde_json::Value>(&message)
                    .unwrap_or_else(|_| serde_json::json!({"ok": false, "error": message}));
                println!("{error}");
            } else {
                eprintln!("t3-hub sync: {err}");
            }
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn parse_sync_resolution_flags() -> Result<(), Box<dyn std::error::Error>> {
        for (flag, adopt, force) in [("--adopt-custom", true, false), ("--force", false, true)] {
            let SyncCliArgs::Run { opts, .. } =
                parse_sync_args(&s(&["--home", "/tmp/fake-home", flag]))?
            else {
                return Err("expected Run variant".into());
            };
            assert_eq!((opts.adopt_custom, opts.force), (adopt, force));
        }
        assert!(parse_sync_args(&s(&["--adopt-custom", "--force"])).is_err());
        Ok(())
    }

    #[test]
    fn parse_sync_args_handles_all_flags_and_rejects_invalid()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse_sync_args(&s(&["--help"])), Ok(SyncCliArgs::Help));
        assert_eq!(parse_sync_args(&s(&["-h"])), Ok(SyncCliArgs::Help));

        let parsed = parse_sync_args(&s(&[
            "--check",
            "--json",
            "--home",
            "/tmp/fake-home",
            "--t3-userdata-dir=/tmp/fake-ud",
            "--project-root",
            "/tmp/fake-proj",
            "--extra-skill",
            "/tmp/skill-a/SKILL.md",
            "--extra-skill=/tmp/skill-b/SKILL.md",
        ]))
        .map_err(std::io::Error::other)?;

        let SyncCliArgs::Run { opts, json } = parsed else {
            return Err("expected Run variant".into());
        };
        assert!(json);
        assert!(opts.check_only);
        assert_eq!(opts.home_dir, PathBuf::from("/tmp/fake-home"));
        assert_eq!(opts.hub_dir, PathBuf::from("/tmp/fake-home/.t3/hub"));
        assert_eq!(opts.t3_userdata_dir, Some(PathBuf::from("/tmp/fake-ud")));
        assert_eq!(opts.project_root, Some(PathBuf::from("/tmp/fake-proj")));
        assert_eq!(
            opts.extra_skill_paths,
            vec![
                PathBuf::from("/tmp/skill-a/SKILL.md"),
                PathBuf::from("/tmp/skill-b/SKILL.md"),
            ]
        );

        assert!(parse_sync_args(&s(&["--unknown"])).is_err());
        assert!(parse_sync_args(&s(&["--home"])).is_err());
        assert!(parse_sync_args(&s(&["--home", "--check"])).is_err());
        assert!(parse_sync_args(&s(&["--project-root", "--json"])).is_err());
        assert!(parse_sync_args(&s(&["--hub-dir="])).is_err());
        assert!(parse_sync_args(&s(&["--extra-skill", "   "])).is_err());
        Ok(())
    }
}
