//! Unified T3 Hub all-in-one CLI binary (`t3-hub`).
//!
//! Subcommands:
//! - `t3-hub --version` / `-V`
//! - `t3-hub mcp [--project <path> | --project-root <path>] [--vault <dir> | --vault-dir <dir>] [--embed-url <url>]`
//! - `t3-hub hook session-start [--vault <dir> | --vault-dir <dir>] [--state-dir <dir>]`
//! - `t3-hub hook pre-invocation [--vault <dir> | --vault-dir <dir>] [--state-dir <dir>]`
//! - `t3-hub memory rpc [--vault <dir> | --vault-dir <dir>] [--embed-url <url>]`
//! - `t3-hub memory <search|save|overview|health|vector-stats|delete|rollback> [flags]`
//! - `t3-hub daemon [--hub-dir <path>] [--run-dir <path>] [--vault <path>] [--builtin-plugins <path>] [--socket <path>] [--http-port <port>] [--watch-pid <pid>] [--desktop-origin <origin>] [--loopback-origin <origin>] [--ready-json]`
//! - `t3-hub status [--socket <path>] [--run-dir <path>]`
//! - `t3-hub bench [--count 1000] [--dim 768]`

mod adapter;
mod bench;
mod hook_cmd;
mod rpc;

use adapter::{
    LocalPlanBackend, LocalSkillBackend, VaultMemoryAdapter, default_hub_dir, default_vault_dir,
    open_vault, resolve_mcp_binding,
};
use hook_cmd::{HookKind, run_hook_cli};
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use t3_daemon::{DaemonConfig, HubDaemon, install_signal_handlers, uds_call};
use t3_mcp::McpServer;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            println!("t3-hub {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") | None => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("mcp") => run_mcp_cmd(&args[1..]),
        Some("hook") => run_hook_dispatch(&args[1..]),
        Some("memory") => run_memory_cmd(&args[1..]),
        Some("daemon") => run_daemon_cmd(&args[1..]),
        Some("status") => run_status_cmd(&args[1..]),
        Some("bench") => run_bench_cmd(&args[1..]),
        Some(other) => {
            eprintln!("t3-hub: unknown subcommand: {other}");
            ExitCode::from(2)
        }
    }
}

fn print_help() {
    println!(
        "t3-hub {} (modules: {}, mcp-tools: {}, memory: {}, mcp: {}, jsonrpc: {})",
        env!("CARGO_PKG_VERSION"),
        t3_core::MODULES.len(),
        t3_mcp::active_tools().len(),
        t3_memory::CRATE_VERSION,
        t3_mcp::CRATE_VERSION,
        t3_protocol::mcp::JSONRPC_VERSION,
    );
    println!("Usage:");
    println!("  t3-hub --version | -V");
    println!(
        "  t3-hub mcp [--project <path> | --project-root <path>] [--vault <dir> | --vault-dir <dir>] [--embed-url <url>]"
    );
    println!("  t3-hub hook session-start [--vault <dir> | --vault-dir <dir>] [--state-dir <dir>]");
    println!(
        "  t3-hub hook pre-invocation [--vault <dir> | --vault-dir <dir>] [--state-dir <dir>]"
    );
    println!("  t3-hub memory rpc [--vault <dir> | --vault-dir <dir>] [--embed-url <url>]");
    println!(
        "  t3-hub memory <search|save|overview|health|vector-stats|delete|rollback> [--vault <dir> | --vault-dir <dir>] [--embed-url <url>] [options]"
    );
    println!(
        "  t3-hub daemon [--hub-dir <path>] [--run-dir <path>] [--vault <path>] [--builtin-plugins <path>] [--socket <path>] [--http-port <port>] [--watch-pid <pid>] [--desktop-origin <origin>] [--loopback-origin <origin>] [--ready-json]"
    );
    println!("  t3-hub status [--socket <path>] [--run-dir <path>]");
    println!("  t3-hub bench [--count 1000] [--dim 768]");
}

fn next_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn run_mcp_cmd(args: &[String]) -> ExitCode {
    let mut project_root: Option<PathBuf> = None;
    let mut vault_dir: Option<PathBuf> = None;
    let mut embed_url: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--project-root" | "--project" => {
                let flag = args[i].as_str();
                match next_arg(args, &mut i, flag) {
                    Ok(v) => project_root = Some(PathBuf::from(v)),
                    Err(err) => {
                        eprintln!("t3-hub mcp: {err}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--vault-dir" | "--vault" => {
                let flag = args[i].as_str();
                match next_arg(args, &mut i, flag) {
                    Ok(v) => vault_dir = Some(PathBuf::from(v)),
                    Err(err) => {
                        eprintln!("t3-hub mcp: {err}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--embed-url" => match next_arg(args, &mut i, "--embed-url") {
                Ok(v) => embed_url = Some(v),
                Err(err) => {
                    eprintln!("t3-hub mcp: {err}");
                    return ExitCode::from(2);
                }
            },
            "--memory-only" => {
                // Accepted for drop-in compatibility with legacy `t3-mcp-router --memory-only`.
            }
            "--help" | "-h" => {
                println!(
                    "Usage: t3-hub mcp [--project <path> | --project-root <path>] [--vault <dir> | --vault-dir <dir>] [--embed-url <url>]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("t3-hub mcp: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let resolved_vault = vault_dir.unwrap_or_else(default_vault_dir);
    let vault = match open_vault(Some(&resolved_vault), embed_url.as_deref(), false) {
        Ok(v) => Arc::new(v),
        Err(err) => {
            eprintln!("t3-hub mcp: failed to open memory vault: {err}");
            return ExitCode::from(1);
        }
    };

    let resolution = resolve_mcp_binding(project_root.as_deref(), vault.vault_dir());
    let bound_root_str = resolution
        .identity
        .as_ref()
        .map(|id| id.canonical_root().to_string_lossy().into_owned());
    let hub_dir = default_hub_dir();
    let plan_backend = LocalPlanBackend::new(hub_dir.join("task-plans"), bound_root_str);
    let skill_backend = LocalSkillBackend::new(hub_dir.clone());

    let mut server = McpServer::new(
        resolution.identity,
        Box::new(VaultMemoryAdapter::new(vault)),
    )
    .with_binding_meta(resolution.source, resolution.reason)
    .with_hub_dir(hub_dir)
    .with_plan_backend(Box::new(plan_backend))
    .with_skill_backend(Box::new(skill_backend))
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
        _ => {
            // Fail-open even on malformed hook subcommand.
            println!(r#"{{"continue":true,"suppressOutput":true}}"#);
            return ExitCode::SUCCESS;
        }
    };

    let mut vault_dir: Option<PathBuf> = None;
    let mut state_dir: Option<PathBuf> = None;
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
            _ => {}
        }
        i += 1;
    }

    run_hook_cli(kind, vault_dir.as_deref(), state_dir.as_deref());
    ExitCode::SUCCESS
}

fn run_memory_cmd(args: &[String]) -> ExitCode {
    let Some(subcmd) = args.first().map(String::as_str) else {
        eprintln!(
            "t3-hub memory: missing subcommand (expected rpc|search|save|overview|health|vector-stats|delete|rollback)"
        );
        return ExitCode::from(2);
    };
    if matches!(subcmd, "--help" | "-h") {
        print_help();
        return ExitCode::SUCCESS;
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

fn run_daemon_cmd(args: &[String]) -> ExitCode {
    let mut cfg = DaemonConfig::from_env();
    let mut explicit_hub_dir = false;
    let mut explicit_run_dir = false;
    let mut explicit_vault = false;
    let mut explicit_socket = false;
    let mut ready_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--hub-dir" => match next_arg(args, &mut i, "--hub-dir") {
                Ok(v) => {
                    cfg.hub_dir = PathBuf::from(v);
                    explicit_hub_dir = true;
                }
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--run-dir" => match next_arg(args, &mut i, "--run-dir") {
                Ok(v) => {
                    cfg.run_dir = PathBuf::from(v);
                    explicit_run_dir = true;
                }
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--vault" | "--vault-dir" => {
                let flag = args[i].as_str();
                match next_arg(args, &mut i, flag) {
                    Ok(v) => {
                        cfg.vault_dir = PathBuf::from(v);
                        explicit_vault = true;
                    }
                    Err(err) => {
                        eprintln!("t3-hub daemon: {err}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--builtin-plugins" => match next_arg(args, &mut i, "--builtin-plugins") {
                Ok(v) => cfg.builtin_plugins_dir = PathBuf::from(v),
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--socket" => match next_arg(args, &mut i, "--socket") {
                Ok(v) => {
                    cfg.socket_path = PathBuf::from(v);
                    explicit_socket = true;
                }
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--http-port" => match next_arg(args, &mut i, "--http-port") {
                Ok(raw) => match raw.parse::<u16>() {
                    Ok(port) => cfg.http_port = port,
                    Err(_) => {
                        eprintln!("t3-hub daemon: invalid --http-port: {raw}");
                        return ExitCode::from(2);
                    }
                },
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--watch-pid" => match next_arg(args, &mut i, "--watch-pid") {
                Ok(raw) => match raw.parse::<u32>() {
                    Ok(pid) => cfg.watch_pid = (pid > 0).then_some(pid),
                    Err(_) => {
                        eprintln!("t3-hub daemon: invalid --watch-pid: {raw}");
                        return ExitCode::from(2);
                    }
                },
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--desktop-origin" => match next_arg(args, &mut i, "--desktop-origin") {
                Ok(v) => cfg.desktop_origin = Some(v),
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--loopback-origin" => match next_arg(args, &mut i, "--loopback-origin") {
                Ok(v) => cfg.loopback_origin = Some(v),
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--embed-url" => match next_arg(args, &mut i, "--embed-url") {
                Ok(v) => cfg.embed_url = Some(v),
                Err(err) => {
                    eprintln!("t3-hub daemon: {err}");
                    return ExitCode::from(2);
                }
            },
            "--ready-json" => {
                ready_json = true;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: t3-hub daemon [--hub-dir <path>] [--run-dir <path>] [--vault <path>] [--builtin-plugins <path>] [--socket <path>] [--http-port <port>] [--watch-pid <pid>] [--desktop-origin <origin>] [--loopback-origin <origin>] [--ready-json]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("t3-hub daemon: unknown argument: {other}");
                return ExitCode::from(2);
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

    install_signal_handlers();
    let handle = match HubDaemon::start(cfg) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("t3-hub daemon: failed to start: {err}");
            return ExitCode::from(1);
        }
    };

    if ready_json {
        let ready = serde_json::json!({
            "ok": true,
            "pid": handle.pid(),
            "url": handle.http_url(),
            "token": handle.token(),
            "socketPath": handle.socket_path().to_string_lossy(),
        });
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
    let mut count: usize = 1000;
    let mut dim: usize = 768;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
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
                println!("Usage: t3-hub bench [--count 1000] [--dim 768]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("t3-hub bench: unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    match bench::run_bench(count, dim) {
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

        // tools/list returns 8 tools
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
        assert_eq!(tools.len(), 8);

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
}
