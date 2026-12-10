//! T3 Code-only runtime hints persistence (`<hub_dir>/t3-runtime-hints.json`)
//! powering `memory:runtimeHints:get` and `memory:runtimeHints:set`.
//!
//! Strictly aligned with [`crate::server`] runtime hints reading contract and
//! `src/hub-memory-access.cjs`, enforcing fail-closed validation, `O_NOFOLLOW`
//! anti-symlink guards, exclusive `flock` serialization, and atomic `0600` writes.

use crate::memory_access::now_iso_utc;
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Filename storing optional T3 Code runtime hints under `<hub_dir>`.
pub const RUNTIME_HINTS_FILENAME: &str = "t3-runtime-hints.json";
/// Lock file guarding serialized updates to `t3-runtime-hints.json`.
const RUNTIME_HINTS_LOCK_FILE: &str = ".t3-runtime-hints.lock";
/// Expected schema version in `t3-runtime-hints.json`.
pub const RUNTIME_HINTS_VERSION: u64 = 1;
/// Required scope tag for `t3-runtime-hints.json`.
pub const RUNTIME_HINTS_SCOPE: &str = "t3-code-only";
/// Maximum UTF-16 code-unit length allowed per hint string (matching JS `.length`).
pub const RUNTIME_HINTS_MAX_LENGTH: usize = 2000;
/// Maximum byte size accepted when reading `t3-runtime-hints.json`.
pub const RUNTIME_HINTS_MAX_BYTES: u64 = 32 * 1024;

/// Default `plan_update` hint when `t3-runtime-hints.json` is absent.
pub const DEFAULT_PLAN_UPDATE_HINT: &str = "仅 T3 顶层主会话执行 >=3 步复杂任务时调 plan_update(title, steps:[{text,status}])（pending|in_progress|completed）点亮顶栏蓝环；简单问答、<=2 步及子代理不调。";

/// Default 48 KiB ACP fallback hint when `t3-runtime-hints.json` is absent.
pub const DEFAULT_ACP_48K_FALLBACK_HINT: &str = "若 48KiB 截断 t3-code 工具，须单条直连执行 ELECTRON_RUN_AS_NODE=1 \"$T3_ACP_MCP_NODE\" ${T3_ACP_MCP_ENTRYPOINT:+\"$T3_ACP_MCP_ENTRYPOINT\"} acp-mcp-call <tool> '<json>'，严禁套壳或串联命令。";

#[derive(Debug, Clone)]
struct ParsedRuntimeHints {
    trusted: bool,
    exists: bool,
    corrupted: bool,
    fallback: bool,
    warning: Option<String>,
    enabled: bool,
    plan_update_hint: String,
    acp_48k_fallback_hint: String,
    updated_at: Option<String>,
}

impl ParsedRuntimeHints {
    fn defaults_missing() -> Self {
        Self {
            trusted: true,
            exists: false,
            corrupted: false,
            fallback: false,
            warning: None,
            enabled: true,
            plan_update_hint: DEFAULT_PLAN_UPDATE_HINT.to_owned(),
            acp_48k_fallback_hint: DEFAULT_ACP_48K_FALLBACK_HINT.to_owned(),
            updated_at: None,
        }
    }

    fn untrusted(warning: impl Into<String>) -> Self {
        Self {
            trusted: false,
            exists: true,
            corrupted: true,
            fallback: true,
            warning: Some(warning.into()),
            enabled: false,
            plan_update_hint: String::new(),
            acp_48k_fallback_hint: String::new(),
            updated_at: None,
        }
    }

    fn to_response(&self) -> Value {
        let is_default = self.trusted
            && self.enabled
            && self.plan_update_hint == DEFAULT_PLAN_UPDATE_HINT
            && self.acp_48k_fallback_hint == DEFAULT_ACP_48K_FALLBACK_HINT;

        let mut obj = Map::new();
        obj.insert("ok".to_owned(), Value::Bool(true));
        obj.insert("trusted".to_owned(), Value::Bool(self.trusted));
        obj.insert("version".to_owned(), Value::from(RUNTIME_HINTS_VERSION));
        obj.insert(
            "enabled".to_owned(),
            Value::Bool(if self.trusted { self.enabled } else { false }),
        );
        obj.insert(
            "scope".to_owned(),
            Value::String(RUNTIME_HINTS_SCOPE.to_owned()),
        );
        obj.insert(
            "planUpdateHint".to_owned(),
            Value::String(self.plan_update_hint.clone()),
        );
        obj.insert(
            "acp48kFallbackHint".to_owned(),
            Value::String(self.acp_48k_fallback_hint.clone()),
        );
        obj.insert(
            "updatedAt".to_owned(),
            self.updated_at
                .as_ref()
                .map_or(Value::Null, |s| Value::String(s.clone())),
        );
        obj.insert(
            "persisted".to_owned(),
            Value::Bool(self.exists && self.trusted),
        );
        obj.insert("isDefault".to_owned(), Value::Bool(is_default));
        obj.insert("fallback".to_owned(), Value::Bool(self.fallback));
        obj.insert("corrupted".to_owned(), Value::Bool(self.corrupted));
        if let Some(warning) = &self.warning {
            obj.insert("warning".to_owned(), Value::String(warning.clone()));
        }
        obj.insert(
            "maxLength".to_owned(),
            Value::from(RUNTIME_HINTS_MAX_LENGTH as u64),
        );
        obj.insert(
            "defaults".to_owned(),
            json!({
                "planUpdateHint": DEFAULT_PLAN_UPDATE_HINT,
                "acp48kFallbackHint": DEFAULT_ACP_48K_FALLBACK_HINT,
            }),
        );
        Value::Object(obj)
    }
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn read_parsed_runtime_hints(hub_dir: &Path) -> ParsedRuntimeHints {
    match fs::symlink_metadata(hub_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return ParsedRuntimeHints::untrusted("unsafe_hub_dir");
        }
        Ok(meta) if !meta.file_type().is_dir() => {
            return ParsedRuntimeHints::untrusted("unsafe_hub_dir");
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return ParsedRuntimeHints::defaults_missing();
        }
        Err(_) => return ParsedRuntimeHints::untrusted("hub_dir_unreadable"),
    }

    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(hub_dir) else {
        return ParsedRuntimeHints::untrusted("unsafe_hub_dir");
    };

    let file = match guard.open_regular_nofollow(Path::new(RUNTIME_HINTS_FILENAME)) {
        Ok(f) => f,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return ParsedRuntimeHints::defaults_missing();
        }
        Err(T3Error::SymlinkEscape { .. }) => {
            return ParsedRuntimeHints::untrusted("unsafe_symlink");
        }
        Err(_) => return ParsedRuntimeHints::untrusted("unsafe_file"),
    };

    let Ok(meta) = file.metadata() else {
        return ParsedRuntimeHints::untrusted("unsafe_file");
    };
    if !meta.is_file() {
        return ParsedRuntimeHints::untrusted("unsafe_file");
    }
    if meta.len() > RUNTIME_HINTS_MAX_BYTES {
        return ParsedRuntimeHints::untrusted("file_too_large");
    }

    #[cfg(unix)]
    if (meta.permissions().mode() & 0o022) != 0 {
        return ParsedRuntimeHints::untrusted("unsafe_permissions");
    }

    let mut bytes = Vec::new();
    let mut limited = file.take(RUNTIME_HINTS_MAX_BYTES.saturating_add(1));
    if limited.read_to_end(&mut bytes).is_err() {
        return ParsedRuntimeHints::untrusted("read_failed");
    }
    if (bytes.len() as u64) > RUNTIME_HINTS_MAX_BYTES {
        return ParsedRuntimeHints::untrusted("file_too_large");
    }

    let Ok(raw_text) = std::str::from_utf8(&bytes) else {
        return ParsedRuntimeHints::untrusted("invalid_utf8");
    };
    let text = raw_text.strip_prefix('\u{feff}').unwrap_or(raw_text);
    let Ok(Value::Object(doc)) = serde_json::from_str::<Value>(text) else {
        return ParsedRuntimeHints::untrusted("invalid_json");
    };

    let version_ok = doc
        .get("version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v == RUNTIME_HINTS_VERSION);
    let Some(enabled) = doc.get("enabled").and_then(Value::as_bool) else {
        return ParsedRuntimeHints::untrusted("invalid_schema");
    };
    let scope_ok = doc
        .get("scope")
        .is_none_or(|v| v.as_str() == Some(RUNTIME_HINTS_SCOPE));
    let Some(plan_hint) = doc.get("planUpdateHint").and_then(Value::as_str) else {
        return ParsedRuntimeHints::untrusted("invalid_schema");
    };
    let Some(acp_hint) = doc.get("acp48kFallbackHint").and_then(Value::as_str) else {
        return ParsedRuntimeHints::untrusted("invalid_schema");
    };

    if !version_ok
        || !scope_ok
        || plan_hint.contains('\0')
        || utf16_len(plan_hint) > RUNTIME_HINTS_MAX_LENGTH
        || acp_hint.contains('\0')
        || utf16_len(acp_hint) > RUNTIME_HINTS_MAX_LENGTH
    {
        return ParsedRuntimeHints::untrusted("invalid_schema");
    }

    let updated_at = doc
        .get("updatedAt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    ParsedRuntimeHints {
        trusted: true,
        exists: true,
        corrupted: false,
        fallback: false,
        warning: None,
        enabled,
        plan_update_hint: plan_hint.to_owned(),
        acp_48k_fallback_hint: acp_hint.to_owned(),
        updated_at,
    }
}

/// Reads and validates `<hub_dir>/t3-runtime-hints.json` without creating any files (`memory:runtimeHints:get`).
#[must_use]
pub fn get_t3_runtime_hints(hub_dir: &Path) -> Value {
    read_parsed_runtime_hints(hub_dir).to_response()
}

fn ensure_safe_hub_dir(hub_dir: &Path) -> T3Result<()> {
    match fs::symlink_metadata(hub_dir) {
        Ok(meta) if meta.file_type().is_symlink() => Err(T3Error::SymlinkEscape {
            path: hub_dir.to_path_buf(),
        }),
        Ok(meta) if !meta.is_dir() => Err(T3Error::InvalidProjectScope(format!(
            "hub directory is not a directory: {}",
            hub_dir.display()
        ))),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(hub_dir)?;
            #[cfg(unix)]
            {
                let _ = fs::set_permissions(hub_dir, fs::Permissions::from_mode(0o700));
            }
            Ok(())
        }
        Err(err) => Err(T3Error::Io(err)),
    }
}

/// Validates and atomically updates `<hub_dir>/t3-runtime-hints.json` with `0600`
/// permissions and exclusive `flock` serialization (`memory:runtimeHints:set`).
#[must_use]
pub fn set_t3_runtime_hints(hub_dir: &Path, payload: &Value) -> Value {
    let input = match payload {
        Value::Object(map) => map,
        Value::Null => {
            return set_t3_runtime_hints(hub_dir, &Value::Object(Map::new()));
        }
        _ => {
            return json!({
                "ok": false,
                "error": "invalid_payload",
                "hints": get_t3_runtime_hints(hub_dir),
            });
        }
    };

    let is_reset = match input.get("reset") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return json!({
                "ok": false,
                "error": "reset_must_be_boolean",
                "hints": get_t3_runtime_hints(hub_dir),
            });
        }
    };

    let next_enabled = match input.get("enabled") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => {
            return json!({
                "ok": false,
                "error": "enabled_must_be_boolean",
                "hints": get_t3_runtime_hints(hub_dir),
            });
        }
    };

    let mut next_plan: Option<&str> = None;
    let mut next_acp: Option<&str> = None;
    for field in ["planUpdateHint", "acp48kFallbackHint"] {
        let Some(val) = input.get(field) else {
            continue;
        };
        let Some(s) = val.as_str() else {
            return json!({
                "ok": false,
                "error": format!("{field}_must_be_string"),
                "hints": get_t3_runtime_hints(hub_dir),
            });
        };
        if s.contains('\0') {
            return json!({
                "ok": false,
                "error": format!("{field}_invalid_char"),
                "hints": get_t3_runtime_hints(hub_dir),
            });
        }
        if utf16_len(s) > RUNTIME_HINTS_MAX_LENGTH {
            return json!({
                "ok": false,
                "error": format!("{field}_too_long"),
                "maxLength": RUNTIME_HINTS_MAX_LENGTH,
                "hints": get_t3_runtime_hints(hub_dir),
            });
        }
        if field == "planUpdateHint" {
            next_plan = Some(s);
        } else {
            next_acp = Some(s);
        }
    }

    if let Err(err) = ensure_safe_hub_dir(hub_dir) {
        return json!({
            "ok": false,
            "error": err.to_string(),
            "hints": get_t3_runtime_hints(hub_dir),
        });
    }

    let guard = match SafePathGuard::new(hub_dir) {
        Ok(g) => g,
        Err(err) => {
            return json!({
                "ok": false,
                "error": err.to_string(),
                "hints": get_t3_runtime_hints(hub_dir),
            });
        }
    };

    let _lock =
        match FlockGuard::lock_exclusive_in_guard(&guard, Path::new(RUNTIME_HINTS_LOCK_FILE)) {
            Ok(l) => l,
            Err(err) => {
                return json!({
                    "ok": false,
                    "error": err.to_string(),
                    "hints": get_t3_runtime_hints(hub_dir),
                });
            }
        };

    let before = read_parsed_runtime_hints(hub_dir);
    if !is_reset && !before.trusted {
        return json!({
            "ok": false,
            "error": before.warning.as_deref().unwrap_or("runtime_hints_untrusted"),
            "hints": before.to_response(),
        });
    }

    let doc = json!({
        "version": RUNTIME_HINTS_VERSION,
        "enabled": if is_reset {
            true
        } else {
            next_enabled.unwrap_or(before.enabled)
        },
        "scope": RUNTIME_HINTS_SCOPE,
        "planUpdateHint": if is_reset {
            DEFAULT_PLAN_UPDATE_HINT.to_owned()
        } else if let Some(p) = next_plan {
            p.trim().to_owned()
        } else {
            before.plan_update_hint
        },
        "acp48kFallbackHint": if is_reset {
            DEFAULT_ACP_48K_FALLBACK_HINT.to_owned()
        } else if let Some(a) = next_acp {
            a.trim().to_owned()
        } else {
            before.acp_48k_fallback_hint
        },
        "updatedAt": now_iso_utc(),
    });

    let mut encoded = match serde_json::to_vec_pretty(&doc) {
        Ok(b) => b,
        Err(err) => {
            return json!({
                "ok": false,
                "error": format!("serialize_failed: {err}"),
                "hints": get_t3_runtime_hints(hub_dir),
            });
        }
    };
    encoded.push(b'\n');

    if let Err(err) = guard.atomic_write_0600(Path::new(RUNTIME_HINTS_FILENAME), &encoded) {
        return json!({
            "ok": false,
            "error": err.to_string(),
            "hints": get_t3_runtime_hints(hub_dir),
        });
    }

    let after = read_parsed_runtime_hints(hub_dir);
    let after_val = after.to_response();
    if !after.exists || !after.trusted || after.fallback {
        return json!({
            "ok": false,
            "error": "readback_failed",
            "hints": after_val,
        });
    }
    after_val
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> io::Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3-hints-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn runtime_hints_defaults_update_disable_and_reset() -> io::Result<()> {
        let dir = TestDir::new("crud")?;
        let hub = dir.0.join("hub");

        // Missing hub dir -> trusted defaults without creating files.
        let initial = get_t3_runtime_hints(&hub);
        assert_eq!(initial["ok"], true);
        assert_eq!(initial["trusted"], true);
        assert_eq!(initial["enabled"], true);
        assert_eq!(initial["persisted"], false);
        assert_eq!(initial["isDefault"], true);
        assert_eq!(initial["planUpdateHint"], DEFAULT_PLAN_UPDATE_HINT);
        assert!(!hub.exists());

        // Custom update persists with 0600 permissions.
        let saved = set_t3_runtime_hints(
            &hub,
            &json!({ "planUpdateHint": "  Custom plan hint  ", "enabled": false }),
        );
        assert_eq!(saved["ok"], true);
        assert_eq!(saved["trusted"], true);
        assert_eq!(saved["persisted"], true);
        assert_eq!(saved["enabled"], false);
        assert_eq!(saved["isDefault"], false);
        assert_eq!(saved["planUpdateHint"], "Custom plan hint");
        assert_eq!(saved["acp48kFallbackHint"], DEFAULT_ACP_48K_FALLBACK_HINT);

        #[cfg(unix)]
        {
            let mode = fs::metadata(hub.join(RUNTIME_HINTS_FILENAME))?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Validation rejects NUL and over-length strings without clobbering.
        let nul_err = set_t3_runtime_hints(&hub, &json!({ "planUpdateHint": "bad\0hint" }));
        assert_eq!(nul_err["ok"], false);
        assert_eq!(nul_err["error"], "planUpdateHint_invalid_char");

        let too_long = "a".repeat(RUNTIME_HINTS_MAX_LENGTH + 1);
        let len_err = set_t3_runtime_hints(&hub, &json!({ "acp48kFallbackHint": too_long }));
        assert_eq!(len_err["ok"], false);
        assert_eq!(len_err["error"], "acp48kFallbackHint_too_long");

        // Reset restores defaults.
        let reset = set_t3_runtime_hints(&hub, &json!({ "reset": true }));
        assert_eq!(reset["ok"], true);
        assert_eq!(reset["enabled"], true);
        assert_eq!(reset["isDefault"], true);
        assert_eq!(reset["planUpdateHint"], DEFAULT_PLAN_UPDATE_HINT);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn runtime_hints_fail_closed_on_corruption_unsafe_perms_and_symlinks() -> io::Result<()> {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new("sec")?;
        let hub = dir.0.join("hub");
        fs::create_dir_all(&hub)?;
        let file = hub.join(RUNTIME_HINTS_FILENAME);

        // 1. Corrupted JSON -> untrusted; non-reset set refuses, reset recovers cleanly.
        fs::write(&file, "{broken")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        let got = get_t3_runtime_hints(&hub);
        assert_eq!(got["ok"], true);
        assert_eq!(got["trusted"], false);
        assert_eq!(got["corrupted"], true);
        assert_eq!(got["warning"], "invalid_json");

        let refused = set_t3_runtime_hints(&hub, &json!({ "enabled": true }));
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"], "invalid_json");

        let recovered = set_t3_runtime_hints(&hub, &json!({ "reset": true }));
        assert_eq!(recovered["ok"], true);
        assert_eq!(recovered["trusted"], true);

        // 2. Group/world writable permissions (0666) -> untrusted.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666))?;
        let unsafe_perm = get_t3_runtime_hints(&hub);
        assert_eq!(unsafe_perm["trusted"], false);
        assert_eq!(unsafe_perm["warning"], "unsafe_permissions");

        // 3. Symlink file -> fail-closed on both get and reset!
        fs::remove_file(&file)?;
        let outside = dir.0.join("outside.json");
        fs::write(&outside, "{}")?;
        symlink(&outside, &file)?;

        let sym_get = get_t3_runtime_hints(&hub);
        assert_eq!(sym_get["trusted"], false);
        let sym_reset = set_t3_runtime_hints(&hub, &json!({ "reset": true }));
        assert_eq!(sym_reset["ok"], false);
        assert_eq!(fs::read_to_string(&outside)?, "{}");
        Ok(())
    }
}
