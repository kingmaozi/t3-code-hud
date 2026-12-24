//! Unified T3 Hub all-in-one CLI binary (`t3-hub`).
//!
//! Subcommands:
//! - `t3-hub --version` / `-V`
//! - `t3-hub version`
//! - `t3-hub assets hash`
//! - `t3-hub assets export --dest <dir> [--assemble] [--version <v>] [--bridge-file <path> | --bridge-url <url> --bridge-token-stdin]`
//! - `t3-hub mcp [--project <path> | --project-root <path>] [--vault <dir> | --vault-dir <dir>] [--hub-dir <dir>] [--embed-url <url>] [--memory-only]`
//! - `t3-hub gate [flags]`
//! - `t3-hub sync [--check] [--json] [--home <dir>] [--hub-dir <dir>] [--t3-userdata-dir <dir>] [--project-root <dir>] [--extra-skill <path>]`
//! - `t3-hub hook session-start [--vault <dir> | --vault-dir <dir>] [--state-dir <dir>]`
//! - `t3-hub hook pre-invocation [--vault <dir> | --vault-dir <dir>] [--state-dir <dir>]`
//! - `t3-hub hook stop [--vault <dir> | --vault-dir <dir>] [--hub-dir <dir>] [--run-dir <dir>] [--home-dir <dir>]`
//! - `t3-hub memory rpc [--vault <dir> | --vault-dir <dir>] [--embed-url <url>]`
//! - `t3-hub memory <search|save|overview|health|vector-stats|delete|rollback> [flags]`
//! - `t3-hub daemon [--hub-dir <path>] [--run-dir <path>] [--vault <path>] [--builtin-plugins <path>] [--socket <path>] [--http-socket <path>] [--http-port <port>] [--watch-pid <pid>] [--desktop-origin <origin>] [--loopback-origin <origin>] [--ready-json]`
//! - `t3-hub maintenance prune [--t3-dir <dir>] [--keep <n>] [--max-age-days <d>] [--dry-run] [--json]`
//! - `t3-hub status [--socket <path>] [--run-dir <path>]`
//! - `t3-hub protocol <export-ts|export-schema> [--out <path> | --check <path>]`
//! - `t3-hub bench [--suite memory-v2] [--count 1000] [--dim 768]`

mod adapter;
mod bench;
mod codegraph_cmd;
mod companion_cmd;
mod council;
mod dream_cmd;
mod gate;
mod hook_cmd;
mod ops_cmd;
mod protocol_cmd;
mod relay;
mod rpc;
mod sync_cmd;
mod system_cmd;

use adapter::{
    LocalCodeGraphBackend, LocalPlanBackend, LocalSkillBackend, VaultMemoryAdapter,
    default_hub_dir, default_vault_dir, open_vault, resolve_mcp_binding,
};
use hook_cmd::{HookKind, run_hook_cli, run_stop_hook_cli};
use serde::Deserialize;
use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
#[cfg(test)]
use std::sync::Arc;
use std::time::Duration;
use t3_control::{BridgeInfo, SUPPORTS_MANUAL_PROBE_GATE};
use t3_core::SafePathGuard;
use t3_daemon::{
    AssembleExportOptions, DaemonConfig, HubDaemon, embedded_assets_summary, embedded_version,
    export_embedded_assets, install_signal_handlers, uds_call,
};
use t3_mcp::McpServer;

const MAX_BRIDGE_FILE_BYTES: u64 = 16 * 1024;
const MAX_STDIN_BRIDGE_TOKEN_BYTES: usize = 4 * 1024;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            println!("t3-hub {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("version") => run_version_cmd(&args[1..]),
        Some("assets") => run_assets_cmd(&args[1..]),
        Some("--help" | "-h") | None => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("mcp") => run_mcp_cmd(&args[1..]),
        Some("gate") => gate::run_gate_cmd(&args[1..]),
        Some("sync") => sync_cmd::run_sync_cmd(&args[1..]),
        Some("relay") => relay::run_relay_cmd(&args[1..]),
        Some("council") => council::run_council_cmd(&args[1..]),
        Some("hook") => run_hook_dispatch(&args[1..]),
        Some("codegraph") => codegraph_cmd::run_codegraph_cmd(&args[1..]),
        Some("context-pack") => codegraph_cmd::run_context_pack_cmd(&args[1..]),
        Some("dream") => dream_cmd::run_dream_cmd(&args[1..]),
        Some("defect") => dream_cmd::run_defect_cmd(&args[1..]),
        Some("memory") => run_memory_cmd(&args[1..]),
        Some("config") => ops_cmd::run_config_cmd(&args[1..]),
        Some("telemetry") => system_cmd::run_telemetry_cmd(&args[1..]),
        Some("guardian") => system_cmd::run_guardian_cmd(&args[1..]),
        Some("maintenance") => system_cmd::run_maintenance_cmd(&args[1..]),
        Some("companiond") => companion_cmd::run(&args[1..]),
        Some("daemon") => run_daemon_cmd(&args[1..]),
        Some("status") => run_status_cmd(&args[1..]),
        Some("protocol") => protocol_cmd::run_protocol_cmd(&args[1..]),
        Some("bench") => run_bench_cmd(&args[1..]),
        Some(other) => {
            eprintln!("t3-hub: unknown subcommand: {other}");
            ExitCode::from(2)
        }
    }
}

fn print_help() {
    println!(
        "t3-hub {} (hud: {}, modules: {}, mcp-tools: {}, memory: {}, mcp: {}, jsonrpc: {})",
        env!("CARGO_PKG_VERSION"),
        embedded_version(),
        t3_core::MODULES.len(),
        t3_mcp::active_tools().len(),
        t3_memory::CRATE_VERSION,
        t3_mcp::CRATE_VERSION,
        t3_protocol::mcp::JSONRPC_VERSION,
    );
    println!("Usage:");
    println!("  t3-hub --version | -V");
    println!("  t3-hub version");
    println!("  t3-hub assets hash");
    println!(
        "  t3-hub assets export --dest <dir> [--assemble] [--version <v>] [--bridge-file <path> | --bridge-url <url> --bridge-token-stdin]"
    );
    println!(
        "  t3-hub mcp [--project <path> | --project-root <path>] [--vault <dir> | --vault-dir <dir>] [--hub-dir <dir>] [--embed-url <url>] [--memory-only]"
    );
    println!("  t3-hub gate [--cwd <dir>] [--author <role>] [--round <n>] [options]");
    println!(
        "  t3-hub sync [--check] [--adopt-custom | --force] [--json] [--home <dir>] [--hub-dir <dir>] [--t3-userdata-dir <dir>] [--project-root <dir>] [--extra-skill <path>]"
    );
    println!("  t3-hub relay <subcommand> [options]");
    println!("  t3-hub council <plan|prepare-r2|verify-r0> [options]");
    println!("  t3-hub hook session-start [--vault <dir> | --vault-dir <dir>] [--state-dir <dir>]");
    println!(
        "  t3-hub hook pre-invocation [--vault <dir> | --vault-dir <dir>] [--state-dir <dir>]"
    );
    println!(
        "  t3-hub hook stop [--vault <dir> | --vault-dir <dir>] [--hub-dir <dir>] [--run-dir <dir>] [--home-dir <dir>]"
    );
    println!(
        "  t3-hub codegraph <index|status|search|callers|callees|impact|bloat> [--project-root <dir>] [--hub-dir <dir>] [--json]"
    );
    println!(
        "  t3-hub context-pack [--project-root <dir>] [--query <q>] [--files a.rs,b.ts] [--budget 4000] [--out <file>] [--vault-dir <dir>] [--hub-dir <dir>] [--json]"
    );
    println!(
        "  t3-hub dream <status|toggle|run|conflicts|resolve> [--project-root <dir>] [--vault-dir <dir>] [--json]"
    );
    println!("  t3-hub defect <list|mark> [--project-root <dir>] [--vault-dir <dir>] [--json]");
    println!("  t3-hub memory rpc [--vault <dir> | --vault-dir <dir>] [--embed-url <url>]");
    println!(
        "  t3-hub memory <search|save|consolidate|export-spec|candidate-review|overview|health|vector-stats|delete|rollback> [--vault <dir> | --vault-dir <dir>] [--embed-url <url>] [options]"
    );
    println!(
        "  t3-hub memory setup [--hub-dir <dir>] [--home <dir>] [--t3-userdata-dir <dir>] [--json]"
    );
    println!(
        "  t3-hub memory access [get|set --enabled <true|false>] [--hub-dir <dir>] [--home <dir>] [--json]"
    );
    println!("  t3-hub config <get|set> [--plugin-dir <dir>] [--home <dir>] [--json] [options]");
    println!(
        "  t3-hub telemetry <status|reconcile|set> [--home <dir>] [--plugin-dir <dir>] [--enabled <true|false>] [--json]"
    );
    println!(
        "  t3-hub guardian --mode=<plist-changed|upgrade-handoff|status|enable|disable> [--hub-dir <dir>] [--plugin-dir <dir>] [--home <dir>] [--json]"
    );
    println!(
        "  t3-hub maintenance prune [--t3-dir <dir>] [--keep <n>] [--max-age-days <d>] [--dry-run] [--json]"
    );
    println!(
        "  t3-hub companiond --socket <path> [--hub-dir <path>] [--watch-pid <pid>] [--ready-json]"
    );
    println!(
        "  t3-hub daemon [--hub-dir <path>] [--run-dir <path>] [--vault <path>] [--builtin-plugins <path>] [--socket <path>] [--http-socket <path>] [--http-port <port>] [--watch-pid <pid>] [--desktop-origin <origin>] [--loopback-origin <origin>] [--ready-json]"
    );
    println!("  t3-hub status [--socket <path>] [--run-dir <path>]");
    println!("  t3-hub protocol <export-ts|export-schema> [--out <path> | --check <path>]");
    println!("  t3-hub bench [--suite memory-v2] [--count 1000] [--dim 768]");
}

fn next_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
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

fn build_version_payload() -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "version": embedded_version(),
        "binary": "t3-hub",
        "capabilities": {
            "rustMemory": true,
            "rustDaemon": true,
            "embeddedAssets": true,
            "supportsManualAgyProbeGate": SUPPORTS_MANUAL_PROBE_GATE,
            "gate": true,
            "sync": true,
            "relay": true,
            "council": true,
            "hookStop": true,
            "mcpMemoryOnly": true,
            "codegraph": true,
            "contextPack": true,
            "singleSourceDream": true,
            "releaseDefectGate": true,
            "protocolExport": true,
            "retentionMaintenance": true,
        },
        "assets": embedded_assets_summary(),
    })
}

fn run_version_cmd(args: &[String]) -> ExitCode {
    if let Some(arg) = args.first() {
        if matches!(arg.as_str(), "--help" | "-h") && args.len() == 1 {
            println!("Usage: t3-hub version");
            return ExitCode::SUCCESS;
        }
        eprintln!("t3-hub version: unknown argument: {arg}");
        return ExitCode::from(2);
    }

    let payload = build_version_payload();
    match serde_json::to_string(&payload) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("t3-hub version: failed to serialize output: {err}");
            ExitCode::from(1)
        }
    }
}

fn build_assets_hash_payload() -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "version": embedded_version(),
        "assets": embedded_assets_summary(),
    })
}

#[derive(Debug, PartialEq, Eq)]
enum AssetsExportBridgeSource {
    None,
    File(PathBuf),
    UrlWithStdinToken(String),
}

#[derive(Debug, PartialEq, Eq)]
enum AssetsExportCliArgs {
    Help,
    Run {
        dest: PathBuf,
        assemble: bool,
        version: Option<String>,
        bridge_source: AssetsExportBridgeSource,
    },
}

#[derive(Deserialize)]
struct BridgeFilePayload {
    url: String,
    token: String,
}

fn parse_assets_export_args(args: &[String]) -> Result<AssetsExportCliArgs, String> {
    let mut dest: Option<PathBuf> = None;
    let mut assemble = false;
    let mut version: Option<String> = None;
    let mut bridge_file: Option<PathBuf> = None;
    let mut bridge_url: Option<String> = None;
    let mut bridge_token_stdin = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--bridge-token" || arg.starts_with("--bridge-token=") {
            return Err(
                "--bridge-token is not supported to avoid exposing secrets in CLI arguments; use --bridge-file <path> or --bridge-token-stdin instead"
                    .to_owned(),
            );
        }
        match arg {
            "--dest" => {
                dest = Some(PathBuf::from(next_arg(args, &mut i, "--dest")?));
            }
            "--assemble" => {
                assemble = true;
            }
            "--version" => {
                version = Some(next_arg(args, &mut i, "--version")?);
            }
            "--bridge-file" => {
                bridge_file = Some(PathBuf::from(next_arg(args, &mut i, "--bridge-file")?));
            }
            "--bridge-url" => {
                bridge_url = Some(next_arg(args, &mut i, "--bridge-url")?);
            }
            "--bridge-token-stdin" => {
                bridge_token_stdin = true;
            }
            "--help" | "-h" => return Ok(AssetsExportCliArgs::Help),
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    let Some(dest) = dest else {
        return Err("missing required flag --dest <dir>".to_owned());
    };

    let bridge_source = match (bridge_file, bridge_url, bridge_token_stdin) {
        (Some(path), None, false) => {
            if path.as_os_str().is_empty() {
                return Err("--bridge-file path must not be empty".to_owned());
            }
            AssetsExportBridgeSource::File(path)
        }
        (Some(_), _, _) => {
            return Err(
                "--bridge-file cannot be combined with --bridge-url or --bridge-token-stdin"
                    .to_owned(),
            );
        }
        (None, Some(url), true) => AssetsExportBridgeSource::UrlWithStdinToken(url),
        (None, Some(_), false) => {
            return Err(
                "--bridge-url requires --bridge-token-stdin (or use --bridge-file <path>)"
                    .to_owned(),
            );
        }
        (None, None, true) => {
            return Err("--bridge-token-stdin requires --bridge-url <url>".to_owned());
        }
        (None, None, false) => AssetsExportBridgeSource::None,
    };

    if !assemble && (version.is_some() || !matches!(bridge_source, AssetsExportBridgeSource::None))
    {
        return Err(
            "--version/--bridge-file/--bridge-url/--bridge-token-stdin require --assemble"
                .to_owned(),
        );
    }

    Ok(AssetsExportCliArgs::Run {
        dest,
        assemble,
        version,
        bridge_source,
    })
}

fn read_bridge_file(path: &Path) -> Result<BridgeInfo, String> {
    if path.as_os_str().is_empty() {
        return Err("--bridge-file path must not be empty".to_owned());
    }
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err("--bridge-file path must not contain NUL bytes".to_owned());
    }
    if path
        .components()
        .any(|comp| matches!(comp, Component::ParentDir))
    {
        return Err(format!(
            "--bridge-file path must not contain parent traversal ('..'): {}",
            path.display()
        ));
    }

    let abs_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let cwd = env::current_dir()
            .and_then(fs::canonicalize)
            .map_err(|err| format!("failed to resolve current directory: {err}"))?;
        cwd.join(path)
    };

    let Some(parent) = abs_path.parent() else {
        return Err(format!(
            "--bridge-file must include a parent directory: {}",
            path.display()
        ));
    };
    let Some(file_name) = abs_path.file_name() else {
        return Err(format!(
            "--bridge-file must include a filename: {}",
            path.display()
        ));
    };

    let guard = SafePathGuard::open_existing_dir_no_follow(parent)
        .map_err(|err| format!("failed to open --bridge-file directory safely: {err}"))?;
    let file = guard
        .open_regular_nofollow(Path::new(file_name))
        .map_err(|err| format!("failed to open --bridge-file safely: {err}"))?;
    let meta = file
        .metadata()
        .map_err(|err| format!("failed to inspect --bridge-file metadata: {err}"))?;

    #[cfg(unix)]
    {
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(format!(
                "--bridge-file must have 0600 permissions (found {mode:04o}): {}",
                path.display()
            ));
        }
    }

    if meta.len() > MAX_BRIDGE_FILE_BYTES {
        return Err(format!(
            "--bridge-file exceeds maximum size of {MAX_BRIDGE_FILE_BYTES} bytes"
        ));
    }

    let mut bytes = Vec::new();
    file.take(MAX_BRIDGE_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read --bridge-file: {err}"))?;
    if bytes.len() as u64 > MAX_BRIDGE_FILE_BYTES {
        return Err(format!(
            "--bridge-file exceeds maximum size of {MAX_BRIDGE_FILE_BYTES} bytes"
        ));
    }

    let payload: BridgeFilePayload = serde_json::from_slice(&bytes)
        .map_err(|err| format!("invalid JSON in --bridge-file (expected {{url, token}}): {err}"))?;
    let url = payload.url.trim();
    let token = payload.token.trim();
    if url.is_empty() || token.is_empty() {
        return Err("--bridge-file must contain non-empty url and token fields".to_owned());
    }
    if token.bytes().any(|b| b <= 0x1F || b == 0x7F) {
        return Err("--bridge-file token must not contain control characters".to_owned());
    }

    Ok(BridgeInfo {
        url: url.to_owned(),
        token: token.to_owned(),
    })
}

fn read_bridge_token_from_reader<R: BufRead>(reader: &mut R) -> Result<String, String> {
    let mut line = String::new();
    reader
        .take((MAX_STDIN_BRIDGE_TOKEN_BYTES + 1) as u64)
        .read_line(&mut line)
        .map_err(|err| format!("failed to read bridge token from stdin: {err}"))?;
    if line.len() > MAX_STDIN_BRIDGE_TOKEN_BYTES {
        return Err(format!(
            "bridge token from stdin exceeds maximum length of {MAX_STDIN_BRIDGE_TOKEN_BYTES} bytes"
        ));
    }
    let token = line.trim_end_matches(['\r', '\n']).trim();
    if token.is_empty() {
        return Err("bridge token from stdin must not be empty".to_owned());
    }
    if token.bytes().any(|b| b <= 0x1F || b == 0x7F) {
        return Err("bridge token from stdin must not contain control characters".to_owned());
    }
    Ok(token.to_owned())
}

fn resolve_assets_export_options<R: BufRead>(
    assemble: bool,
    version: Option<String>,
    bridge_source: &AssetsExportBridgeSource,
    stdin_reader: &mut R,
) -> Result<Option<AssembleExportOptions>, String> {
    if !assemble {
        return Ok(None);
    }

    let bridge = match bridge_source {
        AssetsExportBridgeSource::None => None,
        AssetsExportBridgeSource::File(path) => Some(read_bridge_file(path)?),
        AssetsExportBridgeSource::UrlWithStdinToken(url) => {
            let token = read_bridge_token_from_reader(stdin_reader)?;
            Some(BridgeInfo {
                url: url.clone(),
                token,
            })
        }
    };

    Ok(Some(AssembleExportOptions { version, bridge }))
}

fn run_assets_cmd(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("hash") => run_assets_hash_cmd(&args[1..]),
        Some("export") => run_assets_export_cmd(&args[1..]),
        Some("--help" | "-h") => {
            println!("Usage:");
            println!("  t3-hub assets hash");
            println!(
                "  t3-hub assets export --dest <dir> [--assemble] [--version <v>] [--bridge-file <path> | --bridge-url <url> --bridge-token-stdin]"
            );
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("t3-hub assets: missing subcommand (expected hash|export)");
            ExitCode::from(2)
        }
        Some(other) => {
            eprintln!("t3-hub assets: unknown subcommand: {other}");
            ExitCode::from(2)
        }
    }
}

fn run_assets_hash_cmd(args: &[String]) -> ExitCode {
    if let Some(arg) = args.first() {
        if matches!(arg.as_str(), "--help" | "-h") && args.len() == 1 {
            println!("Usage: t3-hub assets hash");
            return ExitCode::SUCCESS;
        }
        eprintln!("t3-hub assets hash: unknown argument: {arg}");
        return ExitCode::from(2);
    }

    let payload = build_assets_hash_payload();
    match serde_json::to_string(&payload) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("t3-hub assets hash: failed to serialize output: {err}");
            ExitCode::from(1)
        }
    }
}

fn run_assets_export_cmd(args: &[String]) -> ExitCode {
    let parsed = match parse_assets_export_args(args) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("t3-hub assets export: {err}");
            return ExitCode::from(2);
        }
    };

    let (dest, assemble, version, bridge_source) = match parsed {
        AssetsExportCliArgs::Help => {
            println!(
                "Usage: t3-hub assets export --dest <dir> [--assemble] [--version <v>] [--bridge-file <path> | --bridge-url <url> --bridge-token-stdin]"
            );
            return ExitCode::SUCCESS;
        }
        AssetsExportCliArgs::Run {
            dest,
            assemble,
            version,
            bridge_source,
        } => (dest, assemble, version, bridge_source),
    };

    let stdin = io::stdin();
    let mut stdin_lock = stdin.lock();
    let assemble_opts =
        match resolve_assets_export_options(assemble, version, &bridge_source, &mut stdin_lock) {
            Ok(opts) => opts,
            Err(err) => {
                eprintln!("t3-hub assets export: {err}");
                return ExitCode::from(2);
            }
        };

    match export_embedded_assets(&dest, assemble_opts.as_ref()) {
        Ok(report) => {
            let payload = serde_json::json!({
                "ok": true,
                "destDir": report.dest_dir,
                "version": report.version,
                "assembled": report.assembled,
                "files": report.files,
            });
            match serde_json::to_string(&payload) {
                Ok(line) => {
                    println!("{line}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("t3-hub assets export: failed to serialize output: {err}");
                    ExitCode::from(1)
                }
            }
        }
        Err(err) => {
            eprintln!("t3-hub assets export: {err}");
            ExitCode::from(1)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum McpCliArgs {
    Help,
    Run {
        project_root: Option<PathBuf>,
        vault_dir: Option<PathBuf>,
        hub_dir_override: Option<PathBuf>,
        embed_url: Option<String>,
        memory_only: bool,
    },
}

fn parse_mcp_args(args: &[String]) -> Result<McpCliArgs, String> {
    let mut project_root: Option<PathBuf> = None;
    let mut vault_dir: Option<PathBuf> = None;
    let mut hub_dir_override: Option<PathBuf> = None;
    let mut embed_url: Option<String> = None;
    let mut memory_only = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--project-root" | "--project" => {
                let flag = args[i].as_str();
                project_root = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--vault-dir" | "--vault" => {
                let flag = args[i].as_str();
                vault_dir = Some(PathBuf::from(next_arg(args, &mut i, flag)?));
            }
            "--hub-dir" => {
                hub_dir_override = Some(PathBuf::from(next_arg(args, &mut i, "--hub-dir")?));
            }
            "--embed-url" => {
                embed_url = Some(next_arg(args, &mut i, "--embed-url")?);
            }
            "--memory-only" => {
                memory_only = true;
            }
            "--help" | "-h" => {
                return Ok(McpCliArgs::Help);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
        i += 1;
    }

    Ok(McpCliArgs::Run {
        project_root,
        vault_dir,
        hub_dir_override,
        embed_url,
        memory_only,
    })
}

fn run_mcp_cmd(args: &[String]) -> ExitCode {
    let parsed = match parse_mcp_args(args) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("t3-hub mcp: {err}");
            return ExitCode::from(2);
        }
    };

    let (project_root, vault_dir, hub_dir_override, embed_url, memory_only) = match parsed {
        McpCliArgs::Help => {
            println!(
                "Usage: t3-hub mcp [--project <path> | --project-root <path>] [--vault <dir> | --vault-dir <dir>] [--hub-dir <dir>] [--embed-url <url>] [--memory-only]"
            );
            return ExitCode::SUCCESS;
        }
        McpCliArgs::Run {
            project_root,
            vault_dir,
            hub_dir_override,
            embed_url,
            memory_only,
        } => (
            project_root,
            vault_dir,
            hub_dir_override,
            embed_url,
            memory_only,
        ),
    };

    let explicit_hub = hub_dir_override.is_some();
    let hub_dir = hub_dir_override.unwrap_or_else(default_hub_dir);
    let resolved_vault = vault_dir.unwrap_or_else(|| {
        if explicit_hub {
            hub_dir.join("memory")
        } else {
            default_vault_dir()
        }
    });
    let resolution = resolve_mcp_binding(project_root.as_deref(), &resolved_vault);
    let adapter = VaultMemoryAdapter::lazy(resolved_vault, embed_url);
    let bound_root_str = resolution
        .identity
        .as_ref()
        .map(|id| id.canonical_root().to_string_lossy().into_owned());
    let plan_backend = LocalPlanBackend::new(hub_dir.join("task-plans"), bound_root_str);
    let skill_backend = LocalSkillBackend::new(hub_dir.clone());
    let codegraph_backend = LocalCodeGraphBackend::new(hub_dir.clone());

    let mut server = McpServer::new(resolution.identity, Box::new(adapter))
        .with_binding_meta(resolution.source, resolution.reason)
        .with_hub_dir(hub_dir)
        .with_codegraph_backend(Box::new(codegraph_backend))
        .with_plan_backend(Box::new(plan_backend))
        .with_skill_backend(Box::new(skill_backend))
        .with_memory_only(memory_only)
        .with_server_info("t3-hub", env!("CARGO_PKG_VERSION"));

    let stdin = io::stdin();
    let stdout = io::stdout();

    #[cfg(unix)]
    let serve_result = server.serve_stdio_fd(stdin.lock(), stdout.lock());
    #[cfg(not(unix))]
    let serve_result = server.serve_stdio(stdin.lock(), stdout.lock());

    if let Err(err) = serve_result {
        eprintln!("t3-hub mcp: stdio error: {err}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn run_hook_dispatch(args: &[String]) -> ExitCode {
    let kind = match args.first().map(String::as_str) {
        Some("session-start") => HookKind::SessionStart,
        Some("pre-invocation") => HookKind::PreInvocation,
        Some("stop") => HookKind::Stop,
        _ => {
            // Fail-open even on malformed hook subcommand.
            println!(r#"{{"continue":true,"suppressOutput":true}}"#);
            return ExitCode::SUCCESS;
        }
    };

    let mut vault_dir: Option<PathBuf> = None;
    let mut state_dir: Option<PathBuf> = None;
    let mut hub_dir: Option<PathBuf> = None;
    let mut run_dir: Option<PathBuf> = None;
    let mut home_dir: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--vault-dir" | "--vault" => {
                let flag = args[i].as_str();
                if let Ok(v) = next_arg(args, &mut i, flag) {
                    vault_dir = Some(PathBuf::from(v));
                }
            }
            "--state-dir" => {
                if let Ok(v) = next_arg(args, &mut i, "--state-dir") {
                    state_dir = Some(PathBuf::from(v));
                }
            }
            "--hub-dir" => {
                if let Ok(v) = next_arg(args, &mut i, "--hub-dir") {
                    hub_dir = Some(PathBuf::from(v));
                }
            }
            "--run-dir" => {
                if let Ok(v) = next_arg(args, &mut i, "--run-dir") {
                    run_dir = Some(PathBuf::from(v));
                }
            }
            "--home-dir" => {
                if let Ok(v) = next_arg(args, &mut i, "--home-dir") {
                    home_dir = Some(PathBuf::from(v));
                }
            }
            _ => {}
        }
        i += 1;
    }

    if kind == HookKind::Stop {
        run_stop_hook_cli(
            vault_dir.as_deref(),
            hub_dir.as_deref(),
            run_dir.as_deref(),
            home_dir.as_deref(),
        );
    } else {
        run_hook_cli(
            kind,
            vault_dir.as_deref(),
            state_dir.as_deref(),
            hub_dir.as_deref(),
            home_dir.as_deref(),
        );
    }
    ExitCode::SUCCESS
}

fn run_memory_cmd(args: &[String]) -> ExitCode {
    let Some(subcmd) = args.first().map(String::as_str) else {
        eprintln!(
            "t3-hub memory: missing subcommand (expected rpc|search|save|consolidate|export-spec|candidate-review|overview|health|vector-stats|delete|rollback|setup|access)"
        );
        return ExitCode::from(2);
    };
    if matches!(subcmd, "--help" | "-h") {
        print_help();
        return ExitCode::SUCCESS;
    }
    if subcmd == "setup" {
        return ops_cmd::run_memory_setup_cmd(&args[1..]);
    }
    if subcmd == "access" {
        return ops_cmd::run_memory_access_cmd(&args[1..]);
    }

    let rest = &args[1..];
    let mut vault_dir: Option<PathBuf> = None;
    let mut embed_url: Option<String> = None;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--vault-dir" | "--vault" => {
                let flag = rest[i].as_str();
                match next_arg(rest, &mut i, flag) {
                    Ok(v) => vault_dir = Some(PathBuf::from(v)),
                    Err(err) => {
                        eprintln!("t3-hub memory: {err}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--embed-url" => match next_arg(rest, &mut i, "--embed-url") {
                Ok(v) => embed_url = Some(v),
                Err(err) => {
                    eprintln!("t3-hub memory: {err}");
                    return ExitCode::from(2);
                }
            },
            _ => {}
        }
        i += 1;
    }

    let vault = match open_vault(vault_dir.as_deref(), embed_url.as_deref(), false) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("t3-hub memory: failed to open memory vault: {err}");
            return ExitCode::from(1);
        }
    };

    if subcmd == "rpc" {
        let stdin = io::stdin();
        let stdout = io::stdout();
        if let Err(err) = rpc::run_memory_rpc(&vault, stdin.lock(), stdout.lock()) {
            eprintln!("t3-hub memory rpc: {err}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }

    match rpc::run_memory_oneshot(&vault, subcmd, rest) {
        Ok(val) => {
            match serde_json::to_string(&val) {
                Ok(text) => println!("{text}"),
                Err(err) => {
                    eprintln!("t3-hub memory {subcmd}: failed to serialize output: {err}");
                    return ExitCode::from(1);
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("t3-hub memory {subcmd}: {err}");
            ExitCode::from(2)
        }
    }
}

enum DaemonCliArgs {
    Help,
    Run {
        cfg: Box<DaemonConfig>,
        ready_json: bool,
    },
}

fn parse_daemon_args(args: &[String]) -> Result<DaemonCliArgs, String> {
    let mut cfg = DaemonConfig::from_env();
    let mut explicit_hub_dir = false;
    let mut explicit_run_dir = false;
    let mut explicit_vault = false;
    let mut explicit_socket = false;
    let mut ready_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--hub-dir" => {
                let v = next_arg(args, &mut i, "--hub-dir")?;
                cfg.hub_dir = PathBuf::from(v);
                explicit_hub_dir = true;
            }
            "--run-dir" => {
                let v = next_arg(args, &mut i, "--run-dir")?;
                cfg.run_dir = PathBuf::from(v);
                explicit_run_dir = true;
            }
            "--vault" | "--vault-dir" => {
                let flag = args[i].as_str();
                let v = next_arg(args, &mut i, flag)?;
                cfg.vault_dir = PathBuf::from(v);
                explicit_vault = true;
            }
            "--builtin-plugins" => {
                let v = next_arg(args, &mut i, "--builtin-plugins")?;
                cfg.builtin_plugins_dir = PathBuf::from(v);
            }
            "--socket" => {
                let v = next_arg(args, &mut i, "--socket")?;
                cfg.socket_path = PathBuf::from(v);
                explicit_socket = true;
            }
            "--http-socket" => {
                let v = next_arg(args, &mut i, "--http-socket")?;
                cfg.http_socket_path = Some(PathBuf::from(v));
            }
            "--http-port" => {
                let raw = next_arg(args, &mut i, "--http-port")?;
                cfg.http_port = raw
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --http-port: {raw}"))?;
            }
            "--watch-pid" => {
                let raw = next_arg(args, &mut i, "--watch-pid")?;
                let pid = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --watch-pid: {raw}"))?;
                cfg.watch_pid = (pid > 0).then_some(pid);
            }
            "--desktop-origin" => {
                cfg.desktop_origin = Some(next_arg(args, &mut i, "--desktop-origin")?);
            }
            "--loopback-origin" => {
                cfg.loopback_origin = Some(next_arg(args, &mut i, "--loopback-origin")?);
            }
            "--embed-url" => {
                cfg.embed_url = Some(next_arg(args, &mut i, "--embed-url")?);
            }
            "--ready-json" => {
                ready_json = true;
            }
            "--help" | "-h" => {
                return Ok(DaemonCliArgs::Help);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
        i += 1;
    }

    if explicit_hub_dir && !explicit_vault {
        cfg.vault_dir = cfg.hub_dir.join("memory");
    }
    if explicit_run_dir && !explicit_socket {
        cfg.socket_path = cfg.run_dir.join("hubd.sock");
    } else if explicit_socket
        && !explicit_run_dir
        && let Some(parent) = cfg.socket_path.parent()
        && !parent.as_os_str().is_empty()
    {
        cfg.run_dir = parent.to_path_buf();
    }

    Ok(DaemonCliArgs::Run {
        cfg: Box::new(cfg),
        ready_json,
    })
}

fn build_daemon_ready_payload(handle: &t3_daemon::DaemonHandle) -> serde_json::Value {
    let mut ready = serde_json::json!({
        "ok": true,
        "pid": handle.pid(),
        "url": handle.http_url(),
        "token": handle.token(),
        "socketPath": handle.socket_path().to_string_lossy(),
    });
    if let (Some(http_sock), Some(obj)) = (handle.http_socket_path(), ready.as_object_mut()) {
        obj.insert(
            "httpSocketPath".to_owned(),
            serde_json::Value::String(http_sock.to_string_lossy().into_owned()),
        );
    }
    ready
}

fn run_daemon_cmd(args: &[String]) -> ExitCode {
    let (cfg, ready_json) = match parse_daemon_args(args) {
        Ok(DaemonCliArgs::Help) => {
            println!(
                "Usage: t3-hub daemon [--hub-dir <path>] [--run-dir <path>] [--vault <path>] [--builtin-plugins <path>] [--socket <path>] [--http-socket <path>] [--http-port <port>] [--watch-pid <pid>] [--desktop-origin <origin>] [--loopback-origin <origin>] [--ready-json]"
            );
            return ExitCode::SUCCESS;
        }
        Ok(DaemonCliArgs::Run { cfg, ready_json }) => (*cfg, ready_json),
        Err(err) => {
            eprintln!("t3-hub daemon: {err}");
            return ExitCode::from(2);
        }
    };

    install_signal_handlers();
    let handle = match HubDaemon::start(cfg) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("t3-hub daemon: failed to start: {err}");
            return ExitCode::from(1);
        }
    };

    if ready_json {
        let ready = build_daemon_ready_payload(&handle);
        match serde_json::to_string(&ready) {
            Ok(line) => {
                let mut out = io::stdout().lock();
                if writeln!(out, "{line}").is_err() || out.flush().is_err() {
                    handle.shutdown();
                    return ExitCode::from(1);
                }
            }
            Err(err) => {
                eprintln!("t3-hub daemon: failed to serialize ready JSON: {err}");
                handle.shutdown();
                return ExitCode::from(1);
            }
        }
    }

    handle.wait_until_shutdown();
    ExitCode::SUCCESS
}

fn run_status_cmd(args: &[String]) -> ExitCode {
    let mut socket_path: Option<PathBuf> = None;
    let mut run_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--socket" => match next_arg(args, &mut i, "--socket") {
                Ok(v) => socket_path = Some(PathBuf::from(v)),
                Err(err) => {
                    eprintln!("t3-hub status: {err}");
                    return ExitCode::from(2);
                }
            },
            "--run-dir" => match next_arg(args, &mut i, "--run-dir") {
                Ok(v) => run_dir = Some(PathBuf::from(v)),
                Err(err) => {
                    eprintln!("t3-hub status: {err}");
                    return ExitCode::from(2);
                }
            },
            "--help" | "-h" => {
                println!("Usage: t3-hub status [--socket <path>] [--run-dir <path>]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("t3-hub status: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let resolved_socket = socket_path.unwrap_or_else(|| {
        if let Some(dir) = run_dir {
            dir.join("hubd.sock")
        } else {
            DaemonConfig::from_env().socket_path
        }
    });

    let payload = match uds_call(
        &resolved_socket,
        "daemon:status",
        serde_json::json!({}),
        Duration::from_secs(3),
    ) {
        Ok(val) => val,
        Err(_) => serde_json::json!({
            "ok": false,
            "running": false,
            "socketPath": resolved_socket.to_string_lossy(),
        }),
    };

    match serde_json::to_string(&payload) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("t3-hub status: failed to serialize output: {err}");
            ExitCode::from(1)
        }
    }
}

fn run_bench_cmd(args: &[String]) -> ExitCode {
    let mut memory_v2 = false;
    let mut count: usize = 1000;
    let mut dim: usize = 768;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--suite" => match next_arg(args, &mut i, "--suite") {
                Ok(raw) if raw == "memory-v2" => memory_v2 = true,
                _ => {
                    eprintln!("t3-hub bench: expected --suite memory-v2");
                    return ExitCode::from(2);
                }
            },
            "--count" => match next_arg(args, &mut i, "--count") {
                Ok(raw) => match raw.parse::<usize>() {
                    Ok(v) => count = v,
                    Err(_) => {
                        eprintln!("t3-hub bench: invalid --count: {raw}");
                        return ExitCode::from(2);
                    }
                },
                Err(err) => {
                    eprintln!("t3-hub bench: {err}");
                    return ExitCode::from(2);
                }
            },
            "--dim" => match next_arg(args, &mut i, "--dim") {
                Ok(raw) => match raw.parse::<usize>() {
                    Ok(v) => dim = v,
                    Err(_) => {
                        eprintln!("t3-hub bench: invalid --dim: {raw}");
                        return ExitCode::from(2);
                    }
                },
                Err(err) => {
                    eprintln!("t3-hub bench: {err}");
                    return ExitCode::from(2);
                }
            },
            "--help" | "-h" => {
                println!("Usage: t3-hub bench [--suite memory-v2] [--count 1000] [--dim 768]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("t3-hub bench: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let report = if memory_v2 {
        bench::run_memory_v2(count, dim)
    } else {
        bench::run_bench(count, dim)
    };
    match report {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("t3-hub bench: failed to serialize report: {err}");
                ExitCode::from(1)
            }
        },
        Err(err) => {
            eprintln!("t3-hub bench: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adapter::{plan_file_key, resolve_t3_projection_context};
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use std::fs;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_core::VerifiedProjectIdentity;
    use t3_mcp::PlanBackend;
    use t3_memory::MemoryVault;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path =
                env::temp_dir().join(format!("t3-cli-test-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path)?;
            Ok(Self(fs::canonicalize(&path)?))
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn mcp_adapter_end_to_end_roundtrip_and_isolation() -> Result<(), Box<dyn std::error::Error>> {
        let root = TestDir::new("mcp")?;
        let vault_dir = root.0.join("vault");
        let hub_dir = root.0.join("hub");
        let proj_a = root.0.join("proj-a");
        let proj_b = root.0.join("proj-b");
        fs::create_dir_all(&hub_dir)?;
        fs::create_dir_all(&proj_a)?;
        fs::create_dir_all(&proj_b)?;

        let vault = Arc::new(MemoryVault::open_offline(&vault_dir)?);
        let identity = VerifiedProjectIdentity::bind(&proj_a)?;
        let bound_root = identity.canonical_root().to_string_lossy().into_owned();
        let mut server = McpServer::new(Some(identity), Box::new(VaultMemoryAdapter::new(vault)))
            .with_hub_dir(hub_dir.clone())
            .with_plan_backend(Box::new(
                LocalPlanBackend::new(root.0.join("plans"), Some(bound_root.clone()))
                    .with_trusted_thread_id(Some("main-thread-1".to_owned())),
            ))
            .with_skill_backend(Box::new(LocalSkillBackend::new(hub_dir)));

        // The full MCP surface must still exclude private Companion state.
        let list_resp = server
            .handle_raw_value(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list",
                "params": {}
            }))
            .ok_or("missing tools/list response")?;
        let tools = list_resp
            .result
            .as_ref()
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .ok_or("missing tools array")?;
        let names = tools
            .iter()
            .map(|tool| tool["name"].as_str().ok_or("missing tool name"))
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(names, t3_mcp::active_tools());
        assert!(!names.contains(&"companion_project_brief"));

        // memory_status
        let status_resp = server
            .handle_raw_value(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "memory_status", "arguments": {} }
            }))
            .ok_or("missing status response")?;
        let status_text = status_resp.result.as_ref().ok_or("no result")?["content"][0]["text"]
            .as_str()
            .ok_or("no status text")?;
        let status_json: Value = serde_json::from_str(status_text)?;
        assert_eq!(status_json["projectBound"], true);
        assert_eq!(status_json["projectRoot"], bound_root);

        // memory_write + memory_search + memory_read (singular `item`)
        let write_resp = server
            .handle_raw_value(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "memory_write",
                    "arguments": {
                        "projectRoot": bound_root,
                        "module": "pitfalls",
                        "title": "WAL busy timeout",
                        "content": "Always set busy_timeout on SQLite WAL connections."
                    }
                }
            }))
            .ok_or("missing write response")?;
        let write_json: Value = serde_json::from_str(
            write_resp.result.as_ref().ok_or("no write result")?["content"][0]["text"]
                .as_str()
                .ok_or("no write text")?,
        )?;
        assert_eq!(write_json["ok"], true);
        let mem_id = write_json["item"]["id"]
            .as_str()
            .ok_or("missing saved id")?
            .to_owned();

        let search_resp = server
            .handle_raw_value(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "memory_search",
                    "arguments": {
                        "projectRoot": bound_root,
                        "query": "busy_timeout"
                    }
                }
            }))
            .ok_or("missing search response")?;
        let search_json: Value = serde_json::from_str(
            search_resp.result.as_ref().ok_or("no search result")?["content"][0]["text"]
                .as_str()
                .ok_or("no search text")?,
        )?;
        assert_eq!(search_json["ok"], true);
        assert_eq!(
            search_json["items"].as_array().map(Vec::len).unwrap_or(0),
            1
        );

        let read_resp = server
            .handle_raw_value(&json!({
                "jsonrpc": "2.0",
                "id": 41,
                "method": "tools/call",
                "params": {
                    "name": "memory_read",
                    "arguments": {
                        "projectRoot": bound_root,
                        "id": mem_id
                    }
                }
            }))
            .ok_or("missing read response")?;
        let read_json: Value = serde_json::from_str(
            read_resp.result.as_ref().ok_or("no read result")?["content"][0]["text"]
                .as_str()
                .ok_or("no read text")?,
        )?;
        assert_eq!(read_json["ok"], true);
        assert_eq!(read_json["item"]["id"], mem_id);

        // Cross-project rejection
        let cross_resp = server
            .handle_raw_value(&json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "memory_search",
                    "arguments": {
                        "projectRoot": proj_b.to_string_lossy(),
                        "query": "busy_timeout"
                    }
                }
            }))
            .ok_or("missing cross response")?;
        assert_eq!(
            cross_resp.result.as_ref().ok_or("no cross result")?["isError"],
            true
        );

        Ok(())
    }

    #[test]
    fn plan_backend_aligns_with_hub_task_board_and_protects_main_thread_identity()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = TestDir::new("plan-align")?;
        let plans_dir = root.0.join("task-plans");
        let proj = root.0.join("repo");
        fs::create_dir_all(&proj)?;
        let identity = VerifiedProjectIdentity::bind(&proj)?;
        let canon_proj = identity.canonical_root().to_string_lossy().into_owned();

        let backend = LocalPlanBackend::new(plans_dir.clone(), Some(canon_proj.clone()))
            .with_trusted_thread_id(Some("trusted-main-thread".to_owned()));

        // Caller attempts to spoof `threadId` in tool args -> trusted identity wins!
        let res = backend.update_plan(
            Some(&identity),
            &json!({
                "threadId": "spoofed-thread",
                "title": "Wave 3 fixes",
                "steps": [
                    { "text": "Fix MCP", "status": "completed" },
                    { "text": "Run tests", "status": "in_progress" }
                ]
            }),
        )?;
        assert_eq!(res["ok"], true);
        assert_eq!(res["plan"]["threadId"], "trusted-main-thread");
        assert_eq!(res["plan"]["projectRoot"], canon_proj);

        let expected_file = plans_dir.join(format!(
            "{}.json",
            plan_file_key("trusted-main-thread", &canon_proj)
        ));
        assert!(expected_file.is_file(), "expected composite-hash plan file");
        let on_disk: Value = serde_json::from_str(&fs::read_to_string(&expected_file)?)?;
        assert_eq!(on_disk["threadId"], "trusted-main-thread");
        assert_eq!(on_disk["projectRoot"], canon_proj);
        assert_eq!(on_disk["steps"].as_array().map(Vec::len), Some(2));

        // Clear hits the exact same composite-key file
        let cleared = backend.update_plan(
            Some(&identity),
            &json!({ "threadId": "other-spoof", "clear": true }),
        )?;
        assert_eq!(cleared["ok"], true);
        assert_eq!(cleared["deleted"], 1);
        assert!(!expected_file.exists());
        Ok(())
    }

    #[test]
    fn t3_projection_context_never_binds_unregistered_cwd_and_matches_registered_project()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = TestDir::new("proj-ctx")?;
        let fake_home = root.0.join("home");
        let vault_dir = root.0.join("vault");
        let registered_proj = root.0.join("registered");
        let random_cwd = root.0.join("unregistered");
        fs::create_dir_all(&fake_home)?;
        fs::create_dir_all(&vault_dir)?;
        fs::create_dir_all(&registered_proj)?;
        fs::create_dir_all(&random_cwd)?;

        let db_path = root.0.join("statev2.sqlite");
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT NOT NULL, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, payload_json TEXT, deleted_at TEXT);",
        )?;
        conn.execute(
            "INSERT INTO projection_projects (project_id, workspace_root) VALUES ('proj_1', ?1)",
            [registered_proj.to_string_lossy().as_ref()],
        )?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, payload_json) VALUES ('thr_1', 'proj_1', '{}')",
            [],
        )?;
        drop(conn);

        // Unregistered cwd remains strictly unbound!
        let unreg = resolve_t3_projection_context(
            &random_cwd,
            Some(&fake_home),
            None,
            None,
            Some(&db_path),
            &vault_dir,
        );
        assert!(unreg.identity.is_none());
        assert_eq!(unreg.reason, "unmatched");

        // Registered workspace matches cleanly
        let reg = resolve_t3_projection_context(
            &registered_proj,
            Some(&fake_home),
            None,
            None,
            Some(&db_path),
            &vault_dir,
        );
        assert_eq!(reg.source.as_deref(), Some("t3-workspace"));
        assert_eq!(
            reg.identity.as_ref().map(|i| i.canonical_root()),
            Some(registered_proj.as_path())
        );

        // Thread-bound lookup with mismatched cwd is rejected
        let mismatch = resolve_t3_projection_context(
            &random_cwd,
            Some(&fake_home),
            None,
            Some("thr_1"),
            Some(&db_path),
            &vault_dir,
        );
        assert!(mismatch.identity.is_none());
        assert_eq!(mismatch.reason, "cwd_mismatch");

        // Distinct project IDs for the same root are ambiguous, even without a thread.
        Connection::open(&db_path)?.execute(
            "INSERT INTO projection_projects (project_id, workspace_root) VALUES ('proj_2', ?1)",
            [registered_proj.to_string_lossy().as_ref()],
        )?;
        for thread in [None, Some("thr_1")] {
            let ambiguous = resolve_t3_projection_context(
                &registered_proj,
                Some(&fake_home),
                None,
                thread,
                Some(&db_path),
                &vault_dir,
            );
            assert!(ambiguous.identity.is_none());
            assert_eq!(ambiguous.reason, "ambiguous");
        }

        Ok(())
    }

    #[test]
    fn rpc_jsonl_covers_all_methods_desktop_payloads_and_offline_reindex()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = TestDir::new("rpc")?;
        let vault_dir = root.0.join("vault");
        let proj = root.0.join("proj");
        fs::create_dir_all(&proj)?;
        let proj_str = proj.to_string_lossy().into_owned();

        let vault = MemoryVault::open_offline(&vault_dir)?;

        let input = [
            json!({ "id": 1, "method": "ping", "params": {} }),
            json!({
                "id": 2,
                "method": "listMemories",
                "params": { "projectRoot": proj_str, "scope": "project", "scopeFilter": "default", "limit": 500 }
            }),
            json!({
                "id": 3,
                "method": "saveMemory",
                "params": {
                    "projectRoot": proj_str,
                    "scope": "project",
                    "scopeFilter": "default",
                    "module": "constraints",
                    "title": "Never restart T3",
                    "content": "Always use hot reload instead of restarting T3."
                }
            }),
            json!({ "id": 4, "method": "getOverview", "params": { "projectRoot": proj_str } }),
            json!({ "id": 5, "method": "getMemoryHealth", "params": { "projectRoot": proj_str } }),
            json!({ "id": 6, "method": "getVectorStats", "params": { "projectRoot": proj_str } }),
            json!({ "id": 7, "method": "buildProjectMicroIndex", "params": { "projectRoot": proj_str } }),
            json!({ "id": 8, "method": "syncFromMarkdownIfChanged", "params": { "projectRoot": proj_str } }),
            json!({ "id": 9, "method": "consolidateMemories", "params": { "projectRoot": proj_str, "scope": "project", "scopeFilter": "default", "dryRun": true } }),
            json!({ "id": 10, "method": "reindexVectors", "params": { "projectRoot": proj_str } }),
        ]
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()?
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        rpc::run_memory_rpc(&vault, Cursor::new(input.as_bytes()), &mut out)?;
        let lines: Vec<Value> = std::str::from_utf8(&out)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(lines.len(), 10);
        assert_eq!(lines[0]["ok"], true);
        assert_eq!(lines[0]["result"]["ok"], true);
        assert!(lines[1]["result"]["items"].is_array());
        assert_eq!(lines[2]["result"]["ok"], true);
        assert_eq!(lines[2]["result"]["item"]["scope"], "shared");
        let mem_id = lines[2]["result"]["item"]["id"]
            .as_str()
            .ok_or("missing saved id")?
            .to_owned();
        assert_eq!(lines[3]["result"]["totalMemories"], 1);
        assert_eq!(lines[4]["result"]["total"], 1);
        assert_eq!(lines[5]["result"]["vectorStats"]["totalMemories"], 1);
        assert_eq!(lines[6]["result"]["ok"], true);
        assert_eq!(lines[7]["result"]["ok"], true);
        assert_eq!(lines[8]["result"]["ok"], true);
        // Offline reindex properly reports degraded failure (Wave 2 #13).
        assert_eq!(lines[9]["result"]["ok"], false);
        assert_eq!(lines[9]["result"]["degraded"], true);
        assert_eq!(lines[9]["result"]["failedCount"], 1);

        // Reject `_global` and unknown scopes strictly
        for bad_scope in [
            json!({ "projectRoot": proj_str, "scope": "_global" }),
            json!({ "projectRoot": proj_str, "scopeFilter": "_global" }),
            json!({ "projectRoot": proj_str, "scope": "unknown_scope" }),
        ] {
            let bad = rpc::handle_rpc_line(
                &vault,
                &json!({ "id": 99, "method": "listMemories", "params": bad_scope }).to_string(),
            );
            assert_eq!(bad["result"]["ok"], false);
        }

        // Delete & verify
        let del = rpc::handle_rpc_line(
            &vault,
            &json!({
                "id": 11,
                "method": "deleteMemory",
                "params": { "projectRoot": proj_str, "scope": "project", "id": mem_id }
            })
            .to_string(),
        );
        assert_eq!(del["result"]["deleted"], true);
        Ok(())
    }

    #[test]
    fn hook_fail_open_readonly_and_bench_smoke() -> Result<(), Box<dyn std::error::Error>> {
        let root = TestDir::new("hook-bench")?;
        let missing_vault = root.0.join("missing-vault");
        let missing_state = root.0.join("missing-state");
        let noop = hook_cmd::execute_hook_bytes(
            HookKind::SessionStart,
            b"{bad json",
            Some(&missing_vault),
            Some(&missing_state),
            None,
            None,
        );
        assert_eq!(noop, t3_protocol::hook::HookInjectOutput::silent_noop());
        assert!(
            !missing_vault.exists(),
            "hook must never create missing vault dir"
        );
        assert!(
            !missing_state.exists(),
            "hook must never create state dir on invalid input"
        );

        let report = bench::run_bench(16, 64)?;
        assert_eq!(report["ok"], true);
        assert_eq!(report["count"], 16);
        assert_eq!(report["dim"], 64);
        assert_eq!(report["hybridSearch"]["indexedVectors"], 16);
        Ok(())
    }

    #[test]
    fn version_and_assets_cli_commands_roundtrip_and_guard_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let ver = build_version_payload();
        assert_eq!(ver["ok"], true);
        assert_eq!(ver["binary"], "t3-hub");
        assert_eq!(ver["version"], embedded_version());
        assert_eq!(ver["capabilities"]["rustMemory"], true);
        assert_eq!(ver["capabilities"]["rustDaemon"], true);
        assert_eq!(ver["capabilities"]["embeddedAssets"], true);
        assert_eq!(ver["capabilities"]["supportsManualAgyProbeGate"], true);
        assert_eq!(ver["capabilities"]["gate"], true);
        assert_eq!(ver["capabilities"]["sync"], true);
        assert_eq!(ver["capabilities"]["hookStop"], true);
        assert_eq!(ver["capabilities"]["mcpMemoryOnly"], true);
        assert_eq!(ver["capabilities"]["retentionMaintenance"], true);
        assert_eq!(ver["assets"].as_array().map(Vec::len), Some(6));

        let hash_payload = build_assets_hash_payload();
        assert_eq!(hash_payload["ok"], true);
        assert_eq!(hash_payload["version"], embedded_version());
        assert_eq!(hash_payload["assets"], ver["assets"]);

        // Argument validation: missing --dest, plaintext --bridge-token rejected, half-specified
        // bridge, conflicting bridge flags, and missing --assemble.
        assert!(parse_assets_export_args(&[]).is_err());

        let rejected_plaintext = parse_assets_export_args(&[
            "--dest".to_owned(),
            "/tmp/x".to_owned(),
            "--assemble".to_owned(),
            "--bridge-url".to_owned(),
            "http://127.0.0.1:41234".to_owned(),
            "--bridge-token".to_owned(),
            "leaked-secret".to_owned(),
        ]);
        let Err(plaintext_err) = rejected_plaintext else {
            return Err("expected --bridge-token to be rejected".into());
        };
        assert!(plaintext_err.contains("--bridge-file"));
        assert!(plaintext_err.contains("--bridge-token-stdin"));

        let rejected_eq = parse_assets_export_args(&[
            "--dest".to_owned(),
            "/tmp/x".to_owned(),
            "--assemble".to_owned(),
            "--bridge-token=leaked-secret".to_owned(),
        ]);
        assert!(rejected_eq.is_err());

        assert!(
            parse_assets_export_args(&[
                "--dest".to_owned(),
                "/tmp/x".to_owned(),
                "--assemble".to_owned(),
                "--bridge-url".to_owned(),
                "http://127.0.0.1:41234".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_assets_export_args(&[
                "--dest".to_owned(),
                "/tmp/x".to_owned(),
                "--assemble".to_owned(),
                "--bridge-token-stdin".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_assets_export_args(&[
                "--dest".to_owned(),
                "/tmp/x".to_owned(),
                "--assemble".to_owned(),
                "--bridge-file".to_owned(),
                "/tmp/bridge.json".to_owned(),
                "--bridge-url".to_owned(),
                "http://127.0.0.1:41234".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_assets_export_args(&[
                "--dest".to_owned(),
                "/tmp/x".to_owned(),
                "--version".to_owned(),
                "2.0.0".to_owned(),
            ])
            .is_err()
        );

        let root = TestDir::new("assets-cli")?;

        // 1. --bridge-file (0600 JSON { url, token }) assembles cleanly.
        let bridge_json_path = root.0.join("hub-bridge.json");
        let root_guard = SafePathGuard::new(&root.0)?;
        root_guard.atomic_write_0600(
            Path::new("hub-bridge.json"),
            br#"{"url":"http://127.0.0.1:45678","token":"filetoken01234567","pid":1234}"#,
        )?;

        let dest_from_file = root.0.join("exported-from-file");
        let parsed_file = parse_assets_export_args(&[
            "--dest".to_owned(),
            dest_from_file.to_string_lossy().into_owned(),
            "--assemble".to_owned(),
            "--version".to_owned(),
            "2.3.4".to_owned(),
            "--bridge-file".to_owned(),
            bridge_json_path.to_string_lossy().into_owned(),
        ])
        .map_err(std::io::Error::other)?;
        let AssetsExportCliArgs::Run {
            dest: parsed_dest,
            assemble,
            version,
            bridge_source,
        } = parsed_file
        else {
            return Err("expected Run variant for --bridge-file".into());
        };
        let mut empty_stdin = Cursor::new(Vec::<u8>::new());
        let file_opts =
            resolve_assets_export_options(assemble, version, &bridge_source, &mut empty_stdin)
                .map_err(std::io::Error::other)?;
        let report_file = export_embedded_assets(&parsed_dest, file_opts.as_ref())?;
        assert!(report_file.assembled);
        assert_eq!(report_file.version, "2.3.4");
        assert_eq!(report_file.files.len(), 8);
        assert_eq!(
            t3_control::read_installed_version(&parsed_dest).as_deref(),
            Some("2.3.4")
        );
        let file_renderer = fs::read_to_string(parsed_dest.join("renderer-ui.js"))?;
        assert!(file_renderer.contains("http://127.0.0.1:45678"));
        assert!(file_renderer.contains("filetoken01234567"));

        // Non-0600 permissions and symlink --bridge-file must be rejected on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let loose_bridge = root.0.join("loose-bridge.json");
            fs::write(
                &loose_bridge,
                br#"{"url":"http://127.0.0.1:45678","token":"loosetoken012345"}"#,
            )?;
            fs::set_permissions(&loose_bridge, fs::Permissions::from_mode(0o644))?;
            assert!(read_bridge_file(&loose_bridge).is_err());

            let sym_bridge = root.0.join("sym-bridge.json");
            symlink(&bridge_json_path, &sym_bridge)?;
            assert!(read_bridge_file(&sym_bridge).is_err());
        }

        // 2. --bridge-url + --bridge-token-stdin assembles cleanly from single-line stdin.
        let dest_from_stdin = root.0.join("exported-from-stdin");
        let parsed_stdin = parse_assets_export_args(&[
            "--dest".to_owned(),
            dest_from_stdin.to_string_lossy().into_owned(),
            "--assemble".to_owned(),
            "--version".to_owned(),
            "2.3.5".to_owned(),
            "--bridge-url".to_owned(),
            "http://127.0.0.1:45679".to_owned(),
            "--bridge-token-stdin".to_owned(),
        ])
        .map_err(std::io::Error::other)?;
        let AssetsExportCliArgs::Run {
            dest: stdin_dest,
            assemble: stdin_assemble,
            version: stdin_version,
            bridge_source: stdin_bridge_source,
        } = parsed_stdin
        else {
            return Err("expected Run variant for --bridge-token-stdin".into());
        };
        let mut token_stdin = Cursor::new(b"stdintoken98765432\nignored-second-line\n".to_vec());
        let stdin_opts = resolve_assets_export_options(
            stdin_assemble,
            stdin_version,
            &stdin_bridge_source,
            &mut token_stdin,
        )
        .map_err(std::io::Error::other)?;
        let report_stdin = export_embedded_assets(&stdin_dest, stdin_opts.as_ref())?;
        assert!(report_stdin.assembled);
        assert_eq!(report_stdin.version, "2.3.5");
        assert_eq!(report_stdin.files.len(), 8);
        let stdin_renderer = fs::read_to_string(stdin_dest.join("renderer-ui.js"))?;
        assert!(stdin_renderer.contains("http://127.0.0.1:45679"));
        assert!(stdin_renderer.contains("stdintoken98765432"));
        assert!(!stdin_renderer.contains("ignored-second-line"));

        // Empty stdin token must fail.
        let mut blank_stdin = Cursor::new(b"   \n".to_vec());
        assert!(read_bridge_token_from_reader(&mut blank_stdin).is_err());

        Ok(())
    }

    #[test]
    fn parse_mcp_args_rejects_flag_swallowed_as_value() {
        let s = |items: &[&str]| items.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        assert!(parse_mcp_args(&s(&["--project-root", "--memory-only"])).is_err());
        assert!(parse_mcp_args(&s(&["--vault-dir", "--hub-dir", "/tmp/hub"])).is_err());
        assert!(parse_mcp_args(&s(&["--hub-dir", "-h"])).is_err());
        assert!(parse_mcp_args(&s(&["--embed-url", "   "])).is_err());
        assert_eq!(
            parse_mcp_args(&s(&["--memory-only", "--project-root", "/tmp/demo"])),
            Ok(McpCliArgs::Run {
                project_root: Some(PathBuf::from("/tmp/demo")),
                vault_dir: None,
                hub_dir_override: None,
                embed_url: None,
                memory_only: true,
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn parse_daemon_http_socket_and_ready_json_payload() -> Result<(), Box<dyn std::error::Error>> {
        let s = |items: &[&str]| items.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        assert!(parse_daemon_args(&s(&["--http-socket"])).is_err());
        assert!(parse_daemon_args(&s(&["--http-socket", "   "])).is_err());
        assert!(parse_daemon_args(&s(&["--http-socket", "--ready-json"])).is_err());

        let root = TestDir::new("hs")?;
        let hub_dir = root.0.join("h");
        let run_dir = root.0.join("r");
        let http_sock = run_dir.join("h.sock");
        let parsed = parse_daemon_args(&s(&[
            "--hub-dir",
            &hub_dir.to_string_lossy(),
            "--run-dir",
            &run_dir.to_string_lossy(),
            "--http-socket",
            &http_sock.to_string_lossy(),
            "--embed-url",
            "offline",
            "--ready-json",
        ]))
        .map_err(io::Error::other)?;
        let DaemonCliArgs::Run {
            mut cfg,
            ready_json,
        } = parsed
        else {
            return Err("expected DaemonCliArgs::Run".into());
        };
        assert!(ready_json);
        assert_eq!(cfg.http_socket_path.as_deref(), Some(http_sock.as_path()));
        cfg.home_dir = root.0.clone();
        cfg.plugin_dir = root.0.join("hud");
        cfg.builtin_plugins_dir = root.0.join("builtin");
        cfg.force_offline_embed = true;
        cfg.enable_retention_maintenance = false;

        let handle = HubDaemon::start(*cfg)?;
        let payload = build_daemon_ready_payload(&handle);
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["url"], "");
        assert_eq!(
            payload["httpSocketPath"].as_str(),
            handle
                .http_socket_path()
                .map(|p| p.to_string_lossy().into_owned())
                .as_deref()
        );
        handle.shutdown();
        Ok(())
    }
}
