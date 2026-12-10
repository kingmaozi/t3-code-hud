//! Dots Cloud Relay subcommands (`t3-hub relay`).
//!
//! Sync-First Rust implementation of core `t3-dots-relay.mjs` capabilities:
//! policy/ledger governance, secret scanning, local-diff packaging & chunk verification,
//! and dispatch/watch state machine with fail-closed channel guards.

pub mod chunks;
pub mod classify;
pub mod dispatch_reserve;
pub mod io_lock;
pub mod ledger;
pub mod pack;
pub mod pack_emit;
pub mod pack_git;
pub mod policy;
pub mod policy_cmds;
pub mod proc_exec;
pub mod receipt;
pub mod secrets;
pub mod socket_client;
pub mod state_machine;
pub mod state_merge;
pub mod transport;
pub mod util;
pub mod watch_cmd;
pub mod watch_finalize;
pub mod watch_loop;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_adversarial;
#[cfg(test)]
mod tests_adversarial_b;

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{self, Write};
use std::process::ExitCode;
use util::sanitize_short_reason;

// Aligned exit codes (matching t3-dots-relay.mjs EXIT_CODES)
pub const EXIT_OK: u8 = 0;
pub const EXIT_ERROR: u8 = 2;
pub const EXIT_NEEDS_INTERACTION: u8 = 3;
pub const EXIT_TIMEOUT: u8 = 4;
pub const EXIT_CHANNEL_UNAVAILABLE: u8 = 5;
pub const EXIT_REPO_FORBIDDEN: u8 = 10;
pub const EXIT_SECRET_DETECTED: u8 = 11;
pub const EXIT_EMERGENCY_STOP: u8 = 12;
pub const EXIT_NORMAL_MODE: u8 = 13;
pub const EXIT_SHARED_QUOTA: u8 = 14;
pub const EXIT_WRITE_FROZEN: u8 = 15;
pub const EXIT_WIP_BACKPRESSURE: u8 = 16;
pub const EXIT_PATH_VIOLATION: u8 = 17;
pub const EXIT_JUMPBOX_UNSAFE: u8 = 18;

const HELP_TEXT: &str = r#"t3-hub relay — Fusion 模式（t3-fusion-sentinel）机判与哨兵继电器

Commands:
  mode [normal|fusion] [--quota-mode independent|shared]
  stop [--reason <text>]
  resume
  status
  check-repo <owner/repo> --lane <advisor|coding|pure-test|review>
  scan-secrets <file>
  pack-local-diff --repo <owner/repo> --lane <review|advisor> --git-dir <path> --title <title> [--goal <text>] [--base <ref>] [--files "a,b"] [--max-bytes 52000] [--out <path>] [--chunk-dir <dir>] [--chunk-bytes 24576] [--max-chunks 6]
  verify-chunks --manifest <manifest.json> --chunks-dir <dir>
  wip list
  wip add --id <id> --repo <owner/repo> --branch <branch> [--lane coding|pure-test] [--created-at <iso>]
  wip done --id <id> [--repo <owner/repo>]
  reconcile --task-id <id> [--repo <owner/repo>] [--clear-freeze] [--mark-done]
  dispatch --repo <owner/repo> --lane <lane> --message-file <path> --key <key> [--task-id <id>] [--branch <branch>] [--conversation <id>] [--state-file <path>] [--poll-ms 15000] [--deadline-min <15|30>] [--deadline-ms <ms>] [--send-only] [--fetch-receipt] [--keep-open]
  watch --state-file <path> [--conversation <id>] [--lane <lane>] [--poll-ms 15000] [--deadline-min <15|30>] [--deadline-ms <ms>] [--extend-deadline-min <N>] [--fetch-receipt] [--keep-open]
"#;

#[derive(Debug, Clone)]
pub struct RelayError {
    pub code: String,
    pub message: String,
    pub exit_code: u8,
    pub findings: Option<Vec<Value>>,
    pub fallback: Option<String>,
}

impl RelayError {
    pub fn new(code: &str, message: impl Into<String>, exit_code: u8) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            exit_code,
            findings: None,
            fallback: None,
        }
    }

    pub fn with_findings(mut self, findings: Vec<Value>) -> Self {
        self.findings = Some(findings);
        self
    }

    pub fn with_fallback(mut self, fallback: &str) -> Self {
        self.fallback = Some(fallback.to_owned());
        self
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("ok".to_owned(), json!(false));
        obj.insert("code".to_owned(), json!(self.code));
        obj.insert(
            "error".to_owned(),
            json!(sanitize_short_reason(&self.message, 300)),
        );
        if let Some(ref f) = self.findings {
            obj.insert("findings".to_owned(), Value::Array(f.clone()));
        }
        if let Some(ref fb) = self.fallback {
            obj.insert("fallback".to_owned(), json!(fb));
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone)]
pub enum FlagValue {
    Bool(bool),
    Str(String),
}

#[derive(Debug, Clone, Default)]
pub struct ParsedFlags {
    pub positional: Vec<String>,
    pub flags: HashMap<String, FlagValue>,
}

impl ParsedFlags {
    pub fn parse(args: &[String]) -> Self {
        let mut positional = Vec::new();
        let mut flags = HashMap::new();
        let mut i = 0;
        while i < args.len() {
            let tok = &args[i];
            if let Some(rest) = tok.strip_prefix("--") {
                if let Some((k, v)) = rest.split_once('=') {
                    flags.insert(k.to_owned(), FlagValue::Str(v.to_owned()));
                } else if let Some(next) = args.get(i + 1)
                    && !next.starts_with("--")
                {
                    flags.insert(rest.to_owned(), FlagValue::Str(next.clone()));
                    i += 1;
                } else {
                    flags.insert(rest.to_owned(), FlagValue::Bool(true));
                }
            } else {
                positional.push(tok.clone());
            }
            i += 1;
        }
        Self { positional, flags }
    }

    pub fn has_flag(&self, name: &str) -> bool {
        self.flags.contains_key(name)
    }

    pub fn has_truthy(&self, name: &str) -> bool {
        match self.flags.get(name) {
            Some(FlagValue::Bool(b)) => *b,
            Some(FlagValue::Str(s)) => !s.is_empty() && s != "false",
            None => false,
        }
    }

    pub fn get_str(&self, name: &str) -> Option<&str> {
        match self.flags.get(name) {
            Some(FlagValue::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn parse_poll_ms(&self, default_val: u64) -> Result<u64, RelayError> {
        match self.flags.get("poll-ms") {
            None => Ok(default_val),
            Some(FlagValue::Bool(_)) => Err(RelayError::new(
                "INVALID_TIME_PARAM",
                format!(
                    "--poll-ms must be a finite number in [{}, {}]",
                    policy::MIN_POLL_MS,
                    policy::MAX_POLL_MS
                ),
                EXIT_ERROR,
            )),
            Some(FlagValue::Str(s)) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err(RelayError::new(
                        "INVALID_TIME_PARAM",
                        format!(
                            "--poll-ms must be a finite number in [{}, {}]",
                            policy::MIN_POLL_MS,
                            policy::MAX_POLL_MS
                        ),
                        EXIT_ERROR,
                    ));
                }
                policy::validate_poll_ms(Some(trimmed), default_val)
            }
        }
    }

    pub fn require_string(&self, name: &str, required: bool) -> Result<Option<String>, RelayError> {
        match self.flags.get(name) {
            None => {
                if required {
                    Err(RelayError::new(
                        "INVALID_FLAG_VALUE",
                        format!("Option --{name} is required"),
                        EXIT_ERROR,
                    ))
                } else {
                    Ok(None)
                }
            }
            Some(FlagValue::Str(s)) if !s.trim().is_empty() => Ok(Some(s.trim().to_owned())),
            Some(_) => Err(RelayError::new(
                "INVALID_FLAG_VALUE",
                format!("Option --{name} requires a non-empty value"),
                EXIT_ERROR,
            )),
        }
    }

    pub fn parse_strict_bool(&self, name: &str, default_val: bool) -> Result<bool, RelayError> {
        match self.flags.get(name) {
            None => Ok(default_val),
            Some(FlagValue::Bool(true)) => Ok(true),
            Some(FlagValue::Str(s)) if s == "true" => Ok(true),
            Some(FlagValue::Str(s)) if s == "false" => Ok(false),
            Some(FlagValue::Bool(false)) => Ok(false),
            Some(FlagValue::Str(s)) => Err(RelayError::new(
                "INVALID_FLAG_VALUE",
                format!(
                    "Boolean option --{name} only accepts bare flag or explicit \"true\"/\"false\" (got \"{}\")",
                    sanitize_short_reason(s, 40)
                ),
                EXIT_ERROR,
            )),
        }
    }

    pub fn parse_optional_pos_u64(
        &self,
        name: &str,
        error_code: &str,
    ) -> Result<Option<u64>, RelayError> {
        match self.flags.get(name) {
            None => Ok(None),
            Some(FlagValue::Bool(_)) => Err(RelayError::new(
                error_code,
                format!("Option --{name} must be a positive integer"),
                EXIT_ERROR,
            )),
            Some(FlagValue::Str(s)) => {
                let trimmed = s.trim();
                let valid_digits = !trimmed.is_empty()
                    && !trimmed.starts_with('0')
                    && trimmed.bytes().all(|b| b.is_ascii_digit());
                if !valid_digits {
                    return Err(RelayError::new(
                        error_code,
                        format!(
                            "Option --{name} must be a positive integer (got \"{}\")",
                            sanitize_short_reason(s, 40)
                        ),
                        EXIT_ERROR,
                    ));
                }
                let parsed = trimmed.parse::<u64>().map_err(|_| {
                    RelayError::new(
                        error_code,
                        format!("Option --{name} must be a positive integer"),
                        EXIT_ERROR,
                    )
                })?;
                if parsed == 0 {
                    return Err(RelayError::new(
                        error_code,
                        format!("Option --{name} must be a positive integer"),
                        EXIT_ERROR,
                    ));
                }
                Ok(Some(parsed))
            }
        }
    }
}

fn emit_json(val: &Value, exit_code: u8) -> ExitCode {
    let rendered = match serde_json::to_string_pretty(val) {
        Ok(s) => s,
        Err(err) => format!(r#"{{"ok":false,"code":"SERIALIZE_ERROR","error":"{err}"}}"#),
    };
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{rendered}");
    let _ = out.flush();
    ExitCode::from(exit_code)
}

pub fn run_relay_cmd(args: &[String]) -> ExitCode {
    let parsed = ParsedFlags::parse(args);
    let cmd = parsed.positional.first().map(String::as_str);
    if cmd.is_none() || cmd == Some("help") || cmd == Some("-h") || parsed.has_flag("help") {
        let mut out = io::stdout().lock();
        let _ = write!(out, "{HELP_TEXT}");
        let _ = out.flush();
        return ExitCode::from(EXIT_OK);
    }

    let result = match cmd.unwrap_or("") {
        "mode" => policy::cmd_mode(&parsed),
        "stop" => policy::cmd_stop(&parsed),
        "resume" => policy::cmd_resume(),
        "status" => policy::cmd_status(),
        "check-repo" => policy::cmd_check_repo(&parsed),
        "scan-secrets" => {
            let target = parsed
                .positional
                .get(1)
                .map(String::as_str)
                .or_else(|| parsed.get_str("file"));
            secrets::cmd_scan_secrets(target)
        }
        "pack-local-diff" => pack::cmd_pack_local_diff(&parsed),
        "verify-chunks" => pack::cmd_verify_chunks(&parsed),
        "wip" => policy::cmd_wip(&parsed),
        "reconcile" => policy::cmd_reconcile(&parsed),
        "dispatch" => state_machine::cmd_dispatch(&parsed),
        "watch" => state_machine::cmd_watch(&parsed),
        other => Err(RelayError::new(
            "UNKNOWN_COMMAND",
            format!("Unknown command: {other}"),
            EXIT_ERROR,
        )),
    };

    match result {
        Ok((payload, code)) => emit_json(&payload, code),
        Err(err) => emit_json(&err.to_json(), err.exit_code),
    }
}
