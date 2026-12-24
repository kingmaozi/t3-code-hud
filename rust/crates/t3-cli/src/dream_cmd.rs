//! CLI subcommands for Single-Source Dreaming (`t3-hub dream`) and
//! High-Risk Skipped-Bug / Release-Blocker Lifecycle (`t3-hub defect`).

use crate::adapter::default_vault_dir;
use serde_json::{Value, json};
use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use t3_core::VerifiedProjectIdentity;
use t3_memory::{DreamRunOptions, MemoryVault};
use t3_protocol::memory::{ConflictStatus, DefectSeverity, DefectState};

fn next_val(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    if *i + 1 >= args.len() {
        return Err(format!("missing value for {flag}"));
    }
    let val = &args[*i + 1];
    if val.starts_with("--") {
        return Err(format!("missing value for {flag} (got flag {val})"));
    }
    *i += 1;
    Ok(val.clone())
}

fn print_json(value: &Value) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("t3-hub: failed to serialize json: {e}");
            ExitCode::from(1)
        }
    }
}

fn resolve_identity(project_root: Option<&Path>) -> Result<VerifiedProjectIdentity, String> {
    let target = match project_root {
        Some(p) => p.to_path_buf(),
        None => env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?,
    };
    VerifiedProjectIdentity::bind(&target).map_err(|e| format!("project bind failed: {e}"))
}

fn print_dream_help() {
    println!(
        "\
t3-hub dream — Single-source Vault A Dreaming & Boss Conflict Queue

Usage:
  t3-hub dream status [--project-root <dir>] [--vault-dir <dir>] [--json]
  t3-hub dream toggle (--on | --off) [--cooldown-secs <N>] [--project-root <dir>] [--vault-dir <dir>] [--json]
  t3-hub dream run [--force] [--project-root <dir>] [--vault-dir <dir>] [--json]
  t3-hub dream conflicts [--all] [--project-root <dir>] [--vault-dir <dir>] [--json]
  t3-hub dream resolve --id <conflict_id> --action keep-old|accept-new|merge|dismiss [--content <text>] [--project-root <dir>] [--vault-dir <dir>] [--json]"
    );
}

fn print_defect_help() {
    println!(
        "\
t3-hub defect — High-risk skipped-bug & release-blocker lifecycle

Usage:
  t3-hub defect list [--project-root <dir>] [--vault-dir <dir>] [--json]
  t3-hub defect mark --id <mem_id> --state open|deferred|fixed|wontfix [--severity critical|high|medium|low] [--blocker|--no-blocker] [--evidence <ref>] [--project-root <dir>] [--vault-dir <dir>] [--json]"
    );
}

/// Entrypoint for `t3-hub dream <status|toggle|run|conflicts|resolve>`.
pub fn run_dream_cmd(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        print_dream_help();
        return ExitCode::from(2);
    };
    if matches!(sub, "--help" | "-h" | "help") {
        print_dream_help();
        return ExitCode::SUCCESS;
    }

    let mut project_root: Option<PathBuf> = None;
    let mut vault_dir: Option<PathBuf> = None;
    let mut json_out = false;
    let mut toggle_on = false;
    let mut toggle_off = false;
    let mut cooldown_secs: Option<u64> = None;
    let mut force = false;
    let mut show_all = false;
    let mut conflict_id: Option<String> = None;
    let mut action: Option<String> = None;
    let mut merged_content: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--project-root" | "--project" => match next_val(args, &mut i, "--project-root") {
                Ok(v) => project_root = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub dream: {e}");
                    return ExitCode::from(2);
                }
            },
            "--vault-dir" | "--vault" => match next_val(args, &mut i, "--vault-dir") {
                Ok(v) => vault_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub dream: {e}");
                    return ExitCode::from(2);
                }
            },
            "--on" => toggle_on = true,
            "--off" => toggle_off = true,
            "--cooldown-secs" => match next_val(args, &mut i, "--cooldown-secs").and_then(|v| {
                v.parse::<u64>()
                    .map_err(|e| format!("invalid --cooldown-secs: {e}"))
            }) {
                Ok(n) => cooldown_secs = Some(n),
                Err(e) => {
                    eprintln!("t3-hub dream: {e}");
                    return ExitCode::from(2);
                }
            },
            "--force" => force = true,
            "--all" => show_all = true,
            "--id" => match next_val(args, &mut i, "--id") {
                Ok(v) => conflict_id = Some(v),
                Err(e) => {
                    eprintln!("t3-hub dream: {e}");
                    return ExitCode::from(2);
                }
            },
            "--action" => match next_val(args, &mut i, "--action") {
                Ok(v) => action = Some(v),
                Err(e) => {
                    eprintln!("t3-hub dream: {e}");
                    return ExitCode::from(2);
                }
            },
            "--content" => match next_val(args, &mut i, "--content") {
                Ok(v) => merged_content = Some(v),
                Err(e) => {
                    eprintln!("t3-hub dream: {e}");
                    return ExitCode::from(2);
                }
            },
            "--json" => json_out = true,
            "--help" | "-h" => {
                print_dream_help();
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("t3-hub dream: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let identity = match resolve_identity(project_root.as_deref()) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("t3-hub dream: {e}");
            return ExitCode::from(1);
        }
    };
    let resolved_vault = vault_dir.unwrap_or_else(default_vault_dir);

    match sub {
        "status" => {
            let vault = match MemoryVault::open_readonly_offline(&resolved_vault) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("t3-hub dream status: {e}");
                    return ExitCode::from(1);
                }
            };
            match vault.dream_status_with_identity(&identity) {
                Ok(st) => {
                    if json_out {
                        print_json(&json!({"ok": true, "state": st}))
                    } else {
                        println!(
                            "Dream state [{}]: autoEnabled={}, cooldown={}s, recordGen={}/{}, openConflicts={}",
                            st.scope_key,
                            st.auto_enabled,
                            st.cooldown_secs,
                            st.last_record_gen,
                            st.current_record_gen,
                            st.open_conflict_count
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub dream status: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "toggle" => {
            if toggle_on && toggle_off {
                eprintln!("t3-hub dream toggle: cannot pass both --on and --off");
                return ExitCode::from(2);
            }
            let enabled = if toggle_on {
                Some(true)
            } else if toggle_off {
                Some(false)
            } else {
                None
            };
            if enabled.is_none() && cooldown_secs.is_none() {
                eprintln!("t3-hub dream toggle: pass --on, --off, or --cooldown-secs <N>");
                return ExitCode::from(2);
            }
            let vault = match MemoryVault::open_offline(&resolved_vault) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("t3-hub dream toggle: {e}");
                    return ExitCode::from(1);
                }
            };
            match vault.set_dream_config_with_identity(&identity, enabled, cooldown_secs) {
                Ok(st) => {
                    if json_out {
                        print_json(&json!({"ok": true, "state": st}))
                    } else {
                        println!(
                            "Updated dream config [{}]: autoEnabled={}, cooldown={}s",
                            st.scope_key, st.auto_enabled, st.cooldown_secs
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub dream toggle: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "run" => {
            let vault = match MemoryVault::open_offline(&resolved_vault) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("t3-hub dream run: {e}");
                    return ExitCode::from(1);
                }
            };
            match vault.run_dream_pass_a_with_identity(
                &identity,
                DreamRunOptions {
                    force,
                    now_ms: None,
                    extra_source_hash: None,
                },
            ) {
                Ok(res) => {
                    if json_out {
                        match serde_json::to_value(&res) {
                            Ok(v) => print_json(&v),
                            Err(e) => {
                                eprintln!("t3-hub dream run: {e}");
                                ExitCode::from(1)
                            }
                        }
                    } else if res.ran {
                        println!(
                            "Dream Pass A completed: mergedExactDuplicates={}, conflictsQueued={}, openConflicts={}",
                            res.merged_exact_duplicates, res.conflicts_queued, res.open_conflicts
                        );
                        ExitCode::SUCCESS
                    } else {
                        println!(
                            "Dream Pass A skipped: reason={}{}",
                            res.skipped_reason.as_deref().unwrap_or("unknown"),
                            res.next_eligible_in_secs
                                .map_or_else(String::new, |s| format!(" (next in {s}s)"))
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub dream run: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "conflicts" => {
            let vault = match MemoryVault::open_readonly_offline(&resolved_vault) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("t3-hub dream conflicts: {e}");
                    return ExitCode::from(1);
                }
            };
            match vault.list_conflicts_with_identity(&identity, !show_all) {
                Ok(items) => {
                    if json_out {
                        print_json(&json!({"ok": true, "conflicts": items}))
                    } else if items.is_empty() {
                        println!("No conflicts queued.");
                        ExitCode::SUCCESS
                    } else {
                        for c in &items {
                            println!(
                                "[{}] {} ({}): old={} vs new={} — {}",
                                c.status.as_str(),
                                c.id,
                                c.conflict_reason,
                                c.existing_record_id,
                                c.proposed_record_id,
                                c.summary
                            );
                        }
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub dream conflicts: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "resolve" => {
            let Some(cid) = conflict_id else {
                eprintln!("t3-hub dream resolve: --id <conflict_id> is required");
                return ExitCode::from(2);
            };
            let Some(act) = action else {
                eprintln!(
                    "t3-hub dream resolve: --action keep-old|accept-new|merge|dismiss is required"
                );
                return ExitCode::from(2);
            };
            let resolution = match act.as_str() {
                "keep-old" | "keep_old" => ConflictStatus::ResolvedKeepOld,
                "accept-new" | "accept_new" => ConflictStatus::ResolvedAcceptNew,
                "merge" | "merged" => ConflictStatus::ResolvedMerged,
                "dismiss" => ConflictStatus::Dismissed,
                other => {
                    eprintln!("t3-hub dream resolve: unknown --action: {other}");
                    return ExitCode::from(2);
                }
            };
            let vault = match MemoryVault::open_offline(&resolved_vault) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("t3-hub dream resolve: {e}");
                    return ExitCode::from(1);
                }
            };
            match vault.resolve_conflict_with_identity(
                &identity,
                &cid,
                resolution,
                merged_content.as_deref(),
            ) {
                Ok(entry) => {
                    if json_out {
                        print_json(&json!({"ok": true, "conflict": entry}))
                    } else {
                        println!(
                            "Resolved conflict {} -> {}",
                            entry.id,
                            entry.status.as_str()
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub dream resolve: {e}");
                    ExitCode::from(1)
                }
            }
        }
        other => {
            eprintln!("t3-hub dream: unknown subcommand: {other}");
            ExitCode::from(2)
        }
    }
}

/// Entrypoint for `t3-hub defect <list|mark>`.
pub fn run_defect_cmd(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        print_defect_help();
        return ExitCode::from(2);
    };
    if matches!(sub, "--help" | "-h" | "help") {
        print_defect_help();
        return ExitCode::SUCCESS;
    }

    let mut project_root: Option<PathBuf> = None;
    let mut vault_dir: Option<PathBuf> = None;
    let mut json_out = false;
    let mut record_id: Option<String> = None;
    let mut state: Option<DefectState> = None;
    let mut severity: Option<DefectSeverity> = None;
    let mut release_blocker: Option<bool> = None;
    let mut evidence: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--project-root" | "--project" => match next_val(args, &mut i, "--project-root") {
                Ok(v) => project_root = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub defect: {e}");
                    return ExitCode::from(2);
                }
            },
            "--vault-dir" | "--vault" => match next_val(args, &mut i, "--vault-dir") {
                Ok(v) => vault_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("t3-hub defect: {e}");
                    return ExitCode::from(2);
                }
            },
            "--id" => match next_val(args, &mut i, "--id") {
                Ok(v) => record_id = Some(v),
                Err(e) => {
                    eprintln!("t3-hub defect: {e}");
                    return ExitCode::from(2);
                }
            },
            "--state" => match next_val(args, &mut i, "--state") {
                Ok(v) => {
                    state = match v.as_str() {
                        "open" => Some(DefectState::Open),
                        "deferred" => Some(DefectState::Deferred),
                        "fixed" => Some(DefectState::Fixed),
                        "wontfix" => Some(DefectState::Wontfix),
                        other => {
                            eprintln!("t3-hub defect: invalid --state: {other}");
                            return ExitCode::from(2);
                        }
                    };
                }
                Err(e) => {
                    eprintln!("t3-hub defect: {e}");
                    return ExitCode::from(2);
                }
            },
            "--severity" => match next_val(args, &mut i, "--severity") {
                Ok(v) => {
                    severity = match v.as_str() {
                        "critical" => Some(DefectSeverity::Critical),
                        "high" => Some(DefectSeverity::High),
                        "medium" => Some(DefectSeverity::Medium),
                        "low" => Some(DefectSeverity::Low),
                        other => {
                            eprintln!("t3-hub defect: invalid --severity: {other}");
                            return ExitCode::from(2);
                        }
                    };
                }
                Err(e) => {
                    eprintln!("t3-hub defect: {e}");
                    return ExitCode::from(2);
                }
            },
            "--blocker" => release_blocker = Some(true),
            "--no-blocker" => release_blocker = Some(false),
            "--evidence" => match next_val(args, &mut i, "--evidence") {
                Ok(v) => evidence = Some(v),
                Err(e) => {
                    eprintln!("t3-hub defect: {e}");
                    return ExitCode::from(2);
                }
            },
            "--json" => json_out = true,
            "--help" | "-h" => {
                print_defect_help();
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("t3-hub defect: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let identity = match resolve_identity(project_root.as_deref()) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("t3-hub defect: {e}");
            return ExitCode::from(1);
        }
    };
    let resolved_vault = vault_dir.unwrap_or_else(default_vault_dir);

    match sub {
        "list" => {
            let vault = match MemoryVault::open_readonly_offline(&resolved_vault) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("t3-hub defect list: {e}");
                    return ExitCode::from(1);
                }
            };
            match vault.list_release_blockers_with_identity(&identity) {
                Ok(items) => {
                    if json_out {
                        print_json(&json!({"ok": true, "releaseBlockers": items}))
                    } else if items.is_empty() {
                        println!("No open/deferred high-risk release blockers.");
                        ExitCode::SUCCESS
                    } else {
                        for b in &items {
                            println!(
                                "[{}/{}] {} (blocker={}): {}",
                                b.defect_state.as_str(),
                                b.severity.map_or("unset", |s| s.as_str()),
                                b.id,
                                b.release_blocker,
                                b.title
                            );
                        }
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub defect list: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "mark" => {
            let Some(id) = record_id else {
                eprintln!("t3-hub defect mark: --id <mem_id> is required");
                return ExitCode::from(2);
            };
            let Some(st) = state else {
                eprintln!("t3-hub defect mark: --state open|deferred|fixed|wontfix is required");
                return ExitCode::from(2);
            };
            let vault = match MemoryVault::open_offline(&resolved_vault) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("t3-hub defect mark: {e}");
                    return ExitCode::from(1);
                }
            };
            match vault.update_defect_state_with_identity(
                &identity,
                &id,
                st,
                severity,
                release_blocker,
                evidence.as_deref(),
            ) {
                Ok(rec) => {
                    if json_out {
                        print_json(&json!({"ok": true, "item": rec}))
                    } else {
                        println!(
                            "Updated defect {} -> state={} blocker={:?}",
                            rec.id,
                            st.as_str(),
                            rec.spec.release_blocker
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => {
                    eprintln!("t3-hub defect mark: {e}");
                    ExitCode::from(1)
                }
            }
        }
        other => {
            eprintln!("t3-hub defect: unknown subcommand: {other}");
            ExitCode::from(2)
        }
    }
}
