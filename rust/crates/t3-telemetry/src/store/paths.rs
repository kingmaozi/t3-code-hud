//! Telemetry filesystem path configuration, ID validation, and SafePathGuard-anchored file discovery.

use super::sqlite::open_readonly_sqlite;
use rusqlite::OptionalExtension;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use t3_core::SafePathGuard;

const MAX_TELEMETRY_ID_LEN: usize = 128;

/// Validates a telemetry native session / conversation / profile identifier.
///
/// Allows only `^[A-Za-z0-9._-]{1,128}$` and explicitly rejects `/`, `\`, `..`, `.`, and `\0`.
#[must_use]
pub fn is_safe_telemetry_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_TELEMETRY_ID_LEN || id == "." || id.contains("..") {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Configured filesystem locations for telemetry sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryPaths {
    /// T3 `statev2.sqlite` path.
    pub statev2_db: PathBuf,
    /// Official `usage-model-rates.json` path.
    pub model_rates_path: PathBuf,
    /// Muse sessions root (`~/.local/share/muse/sessions`).
    pub muse_sessions_root: PathBuf,
    /// Muse `session-index.db` path.
    pub muse_index_db: PathBuf,
    /// Codex sessions root (`~/.codex/sessions`).
    pub codex_sessions_root: PathBuf,
    /// Antigravity providers root (`<T3_USERDATA>/providers/antigravity`).
    pub agy_providers_root: PathBuf,
    /// Devin CLI `sessions.db` path (`~/.local/share/devin/cli/sessions.db`).
    pub devin_sessions_db: PathBuf,
}

impl TelemetryPaths {
    /// Resolves default paths from environment variables (`T3CODE_HOME`, `MUSE_DATA_DIR`,
    /// `CODEX_HOME`, `DEVIN_DATA_DIR`, `XDG_DATA_HOME`, `HOME`), matching `src/backend.cjs`.
    #[must_use]
    pub fn from_env() -> Self {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));

        let t3_userdata = env::var_os("T3CODE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".t3").join("userdata"));

        let xdg_data_home = env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        let muse_data_root = env::var_os("MUSE_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| xdg_data_home.as_ref().map(|d| d.join("muse")))
            .unwrap_or_else(|| home.join(".local").join("share").join("muse"));

        let codex_home = env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));

        let devin_data_root = env::var_os("DEVIN_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| xdg_data_home.as_ref().map(|d| d.join("devin")))
            .unwrap_or_else(|| home.join(".local").join("share").join("devin"));

        Self {
            statev2_db: t3_userdata.join("statev2.sqlite"),
            model_rates_path: t3_userdata.join("usage-model-rates.json"),
            muse_sessions_root: muse_data_root.join("sessions"),
            muse_index_db: muse_data_root.join("session-index.db"),
            codex_sessions_root: codex_home.join("sessions"),
            agy_providers_root: t3_userdata.join("providers").join("antigravity"),
            devin_sessions_db: devin_data_root.join("cli").join("sessions.db"),
        }
    }
}

pub(super) fn latest_file_mtime_ms(path: &Path) -> f64 {
    let mut best = mtime_ms(path);
    let mut wal_os = path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = PathBuf::from(wal_os);
    let wal_mt = mtime_ms(&wal_path);
    if wal_mt > best {
        best = wal_mt;
    }
    best
}

fn mtime_ms(path: &Path) -> f64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1_000.0)
}

fn verify_regular_in_guard(guard: &SafePathGuard, target: &Path) -> Option<PathBuf> {
    let resolved = guard.assert_no_symlink_segments(target, false).ok()?;
    let _file = guard.open_regular_nofollow(target).ok()?;
    Some(resolved)
}

pub(super) fn find_antigravity_conv_db(
    paths: &TelemetryPaths,
    conv_id: &str,
    provider_instance_id: Option<&str>,
) -> Option<PathBuf> {
    if !is_safe_telemetry_id(conv_id) {
        return None;
    }
    let guard = SafePathGuard::new(&paths.agy_providers_root).ok()?;
    let db_filename = format!("{conv_id}.db");

    if let Some(raw_inst) = provider_instance_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if raw_inst == "antigravity" {
            let exact_rel = Path::new("antigravity")
                .join("antigravity-acp")
                .join("conversations")
                .join(&db_filename);
            if let Some(verified) = verify_regular_in_guard(&guard, &exact_rel) {
                return Some(verified);
            }
            // Generic driver label "antigravity": allow bounded scan below when no literal
            // "antigravity" profile directory matches.
        } else {
            let profile = raw_inst.strip_prefix("antigravity:").unwrap_or(raw_inst);
            if !is_safe_telemetry_id(profile) {
                return None;
            }
            let exact_rel = Path::new(profile)
                .join("antigravity-acp")
                .join("conversations")
                .join(&db_filename);
            return verify_regular_in_guard(&guard, &exact_rel);
        }
    }

    // Flat `<agy_providers_root>/<conv_id>.db` (used when callers pass a flat directory).
    if let Some(verified) = verify_regular_in_guard(&guard, Path::new(&db_filename)) {
        return Some(verified);
    }

    let Ok(entries) = fs::read_dir(guard.anchor()) else {
        return None;
    };
    let mut profile_names: Vec<OsString> = Vec::new();
    for ent in entries.flatten() {
        if ent.file_type().ok().is_some_and(|ft| ft.is_dir()) {
            profile_names.push(ent.file_name());
        }
    }
    profile_names.sort();
    for name in profile_names {
        let rel = Path::new(&name)
            .join("antigravity-acp")
            .join("conversations")
            .join(&db_filename);
        if let Some(verified) = verify_regular_in_guard(&guard, &rel) {
            return Some(verified);
        }
    }
    None
}

pub(super) fn find_muse_session_jsonl_guarded(
    paths: &TelemetryPaths,
    native_id: &str,
) -> Option<(SafePathGuard, PathBuf)> {
    if !is_safe_telemetry_id(native_id) {
        return None;
    }
    let guard = SafePathGuard::new(&paths.muse_sessions_root).ok()?;
    let direct_rel = Path::new(native_id).join("session.jsonl");
    if let Some(verified) = verify_regular_in_guard(&guard, &direct_rel) {
        return Some((guard, verified));
    }
    // Fallback to session-index.db (strictly read-only, zero-write) with SafePathGuard anchoring.
    if let Ok(Some(conn)) = open_readonly_sqlite(&paths.muse_index_db)
        && let Ok(mut stmt) = conn
            .prepare_cached("SELECT session_log_path FROM sessions WHERE session_id = ?1 LIMIT 1")
        && let Ok(Some(raw_path)) = stmt
            .query_row([native_id], |r| r.get::<_, Option<String>>(0))
            .optional()
            .map(Option::flatten)
    {
        let candidate = PathBuf::from(raw_path);
        if let Some(verified) = verify_regular_in_guard(&guard, &candidate) {
            return Some((guard, verified));
        }
    }
    // Bounded directory walk fallback for date-partitioned YYYY/MM/DD/<id>/session.jsonl.
    let found = find_file_in_tree_nofollow(guard.anchor(), 4, &|p| {
        p.file_name().and_then(|n| n.to_str()) == Some("session.jsonl")
            && p.parent()
                .and_then(|d| d.file_name())
                .and_then(|n| n.to_str())
                == Some(native_id)
    })?;
    let verified = verify_regular_in_guard(&guard, &found)?;
    Some((guard, verified))
}

pub(super) fn find_codex_session_jsonl_guarded(
    paths: &TelemetryPaths,
    native_id: &str,
) -> Option<(SafePathGuard, PathBuf)> {
    if !is_safe_telemetry_id(native_id) {
        return None;
    }
    let guard = SafePathGuard::new(&paths.codex_sessions_root).ok()?;
    let exact = format!("{native_id}.jsonl");
    let suffixed = format!("-{native_id}.jsonl");
    let found = find_file_in_tree_nofollow(guard.anchor(), 4, &|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name == exact || name.ends_with(&suffixed))
    })?;
    let verified = verify_regular_in_guard(&guard, &found)?;
    Some((guard, verified))
}

fn find_file_in_tree_nofollow(
    dir: &Path,
    max_depth: usize,
    predicate: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return None;
    };
    for ent in entries.flatten() {
        let Ok(ft) = ent.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = ent.path();
        if ft.is_file() {
            if predicate(&path) {
                return Some(path);
            }
        } else if max_depth > 0
            && ft.is_dir()
            && let Some(found) = find_file_in_tree_nofollow(&path, max_depth - 1, predicate)
        {
            return Some(found);
        }
    }
    None
}
