//! Fail-open CLI runner for `t3-hub hook session-start` and `t3-hub hook pre-invocation`.
//!
//! Strictly validates stdin JSON and project identity BEFORE opening the vault,
//! opens SQLite with `MemoryVault::open_readonly_offline` (zero DDL, zero migrations,
//! zero orphan cleanup, zero directory/file creation when absent), and executes
//! `search_readonly_with_identity` (zero write locks, zero Markdown sync).

use crate::adapter::{VaultMemoryAdapter, default_vault_dir};
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use t3_core::VerifiedProjectIdentity;
use t3_mcp::{MIN_PRE_INVOCATION_PROMPT_CHARS, run_pre_invocation_with_host, run_session_start};
use t3_memory::MemoryVault;
use t3_protocol::hook::{HookInjectOutput, PreInvocationPayload, SessionStartPayload};

const MAX_HOOK_STDIN_BYTES: u64 = 1024 * 1024;

/// Hook trigger mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// `SessionStart` silent memory context injection.
    SessionStart,
    /// `UserPromptSubmit` / `PreToolUse` silent recall injection.
    PreInvocation,
}

enum ParsedHookInput {
    SessionStart(SessionStartPayload),
    PreInvocation {
        payload: PreInvocationPayload,
        host: Option<String>,
    },
}

fn parse_and_validate_hook_input(kind: HookKind, stdin_bytes: &[u8]) -> Option<ParsedHookInput> {
    let json_str = std::str::from_utf8(stdin_bytes)
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    match kind {
        HookKind::SessionStart => {
            let payload: SessionStartPayload = serde_json::from_str(json_str).ok()?;
            verify_hook_project_candidate(payload.project_root.as_deref(), payload.cwd.as_deref())?;
            Some(ParsedHookInput::SessionStart(payload))
        }
        HookKind::PreInvocation => {
            let raw: Value = serde_json::from_str(json_str).ok()?;
            let host = raw
                .get("host")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let payload: PreInvocationPayload = serde_json::from_value(raw).ok()?;
            let prompt = payload.prompt.as_deref().map(str::trim)?;
            if prompt.chars().count() < MIN_PRE_INVOCATION_PROMPT_CHARS {
                return None;
            }
            verify_hook_project_candidate(payload.project_root.as_deref(), payload.cwd.as_deref())?;
            Some(ParsedHookInput::PreInvocation { payload, host })
        }
    }
}

fn verify_hook_project_candidate(
    explicit_root: Option<&str>,
    cwd: Option<&str>,
) -> Option<VerifiedProjectIdentity> {
    let candidate = explicit_root
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| cwd.map(str::trim).filter(|s| !s.is_empty()))?;
    let p = Path::new(candidate);
    if !p.is_absolute() {
        return None;
    }
    let identity = VerifiedProjectIdentity::bind(p).ok()?;
    identity.verify_unchanged().ok()?;
    Some(identity)
}

/// Runs a 100% read-only silent recall hook, returning a [`HookInjectOutput`] and
/// failing open to [`HookInjectOutput::silent_noop`] on every error path.
#[must_use]
pub fn execute_hook_bytes(
    kind: HookKind,
    stdin_bytes: &[u8],
    vault_dir: Option<&Path>,
    state_dir: Option<&Path>,
) -> HookInjectOutput {
    // 1. Parse and validate hook stdin JSON BEFORE touching the vault or state dir.
    let Some(parsed) = parse_and_validate_hook_input(kind, stdin_bytes) else {
        return HookInjectOutput::silent_noop();
    };

    let resolved_vault = vault_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_vault_dir);

    // 2. Strictly read-only fast path: if vault DB does not exist (or is a symlink),
    //    return silent_noop immediately without creating any directories or files.
    let db_path = resolved_vault.join("index.sqlite");
    let Ok(db_meta) = fs::symlink_metadata(&db_path) else {
        return HookInjectOutput::silent_noop();
    };
    if db_meta.file_type().is_symlink() || !db_meta.file_type().is_file() {
        return HookInjectOutput::silent_noop();
    }

    // 3. Open vault strictly read-only offline (SQLITE_OPEN_READ_ONLY, 0 DDL, 0 migrations).
    let Ok(vault) = MemoryVault::open_readonly_offline(&resolved_vault) else {
        return HookInjectOutput::silent_noop();
    };

    let resolved_state: PathBuf = state_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| resolved_vault.join("_state"));
    if !resolved_state.is_dir() && fs::create_dir_all(&resolved_state).is_err() {
        return HookInjectOutput::silent_noop();
    }

    // VaultMemoryAdapter dispatches to `search_readonly_with_identity` whenever `vault.is_read_only()`.
    let adapter = VaultMemoryAdapter::new(Arc::new(vault));

    match parsed {
        ParsedHookInput::SessionStart(payload) => {
            run_session_start(&payload, &adapter, &resolved_state)
        }
        ParsedHookInput::PreInvocation { payload, host } => {
            run_pre_invocation_with_host(&payload, host.as_deref(), &adapter, &resolved_state)
        }
    }
}

/// Reads bounded stdin bytes, runs the hook, and prints JSON to stdout.
///
/// Always fails open (prints `HookInjectOutput::silent_noop()`) and never returns an error.
pub fn run_hook_cli(kind: HookKind, vault_dir: Option<&Path>, state_dir: Option<&Path>) {
    let mut buf = Vec::new();
    let read_ok = io::stdin()
        .take(MAX_HOOK_STDIN_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .is_ok()
        && (buf.len() as u64) <= MAX_HOOK_STDIN_BYTES;

    let output = if read_ok {
        execute_hook_bytes(kind, &buf, vault_dir, state_dir)
    } else {
        HookInjectOutput::silent_noop()
    };

    let serialized = serde_json::to_string(&output)
        .unwrap_or_else(|_| r#"{"continue":true,"suppressOutput":true}"#.to_owned());
    println!("{serialized}");
}
