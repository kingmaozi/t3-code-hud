//! Live `memory-access.json` toggle reader and T3 Code runtime hints resolution.

use serde_json::{Map, Value};
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use t3_core::T3Error;
use t3_core::fs_guard::SafePathGuard;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Maximum byte size accepted when reading `memory-access.json`.
const MAX_MEMORY_ACCESS_BYTES: u64 = 16 * 1024;

/// Expected schema version in `memory-access.json` (aligned with `src/hub-memory-access.cjs`).
const MEMORY_ACCESS_CONFIG_VERSION: u64 = 1;

/// Filename storing the live Agent memory access toggle under `<hub_dir>`.
const MEMORY_ACCESS_FILENAME: &str = "memory-access.json";

/// Filename storing optional T3 Code runtime hints under `<hub_dir>`.
pub(super) const T3_RUNTIME_HINTS_FILENAME: &str = "t3-runtime-hints.json";

/// Required scope tag for `t3-runtime-hints.json` (aligned with `bin/t3-mcp-router`).
pub(super) const T3_RUNTIME_HINTS_SCOPE: &str = "t3-code-only";

/// Expected schema version in `t3-runtime-hints.json`.
const T3_RUNTIME_HINTS_VERSION: u64 = 1;

/// Maximum character length allowed for each runtime hint string.
const T3_RUNTIME_HINTS_MAX_LENGTH: usize = 2000;

/// Maximum byte size accepted when reading `t3-runtime-hints.json`.
const T3_RUNTIME_HINTS_MAX_BYTES: u64 = 32 * 1024;

/// Default `plan_update` hint when `t3-runtime-hints.json` is absent.
const DEFAULT_PLAN_UPDATE_HINT: &str = "仅 T3 顶层主会话执行 >=3 步复杂任务时调 plan_update(title, steps:[{text,status}])（pending|in_progress|completed）点亮顶栏蓝环；简单问答、<=2 步及子代理不调。";

/// Default 48 KiB ACP fallback hint when `t3-runtime-hints.json` is absent.
const DEFAULT_ACP_48K_FALLBACK_HINT: &str = "若 48KiB 截断 t3-code 工具，须单条直连执行 ELECTRON_RUN_AS_NODE=1 \"$T3_ACP_MCP_NODE\" ${T3_ACP_MCP_ENTRYPOINT:+\"$T3_ACP_MCP_ENTRYPOINT\"} acp-mcp-call <tool> '<json>'，严禁套壳或串联命令。";

/// Tools affected by the 48 KiB truncation fallback contract in `t3-mcp-router`.
pub(super) const T3_TRUNCATED_TOOLS: &[&str] = &[
    "delegate_task",
    "html_render",
    "t3_thread_launch",
    "schedule_task",
    "t3_project_update",
];

/// Live Agent memory access status parsed from `<hub_dir>/memory-access.json`.
///
/// Mirrors `readAccess()` in `src/hub-memory-access.cjs`:
/// - Missing file defaults to `enabled` (`legacy_default = true`).
/// - Explicit `{ "version": 1, "enabled": false }` returns `disabled`.
/// - Symlink, oversized, unreadable, or malformed JSON fails closed as `unknown` (`enabled = false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryAccessStatus {
    /// Whether the access configuration was read and parsed cleanly.
    pub ok: bool,
    /// Effective boolean permission (`true` iff `state == "enabled"`).
    pub enabled: bool,
    /// Machine state (`"enabled"`, `"disabled"`, or `"unknown"`).
    pub state: &'static str,
    /// `true` when `memory-access.json` exists on disk.
    pub persisted: bool,
    /// `true` when access defaulted to enabled because `memory-access.json` was absent.
    pub legacy_default: bool,
}

impl MemoryAccessStatus {
    pub(super) const fn default_enabled() -> Self {
        Self {
            ok: true,
            enabled: true,
            state: "enabled",
            persisted: false,
            legacy_default: true,
        }
    }

    pub(super) const fn static_disabled() -> Self {
        Self {
            ok: true,
            enabled: false,
            state: "disabled",
            persisted: false,
            legacy_default: false,
        }
    }

    const fn fail_closed() -> Self {
        Self {
            ok: false,
            enabled: false,
            state: "unknown",
            persisted: true,
            legacy_default: false,
        }
    }
}

/// Reads and validates `<hub_dir>/memory-access.json` without creating any files or directories.
#[must_use]
pub fn read_memory_access(hub_dir: &Path) -> MemoryAccessStatus {
    match fs::symlink_metadata(hub_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return MemoryAccessStatus::fail_closed();
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return MemoryAccessStatus::default_enabled();
        }
        Err(_) => return MemoryAccessStatus::fail_closed(),
    }

    let Ok(guard) = SafePathGuard::new(hub_dir) else {
        return MemoryAccessStatus::fail_closed();
    };

    let bytes = match guard
        .read_regular_limited(Path::new(MEMORY_ACCESS_FILENAME), MAX_MEMORY_ACCESS_BYTES)
    {
        Ok(b) => b,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return MemoryAccessStatus::default_enabled();
        }
        Err(_) => return MemoryAccessStatus::fail_closed(),
    };

    let Ok(text) = std::str::from_utf8(&bytes) else {
        return MemoryAccessStatus::fail_closed();
    };
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(text) else {
        return MemoryAccessStatus::fail_closed();
    };

    let version_ok = obj
        .get("version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v == MEMORY_ACCESS_CONFIG_VERSION);
    let Some(enabled) = obj.get("enabled").and_then(Value::as_bool) else {
        return MemoryAccessStatus::fail_closed();
    };
    if !version_ok {
        return MemoryAccessStatus::fail_closed();
    }

    MemoryAccessStatus {
        ok: true,
        enabled,
        state: if enabled { "enabled" } else { "disabled" },
        persisted: true,
        legacy_default: false,
    }
}

/// Effective access for MCP and all hooks. Keep the persisted user toggle
/// independent so preference management still reads back the original setting.
#[must_use]
pub fn read_memory_feature_access(hub_dir: &Path) -> MemoryAccessStatus {
    let access = read_memory_access(hub_dir);
    if access.enabled
        && let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(hub_dir)
        && let Ok(bytes) = guard.read_regular_limited("installed-plugins.json", 512 * 1024)
        && let Ok(plugins) = serde_json::from_slice::<Value>(&bytes)
        && plugins
            .pointer("/plugins/t3-hub-memory/enabled")
            .and_then(Value::as_bool)
            == Some(false)
    {
        return MemoryAccessStatus::static_disabled();
    }
    access
}

pub(super) fn attach_runtime_hints(payload: &mut Value, hints: Option<Value>) {
    if let (Some(map), Some(h)) = (payload.as_object_mut(), hints) {
        map.insert("t3RuntimeHints".to_owned(), h);
    }
}

pub(super) fn is_loopback_endpoint(raw: &str) -> bool {
    if raw.contains(['\r', '\n', '\t', '\0']) {
        return false;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let rest = if let Some(s) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("HTTP://"))
    {
        s
    } else if let Some(s) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
    {
        s
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(after_v6) = authority.strip_prefix("[::1]") {
        return after_v6.is_empty()
            || after_v6
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost"
    )
}

pub(super) fn is_t3_code_runtime() -> bool {
    if std::env::var("T3_ACP_MCP_NODE")
        .is_ok_and(|v| !v.trim().is_empty() && !v.contains(['\r', '\n', '\0']))
    {
        return true;
    }
    if std::env::var("T3_ACP_MCP_ENDPOINT").is_ok_and(|v| is_loopback_endpoint(&v)) {
        return true;
    }
    for key in ["T3CODE_THREAD_ID", "T3_THREAD_ID"] {
        if std::env::var(key).is_ok_and(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty() && !trimmed.chars().any(|c| c.is_whitespace() || c == '\0')
        }) {
            return true;
        }
    }
    std::env::var("T3_CODE_ENV")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

fn format_t3_runtime_hints(plan_update: &str, acp_48k_fallback: &str) -> Option<Value> {
    let plan = plan_update.trim();
    let acp = acp_48k_fallback.trim();
    if plan.is_empty() && acp.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    obj.insert(
        "scope".to_owned(),
        Value::String(T3_RUNTIME_HINTS_SCOPE.to_owned()),
    );
    if !plan.is_empty() {
        obj.insert("planUpdate".to_owned(), Value::String(plan.to_owned()));
    }
    if !acp.is_empty() {
        obj.insert("acp48kFallback".to_owned(), Value::String(acp.to_owned()));
        obj.insert(
            "truncatedTools".to_owned(),
            Value::Array(
                T3_TRUNCATED_TOOLS
                    .iter()
                    .map(|t| Value::String((*t).to_owned()))
                    .collect(),
            ),
        );
    }
    Some(Value::Object(obj))
}

pub(super) fn read_t3_runtime_hints_payload(hub_dir: Option<&Path>) -> Option<Value> {
    let Some(dir) = hub_dir else {
        return format_t3_runtime_hints(DEFAULT_PLAN_UPDATE_HINT, DEFAULT_ACP_48K_FALLBACK_HINT);
    };
    match fs::symlink_metadata(dir) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.file_type().is_dir() => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return format_t3_runtime_hints(
                DEFAULT_PLAN_UPDATE_HINT,
                DEFAULT_ACP_48K_FALLBACK_HINT,
            );
        }
        _ => return None,
    }
    let guard = SafePathGuard::open_existing_dir_no_follow(dir).ok()?;
    let file = match guard.open_regular_nofollow(Path::new(T3_RUNTIME_HINTS_FILENAME)) {
        Ok(f) => f,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return format_t3_runtime_hints(
                DEFAULT_PLAN_UPDATE_HINT,
                DEFAULT_ACP_48K_FALLBACK_HINT,
            );
        }
        Err(_) => return None,
    };
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > T3_RUNTIME_HINTS_MAX_BYTES {
        return None;
    }
    #[cfg(unix)]
    if (meta.permissions().mode() & 0o022) != 0 {
        return None;
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(T3_RUNTIME_HINTS_MAX_BYTES.saturating_add(1));
    limited.read_to_end(&mut bytes).ok()?;
    if (bytes.len() as u64) > T3_RUNTIME_HINTS_MAX_BYTES {
        return None;
    }
    let raw_text = std::str::from_utf8(&bytes).ok()?;
    let text = raw_text.strip_prefix('\u{feff}').unwrap_or(raw_text);
    let Value::Object(doc) = serde_json::from_str::<Value>(text).ok()? else {
        return None;
    };
    if doc.get("version").and_then(Value::as_u64) != Some(T3_RUNTIME_HINTS_VERSION) {
        return None;
    }
    let enabled = doc.get("enabled").and_then(Value::as_bool)?;
    if let Some(scope_val) = doc.get("scope")
        && scope_val.as_str() != Some(T3_RUNTIME_HINTS_SCOPE)
    {
        return None;
    }
    let plan = doc.get("planUpdateHint").and_then(Value::as_str)?;
    let acp = doc.get("acp48kFallbackHint").and_then(Value::as_str)?;
    if plan.contains('\0')
        || acp.contains('\0')
        || plan.chars().count() > T3_RUNTIME_HINTS_MAX_LENGTH
        || acp.chars().count() > T3_RUNTIME_HINTS_MAX_LENGTH
    {
        return None;
    }
    if !enabled {
        return None;
    }
    format_t3_runtime_hints(plan, acp)
}
