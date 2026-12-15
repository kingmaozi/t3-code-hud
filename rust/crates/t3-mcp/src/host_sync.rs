//! Lossless multi-host MCP configuration synchronizer.
//!
//! - **TOML hosts** (e.g., Codex `~/.codex/config.toml` -> `[mcp_servers.t3_hub]`):
//!   mutated in-place via `toml_edit::DocumentMut`, preserving 100% of user
//!   comments, blank lines, other MCP servers, model/effort settings, and auth.
//! - **JSON hosts** (e.g., Claude / AGY `mcp_config.json` -> `mcpServers.t3_hub`):
//!   updates only the managed `t3_hub` entry while preserving all other entries
//!   and rejecting overwrites of non-managed / conflicting custom entries.
//! - **Strict ownership & CAS**: managed entries must match the normalized binary
//!   path or known legacy managed binary + argument signature inside the expected
//!   install directory, and every write verifies `(mtime_ns, sha256)` CAS against
//!   the read snapshot before publishing atomically through [`SafePathGuard`].

use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use t3_core::fs_guard::SafePathGuard;
use t3_core::{T3Error, T3Result, sha256_hex};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

/// Default MCP server table/object key managed by T3 Hub.
pub const DEFAULT_SERVER_NAME: &str = "t3_hub";

/// Maximum configuration file size read during host sync (2 MiB).
pub const MAX_HOST_CONFIG_BYTES: u64 = 2 * 1024 * 1024;

/// Target host configuration serialization format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostConfigFormat {
    /// Codex-style TOML document (`[mcp_servers.<name>]`).
    Toml,
    /// Claude / AGY-style JSON document (`mcpServers.<name>`).
    Json,
}

/// Desired stdio MCP server entry specification to synchronize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerSpec {
    /// Server key name (defaults to `"t3_hub"`).
    pub server_name: String,
    /// Executable command path.
    pub command: String,
    /// Command-line arguments.
    pub args: Vec<String>,
    /// Optional environment variables required by the server entry.
    pub env: BTreeMap<String, String>,
}

impl McpServerSpec {
    /// Creates a new specification targeting [`DEFAULT_SERVER_NAME`].
    #[must_use]
    pub fn new(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            server_name: DEFAULT_SERVER_NAME.to_owned(),
            command: command.into(),
            args,
            env: BTreeMap::new(),
        }
    }

    /// Overrides the server key name.
    #[must_use]
    pub fn with_server_name(mut self, name: impl Into<String>) -> Self {
        self.server_name = name.into();
        self
    }

    /// Attaches environment variables to the server entry.
    #[must_use]
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }
}

/// Outcome of a host configuration sync or removal attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Newly inserted the managed MCP server entry.
    Inserted,
    /// Updated an existing managed MCP server entry in place.
    Updated,
    /// Existing managed entry already matched the specification; no write occurred.
    Unchanged,
    /// Removed an existing managed MCP server entry.
    Removed,
    /// Entry was already absent during removal; no write occurred.
    AlreadyAbsent,
    /// Refused to modify or delete a non-managed or conflicting custom entry.
    Conflict {
        /// Human-readable reason explaining why the entry was preserved.
        reason: String,
    },
}

/// Synchronizes (inserts or updates) `spec` into a host config file under `anchor_dir`.
pub fn sync_host_config(
    anchor_dir: &Path,
    config_path: &Path,
    format: HostConfigFormat,
    spec: &McpServerSpec,
) -> T3Result<SyncOutcome> {
    match format {
        HostConfigFormat::Toml => sync_toml_host(anchor_dir, config_path, spec),
        HostConfigFormat::Json => sync_json_host(anchor_dir, config_path, spec),
    }
}

/// Removes the managed `spec` entry from a host config file under `anchor_dir`.
pub fn remove_host_config(
    anchor_dir: &Path,
    config_path: &Path,
    format: HostConfigFormat,
    spec: &McpServerSpec,
) -> T3Result<SyncOutcome> {
    match format {
        HostConfigFormat::Toml => remove_toml_host(anchor_dir, config_path, spec),
        HostConfigFormat::Json => remove_json_host(anchor_dir, config_path, spec),
    }
}

/// Losslessly inserts or updates `[mcp_servers.<name>]` in a TOML host config.
pub fn sync_toml_host(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
) -> T3Result<SyncOutcome> {
    sync_toml_host_inner(anchor_dir, config_path, spec, || {})
}

fn sync_toml_host_inner<F: FnOnce()>(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
    before_cas: F,
) -> T3Result<SyncOutcome> {
    validate_spec(spec)?;
    let guard = SafePathGuard::new(anchor_dir)?;
    let existing = read_optional_utf8(&guard, config_path)?;
    let mode = existing.snapshot.mode.unwrap_or(0o600);

    let mut doc: DocumentMut = if existing.snapshot.exists {
        existing
            .text
            .parse::<DocumentMut>()
            .map_err(|err| T3Error::Protocol(format!("invalid TOML config: {err}")))?
    } else {
        DocumentMut::new()
    };

    let inspection = inspect_toml_doc(&doc, spec);
    let outcome = match inspection {
        EntryInspection::Missing => SyncOutcome::Inserted,
        EntryInspection::ManagedUnchanged => return Ok(SyncOutcome::Unchanged),
        EntryInspection::ManagedNeedsUpdate => SyncOutcome::Updated,
        EntryInspection::Conflict(reason) => return Ok(SyncOutcome::Conflict { reason }),
    };

    if doc.get("mcp_servers").is_none() {
        let mut servers = Table::new();
        servers.set_implicit(true);
        doc.insert("mcp_servers", Item::Table(servers));
    }

    let Some(servers_table) = doc.get_mut("mcp_servers").and_then(Item::as_table_mut) else {
        return Ok(SyncOutcome::Conflict {
            reason: "mcp_servers is not a TOML table".to_owned(),
        });
    };

    apply_spec_to_toml_servers(servers_table, spec);

    let rendered = doc.to_string();
    before_cas();
    verify_cas_snapshot(&guard, config_path, &existing.snapshot)?;
    guard.write_atomic_private(config_path, rendered.as_bytes(), mode)?;
    Ok(outcome)
}

/// Losslessly removes a managed `[mcp_servers.<name>]` entry from a TOML host config.
pub fn remove_toml_host(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
) -> T3Result<SyncOutcome> {
    remove_toml_host_inner(anchor_dir, config_path, spec, || {})
}

fn remove_toml_host_inner<F: FnOnce()>(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
    before_cas: F,
) -> T3Result<SyncOutcome> {
    validate_spec(spec)?;
    let guard = SafePathGuard::new(anchor_dir)?;
    let existing = read_optional_utf8(&guard, config_path)?;
    if !existing.snapshot.exists {
        return Ok(SyncOutcome::AlreadyAbsent);
    }
    let mode = existing.snapshot.mode.unwrap_or(0o600);

    let mut doc: DocumentMut = existing
        .text
        .parse::<DocumentMut>()
        .map_err(|err| T3Error::Protocol(format!("invalid TOML config: {err}")))?;

    match inspect_toml_doc(&doc, spec) {
        EntryInspection::Missing => return Ok(SyncOutcome::AlreadyAbsent),
        EntryInspection::Conflict(reason) => return Ok(SyncOutcome::Conflict { reason }),
        EntryInspection::ManagedUnchanged | EntryInspection::ManagedNeedsUpdate => {}
    }

    if let Some(servers_table) = doc.get_mut("mcp_servers").and_then(Item::as_table_mut) {
        servers_table.remove(&spec.server_name);
    }

    let rendered = doc.to_string();
    before_cas();
    verify_cas_snapshot(&guard, config_path, &existing.snapshot)?;
    guard.write_atomic_private(config_path, rendered.as_bytes(), mode)?;
    Ok(SyncOutcome::Removed)
}

/// Inserts or updates `mcpServers.<name>` in a JSON host config, preserving
/// all other keys and refusing to overwrite conflicting custom entries.
pub fn sync_json_host(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
) -> T3Result<SyncOutcome> {
    sync_json_host_inner(anchor_dir, config_path, spec, false, || {})
}

pub(crate) fn has_other_mcp(root: &Map<String, Value>) -> bool {
    root.get("mcpServers")
        .and_then(Value::as_object)
        .is_some_and(|servers| {
            servers.keys().any(|name| {
                !matches!(
                    name.trim().to_ascii_lowercase().as_str(),
                    "t3_hub" | "t3-hub" | ""
                )
            })
        })
}

pub(crate) fn sync_json_host_inner<F: FnOnce()>(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
    require_other_mcp: bool,
    before_cas: F,
) -> T3Result<SyncOutcome> {
    validate_spec(spec)?;
    let guard = SafePathGuard::new(anchor_dir)?;
    let existing = read_optional_utf8(&guard, config_path)?;
    let mode = existing.snapshot.mode.unwrap_or(0o600);

    let mut root: Value = if existing.snapshot.exists && !existing.text.trim().is_empty() {
        serde_json::from_str(&existing.text)
            .map_err(|err| T3Error::Protocol(format!("invalid JSON config: {err}")))?
    } else {
        Value::Object(Map::new())
    };

    let Some(root_obj) = root.as_object_mut() else {
        return Err(T3Error::Protocol(
            "JSON host config root must be an object".to_owned(),
        ));
    };

    if require_other_mcp && !has_other_mcp(root_obj) {
        return Ok(SyncOutcome::Conflict {
            reason: "agy_native_helper_compatibility".to_owned(),
        });
    }
    let inspection = inspect_json_root(root_obj, spec);
    let outcome = match inspection {
        EntryInspection::Missing => SyncOutcome::Inserted,
        EntryInspection::ManagedUnchanged => return Ok(SyncOutcome::Unchanged),
        EntryInspection::ManagedNeedsUpdate => SyncOutcome::Updated,
        EntryInspection::Conflict(reason) => return Ok(SyncOutcome::Conflict { reason }),
    };

    if !root_obj.contains_key("mcpServers") {
        root_obj.insert("mcpServers".to_owned(), Value::Object(Map::new()));
    }

    let Some(servers_obj) = root_obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
    else {
        return Ok(SyncOutcome::Conflict {
            reason: "mcpServers is not a JSON object".to_owned(),
        });
    };

    apply_spec_to_json_servers(servers_obj, spec);

    let mut rendered = serde_json::to_string_pretty(&root)
        .map_err(|err| T3Error::Protocol(format!("failed to serialize JSON config: {err}")))?;
    rendered.push('\n');
    before_cas();
    verify_cas_snapshot(&guard, config_path, &existing.snapshot)?;
    guard.write_atomic_private(config_path, rendered.as_bytes(), mode)?;
    Ok(outcome)
}

/// Removes a managed `mcpServers.<name>` entry from a JSON host config.
pub fn remove_json_host(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
) -> T3Result<SyncOutcome> {
    remove_json_host_inner(anchor_dir, config_path, spec, || {})
}

fn remove_json_host_inner<F: FnOnce()>(
    anchor_dir: &Path,
    config_path: &Path,
    spec: &McpServerSpec,
    before_cas: F,
) -> T3Result<SyncOutcome> {
    validate_spec(spec)?;
    let guard = SafePathGuard::new(anchor_dir)?;
    let existing = read_optional_utf8(&guard, config_path)?;
    if !existing.snapshot.exists || existing.text.trim().is_empty() {
        return Ok(SyncOutcome::AlreadyAbsent);
    }
    let mode = existing.snapshot.mode.unwrap_or(0o600);

    let mut root: Value = serde_json::from_str(&existing.text)
        .map_err(|err| T3Error::Protocol(format!("invalid JSON config: {err}")))?;

    let Some(root_obj) = root.as_object_mut() else {
        return Err(T3Error::Protocol(
            "JSON host config root must be an object".to_owned(),
        ));
    };

    match inspect_json_root(root_obj, spec) {
        EntryInspection::Missing => return Ok(SyncOutcome::AlreadyAbsent),
        EntryInspection::Conflict(reason) => return Ok(SyncOutcome::Conflict { reason }),
        EntryInspection::ManagedUnchanged | EntryInspection::ManagedNeedsUpdate => {}
    }

    if let Some(servers_obj) = root_obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
    {
        servers_obj.remove(&spec.server_name);
    }

    let mut rendered = serde_json::to_string_pretty(&root)
        .map_err(|err| T3Error::Protocol(format!("failed to serialize JSON config: {err}")))?;
    rendered.push('\n');
    before_cas();
    verify_cas_snapshot(&guard, config_path, &existing.snapshot)?;
    guard.write_atomic_private(config_path, rendered.as_bytes(), mode)?;
    Ok(SyncOutcome::Removed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSnapshot {
    exists: bool,
    mtime_ns: Option<i128>,
    sha256: String,
    mode: Option<u32>,
}

struct ReadExisting {
    snapshot: FileSnapshot,
    text: String,
}

fn read_snapshot_and_bytes(
    guard: &SafePathGuard,
    path: &Path,
) -> T3Result<(FileSnapshot, Vec<u8>)> {
    let mut file = match guard.open_regular_nofollow(path) {
        Ok(f) => f,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok((
                FileSnapshot {
                    exists: false,
                    mtime_ns: None,
                    sha256: sha256_hex(b""),
                    mode: None,
                },
                Vec::new(),
            ));
        }
        Err(err) => return Err(err),
    };

    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(T3Error::InvalidProjectScope(format!(
            "host config is not a regular file: {}",
            path.display()
        )));
    }
    if meta.len() > MAX_HOST_CONFIG_BYTES {
        return Err(T3Error::FileTooLarge {
            path: path.to_path_buf(),
            actual: meta.len(),
            limit: MAX_HOST_CONFIG_BYTES,
        });
    }

    let mut bytes = Vec::new();
    let limit_plus_one = MAX_HOST_CONFIG_BYTES.saturating_add(1);
    file.by_ref().take(limit_plus_one).read_to_end(&mut bytes)?;
    if (bytes.len() as u64) > MAX_HOST_CONFIG_BYTES {
        return Err(T3Error::FileTooLarge {
            path: path.to_path_buf(),
            actual: bytes.len() as u64,
            limit: MAX_HOST_CONFIG_BYTES,
        });
    }

    let snapshot = FileSnapshot {
        exists: true,
        mtime_ns: extract_mtime_ns(&meta),
        sha256: sha256_hex(&bytes),
        mode: extract_mode(&meta),
    };
    Ok((snapshot, bytes))
}

fn read_optional_utf8(guard: &SafePathGuard, path: &Path) -> T3Result<ReadExisting> {
    let (snapshot, bytes) = read_snapshot_and_bytes(guard, path)?;
    let text = String::from_utf8(bytes)
        .map_err(|err| T3Error::Protocol(format!("host config is not valid UTF-8: {err}")))?;
    Ok(ReadExisting { snapshot, text })
}

fn verify_cas_snapshot(
    guard: &SafePathGuard,
    path: &Path,
    expected: &FileSnapshot,
) -> T3Result<()> {
    let (current, _) = read_snapshot_and_bytes(guard, path)?;
    if current.exists != expected.exists
        || current.mtime_ns != expected.mtime_ns
        || current.sha256 != expected.sha256
    {
        return Err(T3Error::Protocol(format!(
            "concurrent modification detected during host config sync (CAS mismatch) for {}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn extract_mtime_ns(meta: &std::fs::Metadata) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    Some(i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()))
}

#[cfg(not(unix))]
fn extract_mtime_ns(meta: &std::fs::Metadata) -> Option<i128> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i128::try_from(d.as_nanos()).ok())
}

#[cfg(unix)]
fn extract_mode(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn extract_mode(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

fn validate_spec(spec: &McpServerSpec) -> T3Result<()> {
    if spec.server_name.trim().is_empty() {
        return Err(T3Error::Protocol(
            "MCP server name must not be empty".to_owned(),
        ));
    }
    if spec.command.trim().is_empty() {
        return Err(T3Error::Protocol(
            "MCP server command must not be empty".to_owned(),
        ));
    }
    Ok(())
}

fn is_hub_alias(candidate: &str, target_name: &str) -> bool {
    let c = candidate.trim().to_ascii_lowercase();
    let t = target_name.trim().to_ascii_lowercase();
    if c == t {
        return true;
    }
    matches!(t.as_str(), "t3_hub" | "t3-hub") && matches!(c.as_str(), "t3_hub" | "t3-hub")
}

fn expand_home_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(home) = std::env::var("HOME") {
        let h = home.trim();
        if !h.is_empty() {
            if let Some(rest) = trimmed.strip_prefix("~/") {
                return format!("{h}/{rest}");
            }
            if let Some(rest) = trimmed.strip_prefix("$HOME/") {
                return format!("{h}/{rest}");
            }
            if let Some(rest) = trimmed.strip_prefix("${HOME}/") {
                return format!("{h}/{rest}");
            }
        }
    }
    trimmed.to_owned()
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_command_path(raw: &str) -> Option<PathBuf> {
    let expanded = expand_home_prefix(raw);
    let p = Path::new(&expanded);
    if !p.is_absolute() {
        return None;
    }
    if let Ok(real) = std::fs::canonicalize(p) {
        return Some(real);
    }
    Some(lexical_clean(p))
}

fn is_known_managed_invocation(basename: &str, args: &[String]) -> bool {
    if basename.eq_ignore_ascii_case("t3-mcp-router") {
        return args.is_empty() || (args.len() == 1 && args[0].trim() == "--memory-only");
    }
    if basename.eq_ignore_ascii_case("t3-hub")
        || basename.eq_ignore_ascii_case("t3-cli")
        || basename.eq_ignore_ascii_case("t3-mcp")
    {
        return args.first().map(|s| s.trim()) == Some("mcp");
    }
    false
}

fn parse_sh_exec_wrapper(script: &str) -> Option<(String, Vec<String>)> {
    let trimmed = script.trim();
    if trimmed.is_empty()
        || trimmed.contains(';')
        || trimmed.contains('&')
        || trimmed.contains('|')
        || trimmed.contains('`')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains("$(")
    {
        return None;
    }
    let rest = trimmed
        .strip_prefix("exec")
        .filter(|r| r.starts_with(char::is_whitespace))
        .map_or(trimmed, str::trim_start);

    let (bin, after) = if let Some(after_q) = rest.strip_prefix('"') {
        let end = after_q.find('"')?;
        (&after_q[..end], &after_q[end + 1..])
    } else if let Some(after_q) = rest.strip_prefix('\'') {
        let end = after_q.find('\'')?;
        (&after_q[..end], &after_q[end + 1..])
    } else {
        match rest.find(char::is_whitespace) {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        }
    };
    if bin.is_empty() {
        return None;
    }
    let args: Vec<String> = after.split_whitespace().map(str::to_owned).collect();
    Some((bin.to_owned(), args))
}

/// Strictly checks whether an existing `(command, args)` pair belongs to a T3 Hub
/// managed installation rather than a user's custom binary that happens to share
/// a basename like `t3-hub` or `t3-cli`.
fn is_managed_entry(existing_cmd: &str, existing_args: &[String], spec: &McpServerSpec) -> bool {
    let existing = existing_cmd.trim();
    let expected = spec.command.trim();
    if existing.is_empty() || expected.is_empty() {
        return false;
    }

    let Some(expected_norm) = normalize_command_path(expected) else {
        // Fallback when spec itself is non-absolute (unlikely): only exact match.
        return existing == expected && existing_args == spec.args;
    };
    let Some(expected_dir) = expected_norm.parent() else {
        return false;
    };

    // 1. Direct absolute path check (exact binary or sibling managed binary in the exact install dir)
    if let Some(existing_norm) = normalize_command_path(existing) {
        if existing_norm == expected_norm {
            if existing_args == spec.args {
                return true;
            }
            if let Some(base) = existing_norm.file_name().and_then(|s| s.to_str())
                && is_known_managed_invocation(base, existing_args)
            {
                return true;
            }
            return false;
        }

        if existing_norm.parent() == Some(expected_dir)
            && let Some(base) = existing_norm.file_name().and_then(|s| s.to_str())
            && is_known_managed_invocation(base, existing_args)
        {
            return true;
        }
    }

    // 2. Legacy `node <expected_dir>/t3-mcp-router [--memory-only]` wrapper
    let cmd_base = Path::new(existing)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if (cmd_base.eq_ignore_ascii_case("node") || cmd_base.eq_ignore_ascii_case("nodejs"))
        && let Some(first_arg) = existing_args.first()
        && let Some(script_norm) = normalize_command_path(first_arg)
        && script_norm.parent() == Some(expected_dir)
        && script_norm
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|b| b.eq_ignore_ascii_case("t3-mcp-router"))
        && is_known_managed_invocation("t3-mcp-router", &existing_args[1..])
    {
        return true;
    }

    // 3. Portable `/bin/sh -c 'exec "<expected_dir>/t3-mcp-router" [--memory-only]'` wrapper
    if cmd_base == "sh"
        && existing_args.len() == 2
        && existing_args[0] == "-c"
        && let Some((wrapped_bin, wrapped_args)) = parse_sh_exec_wrapper(&existing_args[1])
        && let Some(wrapped_norm) = normalize_command_path(&wrapped_bin)
        && wrapped_norm.parent() == Some(expected_dir)
        && let Some(base) = wrapped_norm.file_name().and_then(|s| s.to_str())
        && is_known_managed_invocation(base, &wrapped_args)
    {
        return true;
    }

    false
}

fn is_allowed_managed_key(key: &str) -> bool {
    matches!(
        key,
        "command" | "args" | "env" | "enabled" | "disabled" | "type"
    )
}

enum EntryInspection {
    Missing,
    ManagedUnchanged,
    ManagedNeedsUpdate,
    Conflict(String),
}

fn inspect_toml_doc(doc: &DocumentMut, spec: &McpServerSpec) -> EntryInspection {
    let Some(servers_item) = doc.get("mcp_servers") else {
        return EntryInspection::Missing;
    };
    let Some(servers) = servers_item.as_table() else {
        return EntryInspection::Conflict("mcp_servers is not a TOML table".to_owned());
    };

    let matching_keys: Vec<&str> = servers
        .iter()
        .map(|(k, _)| k)
        .filter(|k| is_hub_alias(k, &spec.server_name))
        .collect();

    if matching_keys.is_empty() {
        return EntryInspection::Missing;
    }
    if matching_keys.len() > 1 {
        return EntryInspection::Conflict(format!(
            "duplicate hub entries detected: {}",
            matching_keys.join(", ")
        ));
    }
    let matched_key = matching_keys[0];
    if matched_key != spec.server_name {
        return EntryInspection::Conflict(format!(
            "conflicting hub alias entry '{matched_key}' already exists"
        ));
    }

    let Some(entry_item) = servers.get(matched_key) else {
        return EntryInspection::Missing;
    };

    if let Some(tbl) = entry_item.as_table() {
        inspect_toml_table_entry(tbl, spec)
    } else if let Some(inline) = entry_item.as_inline_table() {
        inspect_toml_inline_entry(inline, spec)
    } else {
        EntryInspection::Conflict("existing entry is not a TOML table".to_owned())
    }
}

fn inspect_toml_table_entry(tbl: &Table, spec: &McpServerSpec) -> EntryInspection {
    for (k, _) in tbl.iter() {
        if !is_allowed_managed_key(k) {
            return EntryInspection::Conflict(format!(
                "existing entry contains custom option '{k}'"
            ));
        }
    }

    if let Some(enabled) = tbl.get("enabled") {
        match enabled.as_bool() {
            Some(true) => {}
            Some(false) => {
                return EntryInspection::Conflict(
                    "existing entry is explicitly disabled".to_owned(),
                );
            }
            None => {
                return EntryInspection::Conflict(
                    "existing entry has invalid 'enabled' field".to_owned(),
                );
            }
        }
    }

    if let Some(disabled) = tbl.get("disabled") {
        match disabled.as_bool() {
            Some(false) => {}
            Some(true) => {
                return EntryInspection::Conflict(
                    "existing entry is explicitly disabled".to_owned(),
                );
            }
            None => {
                return EntryInspection::Conflict(
                    "existing entry has invalid 'disabled' field".to_owned(),
                );
            }
        }
    }

    if let Some(kind) = tbl.get("type")
        && kind.as_str() != Some("stdio")
    {
        return EntryInspection::Conflict("existing entry uses non-stdio transport".to_owned());
    }

    let Some(cmd) = tbl.get("command").and_then(Item::as_str) else {
        return EntryInspection::Conflict("existing entry is missing string 'command'".to_owned());
    };

    let existing_args = match tbl.get("args") {
        None => Vec::new(),
        Some(item) => match extract_toml_string_array(item.as_array()) {
            Some(v) => v,
            None => {
                return EntryInspection::Conflict(
                    "existing entry has non-string 'args'".to_owned(),
                );
            }
        },
    };

    if !is_managed_entry(cmd, &existing_args, spec) {
        return EntryInspection::Conflict(format!(
            "existing entry uses non-managed command '{cmd}'"
        ));
    }

    let existing_env = match tbl.get("env") {
        None => BTreeMap::new(),
        Some(item) => match extract_toml_env(item) {
            Some(map) => map,
            None => {
                return EntryInspection::Conflict("existing entry has invalid 'env'".to_owned());
            }
        },
    };

    if existing_env.keys().any(|k| !spec.env.contains_key(k)) {
        return EntryInspection::Conflict(
            "existing entry contains custom env variables".to_owned(),
        );
    }

    if cmd == spec.command && existing_args == spec.args && existing_env == spec.env {
        EntryInspection::ManagedUnchanged
    } else {
        EntryInspection::ManagedNeedsUpdate
    }
}

fn inspect_toml_inline_entry(inline: &InlineTable, spec: &McpServerSpec) -> EntryInspection {
    for (k, _) in inline.iter() {
        if !is_allowed_managed_key(k) {
            return EntryInspection::Conflict(format!(
                "existing entry contains custom option '{k}'"
            ));
        }
    }

    if let Some(enabled) = inline.get("enabled")
        && enabled.as_bool() != Some(true)
    {
        return EntryInspection::Conflict("existing entry is explicitly disabled".to_owned());
    }
    if let Some(disabled) = inline.get("disabled")
        && disabled.as_bool() != Some(false)
    {
        return EntryInspection::Conflict("existing entry is explicitly disabled".to_owned());
    }
    if let Some(kind) = inline.get("type")
        && kind.as_str() != Some("stdio")
    {
        return EntryInspection::Conflict("existing entry uses non-stdio transport".to_owned());
    }

    let Some(cmd) = inline.get("command").and_then(TomlValue::as_str) else {
        return EntryInspection::Conflict("existing entry is missing string 'command'".to_owned());
    };

    let existing_args = match inline.get("args") {
        None => Vec::new(),
        Some(val) => match extract_toml_string_array(val.as_array()) {
            Some(v) => v,
            None => {
                return EntryInspection::Conflict(
                    "existing entry has non-string 'args'".to_owned(),
                );
            }
        },
    };

    if !is_managed_entry(cmd, &existing_args, spec) {
        return EntryInspection::Conflict(format!(
            "existing entry uses non-managed command '{cmd}'"
        ));
    }

    let existing_env = match inline.get("env") {
        None => BTreeMap::new(),
        Some(val) => match val.as_inline_table().and_then(extract_inline_env) {
            Some(map) => map,
            None => {
                return EntryInspection::Conflict("existing entry has invalid 'env'".to_owned());
            }
        },
    };

    if existing_env.keys().any(|k| !spec.env.contains_key(k)) {
        return EntryInspection::Conflict(
            "existing entry contains custom env variables".to_owned(),
        );
    }

    if cmd == spec.command && existing_args == spec.args && existing_env == spec.env {
        EntryInspection::ManagedUnchanged
    } else {
        EntryInspection::ManagedNeedsUpdate
    }
}

fn extract_toml_string_array(arr: Option<&Array>) -> Option<Vec<String>> {
    let arr = arr?;
    let mut out = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        out.push(elem.as_str()?.to_owned());
    }
    Some(out)
}

fn extract_inline_env(tbl: &InlineTable) -> Option<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for (k, v) in tbl.iter() {
        map.insert(k.to_owned(), v.as_str()?.to_owned());
    }
    Some(map)
}

fn extract_toml_env(item: &Item) -> Option<BTreeMap<String, String>> {
    if let Some(tbl) = item.as_table() {
        let mut map = BTreeMap::new();
        for (k, v) in tbl.iter() {
            map.insert(k.to_owned(), v.as_str()?.to_owned());
        }
        return Some(map);
    }
    if let Some(inline) = item.as_inline_table() {
        return extract_inline_env(inline);
    }
    None
}

fn apply_spec_to_toml_servers(servers: &mut Table, spec: &McpServerSpec) {
    let mut args_arr = Array::new();
    for arg in &spec.args {
        args_arr.push(arg.as_str());
    }

    if let Some(existing_tbl) = servers
        .get_mut(&spec.server_name)
        .and_then(Item::as_table_mut)
    {
        existing_tbl.insert("command", toml_edit::value(spec.command.as_str()));
        existing_tbl.insert("args", toml_edit::value(args_arr));
        if spec.env.is_empty() {
            existing_tbl.remove("env");
        } else {
            let mut env_tbl = InlineTable::new();
            for (k, v) in &spec.env {
                env_tbl.insert(k, TomlValue::from(v.as_str()));
            }
            existing_tbl.insert("env", Item::Value(TomlValue::InlineTable(env_tbl)));
        }
        return;
    }

    let mut entry = Table::new();
    entry.insert("command", toml_edit::value(spec.command.as_str()));
    entry.insert("args", toml_edit::value(args_arr));
    if !spec.env.is_empty() {
        let mut env_tbl = InlineTable::new();
        for (k, v) in &spec.env {
            env_tbl.insert(k, TomlValue::from(v.as_str()));
        }
        entry.insert("env", Item::Value(TomlValue::InlineTable(env_tbl)));
    }
    servers.insert(&spec.server_name, Item::Table(entry));
}

fn inspect_json_root(root: &Map<String, Value>, spec: &McpServerSpec) -> EntryInspection {
    let Some(servers_val) = root.get("mcpServers") else {
        return EntryInspection::Missing;
    };
    let Some(servers) = servers_val.as_object() else {
        return EntryInspection::Conflict("mcpServers is not a JSON object".to_owned());
    };

    let matching_keys: Vec<&str> = servers
        .keys()
        .map(String::as_str)
        .filter(|k| is_hub_alias(k, &spec.server_name))
        .collect();

    if matching_keys.is_empty() {
        return EntryInspection::Missing;
    }
    if matching_keys.len() > 1 {
        return EntryInspection::Conflict(format!(
            "duplicate hub entries detected: {}",
            matching_keys.join(", ")
        ));
    }
    let matched_key = matching_keys[0];
    if matched_key != spec.server_name {
        return EntryInspection::Conflict(format!(
            "conflicting hub alias entry '{matched_key}' already exists"
        ));
    }

    let Some(entry_val) = servers.get(matched_key) else {
        return EntryInspection::Missing;
    };
    let Some(entry) = entry_val.as_object() else {
        return EntryInspection::Conflict("existing entry is not a JSON object".to_owned());
    };

    for key in entry.keys() {
        if !is_allowed_managed_key(key) {
            return EntryInspection::Conflict(format!(
                "existing entry contains custom option '{key}'"
            ));
        }
    }

    if let Some(enabled) = entry.get("enabled") {
        match enabled.as_bool() {
            Some(true) => {}
            Some(false) => {
                return EntryInspection::Conflict(
                    "existing entry is explicitly disabled".to_owned(),
                );
            }
            None => {
                return EntryInspection::Conflict(
                    "existing entry has invalid 'enabled' field".to_owned(),
                );
            }
        }
    }

    if let Some(disabled) = entry.get("disabled") {
        match disabled.as_bool() {
            Some(false) => {}
            Some(true) => {
                return EntryInspection::Conflict(
                    "existing entry is explicitly disabled".to_owned(),
                );
            }
            None => {
                return EntryInspection::Conflict(
                    "existing entry has invalid 'disabled' field".to_owned(),
                );
            }
        }
    }

    if let Some(kind) = entry.get("type")
        && kind.as_str() != Some("stdio")
    {
        return EntryInspection::Conflict("existing entry uses non-stdio transport".to_owned());
    }

    let Some(cmd) = entry.get("command").and_then(Value::as_str) else {
        return EntryInspection::Conflict("existing entry is missing string 'command'".to_owned());
    };

    let existing_args = match entry.get("args") {
        None => Vec::new(),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return EntryInspection::Conflict(
                        "existing entry has non-string 'args'".to_owned(),
                    );
                };
                out.push(s.to_owned());
            }
            out
        }
        Some(_) => {
            return EntryInspection::Conflict("existing entry has non-array 'args'".to_owned());
        }
    };

    if !is_managed_entry(cmd, &existing_args, spec) {
        return EntryInspection::Conflict(format!(
            "existing entry uses non-managed command '{cmd}'"
        ));
    }

    let existing_env = match entry.get("env") {
        None => BTreeMap::new(),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                let Some(s) = v.as_str() else {
                    return EntryInspection::Conflict(
                        "existing entry has non-string 'env' value".to_owned(),
                    );
                };
                out.insert(k.clone(), s.to_owned());
            }
            out
        }
        Some(_) => {
            return EntryInspection::Conflict("existing entry has non-object 'env'".to_owned());
        }
    };

    if existing_env.keys().any(|k| !spec.env.contains_key(k)) {
        return EntryInspection::Conflict(
            "existing entry contains custom env variables".to_owned(),
        );
    }

    if cmd == spec.command && existing_args == spec.args && existing_env == spec.env {
        EntryInspection::ManagedUnchanged
    } else {
        EntryInspection::ManagedNeedsUpdate
    }
}

fn apply_spec_to_json_servers(servers: &mut Map<String, Value>, spec: &McpServerSpec) {
    let mut obj = servers
        .get(&spec.server_name)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    obj.insert("command".to_owned(), Value::String(spec.command.clone()));
    obj.insert(
        "args".to_owned(),
        Value::Array(spec.args.iter().cloned().map(Value::String).collect()),
    );
    if spec.env.is_empty() {
        obj.remove("env");
    } else {
        let mut env_obj = Map::new();
        for (k, v) in &spec.env {
            env_obj.insert(k.clone(), Value::String(v.clone()));
        }
        obj.insert("env".to_owned(), Value::Object(env_obj));
    }
    servers.insert(spec.server_name.clone(), Value::Object(obj));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("t3-mcp-sync-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn toml_sync_preserves_comments_blank_lines_models_and_other_mcps()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = TempDir::new("codex-toml")?;
        let codex_cfg = Path::new(".codex/config.toml");

        let original = concat!(
            "# Top-level user comment (must survive)\n",
            "model = \"gpt-6.2-sol\"\n",
            "model_reasoning_effort = \"high\" # inline comment\n",
            "\n",
            "[auth]\n",
            "provider = \"openai\"\n",
            "\n",
            "# Existing third-party MCP server\n",
            "[mcp_servers.context7]\n",
            "command = \"npx\"\n",
            "args = [\"-y\", \"@upstash/context7-mcp\"]\n",
        );

        let guard = SafePathGuard::new(&home.0)?;
        guard.write_atomic_private(codex_cfg, original.as_bytes(), 0o600)?;

        let spec = McpServerSpec::new(
            "/Users/dev/.t3/bin/t3-cli",
            vec!["mcp".to_owned(), "--memory-only".to_owned()],
        );

        let r1 = sync_toml_host(&home.0, codex_cfg, &spec)?;
        assert_eq!(r1, SyncOutcome::Inserted);

        let after_insert = String::from_utf8(guard.read_regular_limited(codex_cfg, 65_536)?)?;
        assert!(after_insert.contains("# Top-level user comment (must survive)"));
        assert!(after_insert.contains("model_reasoning_effort = \"high\" # inline comment"));
        assert!(after_insert.contains("# Existing third-party MCP server"));
        assert!(after_insert.contains("[mcp_servers.context7]"));
        assert!(after_insert.contains("[mcp_servers.t3_hub]"));
        assert!(after_insert.contains("/Users/dev/.t3/bin/t3-cli"));

        let r2 = sync_toml_host(&home.0, codex_cfg, &spec)?;
        assert_eq!(r2, SyncOutcome::Unchanged);

        // Managed sibling binary in same install dir updates cleanly
        let spec_v2 = McpServerSpec::new("/Users/dev/.t3/bin/t3-hub", vec!["mcp".to_owned()]);
        let r3 = sync_toml_host(&home.0, codex_cfg, &spec_v2)?;
        assert_eq!(r3, SyncOutcome::Updated);

        let after_update = String::from_utf8(guard.read_regular_limited(codex_cfg, 65_536)?)?;
        assert!(after_update.contains("# Top-level user comment (must survive)"));
        assert!(after_update.contains("# Existing third-party MCP server"));
        assert!(after_update.contains("/Users/dev/.t3/bin/t3-hub"));

        let r4 = remove_toml_host(&home.0, codex_cfg, &spec_v2)?;
        assert_eq!(r4, SyncOutcome::Removed);

        let after_remove = String::from_utf8(guard.read_regular_limited(codex_cfg, 65_536)?)?;
        assert!(after_remove.contains("# Top-level user comment (must survive)"));
        assert!(after_remove.contains("[mcp_servers.context7]"));
        assert!(!after_remove.contains("[mcp_servers.t3_hub]"));

        let r5 = remove_toml_host(&home.0, codex_cfg, &spec_v2)?;
        assert_eq!(r5, SyncOutcome::AlreadyAbsent);
        Ok(())
    }

    #[test]
    fn strict_ownership_refuses_basename_spoof_and_unknown_subcommand()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = TempDir::new("ownership")?;
        let guard = SafePathGuard::new(&home.0)?;
        let spec = McpServerSpec::new("/Users/dev/.t3/bin/t3-hub", vec!["mcp".to_owned()]);

        // 1. User's custom binary in another directory sharing basename `t3-hub` -> Conflict!
        let spoof_json = r#"{
  "mcpServers": {
    "t3_hub": {
      "command": "/usr/local/bin/t3-hub",
      "args": ["mcp"]
    }
  }
}
"#;
        let p1 = Path::new("spoof-dir.json");
        guard.write_atomic_private(p1, spoof_json.as_bytes(), 0o600)?;
        assert!(matches!(
            sync_json_host(&home.0, p1, &spec)?,
            SyncOutcome::Conflict { .. }
        ));
        assert!(matches!(
            remove_json_host(&home.0, p1, &spec)?,
            SyncOutcome::Conflict { .. }
        ));
        assert_eq!(
            String::from_utf8(guard.read_regular_limited(p1, 65_536)?)?,
            spoof_json
        );

        // 2. Bare command name `t3-cli` without managed install dir -> Conflict!
        let bare_toml = "[mcp_servers.t3_hub]\ncommand = \"t3-cli\"\nargs = [\"mcp\"]\n";
        let p2 = Path::new("bare.toml");
        guard.write_atomic_private(p2, bare_toml.as_bytes(), 0o600)?;
        assert!(matches!(
            sync_toml_host(&home.0, p2, &spec)?,
            SyncOutcome::Conflict { .. }
        ));
        assert!(matches!(
            remove_toml_host(&home.0, p2, &spec)?,
            SyncOutcome::Conflict { .. }
        ));

        // 3. Managed path with non-mcp custom subcommand -> Conflict!
        let custom_args_toml = "[mcp_servers.t3_hub]\ncommand = \"/Users/dev/.t3/bin/t3-hub\"\nargs = [\"custom-daemon\"]\n";
        let p3 = Path::new("custom-args.toml");
        guard.write_atomic_private(p3, custom_args_toml.as_bytes(), 0o600)?;
        assert!(matches!(
            sync_toml_host(&home.0, p3, &spec)?,
            SyncOutcome::Conflict { .. }
        ));
        Ok(())
    }

    #[test]
    fn cas_aborts_write_when_file_changes_concurrently() -> Result<(), Box<dyn std::error::Error>> {
        let home = TempDir::new("cas")?;
        let guard = SafePathGuard::new(&home.0)?;
        let spec = McpServerSpec::new("/Users/dev/.t3/bin/t3-hub", vec!["mcp".to_owned()]);

        // TOML concurrent edit between read and write -> abort, keep user's edit
        let toml_path = Path::new("config.toml");
        guard.write_atomic_private(toml_path, b"model = \"sol\"\n", 0o600)?;
        let user_edit = "model = \"neon\"\n# concurrent user edit\n";
        let err = sync_toml_host_inner(&home.0, toml_path, &spec, || {
            let _ = guard.write_atomic_private(toml_path, user_edit.as_bytes(), 0o600);
        });
        assert!(matches!(err, Err(T3Error::Protocol(ref m)) if m.contains("CAS")));
        assert_eq!(
            String::from_utf8(guard.read_regular_limited(toml_path, 65_536)?)?,
            user_edit
        );

        // JSON concurrent edit between read and write -> abort, keep user's edit
        let json_path = Path::new("mcp.json");
        guard.write_atomic_private(json_path, b"{}\n", 0o600)?;
        let user_json = "{\n  \"userKey\": true\n}\n";
        let err2 = sync_json_host_inner(&home.0, json_path, &spec, false, || {
            let _ = guard.write_atomic_private(json_path, user_json.as_bytes(), 0o600);
        });
        assert!(matches!(err2, Err(T3Error::Protocol(ref m)) if m.contains("CAS")));
        assert_eq!(
            String::from_utf8(guard.read_regular_limited(json_path, 65_536)?)?,
            user_json
        );
        Ok(())
    }

    #[test]
    fn json_sync_inserts_updates_and_preserves_conflicting_custom_entries()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = TempDir::new("json-sync")?;
        let cfg_path = Path::new("config/mcp_config.json");
        let guard = SafePathGuard::new(&home.0)?;

        let initial = r#"{
  "auth": { "tokenRef": "keychain" },
  "mcpServers": {
    "github": {
      "command": "gh-mcp",
      "args": []
    }
  }
}
"#;
        guard.write_atomic_private(cfg_path, initial.as_bytes(), 0o600)?;

        let spec = McpServerSpec::new(
            "/Users/dev/.t3/bin/t3-cli",
            vec!["mcp".to_owned(), "--memory-only".to_owned()],
        );

        assert_eq!(
            sync_host_config(&home.0, cfg_path, HostConfigFormat::Json, &spec)?,
            SyncOutcome::Inserted
        );
        assert_eq!(
            sync_host_config(&home.0, cfg_path, HostConfigFormat::Json, &spec)?,
            SyncOutcome::Unchanged
        );

        let parsed: Value = serde_json::from_slice(&guard.read_regular_limited(cfg_path, 65_536)?)?;
        assert_eq!(parsed["auth"]["tokenRef"], "keychain");
        assert_eq!(parsed["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(
            parsed["mcpServers"]["t3_hub"]["command"],
            "/Users/dev/.t3/bin/t3-cli"
        );

        let custom = r#"{
  "mcpServers": {
    "t3_hub": {
      "command": "/usr/local/bin/my-custom-hub",
      "args": ["--custom-flag"]
    }
  }
}
"#;
        guard.write_atomic_private(cfg_path, custom.as_bytes(), 0o600)?;

        let sync_res = sync_json_host(&home.0, cfg_path, &spec)?;
        assert!(matches!(sync_res, SyncOutcome::Conflict { .. }));

        let rm_res = remove_json_host(&home.0, cfg_path, &spec)?;
        assert!(matches!(rm_res, SyncOutcome::Conflict { .. }));

        let untouched = String::from_utf8(guard.read_regular_limited(cfg_path, 65_536)?)?;
        assert_eq!(untouched, custom);
        Ok(())
    }

    #[test]
    fn rejects_disabled_custom_options_duplicate_aliases_and_symlink_escape()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = TempDir::new("conflict-edge")?;
        let guard = SafePathGuard::new(&home.0)?;
        let spec = McpServerSpec::new("/Users/dev/.t3/bin/t3-cli", vec!["mcp".to_owned()]);

        let disabled_toml =
            "[mcp_servers.t3_hub]\ncommand = \"/Users/dev/.t3/bin/t3-cli\"\nenabled = false\n";
        let disabled_path = Path::new("disabled.toml");
        guard.write_atomic_private(disabled_path, disabled_toml.as_bytes(), 0o600)?;
        assert!(matches!(
            sync_toml_host(&home.0, disabled_path, &spec)?,
            SyncOutcome::Conflict { .. }
        ));

        let dup_json = r#"{"mcpServers":{"t3_hub":{"command":"/Users/dev/.t3/bin/t3-cli","args":["mcp"]},"t3-hub":{"command":"/Users/dev/.t3/bin/t3-cli","args":["mcp"]}}}"#;
        let dup_path = Path::new("dup.json");
        guard.write_atomic_private(dup_path, dup_json.as_bytes(), 0o600)?;
        assert!(matches!(
            sync_json_host(&home.0, dup_path, &spec)?,
            SyncOutcome::Conflict { .. }
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = TempDir::new("outside")?;
            let outside_file = outside.0.join("real.toml");
            fs::write(&outside_file, "model = \"keep\"\n")?;
            let link_path = home.0.join("escape.toml");
            symlink(&outside_file, &link_path)?;

            let err = sync_toml_host(&home.0, Path::new("escape.toml"), &spec);
            assert!(matches!(err, Err(T3Error::SymlinkEscape { .. })));
            assert_eq!(fs::read_to_string(&outside_file)?, "model = \"keep\"\n");
        }

        let legacy_toml = concat!(
            "# keep me\n",
            "[mcp_servers.t3_hub]\n",
            "command = \"/Users/dev/.t3/bin/t3-mcp-router\"\n",
            "args = [\"--memory-only\"]\n",
        );
        let upgrade_path = Path::new("upgrade.toml");
        guard.write_atomic_private(upgrade_path, legacy_toml.as_bytes(), 0o600)?;

        let mut env = BTreeMap::new();
        env.insert("T3_HUB_MODE".to_owned(), "rust".to_owned());
        let env_spec = spec.clone().with_env(env);
        assert_eq!(
            sync_toml_host(&home.0, upgrade_path, &env_spec)?,
            SyncOutcome::Updated
        );
        assert_eq!(
            sync_toml_host(&home.0, upgrade_path, &env_spec)?,
            SyncOutcome::Unchanged
        );
        let upgraded = String::from_utf8(guard.read_regular_limited(upgrade_path, 65_536)?)?;
        assert!(upgraded.contains("# keep me"));
        assert!(upgraded.contains("T3_HUB_MODE"));

        assert!(matches!(
            sync_toml_host(&home.0, upgrade_path, &spec)?,
            SyncOutcome::Conflict { .. }
        ));

        Ok(())
    }
}
