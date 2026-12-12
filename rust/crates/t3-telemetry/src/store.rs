//! Persistent read-only SQLite telemetry aggregator for T3 `statev2.sqlite`,
//! Antigravity `conversations/<convId>.db`, Devin `sessions.db`, and native JSONL logs.
//!
//! Strictly opens every SQLite database with `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`.
//! Missing databases gracefully yield empty snapshots and never create or mutate any database file.

mod context;

use crate::jsonl_tail::{
    IncrementalJsonlTailer, JsonlFormat, ModelDecodeBucket, UsageStepSample, UsageSummary,
    parse_iso8601_ms,
};
use crate::protobuf::{MAX_PROTO_BYTES, decode_agy_step_metadata};
use crate::rates::{
    ModelRate, OfficialRateCatalog, RateCatalogCache, TokenUsageCounts, price_step,
    resolve_model_rate,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use t3_core::{SafePathGuard, T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

const EPOCH_2000_MS: f64 = 946_684_800_000.0;
const MAX_VISITED_SUBAGENT_THREADS: usize = 2_000;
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

/// Summary of a project row from `projection_projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    /// Project identifier.
    pub project_id: String,
    /// Human-readable project title.
    pub title: String,
    /// Project workspace root directory.
    pub workspace_root: String,
    /// Last updated timestamp string, if present.
    pub updated_at: Option<String>,
}

/// Summary of a subagent row from `orchestration_v2_projection_subagents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentSummary {
    /// Subagent identifier.
    pub subagent_id: Option<String>,
    /// Parent run identifier.
    pub run_id: Option<String>,
    /// Delegated child thread identifier, if app-owned.
    pub child_thread_id: Option<String>,
    /// Provider driver name.
    pub driver: Option<String>,
    /// Current status string.
    pub status: Option<String>,
    /// Start timestamp.
    pub started_at: Option<String>,
    /// Completion timestamp.
    pub completed_at: Option<String>,
}

/// Structured thread telemetry snapshot returned by [`TelemetryAggregator::aggregate_thread`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTelemetrySnapshot {
    /// `true` when a thread was located and aggregated; `false` for missing DB / missing thread.
    pub ok: bool,
    /// Resolved T3 thread ID.
    pub thread_id: Option<String>,
    /// Associated project ID.
    pub project_id: Option<String>,
    /// Associated project title.
    pub project_title: Option<String>,
    /// Local repository or worktree path if it exists on disk.
    pub repo_path: Option<String>,
    /// Git branch recorded on the thread payload, if any.
    pub branch: Option<String>,
    /// Thread title.
    pub title: Option<String>,
    /// Attribution source (`"native"`, `"sqlite-fallback"`, or `"empty"`).
    pub source: String,
    /// Effective provider/driver identifier.
    pub provider: Option<String>,
    /// Effective model identifier.
    pub model: Option<String>,
    /// Whether the latest turn or active provider session is running.
    pub is_running: bool,
    /// Total provider turns recorded.
    pub turn_count: u64,
    /// Total usage steps observed.
    pub step_count: u64,
    /// Main-thread uncached input tokens.
    pub uncached: u64,
    /// Main-thread cache-read input tokens.
    pub cached: u64,
    /// Main-thread cache-write input tokens.
    pub cache_write: u64,
    /// Main-thread total prompt tokens (`uncached + cached + cache_write`).
    pub input: u64,
    /// Main-thread output tokens (includes reasoning tokens).
    pub output: u64,
    /// Main-thread reasoning tokens.
    pub reasoning: u64,
    /// Main-thread USD cost.
    pub usd: f64,
    /// Main-thread USD saved via prompt caching.
    pub saved_usd: f64,
    /// Session-wide cache hit ratio across main + subagents.
    pub session_cache_rate: Option<f64>,
    /// Latest turn cache hit ratio (with AGY double-count dedup).
    pub turn_cache_rate: Option<f64>,
    /// Latest individual call cache hit ratio from native logs.
    pub last_call_cache_rate: Option<f64>,
    /// Headline tokens/second throughput.
    pub tok_per_sec: Option<f64>,
    /// Most recent streaming decode throughput (tok/s).
    pub last_decode_tps: Option<f64>,
    /// Session-wide E2E throughput (tok/s).
    pub e2e_tok_per_sec: Option<f64>,
    /// Per-model rounded decode throughput (`tok / sec`).
    pub by_model_speed: BTreeMap<String, f64>,
    /// Latest context window usage estimate.
    pub context_used: Option<u64>,
    /// Effective context window capacity.
    pub context_max: Option<u64>,
    /// Provenance of `context_max`.
    pub context_max_source: Option<String>,
    /// Number of unique descendant subagents aggregated.
    pub subagent_count: u64,
    /// Subagent USD cost.
    pub subagent_usd: f64,
    /// Subagent USD saved via prompt caching.
    pub subagent_saved_usd: f64,
    /// Subagent total prompt tokens.
    pub subagent_input: u64,
    /// Subagent cache-read tokens.
    pub subagent_cached: u64,
    /// Subagent output tokens.
    pub subagent_output: u64,
    /// Subagent reasoning tokens.
    pub subagent_reasoning: u64,
    /// Combined main + subagent USD cost.
    pub combined_usd: f64,
    /// Combined main + subagent USD saved.
    pub combined_saved_usd: f64,
    /// Combined main + subagent total tokens (`input + output`).
    pub combined_tokens: u64,
    /// Deduplicated descendant subagent metadata records.
    pub subagents: Vec<SubagentSummary>,
}

impl ThreadTelemetrySnapshot {
    /// Returns a clean empty snapshot for missing databases or threads.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            ok: false,
            source: "empty".to_owned(),
            ..Self::default()
        }
    }
}

struct CachedReadOnlyConn {
    path: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    mtime: Option<SystemTime>,
    immutable: bool,
    conn: Connection,
}

/// Opens a SQLite database strictly in zero-write read-only mode (`SQLITE_OPEN_READ_ONLY` +
/// `PRAGMA query_only = ON`), guaranteeing that SQLite never creates or modifies `-shm` files
/// in the source directory.
///
/// - When no active non-empty `-wal` sidecar exists, opens via SQLite URI
///   `file:<encoded>?immutable=1` (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_URI`) so even WAL-header
///   databases never create `-shm`.
/// - When a non-empty `-wal` sidecar exists alongside an existing `-shm`, opens read-only to see
///   live WAL frames without creating a new `-shm`.
/// - When a non-empty `-wal` exists but `-shm` is missing, refuses to touch the source directory
///   and returns an explicit [`T3Error::Sqlite`] error.
/// - Returns `Ok(None)` if `path` does not exist; never creates or writes any database file.
pub fn open_readonly_sqlite(path: impl AsRef<Path>) -> T3Result<Option<Connection>> {
    open_readonly_sqlite_with_mode(path.as_ref()).map(|opt| opt.map(|(conn, _)| conn))
}

fn open_readonly_sqlite_with_mode(path_ref: &Path) -> T3Result<Option<(Connection, bool)>> {
    let sym_meta = match fs::symlink_metadata(path_ref) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if sym_meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: path_ref.to_path_buf(),
        });
    }
    if !sym_meta.file_type().is_file() {
        return Ok(None);
    }

    let (has_nonempty_wal, has_shm) = wal_sidecar_state(path_ref)?;

    let (conn, opened_immutable) = if !has_nonempty_wal {
        let uri = encode_sqlite_immutable_uri(path_ref);
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&uri, flags).map_err(|err| {
            T3Error::Sqlite(format!(
                "failed to open immutable {}: {err}",
                path_ref.display()
            ))
        })?;
        (conn, true)
    } else if has_shm {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path_ref, flags).map_err(|err| {
            T3Error::Sqlite(format!("failed to open {}: {err}", path_ref.display()))
        })?;
        (conn, false)
    } else {
        return Err(T3Error::Sqlite(format!(
            "refusing to open WAL database with non-empty -wal and missing -shm without creating -shm: {}",
            path_ref.display()
        )));
    };

    conn.execute_batch("PRAGMA query_only = ON; PRAGMA busy_timeout = 2500;")
        .map_err(|err| T3Error::Sqlite(format!("failed to set read-only pragmas: {err}")))?;
    Ok(Some((conn, opened_immutable)))
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn wal_sidecar_state(db_path: &Path) -> T3Result<(bool, bool)> {
    let wal_path = sidecar_path(db_path, "-wal");
    let has_nonempty_wal = match fs::symlink_metadata(&wal_path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(T3Error::SymlinkEscape { path: wal_path });
        }
        Ok(m) if m.file_type().is_file() => m.len() > 0,
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.into()),
    };

    let shm_path = sidecar_path(db_path, "-shm");
    let has_shm = match fs::symlink_metadata(&shm_path) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(T3Error::SymlinkEscape { path: shm_path });
        }
        Ok(m) if m.file_type().is_file() => true,
        Ok(_) => false,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.into()),
    };

    Ok((has_nonempty_wal, has_shm))
}

fn encode_sqlite_immutable_uri(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    #[cfg(unix)]
    let raw_bytes = abs.as_os_str().as_bytes();
    #[cfg(not(unix))]
    let owned_utf8 = abs.to_string_lossy().replace('\\', "/");
    #[cfg(not(unix))]
    let raw_bytes = owned_utf8.as_bytes();

    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut uri = String::with_capacity(raw_bytes.len() + 24);
    uri.push_str("file:");
    for &b in raw_bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            uri.push(char::from(b));
        } else {
            uri.push('%');
            uri.push(char::from(HEX[usize::from(b >> 4)]));
            uri.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// Reads an Antigravity `conversations/<convId>.db` strictly read-only and extracts token/speed metrics.
pub fn read_antigravity_conv_db(
    db_path: impl AsRef<Path>,
    fallback_model: Option<&str>,
    catalog: Option<&OfficialRateCatalog>,
) -> T3Result<Option<UsageSummary>> {
    let Some(conn) = open_readonly_sqlite(db_path.as_ref())? else {
        return Ok(None);
    };
    read_antigravity_conv_conn(&conn, fallback_model, catalog)
}

fn read_antigravity_conv_conn(
    conn: &Connection,
    fallback_model: Option<&str>,
    catalog: Option<&OfficialRateCatalog>,
) -> T3Result<Option<UsageSummary>> {
    let has_step_type = table_columns(conn, "steps")
        .map(|cols| cols.contains("step_type"))
        .unwrap_or(false);

    let max_proto_bytes = i64::try_from(MAX_PROTO_BYTES).unwrap_or(1024 * 1024);
    let sql = if has_step_type {
        "SELECT idx, step_type, \
                CASE WHEN metadata IS NOT NULL AND length(metadata) <= ?1 THEN metadata ELSE NULL END AS metadata, \
                CASE WHEN metadata IS NOT NULL AND length(metadata) > ?1 THEN 1 ELSE 0 END AS oversized \
         FROM steps \
         WHERE (metadata IS NOT NULL AND length(metadata) <= ?1) OR step_type = 15 \
         ORDER BY idx ASC"
    } else {
        "SELECT idx, NULL AS step_type, metadata, 0 AS oversized \
         FROM steps \
         WHERE metadata IS NOT NULL AND length(metadata) <= ?1 \
         ORDER BY idx ASC"
    };

    let mut stmt = match conn.prepare_cached(sql) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };

    let mut rows = stmt
        .query([max_proto_bytes])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;

    let mut summary = UsageSummary {
        model: fallback_model.map(str::to_owned),
        ..UsageSummary::default()
    };
    let mut last_stream_sec: Option<f64> = None;

    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        let step_type: Option<i64> = row.get(1).ok();
        let metadata: Option<Vec<u8>> = row.get(2).ok();
        let oversized: i64 = row.get(3).unwrap_or(0);
        if oversized != 0 {
            continue;
        }

        let Some(meta_bytes) = metadata else {
            if step_type == Some(15) {
                summary.last_decode_tps = None;
                last_stream_sec = None;
                summary.last_step_cache_rate = None;
                summary.last_speed_event_ms = None;
                summary.has_pending_unfinished_call_after_last_usage = true;
            }
            continue;
        };

        let Ok(decoded) = decode_agy_step_metadata(&meta_bytes) else {
            continue;
        };

        if let Some(ev_ms) = decoded.event_ms {
            summary.last_event_ms = Some(ev_ms);
        }

        if let Some(st) = step_type
            && st != 15
        {
            match decoded.usage {
                Some(u) if u.total_tokens() > 0 => {}
                _ => continue,
            }
        }

        let Some(usage) = decoded.usage else {
            if step_type == Some(15) {
                summary.last_decode_tps = None;
                last_stream_sec = None;
                summary.last_step_cache_rate = None;
                summary.last_speed_event_ms = None;
                summary.has_pending_unfinished_call_after_last_usage = true;
            }
            continue;
        };

        summary.last_decode_tps = None;
        last_stream_sec = None;
        summary.last_speed_event_ms = None;
        summary.last_step_cache_rate = None;

        let prompt_total = usage.prompt_total();
        if prompt_total.saturating_add(usage.output) == 0 {
            if step_type == Some(15) {
                summary.has_pending_unfinished_call_after_last_usage = true;
            }
            continue;
        }

        summary.step_count = summary.step_count.saturating_add(1);
        summary.last_usage_event_ms = decoded.event_ms;
        summary.has_pending_unfinished_call_after_last_usage = false;

        if let Some(m) = decoded.model {
            summary.model = Some(m);
        }

        let bounded_reasoning = usage.reasoning.min(usage.output);
        summary.uncached = summary.uncached.saturating_add(usage.uncached);
        summary.cached = summary.cached.saturating_add(usage.cache_read);
        summary.cache_write = summary.cache_write.saturating_add(usage.cache_write);
        summary.output = summary.output.saturating_add(usage.output);
        summary.reasoning = summary.reasoning.saturating_add(bounded_reasoning);

        let priced = price_step(
            catalog,
            TokenUsageCounts {
                uncached: usage.uncached,
                cached: usage.cache_read,
                cache_write: usage.cache_write,
                output: usage.output,
            },
            summary.model.as_deref(),
            Some("gemini"),
        );
        summary.usd += priced.usd;
        summary.saved_usd += priced.saved_usd;

        if prompt_total > 0 {
            summary.last_step_cache_rate = Some((usage.cache_read as f64) / (prompt_total as f64));
            summary.last_context_prompt = Some(prompt_total.saturating_add(usage.output));
            summary.usage_steps.push(UsageStepSample {
                event_ms: decoded.event_ms,
                prompt: prompt_total,
                cached: usage.cache_read,
            });
        }

        if let (Some(t1), Some(t7)) = (decoded.t1_sec, decoded.t7_sec)
            && t7 > t1 + 0.05
            && usage.output > 0
        {
            summary.e2e_tokens_sum = summary.e2e_tokens_sum.saturating_add(usage.output);
            summary.e2e_sec_sum += t7 - t1;
        }

        let stream_tok = if usage.visible_out > 0 {
            usage.visible_out
        } else {
            usage.output
        };
        if let (Some(t6), Some(t7)) = (decoded.t6_sec, decoded.t7_sec)
            && t7 - t6 >= 0.18
            && stream_tok >= 25
        {
            let s_dur = t7 - t6;
            let s_tps = (stream_tok as f64) / s_dur;
            if s_tps <= 900.0 {
                summary.decode_tokens_sum = summary.decode_tokens_sum.saturating_add(stream_tok);
                summary.decode_sec_sum += s_dur;
                if let Some(m) = summary.model.as_deref() {
                    let bucket = summary.by_model_decode.entry(m.to_owned()).or_default();
                    bucket.tok = bucket.tok.saturating_add(stream_tok);
                    bucket.sec += s_dur;
                }
                summary.last_decode_tps = Some(s_tps);
                last_stream_sec = Some(s_dur);
                summary.last_speed_event_ms = decoded.event_ms;
            }
        }
    }

    let avg_decode_tps = if summary.decode_sec_sum > 0.2 {
        Some((summary.decode_tokens_sum as f64) / summary.decode_sec_sum)
    } else {
        None
    };
    let avg_e2e_tps = if summary.e2e_sec_sum > 0.2 {
        Some((summary.e2e_tokens_sum as f64) / summary.e2e_sec_sum)
    } else {
        None
    };

    summary.avg_decode_tps = avg_decode_tps;
    summary.e2e_tok_per_sec = avg_e2e_tps;
    summary.tok_per_sec = avg_decode_tps.or(summary.last_decode_tps).or(avg_e2e_tps);
    summary.duration_sec = last_stream_sec;

    Ok(Some(summary))
}

/// Reads a Devin CLI session from `sessions.db` strictly read-only with request-ID deduplication.
pub fn read_devin_session_db(
    db_path: impl AsRef<Path>,
    session_id: &str,
    fallback_model: Option<&str>,
    catalog: Option<&OfficialRateCatalog>,
) -> T3Result<Option<UsageSummary>> {
    if session_id.trim().is_empty() {
        return Ok(None);
    }
    let Some(conn) = open_readonly_sqlite(db_path.as_ref())? else {
        return Ok(None);
    };
    read_devin_session_conn(&conn, session_id, fallback_model, catalog)
}

fn read_devin_session_conn(
    conn: &Connection,
    session_id: &str,
    fallback_model: Option<&str>,
    catalog: Option<&OfficialRateCatalog>,
) -> T3Result<Option<UsageSummary>> {
    let sess_model: Option<String> =
        match conn.prepare_cached("SELECT model FROM sessions WHERE id = ?1") {
            Ok(mut stmt) => stmt
                .query_row([session_id], |row| row.get::<_, Option<String>>(0))
                .optional()
                .map_err(|err| T3Error::Sqlite(err.to_string()))?
                .flatten()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            Err(err) if is_missing_schema_error(&err) => return Ok(None),
            Err(err) => return Err(T3Error::Sqlite(err.to_string())),
        };

    let mut stmt = match conn.prepare_cached(
        "SELECT row_id, created_at, chat_message FROM message_nodes WHERE session_id = ?1 ORDER BY row_id ASC",
    ) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };

    let mut rows = stmt
        .query([session_id])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;

    let mut summary = UsageSummary {
        model: sess_model.or_else(|| fallback_model.map(str::to_owned)),
        ..UsageSummary::default()
    };
    let mut seen_requests: HashSet<String> = HashSet::new();
    let mut last_decode_sec: Option<f64> = None;

    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        let created_raw: rusqlite::types::Value =
            row.get(1).unwrap_or(rusqlite::types::Value::Null);
        let chat_msg_str: Option<String> = row.get(2).ok();
        let Some(raw_json) = chat_msg_str else {
            continue;
        };
        let Ok(cm) = serde_json::from_str::<Value>(&raw_json) else {
            continue;
        };
        if cm.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(meta) = cm.get("metadata") else {
            continue;
        };
        let Some(metrics) = meta.get("metrics").and_then(Value::as_object) else {
            continue;
        };

        let created_ms_raw = meta
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_iso8601_ms)
            .or_else(|| sqlite_value_to_ms(&created_raw));
        let event_ms = created_ms_raw.filter(|&ms| ms >= EPOCH_2000_MS);

        let req_key = meta
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let start_gen = meta
                    .get("started_generation_at")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let meta_created = meta
                    .get("created_at")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| sqlite_value_to_key_part(&created_raw));
                let out_key = metrics
                    .get("output_tokens")
                    .map(Value::to_string)
                    .unwrap_or_default();
                format!("{start_gen}|{meta_created}|{out_key}")
            });
        if !seen_requests.insert(req_key) {
            continue;
        }

        summary.last_step_cache_rate = None;
        summary.last_decode_tps = None;
        last_decode_sec = None;
        summary.last_speed_event_ms = None;

        if let Some(ms) = event_ms {
            summary.last_event_ms = Some(ms);
            summary.last_usage_event_ms = Some(ms);
        }

        if let Some(gen_model) = meta
            .get("generation_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            summary.model = Some(gen_model.to_owned());
        }

        let unc = val_nonneg_u64(metrics.get("input_tokens"));
        let cr = val_nonneg_u64(
            metrics
                .get("cache_read_tokens")
                .or_else(|| metrics.get("cached_input_tokens"))
                .or_else(|| metrics.get("cache_read_input_tokens")),
        );
        let cw = val_nonneg_u64(metrics.get("cache_creation_tokens"));
        let out = val_nonneg_u64(metrics.get("output_tokens"));
        let total_prompt = unc.saturating_add(cr).saturating_add(cw);
        let ctx_in = val_positive_u64(metrics.get("context_input_tokens")).unwrap_or(total_prompt);

        summary.uncached = summary.uncached.saturating_add(unc);
        summary.cached = summary.cached.saturating_add(cr);
        summary.cache_write = summary.cache_write.saturating_add(cw);
        summary.output = summary.output.saturating_add(out);
        summary.step_count = summary.step_count.saturating_add(1);

        let priced = price_step(
            catalog,
            TokenUsageCounts {
                uncached: unc,
                cached: cr,
                cache_write: cw,
                output: out,
            },
            summary.model.as_deref(),
            Some("acpRegistry_devin"),
        );
        summary.usd += priced.usd;
        summary.saved_usd += priced.saved_usd;

        if total_prompt > 0 {
            let clamped_cr = cr.min(total_prompt);
            summary.last_step_cache_rate = Some((clamped_cr as f64) / (total_prompt as f64));
            summary.usage_steps.push(UsageStepSample {
                event_ms,
                prompt: total_prompt,
                cached: clamped_cr,
            });
        }
        if ctx_in > 0 || out > 0 {
            summary.last_context_prompt = Some(ctx_in.saturating_add(out));
        }

        let total_ms = metrics.get("total_time_ms").and_then(val_finite_f64);
        let ttft_ms = metrics.get("ttft_ms").and_then(val_finite_f64);
        let decode_sec = match (total_ms, ttft_ms) {
            (Some(t), Some(ft)) if t > ft => Some((t - ft) / 1_000.0),
            _ => None,
        };
        let e2e_sec = total_ms.filter(|&t| t > 0.0).map(|t| t / 1_000.0);

        if let Some(es) = e2e_sec
            && es >= 0.1
            && out > 0
        {
            summary.e2e_tokens_sum = summary.e2e_tokens_sum.saturating_add(out);
            summary.e2e_sec_sum += es;
        }

        let chosen_sec = if out >= 15
            && let Some(ds) = decode_sec
            && ds >= 0.15
            && (out as f64) / ds <= 1_500.0
        {
            Some(ds)
        } else if out >= 15
            && let Some(es) = e2e_sec
            && es >= 0.15
            && (out as f64) / es <= 1_500.0
        {
            Some(es)
        } else {
            None
        };

        if let Some(sec) = chosen_sec {
            let tps = (out as f64) / sec;
            summary.decode_tokens_sum = summary.decode_tokens_sum.saturating_add(out);
            summary.decode_sec_sum += sec;
            summary.last_decode_tps = Some(tps);
            last_decode_sec = Some(sec);
            if let Some(ms) = event_ms {
                summary.last_speed_event_ms = Some(ms);
            }
            if let Some(m) = summary.model.as_deref() {
                let bucket = summary.by_model_decode.entry(m.to_owned()).or_default();
                bucket.tok = bucket.tok.saturating_add(out);
                bucket.sec += sec;
            }
        }
    }

    if summary.step_count == 0 {
        return Ok(None);
    }

    let avg_decode_tps = if summary.decode_sec_sum > 0.1 {
        Some((summary.decode_tokens_sum as f64) / summary.decode_sec_sum)
    } else {
        None
    };
    let avg_e2e_tps = if summary.e2e_sec_sum > 0.1 {
        Some((summary.e2e_tokens_sum as f64) / summary.e2e_sec_sum)
    } else {
        None
    };
    summary.avg_decode_tps = avg_decode_tps;
    summary.e2e_tok_per_sec = avg_e2e_tps;
    summary.tok_per_sec = avg_decode_tps.or(summary.last_decode_tps).or(avg_e2e_tps);
    summary.duration_sec = last_decode_sec;

    Ok(Some(summary))
}

/// Persistent read-only telemetry aggregator designed for millisecond-level reuse in `t3-daemon`.
pub struct TelemetryAggregator {
    paths: TelemetryPaths,
    statev2: Option<CachedReadOnlyConn>,
    devin: Option<CachedReadOnlyConn>,
    rates_cache: RateCatalogCache,
    jsonl_tailer: IncrementalJsonlTailer,
}

impl TelemetryAggregator {
    /// Creates an aggregator with explicit filesystem paths.
    #[must_use]
    pub fn new(paths: TelemetryPaths) -> Self {
        let rates_cache = RateCatalogCache::new(&paths.model_rates_path);
        Self {
            paths,
            statev2: None,
            devin: None,
            rates_cache,
            jsonl_tailer: IncrementalJsonlTailer::default(),
        }
    }

    /// Creates an aggregator configured from environment defaults.
    #[must_use]
    pub fn from_env() -> Self {
        Self::new(TelemetryPaths::from_env())
    }

    /// Returns the configured [`TelemetryPaths`].
    #[must_use]
    pub fn paths(&self) -> &TelemetryPaths {
        &self.paths
    }

    /// Returns a reference to the underlying incremental JSONL tailer.
    #[must_use]
    pub fn jsonl_tailer(&self) -> &IncrementalJsonlTailer {
        &self.jsonl_tailer
    }

    /// Resolves a model rate using the cached official rate catalog and HUD fallback rules.
    pub fn resolve_rate(
        &mut self,
        model: Option<&str>,
        provider: Option<&str>,
        prompt_tokens: u64,
    ) -> ModelRate {
        let catalog = self.rates_cache.get_or_reload();
        resolve_model_rate(catalog, model, provider, prompt_tokens)
    }

    /// Incrementally tails a Muse or Codex JSONL log using the internal cursor cache.
    pub fn tail_jsonl(
        &mut self,
        path: impl AsRef<Path>,
        format: JsonlFormat,
        fallback_model: Option<&str>,
    ) -> T3Result<Option<UsageSummary>> {
        let catalog = self.rates_cache.get_or_reload().cloned();
        self.jsonl_tailer
            .tail_file(path, format, fallback_model, catalog.as_ref())
    }

    /// Reads an Antigravity `conversations/<convId>.db` strictly read-only.
    pub fn read_antigravity_conv(
        &mut self,
        db_path: impl AsRef<Path>,
        fallback_model: Option<&str>,
    ) -> T3Result<Option<UsageSummary>> {
        let catalog = self.rates_cache.get_or_reload().cloned();
        read_antigravity_conv_db(db_path, fallback_model, catalog.as_ref())
    }

    /// Reads a Devin session from `sessions.db` strictly read-only (reusing cached connection if matching path).
    pub fn read_devin_session(
        &mut self,
        session_id: &str,
        fallback_model: Option<&str>,
    ) -> T3Result<Option<UsageSummary>> {
        let catalog = self.rates_cache.get_or_reload().cloned();
        let db_path = self.paths.devin_sessions_db.clone();
        refresh_cached_conn(&mut self.devin, &db_path)?;
        let Some(cached) = self.devin.as_ref() else {
            return Ok(None);
        };
        read_devin_session_conn(&cached.conn, session_id, fallback_model, catalog.as_ref())
    }

    /// Lists projects recorded in `statev2.sqlite` (`projection_projects`), returning empty if DB is absent.
    pub fn list_projects(&mut self) -> T3Result<Vec<ProjectSummary>> {
        let db_path = self.paths.statev2_db.clone();
        refresh_cached_conn(&mut self.statev2, &db_path)?;
        let Some(cached) = self.statev2.as_ref() else {
            return Ok(Vec::new());
        };
        let mut stmt = match cached.conn.prepare_cached(
            "SELECT project_id, title, workspace_root, updated_at FROM projection_projects ORDER BY updated_at DESC",
        ) {
            Ok(s) => s,
            Err(err) if is_missing_schema_error(&err) => return Ok(Vec::new()),
            Err(err) => return Err(T3Error::Sqlite(err.to_string())),
        };
        let mut rows = stmt
            .query([])
            .map_err(|err| T3Error::Sqlite(err.to_string()))?;
        let mut out = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|err| T3Error::Sqlite(err.to_string()))?
        {
            let project_id: String = row.get(0).unwrap_or_default();
            let title: String = row.get(1).unwrap_or_default();
            let workspace_root: String = row.get(2).unwrap_or_default();
            let updated_at: Option<String> = row.get(3).ok();
            out.push(ProjectSummary {
                project_id,
                title,
                workspace_root,
                updated_at,
            });
        }
        Ok(out)
    }

    /// Aggregates full telemetry for `thread_id` (or the latest non-archived thread when `None`).
    ///
    /// Gracefully returns [`ThreadTelemetrySnapshot::empty()`] if `statev2.sqlite` or the thread does not exist.
    pub fn aggregate_thread(
        &mut self,
        thread_id: Option<&str>,
    ) -> T3Result<ThreadTelemetrySnapshot> {
        let db_path = self.paths.statev2_db.clone();
        refresh_cached_conn(&mut self.statev2, &db_path)?;
        let catalog = self.rates_cache.get_or_reload().cloned();

        let Some(cached) = self.statev2.as_ref() else {
            return Ok(ThreadTelemetrySnapshot::empty());
        };
        let conn = &cached.conn;

        let Some(thread_row) = load_thread_row(conn, thread_id)? else {
            return Ok(ThreadTelemetrySnapshot::empty());
        };

        let thread_payload = parse_json_opt(thread_row.payload_json.as_deref());
        let project_row = load_project_row(conn, &thread_row.project_id)?;
        let ps_row = load_latest_provider_session(conn, &thread_row.thread_id)?;

        let selected_provider = thread_payload
            .as_ref()
            .and_then(|p| p.get("modelSelection"))
            .and_then(|ms| ms.get("provider").or_else(|| ms.get("instanceId")))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let selected_model = thread_payload
            .as_ref()
            .and_then(|p| p.get("modelSelection"))
            .and_then(|ms| ms.get("model"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let active_provider_thread_id = thread_payload
            .as_ref()
            .and_then(|p| p.get("activeProviderThreadId"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        let ps_provider = ps_row.as_ref().and_then(|ps| {
            normalize_effective_driver(ps.driver.as_deref(), ps.provider.as_deref())
        });
        let base_model = ps_row
            .as_ref()
            .and_then(|ps| ps.model.clone())
            .or_else(|| selected_model.clone());
        let base_provider = ps_provider
            .clone()
            .or_else(|| selected_provider.clone())
            .or_else(|| thread_row.default_provider.clone());

        // Aggregate main thread (reading native files + statev2 turns).
        let main_tel = aggregate_single_thread(
            conn,
            &self.paths,
            &mut self.jsonl_tailer,
            catalog.as_ref(),
            ThreadAggregationTarget {
                thread_id: &thread_row.thread_id,
                fallback_model: base_model.as_deref(),
                fallback_provider: base_provider.as_deref(),
                active_provider_thread_id: active_provider_thread_id.as_deref(),
            },
        )?;

        // Recursively aggregate child/grandchild subagents via BFS.
        let mut visited_threads: HashSet<String> = HashSet::new();
        visited_threads.insert(thread_row.thread_id.clone());
        let mut visited_subagent_ids: HashSet<String> = HashSet::new();
        let mut visited_muse_native: HashSet<String> = HashSet::new();
        let mut subagents: Vec<SubagentSummary> = Vec::new();
        let mut queue: VecDeque<(String, Option<String>)> = VecDeque::new();
        queue.push_back((thread_row.thread_id.clone(), None));

        let mut subagent_usd = 0.0_f64;
        let mut subagent_saved_usd = 0.0_f64;
        let mut subagent_input = 0_u64;
        let mut subagent_cached = 0_u64;
        let mut subagent_output = 0_u64;
        let mut subagent_reasoning = 0_u64;
        let mut subagent_count = 0_u64;

        while let Some((cur_parent, parent_run_id)) = queue.pop_front() {
            if visited_threads.len() >= MAX_VISITED_SUBAGENT_THREADS {
                break;
            }
            let rows = load_subagent_rows(conn, &cur_parent)?;
            for sr in rows {
                let effective_run_id = if cur_parent == thread_row.thread_id {
                    sr.run_id.clone()
                } else {
                    parent_run_id.clone().or_else(|| sr.run_id.clone())
                };
                let sub_key = sr
                    .subagent_id
                    .as_deref()
                    .or(sr.child_thread_id.as_deref())
                    .map(str::to_owned);
                let record_sub = match &sub_key {
                    Some(k) => visited_subagent_ids.insert(k.clone()),
                    None => true,
                };
                if record_sub {
                    subagents.push(SubagentSummary {
                        subagent_id: sr.subagent_id.clone(),
                        run_id: effective_run_id.clone(),
                        child_thread_id: sr.child_thread_id.clone(),
                        driver: sr.driver.clone(),
                        status: sr.status.clone(),
                        started_at: sr.started_at.clone(),
                        completed_at: sr.completed_at.clone(),
                    });
                }

                if let Some(child_tid) = sr
                    .child_thread_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !visited_threads.insert(child_tid.to_owned()) {
                        continue;
                    }
                    queue.push_back((child_tid.to_owned(), effective_run_id));
                    subagent_count = subagent_count.saturating_add(1);

                    let child_meta = load_thread_row(conn, Some(child_tid))?;
                    let child_payload = child_meta
                        .as_ref()
                        .and_then(|c| parse_json_opt(c.payload_json.as_deref()));
                    let child_model = child_payload
                        .as_ref()
                        .and_then(|p| p.get("modelSelection"))
                        .and_then(|ms| ms.get("model"))
                        .and_then(Value::as_str)
                        .or(base_model.as_deref());
                    let child_provider = child_payload
                        .as_ref()
                        .and_then(|p| p.get("modelSelection"))
                        .and_then(|ms| ms.get("provider"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            child_meta
                                .as_ref()
                                .and_then(|c| c.default_provider.as_deref())
                        })
                        .or(base_provider.as_deref());
                    let child_active_pt = child_payload
                        .as_ref()
                        .and_then(|p| p.get("activeProviderThreadId"))
                        .and_then(Value::as_str);

                    let c_tel = aggregate_single_thread(
                        conn,
                        &self.paths,
                        &mut self.jsonl_tailer,
                        catalog.as_ref(),
                        ThreadAggregationTarget {
                            thread_id: child_tid,
                            fallback_model: child_model,
                            fallback_provider: child_provider,
                            active_provider_thread_id: child_active_pt,
                        },
                    )?;
                    subagent_usd += c_tel.usd;
                    subagent_saved_usd += c_tel.saved_usd;
                    subagent_input = subagent_input.saturating_add(c_tel.input);
                    subagent_cached = subagent_cached.saturating_add(c_tel.cached);
                    subagent_output = subagent_output.saturating_add(c_tel.output);
                    subagent_reasoning = subagent_reasoning.saturating_add(c_tel.reasoning);
                } else if sr.driver.as_deref() == Some("muse")
                    && let Some(sub_id) = sr.subagent_id.as_deref()
                    && let Some(native_uuid) = extract_muse_subagent_uuid(sub_id)
                    && visited_muse_native.insert(native_uuid.clone())
                    && let Some((guard, fp)) =
                        find_muse_session_jsonl_guarded(&self.paths, &native_uuid)
                    && let Some(md) = self.jsonl_tailer.tail_file_in_guard(
                        &guard,
                        &fp,
                        JsonlFormat::Muse,
                        base_model.as_deref(),
                        catalog.as_ref(),
                    )?
                    && md.step_count > 0
                {
                    subagent_count = subagent_count.saturating_add(1);
                    subagent_usd += md.usd;
                    subagent_saved_usd += md.saved_usd;
                    subagent_input = subagent_input
                        .saturating_add(md.uncached)
                        .saturating_add(md.cached)
                        .saturating_add(md.cache_write);
                    subagent_cached = subagent_cached.saturating_add(md.cached);
                    subagent_output = subagent_output.saturating_add(md.output);
                    subagent_reasoning = subagent_reasoning.saturating_add(md.reasoning);
                }
            }
        }

        let worktree_path = thread_payload
            .as_ref()
            .and_then(|p| p.get("worktreePath"))
            .and_then(Value::as_str)
            .filter(|p| Path::new(p).exists())
            .map(str::to_owned);
        let repo_path = worktree_path.or_else(|| {
            project_row
                .as_ref()
                .map(|p| p.workspace_root.as_str())
                .filter(|p| !p.is_empty() && Path::new(p).exists())
                .map(str::to_owned)
        });
        let branch = thread_payload
            .as_ref()
            .and_then(|p| p.get("branch"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        let combined_input = main_tel.input.saturating_add(subagent_input);
        let combined_cached = main_tel.cached.saturating_add(subagent_cached);
        let combined_output = main_tel.output.saturating_add(subagent_output);
        let combined_session_cache_rate = if combined_input > 0 {
            Some((combined_cached as f64) / (combined_input as f64))
        } else {
            main_tel.session_cache_rate
        };

        let resolved_provider = main_tel
            .provider
            .clone()
            .or(base_provider)
            .or(selected_provider)
            .or(thread_row.default_provider);
        let resolved_model = main_tel.model.clone().or(base_model);

        let session_running = ps_row
            .as_ref()
            .is_some_and(|ps| ps.status.as_deref() == Some("running"))
            && ps_provider == resolved_provider;
        let is_running = main_tel.is_running || session_running;

        Ok(ThreadTelemetrySnapshot {
            ok: true,
            thread_id: Some(thread_row.thread_id),
            project_id: Some(thread_row.project_id),
            project_title: project_row.map(|p| p.title),
            repo_path,
            branch,
            title: thread_row.title,
            source: main_tel.source,
            provider: resolved_provider,
            model: resolved_model,
            is_running,
            turn_count: main_tel.turn_count,
            step_count: main_tel.step_count,
            uncached: main_tel.uncached,
            cached: main_tel.cached,
            cache_write: main_tel.cache_write,
            input: main_tel.input,
            output: main_tel.output,
            reasoning: main_tel.reasoning,
            usd: main_tel.usd,
            saved_usd: main_tel.saved_usd,
            session_cache_rate: combined_session_cache_rate,
            turn_cache_rate: main_tel.turn_cache_rate,
            last_call_cache_rate: main_tel.last_call_cache_rate,
            tok_per_sec: main_tel.tok_per_sec,
            last_decode_tps: main_tel.last_decode_tps,
            e2e_tok_per_sec: main_tel.e2e_tok_per_sec,
            by_model_speed: main_tel.by_model_speed,
            context_used: main_tel.context_used,
            context_max: main_tel.context_max,
            context_max_source: main_tel.context_max_source,
            subagent_count,
            subagent_usd,
            subagent_saved_usd,
            subagent_input,
            subagent_cached,
            subagent_output,
            subagent_reasoning,
            combined_usd: main_tel.usd + subagent_usd,
            combined_saved_usd: main_tel.saved_usd + subagent_saved_usd,
            combined_tokens: combined_input.saturating_add(combined_output),
            subagents,
        })
    }
}

struct SingleThreadTelemetry {
    source: String,
    provider: Option<String>,
    model: Option<String>,
    is_running: bool,
    turn_count: u64,
    step_count: u64,
    uncached: u64,
    cached: u64,
    cache_write: u64,
    input: u64,
    output: u64,
    reasoning: u64,
    usd: f64,
    saved_usd: f64,
    session_cache_rate: Option<f64>,
    turn_cache_rate: Option<f64>,
    last_call_cache_rate: Option<f64>,
    tok_per_sec: Option<f64>,
    last_decode_tps: Option<f64>,
    e2e_tok_per_sec: Option<f64>,
    by_model_speed: BTreeMap<String, f64>,
    context_used: Option<u64>,
    context_max: Option<u64>,
    context_max_source: Option<String>,
}

struct NativePart {
    summary: UsageSummary,
    driver: String,
    native_id: String,
    mtime_ms: f64,
}

struct DriverContextInfo {
    used: Option<u64>,
    max: Option<u64>,
    updated_ms: Option<f64>,
    is_active: bool,
}

#[derive(Debug)]
struct ThreadRow {
    thread_id: String,
    project_id: String,
    title: Option<String>,
    default_provider: Option<String>,
    payload_json: Option<String>,
}

#[derive(Debug)]
struct ProviderSessionRow {
    provider: Option<String>,
    driver: Option<String>,
    model: Option<String>,
    status: Option<String>,
}

#[derive(Debug)]
struct ProviderThreadRow {
    provider_thread_id: Option<String>,
    driver: Option<String>,
    updated_at: Option<String>,
    payload_json: Option<String>,
}

#[derive(Debug)]
struct ProviderTurnRow {
    attempt_id: Option<String>,
    provider_turn_id: Option<String>,
    provider_thread_id: Option<String>,
    provider_session_id: Option<String>,
    status: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    payload_json: Option<String>,
}

#[derive(Debug)]
struct SubagentRow {
    subagent_id: Option<String>,
    run_id: Option<String>,
    driver: Option<String>,
    child_thread_id: Option<String>,
    status: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
}

struct ThreadAggregationTarget<'a> {
    thread_id: &'a str,
    fallback_model: Option<&'a str>,
    fallback_provider: Option<&'a str>,
    active_provider_thread_id: Option<&'a str>,
}

fn aggregate_single_thread(
    conn: &Connection,
    paths: &TelemetryPaths,
    jsonl_tailer: &mut IncrementalJsonlTailer,
    catalog: Option<&OfficialRateCatalog>,
    target: ThreadAggregationTarget<'_>,
) -> T3Result<SingleThreadTelemetry> {
    let ThreadAggregationTarget {
        thread_id,
        fallback_model,
        fallback_provider,
        active_provider_thread_id,
    } = target;
    let p_thread_rows = load_provider_threads(conn, thread_id)?;
    let turn_rows = load_provider_turns(conn, thread_id)?;

    let mut provider_thread_driver_by_id: HashMap<String, String> = HashMap::new();
    let mut provider_thread_profile_by_id: HashMap<String, String> = HashMap::new();
    let mut provider_thread_to_native: HashMap<String, (String, String)> = HashMap::new();
    let mut provider_session_to_native: HashMap<String, (String, String)> = HashMap::new();
    let mut known_native_sessions: BTreeSet<(String, String)> = BTreeSet::new();
    let mut contexts_by_driver: HashMap<String, DriverContextInfo> = HashMap::new();
    let mut latest_driver: Option<String> = fallback_provider.map(str::to_owned);
    let mut latest_model: Option<String> = fallback_model.map(str::to_owned);

    let mut agy_conv_profiles: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut muse_native_ids: BTreeSet<String> = BTreeSet::new();
    let mut codex_native_ids: BTreeSet<String> = BTreeSet::new();
    let mut devin_native_ids: BTreeSet<String> = BTreeSet::new();

    for pt in &p_thread_rows {
        let payload = parse_json_opt(pt.payload_json.as_deref());
        let p_instance = payload
            .as_ref()
            .and_then(|p| p.get("providerInstanceId"))
            .and_then(Value::as_str);
        let pt_driver = normalize_effective_driver(pt.driver.as_deref(), p_instance);
        let agy_profile = extract_agy_profile_id(payload.as_ref());
        if let (Some(pt_id), Some(drv)) = (pt.provider_thread_id.as_deref(), pt_driver.as_deref()) {
            provider_thread_driver_by_id.insert(pt_id.to_owned(), drv.to_owned());
            if let Some(prof) = agy_profile.as_ref() {
                provider_thread_profile_by_id.insert(pt_id.to_owned(), prof.clone());
            }
        }
        if let Some(drv) = pt_driver.as_deref() {
            latest_driver = Some(drv.to_owned());
            let updated_ms = pt.updated_at.as_deref().and_then(parse_iso8601_ms);
            let is_active = active_provider_thread_id
                .is_some_and(|aid| pt.provider_thread_id.as_deref() == Some(aid));
            let prev = contexts_by_driver.get(drv);
            let should_update = is_active
                || prev.is_none_or(|p| {
                    !p.is_active
                        && match (p.updated_ms, updated_ms) {
                            (Some(pm), Some(um)) => um >= pm,
                            (None, _) => true,
                            (Some(_), None) => false,
                        }
                });
            if should_update {
                let ctx_usage = payload.as_ref().and_then(|p| p.get("contextUsage"));
                let used = ctx_usage
                    .and_then(|cu| cu.get("usedTokens"))
                    .and_then(|v| val_positive_u64(Some(v)));
                let max = ctx_usage
                    .and_then(|cu| cu.get("maxTokens"))
                    .and_then(|v| val_positive_u64(Some(v)));
                contexts_by_driver.insert(
                    drv.to_owned(),
                    DriverContextInfo {
                        used,
                        max,
                        updated_ms,
                        is_active,
                    },
                );
            }
        }

        let pt_session_id = payload.as_ref().and_then(extract_session_id_from_payload);

        if let Some(nid) = payload
            .as_ref()
            .and_then(|p| p.get("nativeThreadRef"))
            .and_then(|r| r.get("nativeId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let mut canonical_native: Option<(&str, String)> = None;
            match pt_driver.as_deref() {
                Some("muse") if is_safe_telemetry_id(nid) => {
                    muse_native_ids.insert(nid.to_owned());
                    canonical_native = Some(("muse", nid.to_owned()));
                }
                Some("codex") if is_safe_telemetry_id(nid) => {
                    codex_native_ids.insert(nid.to_owned());
                    canonical_native = Some(("codex", nid.to_owned()));
                }
                Some("acpRegistry_devin") if !nid.starts_with("pending:") => {
                    devin_native_ids.insert(nid.to_owned());
                    canonical_native = Some(("acpRegistry_devin", nid.to_owned()));
                }
                Some("antigravity") if !nid.starts_with("pending:") => {
                    if let Some(cid) = nid.split(':').next()
                        && is_safe_telemetry_id(cid)
                    {
                        record_agy_conv_profile(
                            &mut agy_conv_profiles,
                            cid,
                            agy_profile.as_deref(),
                        );
                        canonical_native = Some(("antigravity", cid.to_owned()));
                    }
                }
                _ => {}
            }
            if let Some((drv, canon_id)) = canonical_native {
                known_native_sessions.insert((drv.to_owned(), canon_id.clone()));
                if let Some(pt_id) = pt.provider_thread_id.as_deref() {
                    provider_thread_to_native
                        .insert(pt_id.to_owned(), (drv.to_owned(), canon_id.clone()));
                }
                if let Some(ps_id) = pt_session_id {
                    provider_session_to_native.insert(ps_id.to_owned(), (drv.to_owned(), canon_id));
                }
            }
        }
    }

    let mut window = context::Window::new(conn, thread_id)?;
    // Also harvest AGY conversation IDs directly from provider_turns (deduplicated via BTreeMap).
    for tr in &turn_rows {
        let payload = parse_json_opt(tr.payload_json.as_deref());
        let pt = extract_turn_provider_thread_id(tr, payload.as_ref());
        let driver = payload
            .as_ref()
            .and_then(|p| resolve_turn_driver(p, &provider_thread_driver_by_id));
        let driver = pt
            .and_then(|id| provider_thread_driver_by_id.get(id).map(String::as_str))
            .or(driver.as_deref());
        if active_provider_thread_id.is_none_or(|active| pt == Some(active))
            && fallback_provider.is_none_or(|expected| {
                driver.map_or(active_provider_thread_id.is_some(), |d| expected == d)
            })
        {
            window.observe(tr.attempt_id.as_deref(), payload.as_ref());
        }
        let turn_ref = payload.as_ref().and_then(|p| p.get("nativeTurnRef"));
        if turn_ref
            .and_then(|r| r.get("driver"))
            .and_then(Value::as_str)
            == Some("antigravity")
            && let Some(nid) = turn_ref
                .and_then(|r| r.get("nativeId"))
                .and_then(Value::as_str)
            && let Some(cid) = nid.split(':').next()
            && is_safe_telemetry_id(cid)
            && is_uuid_like(cid)
        {
            let turn_profile = extract_agy_profile_id(payload.as_ref()).or_else(|| {
                extract_turn_provider_thread_id(tr, payload.as_ref())
                    .and_then(|pt_id| provider_thread_profile_by_id.get(pt_id).cloned())
            });
            record_agy_conv_profile(&mut agy_conv_profiles, cid, turn_profile.as_deref());
            known_native_sessions.insert(("antigravity".to_owned(), cid.to_owned()));
        }
    }

    window.compact(
        conn,
        thread_id,
        active_provider_thread_id,
        fallback_provider.and_then(|d| contexts_by_driver.get(d)),
    )?;

    // Determine latest turn active status and driver.
    let latest_turn = turn_rows.last();
    let latest_turn_payload = latest_turn.and_then(|t| parse_json_opt(t.payload_json.as_deref()));
    let latest_turn_driver = latest_turn_payload
        .as_ref()
        .and_then(|p| resolve_turn_driver(p, &provider_thread_driver_by_id));
    let is_running = latest_turn.is_some_and(|t| is_turn_active(t, latest_turn_payload.as_ref()));

    // Collect native provider session logs/DBs (anchored via SafePathGuard where applicable).
    let mut native_parts: Vec<NativePart> = Vec::new();
    for mid in &muse_native_ids {
        if let Some((guard, fp)) = find_muse_session_jsonl_guarded(paths, mid)
            && let Some(d) = jsonl_tailer.tail_file_in_guard(
                &guard,
                &fp,
                JsonlFormat::Muse,
                latest_model.as_deref(),
                catalog,
            )?
            && d.step_count > 0
        {
            native_parts.push(NativePart {
                summary: d,
                driver: "muse".to_owned(),
                native_id: mid.clone(),
                mtime_ms: latest_file_mtime_ms(&fp),
            });
        }
    }
    for (cid, prof) in &agy_conv_profiles {
        if let Some(fp) = find_antigravity_conv_db(paths, cid, prof.as_deref())
            && let Ok(Some(d)) = read_antigravity_conv_db(&fp, latest_model.as_deref(), catalog)
            && d.step_count > 0
        {
            native_parts.push(NativePart {
                summary: d,
                driver: "antigravity".to_owned(),
                native_id: cid.clone(),
                mtime_ms: latest_file_mtime_ms(&fp),
            });
        }
    }
    for xid in &codex_native_ids {
        if let Some((guard, fp)) = find_codex_session_jsonl_guarded(paths, xid)
            && let Some(d) = jsonl_tailer.tail_file_in_guard(
                &guard,
                &fp,
                JsonlFormat::Codex,
                latest_model.as_deref(),
                catalog,
            )?
            && d.step_count > 0
        {
            native_parts.push(NativePart {
                summary: d,
                driver: "codex".to_owned(),
                native_id: xid.clone(),
                mtime_ms: latest_file_mtime_ms(&fp),
            });
        }
    }
    if !devin_native_ids.is_empty() && paths.devin_sessions_db.is_file() {
        let devin_mtime = latest_file_mtime_ms(&paths.devin_sessions_db);
        for did in &devin_native_ids {
            if let Ok(Some(d)) = read_devin_session_db(
                &paths.devin_sessions_db,
                did,
                latest_model.as_deref(),
                catalog,
            ) && d.step_count > 0
            {
                let mtime_ms = d.last_event_ms.unwrap_or(devin_mtime);
                native_parts.push(NativePart {
                    summary: d,
                    driver: "acpRegistry_devin".to_owned(),
                    native_id: did.clone(),
                    mtime_ms,
                });
            }
        }
    }

    let raw_turn_cache_rate = latest_provider_turn_cache_rate(
        &turn_rows,
        &provider_thread_driver_by_id,
        latest_driver.as_deref(),
    );

    if !native_parts.is_empty() {
        native_parts.sort_by(|a, b| a.mtime_ms.total_cmp(&b.mtime_ms));
        let covered_native_keys: HashSet<(String, String)> = native_parts
            .iter()
            .map(|p| (p.driver.clone(), p.native_id.clone()))
            .collect();
        let covered_drivers: HashSet<String> =
            native_parts.iter().map(|p| p.driver.clone()).collect();
        let covered_provider_threads: HashSet<String> = provider_thread_to_native
            .iter()
            .filter(|(_, key)| covered_native_keys.contains(*key))
            .map(|(pt_id, _)| pt_id.clone())
            .collect();
        let covered_provider_sessions: HashSet<String> = provider_session_to_native
            .iter()
            .filter(|(_, key)| covered_native_keys.contains(*key))
            .map(|(ps_id, _)| ps_id.clone())
            .collect();
        let drivers_with_uncovered_sessions: HashSet<String> = known_native_sessions
            .iter()
            .filter(|key| !covered_native_keys.contains(*key))
            .map(|(drv, _)| drv.clone())
            .collect();

        let mut uncached = 0_u64;
        let mut cached = 0_u64;
        let mut cache_write = 0_u64;
        let mut output = 0_u64;
        let mut reasoning = 0_u64;
        let mut usd = 0.0_f64;
        let mut saved_usd = 0.0_f64;
        let mut step_count = 0_u64;
        let mut total_decode_tok = 0_u64;
        let mut total_decode_sec = 0.0_f64;
        let mut merged_by_model: BTreeMap<String, ModelDecodeBucket> = BTreeMap::new();

        for part in &native_parts {
            uncached = uncached.saturating_add(part.summary.uncached);
            cached = cached.saturating_add(part.summary.cached);
            cache_write = cache_write.saturating_add(part.summary.cache_write);
            output = output.saturating_add(part.summary.output);
            reasoning = reasoning.saturating_add(part.summary.reasoning);
            usd += part.summary.usd;
            saved_usd += part.summary.saved_usd;
            step_count = step_count.saturating_add(part.summary.step_count);
            total_decode_tok = total_decode_tok.saturating_add(part.summary.decode_tokens_sum);
            total_decode_sec += part.summary.decode_sec_sum;
            for (mk, mv) in &part.summary.by_model_decode {
                let entry = merged_by_model.entry(mk.clone()).or_default();
                entry.tok = entry.tok.saturating_add(mv.tok);
                entry.sec += mv.sec;
            }
            if let Some(m) = part.summary.model.as_deref() {
                latest_model = Some(m.to_owned());
            }
        }

        // Fine-grained session/native/turn deduplication: include turns belonging to any session
        // whose native log is missing, even when another session under the same driver WAS covered.
        let mut seen_turn_ids: HashSet<String> = HashSet::new();
        for tr in &turn_rows {
            let payload = parse_json_opt(tr.payload_json.as_deref());
            let Some(p) = payload.as_ref() else {
                continue;
            };
            let Some(drv) = resolve_turn_driver(p, &provider_thread_driver_by_id) else {
                continue;
            };

            let turn_session_id = extract_turn_provider_session_id(tr, Some(p));
            let turn_pt_id = extract_turn_provider_thread_id(tr, Some(p));
            let turn_native_ids = extract_turn_native_session_ids(p, &drv);

            let matched_covered = turn_session_id.is_some_and(|sid| {
                covered_provider_sessions.contains(sid)
                    || covered_native_keys.contains(&(drv.clone(), sid.to_owned()))
            }) || turn_pt_id
                .is_some_and(|ptid| covered_provider_threads.contains(ptid))
                || turn_native_ids
                    .iter()
                    .any(|nid| covered_native_keys.contains(&(drv.clone(), nid.clone())));

            if matched_covered {
                continue;
            }

            let has_explicit_session_scope =
                turn_session_id.is_some() || turn_pt_id.is_some() || !turn_native_ids.is_empty();
            if !has_explicit_session_scope
                && covered_drivers.contains(&drv)
                && !drivers_with_uncovered_sessions.contains(&drv)
            {
                continue;
            }

            if let Some(tid) = extract_turn_dedup_id(tr, Some(p))
                && !seen_turn_ids.insert(tid)
            {
                continue;
            }

            let Some(u) = p.get("turnTokenUsage").and_then(Value::as_object) else {
                continue;
            };
            if u.get("usageStatus").and_then(Value::as_str) == Some("unavailable") {
                continue;
            }
            let Some(raw_inp) = u.get("inputTokens").and_then(val_finite_nonneg_u64) else {
                continue;
            };
            let cr = val_nonneg_u64(u.get("cachedInputTokens"));
            let cw = val_nonneg_u64(u.get("cacheCreationTokens"));
            let inp = adjust_agy_input_tokens(raw_inp, cr, &drv);
            let unc = inp.saturating_sub(cr.saturating_add(cw));
            let out = val_nonneg_u64(u.get("outputTokens"));
            let reas = val_nonneg_u64(u.get("reasoningTokens")).min(out);

            let turn_model = u
                .get("models")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .or_else(|| p.get("model").and_then(Value::as_str))
                .or(latest_model.as_deref());

            step_count = step_count.saturating_add(1);
            uncached = uncached.saturating_add(unc);
            cached = cached.saturating_add(cr);
            cache_write = cache_write.saturating_add(cw);
            output = output.saturating_add(out);
            reasoning = reasoning.saturating_add(reas);

            let priced = price_step(
                catalog,
                TokenUsageCounts {
                    uncached: unc,
                    cached: cr,
                    cache_write: cw,
                    output: out,
                },
                turn_model,
                Some(&drv),
            );
            usd += priced.usd;
            saved_usd += priced.saved_usd;
        }

        let last_part = &native_parts[native_parts.len() - 1];
        let eff_driver = latest_turn_driver.or_else(|| Some(last_part.driver.clone()));

        // AGY direct-match dedup refinement for latest turn cache rate (matching backend.cjs:3405-3414).
        let mut effective_turn_cache_rate = raw_turn_cache_rate;
        if eff_driver.as_deref() == Some("antigravity")
            && let Some(u) = latest_turn_payload
                .as_ref()
                .and_then(|p| p.get("turnTokenUsage"))
                .and_then(Value::as_object)
            && u.get("usageStatus").and_then(Value::as_str) != Some("unavailable")
            && let Some(inp) = u.get("inputTokens").and_then(val_finite_nonneg_u64)
            && inp > 0
            && let Some(cr) = u.get("cachedInputTokens").and_then(val_finite_nonneg_u64)
        {
            let native_prompt_sum: u64 =
                last_part.summary.usage_steps.iter().map(|s| s.prompt).sum();
            let native_cached_sum: u64 =
                last_part.summary.usage_steps.iter().map(|s| s.cached).sum();
            if native_prompt_sum > 0 {
                let tol = 100.0_f64.max((native_prompt_sum as f64) * 0.02);
                let direct_match = ((inp as f64) - (native_prompt_sum as f64)).abs() <= tol;
                let doubled_match = ((inp as f64)
                    - ((native_prompt_sum.saturating_add(native_cached_sum)) as f64))
                    .abs()
                    <= tol;
                if direct_match && !doubled_match {
                    effective_turn_cache_rate = Some((cr.min(inp) as f64) / (inp as f64));
                }
            }
        }

        let prompt_total = uncached.saturating_add(cached).saturating_add(cache_write);
        let session_cache_rate = if prompt_total > 0 {
            Some((cached as f64) / (prompt_total as f64))
        } else {
            None
        };
        let session_avg_tps = if total_decode_sec > 0.1 {
            Some((total_decode_tok as f64) / total_decode_sec)
        } else {
            last_part.summary.tok_per_sec
        };

        let by_model_speed = merged_by_model
            .into_iter()
            .filter(|(_, b)| b.sec > 0.1)
            .map(|(k, b)| (k, (((b.tok as f64) / b.sec) * 10.0).round() / 10.0))
            .collect();

        let ctx_info = eff_driver
            .as_deref()
            .and_then(|d| contexts_by_driver.get(d));
        let context_used = ctx_info
            .and_then(|c| c.used)
            .or(last_part.summary.last_context_prompt);
        let (context_max, context_max_source) = resolve_context_max(
            ctx_info
                .and_then(|c| c.max)
                .or(last_part.summary.context_max),
            if ctx_info.and_then(|c| c.max).is_some() {
                Some("reported".to_owned())
            } else {
                last_part.summary.context_max_source.clone()
            },
            catalog,
            latest_model.as_deref(),
            eff_driver.as_deref(),
        );

        let _ = &last_part.native_id;

        let mut telemetry = SingleThreadTelemetry {
            source: "native".to_owned(),
            provider: eff_driver,
            model: latest_model,
            is_running,
            turn_count: if turn_rows.is_empty() {
                step_count
            } else {
                turn_rows.len() as u64
            },
            step_count,
            uncached,
            cached,
            cache_write,
            input: prompt_total,
            output,
            reasoning,
            usd,
            saved_usd,
            session_cache_rate,
            turn_cache_rate: effective_turn_cache_rate,
            last_call_cache_rate: last_part.summary.last_step_cache_rate,
            tok_per_sec: session_avg_tps,
            last_decode_tps: last_part.summary.last_decode_tps,
            e2e_tok_per_sec: last_part.summary.e2e_tok_per_sec,
            by_model_speed,
            context_used,
            context_max,
            context_max_source,
        };
        window.apply(&mut telemetry);
        return Ok(telemetry);
    }

    // Fallback via statev2.sqlite provider turns (`turnTokenUsage`).
    let mut uncached = 0_u64;
    let mut cached = 0_u64;
    let mut cache_write = 0_u64;
    let mut output = 0_u64;
    let mut reasoning = 0_u64;
    let mut usd = 0.0_f64;
    let mut saved_usd = 0.0_f64;
    let mut completed_steps = 0_u64;
    let mut turn_dur_sec_sum = 0.0_f64;
    let mut last_turn_tps: Option<f64> = None;
    let mut seen_fallback_turn_ids: HashSet<String> = HashSet::new();

    for tr in &turn_rows {
        let payload = parse_json_opt(tr.payload_json.as_deref());
        if let Some(tid) = extract_turn_dedup_id(tr, payload.as_ref())
            && !seen_fallback_turn_ids.insert(tid)
        {
            continue;
        }
        let completed = tr.status.as_deref() == Some("completed") || tr.completed_at.is_some();
        if completed {
            completed_steps = completed_steps.saturating_add(1);
        }
        last_turn_tps = None;

        let Some(p) = payload.as_ref() else {
            continue;
        };
        let Some(u) = p.get("turnTokenUsage").and_then(Value::as_object) else {
            continue;
        };
        if u.get("usageStatus").and_then(Value::as_str) == Some("unavailable") {
            continue;
        }
        let Some(raw_inp) = u.get("inputTokens").and_then(val_finite_nonneg_u64) else {
            continue;
        };

        let tr_driver = resolve_turn_driver(p, &provider_thread_driver_by_id)
            .or_else(|| latest_driver.clone())
            .unwrap_or_default();
        if latest_model.is_none()
            && let Some(m) = u
                .get("models")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
        {
            latest_model = Some(m.to_owned());
        }

        let cr = val_nonneg_u64(u.get("cachedInputTokens"));
        let cw = val_nonneg_u64(u.get("cacheCreationTokens"));
        let inp = adjust_agy_input_tokens(raw_inp, cr, &tr_driver);
        let unc = inp.saturating_sub(cr.saturating_add(cw));
        let out = val_nonneg_u64(u.get("outputTokens"));
        let reas = val_nonneg_u64(u.get("reasoningTokens")).min(out);

        uncached = uncached.saturating_add(unc);
        cached = cached.saturating_add(cr);
        cache_write = cache_write.saturating_add(cw);
        output = output.saturating_add(out);
        reasoning = reasoning.saturating_add(reas);

        let priced = price_step(
            catalog,
            TokenUsageCounts {
                uncached: unc,
                cached: cr,
                cache_write: cw,
                output: out,
            },
            latest_model.as_deref(),
            if tr_driver.is_empty() {
                latest_driver.as_deref()
            } else {
                Some(&tr_driver)
            },
        );
        usd += priced.usd;
        saved_usd += priced.saved_usd;

        let s_ms = tr
            .started_at
            .as_deref()
            .or_else(|| p.get("startedAt").and_then(Value::as_str))
            .and_then(parse_iso8601_ms);
        let e_ms = tr
            .completed_at
            .as_deref()
            .or_else(|| p.get("completedAt").and_then(Value::as_str))
            .and_then(parse_iso8601_ms);
        if let (Some(s), Some(e)) = (s_ms, e_ms)
            && e > s
        {
            let dur_sec = (e - s) / 1_000.0;
            turn_dur_sec_sum += dur_sec;
            if completed && out >= 15 && dur_sec > 0.05 && (out as f64) / dur_sec <= 1_500.0 {
                last_turn_tps = Some((out as f64) / dur_sec);
            }
        }
    }

    let prompt_total = uncached.saturating_add(cached).saturating_add(cache_write);
    let session_cache_rate = if prompt_total > 0 {
        Some((cached as f64) / (prompt_total as f64))
    } else {
        None
    };
    let tok_per_sec = if turn_dur_sec_sum > 0.2 && output > 0 {
        Some((output as f64) / turn_dur_sec_sum.max(0.2))
    } else {
        None
    };

    let eff_driver = latest_turn_driver.or(latest_driver);
    let ctx_info = eff_driver
        .as_deref()
        .and_then(|d| contexts_by_driver.get(d));
    let (context_max, context_max_source) = resolve_context_max(
        ctx_info.and_then(|c| c.max),
        if ctx_info.and_then(|c| c.max).is_some() {
            Some("reported".to_owned())
        } else {
            None
        },
        catalog,
        latest_model.as_deref(),
        eff_driver.as_deref(),
    );

    let mut telemetry = SingleThreadTelemetry {
        source: "sqlite-fallback".to_owned(),
        provider: eff_driver,
        model: latest_model,
        is_running,
        turn_count: turn_rows.len() as u64,
        step_count: completed_steps,
        uncached,
        cached,
        cache_write,
        input: prompt_total,
        output,
        reasoning,
        usd,
        saved_usd,
        session_cache_rate,
        turn_cache_rate: raw_turn_cache_rate,
        last_call_cache_rate: None,
        tok_per_sec,
        last_decode_tps: last_turn_tps,
        e2e_tok_per_sec: tok_per_sec,
        by_model_speed: BTreeMap::new(),
        context_used: ctx_info.and_then(|c| c.used),
        context_max,
        context_max_source,
    };
    window.apply(&mut telemetry);
    Ok(telemetry)
}

fn adjust_agy_input_tokens(raw_input: u64, cached_read: u64, driver: &str) -> u64 {
    if driver == "antigravity" && raw_input >= cached_read.saturating_mul(2) {
        raw_input.saturating_sub(cached_read)
    } else {
        raw_input
    }
}

fn latest_provider_turn_cache_rate(
    turn_rows: &[ProviderTurnRow],
    provider_thread_driver_by_id: &HashMap<String, String>,
    fallback_driver: Option<&str>,
) -> Option<f64> {
    for tr in turn_rows.iter().rev() {
        let Some(p) = parse_json_opt(tr.payload_json.as_deref()) else {
            continue;
        };
        let Some(u) = p.get("turnTokenUsage").and_then(Value::as_object) else {
            continue;
        };
        if u.get("usageStatus").and_then(Value::as_str) == Some("unavailable") {
            continue;
        }
        let Some(raw_inp) = u.get("inputTokens").and_then(val_finite_nonneg_u64) else {
            continue;
        };
        let Some(cr) = u.get("cachedInputTokens").and_then(val_finite_nonneg_u64) else {
            continue;
        };
        let drv = resolve_turn_driver(&p, provider_thread_driver_by_id)
            .or_else(|| fallback_driver.map(str::to_owned))
            .unwrap_or_default();
        let inp = adjust_agy_input_tokens(raw_inp, cr, &drv);
        if inp > 0 {
            return Some((cr.min(inp) as f64) / (inp as f64));
        }
    }
    None
}

fn resolve_context_max(
    reported_max: Option<u64>,
    reported_source: Option<String>,
    catalog: Option<&OfficialRateCatalog>,
    model: Option<&str>,
    driver: Option<&str>,
) -> (Option<u64>, Option<String>) {
    if let Some(m) = reported_max {
        return (
            Some(m),
            reported_source.or_else(|| Some("reported".to_owned())),
        );
    }
    if let Some(cat) = catalog
        && let Some(cat_max) = cat.lookup_context_max(model, driver)
    {
        return (Some(cat_max), Some("local-catalog".to_owned()));
    }
    match driver {
        Some("antigravity") => {
            let mdl = model.unwrap_or("").to_lowercase();
            let is_claude = mdl.contains("opus")
                || mdl.contains("sonnet")
                || mdl.contains("haiku")
                || mdl.contains("claude");
            (
                Some(if is_claude { 1_000_000 } else { 1_048_576 }),
                Some("estimated".to_owned()),
            )
        }
        Some("muse") => (Some(1_007_997), Some("estimated".to_owned())),
        Some("acpRegistry_devin") => {
            let mdl = model.unwrap_or("").to_lowercase();
            if mdl.contains("swe-2") {
                (Some(262_000), Some("estimated".to_owned()))
            } else {
                (None, None)
            }
        }
        _ => (None, None),
    }
}

fn load_thread_row(conn: &Connection, thread_id: Option<&str>) -> T3Result<Option<ThreadRow>> {
    if let Some(tid) = thread_id {
        let mut stmt = match conn.prepare_cached(
            "SELECT thread_id, project_id, title, default_provider, payload_json \
             FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
        ) {
            Ok(s) => s,
            Err(err) if is_missing_schema_error(&err) => return Ok(None),
            Err(err) => return Err(T3Error::Sqlite(err.to_string())),
        };
        let row = stmt
            .query_row([tid], map_thread_row)
            .optional()
            .map_err(|err| T3Error::Sqlite(err.to_string()))?;
        return Ok(row);
    }

    let cols = table_columns(conn, "orchestration_v2_projection_threads").unwrap_or_default();
    let sql = if cols.contains("archived_at") && cols.contains("deleted_at") {
        "SELECT thread_id, project_id, title, default_provider, payload_json \
         FROM orchestration_v2_projection_threads \
         WHERE archived_at IS NULL AND deleted_at IS NULL \
         ORDER BY updated_at DESC LIMIT 1"
    } else {
        "SELECT thread_id, project_id, title, default_provider, payload_json \
         FROM orchestration_v2_projection_threads \
         ORDER BY updated_at DESC LIMIT 1"
    };
    let mut stmt = match conn.prepare_cached(sql) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    let row = stmt
        .query_row([], map_thread_row)
        .optional()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    Ok(row)
}

fn map_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadRow> {
    Ok(ThreadRow {
        thread_id: row.get(0)?,
        project_id: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        title: row.get(2)?,
        default_provider: row.get(3)?,
        payload_json: row.get(4)?,
    })
}

fn load_project_row(conn: &Connection, project_id: &str) -> T3Result<Option<ProjectSummary>> {
    if project_id.is_empty() {
        return Ok(None);
    }
    let mut stmt = match conn.prepare_cached(
        "SELECT project_id, title, workspace_root, updated_at FROM projection_projects WHERE project_id = ?1",
    ) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    stmt.query_row([project_id], |row| {
        Ok(ProjectSummary {
            project_id: row.get(0)?,
            title: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            workspace_root: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            updated_at: row.get(3)?,
        })
    })
    .optional()
    .map_err(|err| T3Error::Sqlite(err.to_string()))
}

fn load_latest_provider_session(
    conn: &Connection,
    thread_id: &str,
) -> T3Result<Option<ProviderSessionRow>> {
    let mut stmt = match conn.prepare_cached(
        "SELECT provider, driver, model, status \
         FROM orchestration_v2_projection_provider_sessions \
         WHERE thread_id = ?1 ORDER BY updated_at DESC, rowid DESC LIMIT 1",
    ) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    stmt.query_row([thread_id], |row| {
        Ok(ProviderSessionRow {
            provider: row.get(0)?,
            driver: row.get(1)?,
            model: row.get(2)?,
            status: row.get(3)?,
        })
    })
    .optional()
    .map_err(|err| T3Error::Sqlite(err.to_string()))
}

fn load_provider_threads(conn: &Connection, thread_id: &str) -> T3Result<Vec<ProviderThreadRow>> {
    let mut stmt = match conn.prepare_cached(
        "SELECT provider_thread_id, driver, updated_at, payload_json \
         FROM orchestration_v2_projection_provider_threads \
         WHERE thread_id = ?1 ORDER BY rowid ASC",
    ) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    let mut rows = stmt
        .query([thread_id])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        out.push(ProviderThreadRow {
            provider_thread_id: row.get(0).ok(),
            driver: row.get(1).ok(),
            updated_at: row.get(2).ok(),
            payload_json: row.get(3).ok(),
        });
    }
    Ok(out)
}

fn load_provider_turns(conn: &Connection, thread_id: &str) -> T3Result<Vec<ProviderTurnRow>> {
    let cols =
        table_columns(conn, "orchestration_v2_projection_provider_turns").unwrap_or_default();
    if !cols.contains("thread_id") {
        return Ok(Vec::new());
    }
    let turn_id_expr = if cols.contains("provider_turn_id") {
        "provider_turn_id"
    } else if cols.contains("turn_id") {
        "turn_id AS provider_turn_id"
    } else {
        "NULL AS provider_turn_id"
    };
    let pt_id_expr = if cols.contains("provider_thread_id") {
        "provider_thread_id"
    } else {
        "NULL AS provider_thread_id"
    };
    let ps_id_expr = if cols.contains("provider_session_id") {
        "provider_session_id"
    } else {
        "NULL AS provider_session_id"
    };
    let status_expr = if cols.contains("status") {
        "status"
    } else {
        "NULL AS status"
    };
    let started_expr = if cols.contains("started_at") {
        "started_at"
    } else {
        "NULL AS started_at"
    };
    let completed_expr = if cols.contains("completed_at") {
        "completed_at"
    } else {
        "NULL AS completed_at"
    };
    let payload_expr = if cols.contains("payload_json") {
        "payload_json"
    } else {
        "NULL AS payload_json"
    };
    let attempt_expr = if cols.contains("run_attempt_id") {
        "run_attempt_id"
    } else {
        "NULL"
    };
    let sql = format!(
        "SELECT {turn_id_expr}, {pt_id_expr}, {ps_id_expr}, {status_expr}, {started_expr}, {completed_expr}, {payload_expr}, {attempt_expr} \
         FROM orchestration_v2_projection_provider_turns WHERE thread_id = ?1 ORDER BY rowid ASC"
    );
    let mut stmt = match conn.prepare_cached(&sql) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    let mut rows = stmt
        .query([thread_id])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        out.push(ProviderTurnRow {
            attempt_id: row.get(7).ok(),
            provider_turn_id: row.get(0).ok(),
            provider_thread_id: row.get(1).ok(),
            provider_session_id: row.get(2).ok(),
            status: row.get(3).ok(),
            started_at: row.get(4).ok(),
            completed_at: row.get(5).ok(),
            payload_json: row.get(6).ok(),
        });
    }
    Ok(out)
}

fn load_subagent_rows(conn: &Connection, parent_thread_id: &str) -> T3Result<Vec<SubagentRow>> {
    let cols = table_columns(conn, "orchestration_v2_projection_subagents").unwrap_or_default();
    if !cols.contains("thread_id") {
        return Ok(Vec::new());
    }
    let sub_id = if cols.contains("subagent_id") {
        "subagent_id"
    } else {
        "NULL AS subagent_id"
    };
    let run_id = if cols.contains("run_id") {
        "run_id"
    } else {
        "NULL AS run_id"
    };
    let driver = if cols.contains("driver") {
        "driver"
    } else {
        "NULL AS driver"
    };
    let child_tid = if cols.contains("child_thread_id") {
        "child_thread_id"
    } else {
        "NULL AS child_thread_id"
    };
    let status = if cols.contains("status") {
        "status"
    } else {
        "NULL AS status"
    };
    let started = if cols.contains("started_at") {
        "started_at"
    } else {
        "NULL AS started_at"
    };
    let completed = if cols.contains("completed_at") {
        "completed_at"
    } else {
        "NULL AS completed_at"
    };
    let sql = format!(
        "SELECT {sub_id}, {run_id}, {driver}, {child_tid}, {status}, {started}, {completed} \
         FROM orchestration_v2_projection_subagents WHERE thread_id = ?1"
    );
    let mut stmt = match conn.prepare_cached(&sql) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    let mut rows = stmt
        .query([parent_thread_id])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        out.push(SubagentRow {
            subagent_id: row.get(0).ok(),
            run_id: row.get(1).ok(),
            driver: row.get(2).ok(),
            child_thread_id: row.get(3).ok(),
            status: row.get(4).ok(),
            started_at: row.get(5).ok(),
            completed_at: row.get(6).ok(),
        });
    }
    Ok(out)
}

fn table_columns(conn: &Connection, table: &str) -> T3Result<HashSet<String>> {
    // Allowlist table names to guarantee static PRAGMA safety.
    let valid = matches!(
        table,
        "steps"
            | "orchestration_v2_projection_threads"
            | "orchestration_v2_projection_provider_turns"
            | "orchestration_v2_projection_subagents"
            | "orchestration_v2_projection_messages"
    );
    if !valid {
        return Ok(HashSet::new());
    }
    let sql = format!("PRAGMA table_info(\"{table}\")");
    let mut stmt = conn
        .prepare_cached(&sql)
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut rows = stmt
        .query([])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut cols = HashSet::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        if let Ok(name) = row.get::<_, String>(1) {
            cols.insert(name);
        }
    }
    Ok(cols)
}

fn refresh_cached_conn(slot: &mut Option<CachedReadOnlyConn>, path: &Path) -> T3Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            *slot = None;
            return Err(T3Error::SymlinkEscape {
                path: path.to_path_buf(),
            });
        }
        Ok(m) if m.file_type().is_file() => m,
        Ok(_) => {
            *slot = None;
            return Ok(());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            *slot = None;
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    };
    let (dev, ino) = file_identity(&meta);
    let len = meta.len();
    let mtime = meta.modified().ok();
    let (has_nonempty_wal, _) = wal_sidecar_state(path)?;
    if let Some(existing) = slot.as_ref()
        && existing.path == path
        && existing.dev == dev
        && existing.ino == ino
        && (!existing.immutable
            || (existing.len == len && existing.mtime == mtime && !has_nonempty_wal))
    {
        return Ok(());
    }
    *slot = None;
    if let Some((conn, immutable)) = open_readonly_sqlite_with_mode(path)? {
        *slot = Some(CachedReadOnlyConn {
            path: path.to_path_buf(),
            dev,
            ino,
            len,
            mtime,
            immutable,
            conn,
        });
    }
    Ok(())
}

fn file_identity(meta: &fs::Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        (meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (0, 0)
    }
}

fn latest_file_mtime_ms(path: &Path) -> f64 {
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

fn record_agy_conv_profile(
    map: &mut BTreeMap<String, Option<String>>,
    conv_id: &str,
    profile: Option<&str>,
) {
    let candidate = profile.map(str::trim).filter(|s| !s.is_empty());
    match map.get_mut(conv_id) {
        Some(existing) => {
            let existing_is_specific = existing.as_deref().is_some_and(|p| p != "antigravity");
            if !existing_is_specific && let Some(p) = candidate {
                *existing = Some(p.to_owned());
            }
        }
        None => {
            map.insert(conv_id.to_owned(), candidate.map(str::to_owned));
        }
    }
}

fn extract_agy_profile_id(payload: Option<&Value>) -> Option<String> {
    let p = payload?;
    let candidates = [
        p.get("providerProfileId").and_then(Value::as_str),
        p.get("profileId").and_then(Value::as_str),
        p.get("profile").and_then(Value::as_str),
        p.get("nativeThreadRef")
            .and_then(|r| r.get("providerProfileId"))
            .and_then(Value::as_str),
        p.get("nativeThreadRef")
            .and_then(|r| r.get("profile"))
            .and_then(Value::as_str),
        p.get("nativeThreadRef")
            .and_then(|r| r.get("providerInstanceId"))
            .and_then(Value::as_str),
        p.get("nativeTurnRef")
            .and_then(|r| r.get("providerProfileId"))
            .and_then(Value::as_str),
        p.get("nativeTurnRef")
            .and_then(|r| r.get("profile"))
            .and_then(Value::as_str),
        p.get("nativeTurnRef")
            .and_then(|r| r.get("providerInstanceId"))
            .and_then(Value::as_str),
        p.get("providerInstanceId").and_then(Value::as_str),
    ];
    let mut generic_seen = false;
    for raw in candidates.into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "antigravity" {
            generic_seen = true;
            continue;
        }
        return Some(trimmed.to_owned());
    }
    if generic_seen {
        Some("antigravity".to_owned())
    } else {
        None
    }
}

fn extract_session_id_from_payload(payload: &Value) -> Option<&str> {
    payload
        .get("providerSessionId")
        .or_else(|| payload.get("provider_session_id"))
        .or_else(|| payload.get("sessionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_turn_provider_thread_id<'a>(
    tr: &'a ProviderTurnRow,
    payload: Option<&'a Value>,
) -> Option<&'a str> {
    tr.provider_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload
                .and_then(|p| {
                    p.get("providerThreadId")
                        .or_else(|| p.get("provider_thread_id"))
                })
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

fn extract_turn_provider_session_id<'a>(
    tr: &'a ProviderTurnRow,
    payload: Option<&'a Value>,
) -> Option<&'a str> {
    tr.provider_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| payload.and_then(extract_session_id_from_payload))
}

fn extract_turn_dedup_id(tr: &ProviderTurnRow, payload: Option<&Value>) -> Option<String> {
    tr.provider_turn_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload
                .and_then(|p| {
                    p.get("providerTurnId")
                        .or_else(|| p.get("turnId"))
                        .or_else(|| p.get("nativeTurnRef").and_then(|r| r.get("nativeId")))
                })
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_owned)
}

fn extract_turn_native_session_ids(payload: &Value, driver: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut push_unique = |raw: &str| {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !ids.iter().any(|existing: &String| existing == trimmed) {
            ids.push(trimmed.to_owned());
        }
    };

    for field in [
        payload
            .get("nativeThreadRef")
            .and_then(|r| r.get("nativeId"))
            .and_then(Value::as_str),
        payload.get("nativeSessionId").and_then(Value::as_str),
        payload.get("nativeId").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    {
        push_unique(field);
        if driver == "antigravity"
            && let Some(prefix) = field.split(':').next()
        {
            push_unique(prefix);
        }
    }

    if let Some(turn_native) = payload
        .get("nativeTurnRef")
        .and_then(|r| r.get("nativeId"))
        .and_then(Value::as_str)
    {
        if driver == "antigravity" {
            if let Some(prefix) = turn_native.split(':').next() {
                push_unique(prefix);
            }
        } else if let Some((prefix, _)) = turn_native.split_once(':') {
            push_unique(prefix);
        }
    }

    ids
}

fn verify_regular_in_guard(guard: &SafePathGuard, target: &Path) -> Option<PathBuf> {
    let resolved = guard.assert_no_symlink_segments(target, false).ok()?;
    let _file = guard.open_regular_nofollow(target).ok()?;
    Some(resolved)
}

fn find_antigravity_conv_db(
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

fn find_muse_session_jsonl_guarded(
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

fn find_codex_session_jsonl_guarded(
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

fn normalize_effective_driver(
    driver: Option<&str>,
    provider_or_instance: Option<&str>,
) -> Option<String> {
    if driver == Some("acpRegistry")
        && let Some(p) = provider_or_instance
        && p.starts_with("acpRegistry_")
    {
        return Some(p.to_owned());
    }
    driver
        .filter(|s| !s.is_empty())
        .or_else(|| provider_or_instance.filter(|s| !s.is_empty()))
        .map(str::to_owned)
}

fn resolve_turn_driver(
    payload: &Value,
    provider_thread_driver_by_id: &HashMap<String, String>,
) -> Option<String> {
    let raw = payload
        .get("nativeTurnRef")
        .and_then(|r| r.get("driver"))
        .and_then(Value::as_str)
        .or_else(|| payload.get("driver").and_then(Value::as_str));
    let raw_instance = payload
        .get("providerInstanceId")
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("nativeTurnRef")
                .and_then(|r| r.get("providerInstanceId"))
                .and_then(Value::as_str)
        })
        .or_else(|| payload.get("provider").and_then(Value::as_str));

    if raw == Some("acpRegistry")
        && let Some(inst) = raw_instance
        && inst.starts_with("acpRegistry_")
    {
        return normalize_effective_driver(raw, Some(inst));
    }
    if raw == Some("acpRegistry")
        && let Some(pt_id) = payload.get("providerThreadId").and_then(Value::as_str)
        && let Some(mapped) = provider_thread_driver_by_id.get(pt_id)
    {
        return Some(mapped.clone());
    }
    if raw.is_none()
        && let Some(inst) = raw_instance
        && !inst.is_empty()
    {
        return Some(inst.to_owned());
    }
    raw.filter(|s| !s.is_empty()).map(str::to_owned)
}

fn is_turn_active(row: &ProviderTurnRow, payload: Option<&Value>) -> bool {
    let st = row
        .status
        .as_deref()
        .or_else(|| {
            payload
                .and_then(|p| p.get("status"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if !matches!(
        st.as_str(),
        "running" | "pending" | "starting" | "in_progress"
    ) {
        return false;
    }
    let completed = row.completed_at.as_deref().or_else(|| {
        payload
            .and_then(|p| p.get("completedAt").or_else(|| p.get("completed_at")))
            .and_then(Value::as_str)
    });
    completed.is_none_or(|c| c.trim().is_empty())
}

fn extract_muse_subagent_uuid(subagent_id: &str) -> Option<String> {
    let idx = subagent_id.rfind(":agent:")?;
    let tail = &subagent_id[idx + 7..];
    if is_uuid_like(tail) {
        Some(tail.to_owned())
    } else {
        None
    }
}

fn is_uuid_like(s: &str) -> bool {
    s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn parse_json_opt(raw: Option<&str>) -> Option<Value> {
    let text = raw?;
    serde_json::from_str::<Value>(text).ok()
}

fn is_missing_schema_error(err: &rusqlite::Error) -> bool {
    let msg = err.to_string().to_lowercase();
    msg.contains("no such table") || msg.contains("no such column")
}

fn val_finite_f64(v: &Value) -> Option<f64> {
    let f = v.as_f64()?;
    if f.is_finite() { Some(f) } else { None }
}

fn val_finite_nonneg_u64(v: &Value) -> Option<u64> {
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    if let Some(i) = v.as_i64() {
        return Some(if i > 0 { i as u64 } else { 0 });
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
    {
        return Some(if f > 0.0 { f.trunc() as u64 } else { 0 });
    }
    None
}

fn val_nonneg_u64(v: Option<&Value>) -> u64 {
    v.and_then(val_finite_nonneg_u64).unwrap_or(0)
}

fn val_positive_u64(v: Option<&Value>) -> Option<u64> {
    let n = val_nonneg_u64(v);
    if n > 0 { Some(n) } else { None }
}

fn sqlite_value_to_ms(v: &rusqlite::types::Value) -> Option<f64> {
    match v {
        rusqlite::types::Value::Integer(i) => Some((*i as f64) * 1_000.0),
        rusqlite::types::Value::Real(f) if f.is_finite() => Some(f * 1_000.0),
        rusqlite::types::Value::Text(s) => parse_iso8601_ms(s),
        _ => None,
    }
}

fn sqlite_value_to_key_part(v: &rusqlite::types::Value) -> String {
    match v {
        rusqlite::types::Value::Integer(i) => i.to_string(),
        rusqlite::types::Value::Real(f) => f.to_string(),
        rusqlite::types::Value::Text(s) => s.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protobuf::{encode_bytes_field, encode_varint_field};
    use std::time::{SystemTime, UNIX_EPOCH};

    pub(super) fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "t3-tel-store-{label}-{}-{nanos}",
            std::process::id()
        ))
    }

    fn encode_ts(sec: u64) -> Vec<u8> {
        encode_varint_field(1, sec)
    }

    #[test]
    fn missing_sqlite_returns_empty_and_never_creates_file() -> T3Result<()> {
        let root = unique_temp_dir("missing");
        let missing_db = root.join("nonexistent-statev2.sqlite");
        assert!(!missing_db.exists());

        let paths = TelemetryPaths {
            statev2_db: missing_db.clone(),
            model_rates_path: root.join("usage-model-rates.json"),
            muse_sessions_root: root.join("muse"),
            muse_index_db: root.join("muse-index.db"),
            codex_sessions_root: root.join("codex"),
            agy_providers_root: root.join("agy"),
            devin_sessions_db: root.join("devin.db"),
        };

        let mut agg = TelemetryAggregator::new(paths);
        let snap = agg.aggregate_thread(Some("thread-none"))?;
        assert!(!snap.ok);
        assert_eq!(snap.source, "empty");
        assert!(agg.list_projects()?.is_empty());
        assert!(!missing_db.exists());
        Ok(())
    }

    #[test]
    fn readonly_aggregator_combines_statev2_agy_protobuf_and_subagents() -> T3Result<()> {
        let root = unique_temp_dir("full");
        fs::create_dir_all(&root)?;

        let state_db_path = root.join("statev2.sqlite");
        let conv_id = "11111111-2222-3333-4444-555555555555";
        let agy_conv_dir = root
            .join("agy")
            .join("acct1")
            .join("antigravity-acp")
            .join("conversations");
        fs::create_dir_all(&agy_conv_dir)?;
        let agy_db_path = agy_conv_dir.join(format!("{conv_id}.db"));

        // 1. Create AGY conversation DB with one step_type=15 protobuf inference step.
        {
            let conn =
                Connection::open(&agy_db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB);",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            let mut usage = Vec::new();
            usage.extend_from_slice(&encode_varint_field(2, 1_000)); // uncached
            usage.extend_from_slice(&encode_varint_field(5, 4_000)); // cache_read
            usage.extend_from_slice(&encode_varint_field(4, 0)); // cache_write
            usage.extend_from_slice(&encode_varint_field(3, 200)); // output_total
            usage.extend_from_slice(&encode_varint_field(9, 100)); // reasoning
            usage.extend_from_slice(&encode_varint_field(10, 150)); // visible_out => max(200, 250) = 250

            let model_msg = encode_bytes_field(12, b"gemini-4-neon");
            let mut meta = Vec::new();
            meta.extend_from_slice(&encode_bytes_field(1, &encode_ts(1_760_000_000)));
            meta.extend_from_slice(&encode_bytes_field(6, &encode_ts(1_760_000_001)));
            meta.extend_from_slice(&encode_bytes_field(7, &encode_ts(1_760_000_003)));
            meta.extend_from_slice(&encode_bytes_field(9, &usage));
            meta.extend_from_slice(&encode_bytes_field(24, &model_msg));

            conn.execute(
                "INSERT INTO steps (idx, step_type, metadata) VALUES (1, 15, ?1)",
                [meta],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        }

        // 2. Create statev2.sqlite with main thread (AGY) + child subagent (claude sqlite-fallback).
        {
            let conn =
                Connection::open(&state_db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "CREATE TABLE projection_projects (
                    project_id TEXT PRIMARY KEY,
                    title TEXT,
                    workspace_root TEXT,
                    updated_at TEXT
                );
                CREATE TABLE orchestration_v2_projection_threads (
                    thread_id TEXT PRIMARY KEY,
                    project_id TEXT,
                    title TEXT,
                    default_provider TEXT,
                    updated_at TEXT,
                    archived_at TEXT,
                    deleted_at TEXT,
                    payload_json TEXT
                );
                CREATE TABLE orchestration_v2_projection_provider_sessions (
                    thread_id TEXT,
                    provider TEXT,
                    driver TEXT,
                    model TEXT,
                    status TEXT,
                    updated_at TEXT
                );
                CREATE TABLE orchestration_v2_projection_provider_threads (
                    thread_id TEXT,
                    provider_thread_id TEXT,
                    driver TEXT,
                    updated_at TEXT,
                    payload_json TEXT
                );
                CREATE TABLE orchestration_v2_projection_provider_turns (
                    thread_id TEXT,
                    status TEXT,
                    started_at TEXT,
                    completed_at TEXT,
                    payload_json TEXT
                );
                CREATE TABLE orchestration_v2_projection_subagents (
                    thread_id TEXT,
                    subagent_id TEXT,
                    run_id TEXT,
                    driver TEXT,
                    child_thread_id TEXT,
                    status TEXT,
                    started_at TEXT,
                    completed_at TEXT
                );",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            conn.execute(
                "INSERT INTO projection_projects VALUES ('proj-1', 'T3 Hub', ?1, '2026-11-16T10:00:00Z')",
                [root.to_string_lossy().to_string()],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            conn.execute(
                "INSERT INTO orchestration_v2_projection_threads VALUES \
                 ('main-t', 'proj-1', 'Main Task', 'antigravity', '2026-11-16T10:05:00Z', NULL, NULL, ?1)",
                [r#"{"modelSelection":{"provider":"antigravity","model":"gemini-4-neon"},"branch":"main"}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            conn.execute(
                "INSERT INTO orchestration_v2_projection_threads VALUES \
                 ('child-t', 'proj-1', 'Subagent', 'claude', '2026-11-16T10:04:00Z', NULL, NULL, ?1)",
                [r#"{"modelSelection":{"provider":"claude","model":"claude-sonnet-4"}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            // Reference the same AGY convId in BOTH provider_threads AND provider_turns to test dedup.
            let pt_payload = format!(r#"{{"nativeThreadRef":{{"nativeId":"{conv_id}:turn0"}}}}"#);
            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_threads VALUES \
                 ('main-t', 'pt-1', 'antigravity', '2026-11-16T10:05:00Z', ?1)",
                [pt_payload],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            let turn_payload = format!(
                r#"{{"driver":"antigravity","nativeTurnRef":{{"driver":"antigravity","nativeId":"{conv_id}:turn1"}},"turnTokenUsage":{{"inputTokens":5000,"cachedInputTokens":4000,"outputTokens":250}}}}"#
            );
            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
                 ('main-t', 'completed', '2026-11-16T10:00:00Z', '2026-11-16T10:00:05Z', ?1)",
                [turn_payload],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            // Child thread turn using sqlite-fallback.
            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
                 ('child-t', 'completed', '2026-11-16T10:01:00Z', '2026-11-16T10:01:02Z', ?1)",
                [r#"{"driver":"claude","turnTokenUsage":{"inputTokens":2000,"cachedInputTokens":1000,"outputTokens":100}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            conn.execute(
                "INSERT INTO orchestration_v2_projection_subagents VALUES \
                 ('main-t', 'sub-1', 'run-1', 'claude', 'child-t', 'completed', '2026-11-16T10:01:00Z', '2026-11-16T10:01:02Z')",
                [],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        }

        let paths = TelemetryPaths {
            statev2_db: state_db_path,
            model_rates_path: root.join("usage-model-rates.json"),
            muse_sessions_root: root.join("muse"),
            muse_index_db: root.join("muse-index.db"),
            codex_sessions_root: root.join("codex"),
            agy_providers_root: root.join("agy"),
            devin_sessions_db: root.join("devin.db"),
        };

        let mut agg = TelemetryAggregator::new(paths);
        let projects = agg.list_projects()?;
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].title, "T3 Hub");

        let snap = agg.aggregate_thread(Some("main-t"))?;
        assert!(snap.ok);
        assert_eq!(snap.source, "native");
        assert_eq!(snap.provider.as_deref(), Some("antigravity"));
        assert_eq!(snap.model.as_deref(), Some("gemini-4-neon"));
        // AGY convId was referenced twice, must be counted only once: 1000 uncached + 4000 cached, 250 output.
        assert_eq!(snap.uncached, 1_000);
        assert_eq!(snap.cached, 4_000);
        assert_eq!(snap.output, 250);
        // Direct match (5000 == 1000 + 4000) keeps 4000/5000 = 0.8 cache rate without double-subtraction.
        assert_eq!(snap.turn_cache_rate, Some(0.8));
        // Subagent aggregated cleanly.
        assert_eq!(snap.subagent_count, 1);
        assert_eq!(snap.subagent_input, 2_000);
        assert_eq!(snap.subagent_cached, 1_000);
        assert_eq!(snap.subagent_output, 100);
        assert_eq!(snap.combined_tokens, 5_250 + 2_100);

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn devin_session_reader_deduplicates_request_id() -> T3Result<()> {
        let root = unique_temp_dir("devin");
        fs::create_dir_all(&root)?;
        let devin_db = root.join("sessions.db");
        {
            let conn = Connection::open(&devin_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, model TEXT);
                 CREATE TABLE message_nodes (row_id INTEGER PRIMARY KEY, session_id TEXT, created_at TEXT, chat_message TEXT);",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute(
                "INSERT INTO sessions VALUES ('dev-1', 'claude-opus-5-5')",
                [],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            let msg = r#"{"role":"assistant","metadata":{"request_id":"req-1","created_at":"2026-11-16T10:00:05Z","metrics":{"input_tokens":500,"cache_read_tokens":1500,"cache_creation_tokens":100,"output_tokens":120,"total_time_ms":2000,"ttft_ms":500}}}"#;
            // Insert duplicate rows with identical request_id.
            conn.execute(
                "INSERT INTO message_nodes VALUES (1, 'dev-1', '2026-11-16T10:00:05Z', ?1)",
                [msg],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute(
                "INSERT INTO message_nodes VALUES (2, 'dev-1', '2026-11-16T10:00:05Z', ?1)",
                [msg],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        }

        let summary = read_devin_session_db(&devin_db, "dev-1", None, None)?
            .ok_or_else(|| T3Error::Other("expected devin summary".to_owned()))?;
        assert_eq!(summary.step_count, 1);
        assert_eq!(summary.uncached, 500);
        assert_eq!(summary.cached, 1_500);
        assert_eq!(summary.cache_write, 100);
        assert_eq!(summary.output, 120);
        assert_eq!(summary.last_decode_tps, Some(80.0));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn agy_legacy_double_count_guard_subtracts_cached_when_doubled() -> T3Result<()> {
        let root = unique_temp_dir("agy-legacy");
        fs::create_dir_all(&root)?;
        let state_db = root.join("statev2.sqlite");
        {
            let conn = Connection::open(&state_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (
                    thread_id TEXT PRIMARY KEY,
                    project_id TEXT,
                    title TEXT,
                    default_provider TEXT,
                    updated_at TEXT,
                    payload_json TEXT
                );
                CREATE TABLE orchestration_v2_projection_provider_turns (
                    thread_id TEXT,
                    status TEXT,
                    started_at TEXT,
                    completed_at TEXT,
                    payload_json TEXT
                );",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute(
                "INSERT INTO orchestration_v2_projection_threads VALUES \
                 ('agy-leg', 'p1', 'Legacy', 'antigravity', '2026-11-16T10:00:00Z', '{}')",
                [],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            // Legacy doubled inputTokens = 9000 with cachedInputTokens = 4000 => adjusted input = 5000, uncached = 1000.
            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
                 ('agy-leg', 'completed', '2026-11-16T10:00:00Z', '2026-11-16T10:00:02Z', ?1)",
                [r#"{"driver":"antigravity","turnTokenUsage":{"inputTokens":9000,"cachedInputTokens":4000,"outputTokens":100}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        }

        let paths = TelemetryPaths {
            statev2_db: state_db,
            model_rates_path: root.join("rates.json"),
            muse_sessions_root: root.join("muse"),
            muse_index_db: root.join("muse-index.db"),
            codex_sessions_root: root.join("codex"),
            agy_providers_root: root.join("agy"),
            devin_sessions_db: root.join("devin.db"),
        };
        let mut agg = TelemetryAggregator::new(paths);
        let snap = agg.aggregate_thread(Some("agy-leg"))?;
        assert!(snap.ok);
        assert_eq!(snap.source, "sqlite-fallback");
        assert_eq!(snap.uncached, 1_000);
        assert_eq!(snap.cached, 4_000);
        assert_eq!(snap.input, 5_000);
        assert_eq!(snap.turn_cache_rate, Some(0.8));

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn rejects_invalid_telemetry_ids_cross_profile_agy_and_muse_symlink_escapes() -> T3Result<()> {
        // 1. Strict ID validation regex ^[A-Za-z0-9._-]{1,128}$ rejecting /, \, .., \0.
        for valid in [
            "11111111-2222-3333-4444-555555555555",
            "sess_01.alpha-2",
            "a",
        ] {
            assert!(is_safe_telemetry_id(valid), "expected valid id: {valid:?}");
        }
        let too_long = "a".repeat(129);
        for invalid in [
            "",
            ".",
            "..",
            "../escape",
            "foo/../bar",
            "foo/bar",
            "foo\\bar",
            "foo..bar",
            "abc\0def",
            "bad space",
            too_long.as_str(),
        ] {
            assert!(
                !is_safe_telemetry_id(invalid),
                "expected invalid id rejection: {invalid:?}"
            );
        }

        let root = unique_temp_dir("p20-anchors");
        let muse_sessions = root.join("muse_sessions");
        let agy_root = root.join("agy");
        let outside_dir = root.join("outside");
        fs::create_dir_all(&muse_sessions)?;
        fs::create_dir_all(&outside_dir)?;

        // 2. AGY profile scoping: when provider_instance_id is specified, NEVER blind-scan other profiles.
        let conv_id = "22222222-3333-4444-5555-666666666666";
        let prof_a_dir = agy_root
            .join("profile-a")
            .join("antigravity-acp")
            .join("conversations");
        let prof_b_dir = agy_root
            .join("profile-b")
            .join("antigravity-acp")
            .join("conversations");
        fs::create_dir_all(&prof_a_dir)?;
        fs::create_dir_all(&prof_b_dir)?;
        let db_a = prof_a_dir.join(format!("{conv_id}.db"));
        let db_b = prof_b_dir.join(format!("{conv_id}.db"));
        fs::write(&db_a, b"dummy-a")?;

        let paths = TelemetryPaths {
            statev2_db: root.join("statev2.sqlite"),
            model_rates_path: root.join("rates.json"),
            muse_sessions_root: muse_sessions.clone(),
            muse_index_db: root.join("session-index.db"),
            codex_sessions_root: root.join("codex"),
            agy_providers_root: agy_root,
            devin_sessions_db: root.join("devin.db"),
        };

        // Illegal convId is always rejected.
        assert_eq!(
            find_antigravity_conv_db(&paths, "../escape", Some("profile-a")),
            None
        );
        // Illegal profileId is always rejected.
        assert_eq!(
            find_antigravity_conv_db(&paths, conv_id, Some("../outside")),
            None
        );
        // Requesting profile-b when only profile-a exists MUST return None (no cross-profile steal).
        assert_eq!(
            find_antigravity_conv_db(&paths, conv_id, Some("profile-b")),
            None
        );
        // Once profile-b exists, requesting profile-b resolves strictly to profile-b, not profile-a.
        fs::write(&db_b, b"dummy-b")?;
        let found_b = find_antigravity_conv_db(&paths, conv_id, Some("profile-b"));
        assert!(found_b.as_ref().is_some_and(|p| p.ends_with(format!(
            "profile-b/antigravity-acp/conversations/{conv_id}.db"
        ))));

        // 3. Muse session-index.db path anchoring via SafePathGuard (reject outside path & symlink).
        let outside_jsonl = outside_dir.join("secret.jsonl");
        fs::write(
            &outside_jsonl,
            "{\"recorded_at\":1760000000000000,\"payload\":{\"event\":{\"kind\":\"model_completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}}\n",
        )?;

        let inside_good_dir = muse_sessions
            .join("2026")
            .join("11")
            .join("17")
            .join("good-sess");
        fs::create_dir_all(&inside_good_dir)?;
        let inside_good_jsonl = inside_good_dir.join("session.jsonl");
        fs::write(&inside_good_jsonl, "{}\n")?;

        #[cfg(unix)]
        let symlink_jsonl = {
            let link_dir = muse_sessions.join("symlink-sess");
            fs::create_dir_all(&link_dir)?;
            let link_path = link_dir.join("session.jsonl");
            std::os::unix::fs::symlink(&outside_jsonl, &link_path)?;
            link_path
        };

        {
            let conn = Connection::open(&paths.muse_index_db)
                .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "CREATE TABLE sessions (session_id TEXT PRIMARY KEY, session_log_path TEXT);",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute(
                "INSERT INTO sessions VALUES ('outside-sess', ?1)",
                [outside_jsonl.to_string_lossy().to_string()],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute(
                "INSERT INTO sessions VALUES ('good-sess', ?1)",
                [inside_good_jsonl.to_string_lossy().to_string()],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            #[cfg(unix)]
            conn.execute(
                "INSERT INTO sessions VALUES ('symlink-sess', ?1)",
                [symlink_jsonl.to_string_lossy().to_string()],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        }

        // Illegal nativeId rejected.
        assert!(find_muse_session_jsonl_guarded(&paths, "../escape").is_none());
        // Outside session_log_path rejected.
        assert!(find_muse_session_jsonl_guarded(&paths, "outside-sess").is_none());
        // Symlink pointing outside muse_sessions_root rejected.
        #[cfg(unix)]
        assert!(find_muse_session_jsonl_guarded(&paths, "symlink-sess").is_none());
        // Regular non-symlink file inside muse_sessions_root accepted.
        assert!(find_muse_session_jsonl_guarded(&paths, "good-sess").is_some());

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn same_driver_mixed_native_and_missing_log_sessions_both_counted_without_drop() -> T3Result<()>
    {
        let root = unique_temp_dir("p21-dedup");
        let codex_dir = root.join("codex").join("2026").join("11");
        fs::create_dir_all(&codex_dir)?;

        // Session A has a readable native Codex JSONL log.
        let sess_a_jsonl = codex_dir.join("rollout-codex-sess-a.jsonl");
        let sess_a_content = concat!(
            r#"{"timestamp":"2026-11-16T10:00:00.000Z","type":"event_msg","payload":{"type":"task_started","thread_settings":{"model":"gpt-6.2-sol"}}}"#,
            "\n",
            r#"{"timestamp":"2026-11-16T10:00:02.000Z","type":"token_usage_record","payload":{"usage":{"input_tokens":1500,"cached_input_tokens":500,"cache_write_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":20}}}"#,
            "\n"
        );
        fs::write(&sess_a_jsonl, sess_a_content)?;

        // Session B (SAME driver: "codex") has NO native JSONL log on disk; its usage only lives in provider_turns.
        let state_db = root.join("statev2.sqlite");
        {
            let conn = Connection::open(&state_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (
                    thread_id TEXT PRIMARY KEY,
                    project_id TEXT,
                    title TEXT,
                    default_provider TEXT,
                    updated_at TEXT,
                    payload_json TEXT
                );
                CREATE TABLE orchestration_v2_projection_provider_threads (
                    thread_id TEXT,
                    provider_thread_id TEXT,
                    driver TEXT,
                    updated_at TEXT,
                    payload_json TEXT
                );
                CREATE TABLE orchestration_v2_projection_provider_turns (
                    thread_id TEXT,
                    provider_turn_id TEXT,
                    provider_thread_id TEXT,
                    status TEXT,
                    started_at TEXT,
                    completed_at TEXT,
                    payload_json TEXT
                );",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            conn.execute(
                "INSERT INTO orchestration_v2_projection_threads VALUES \
                 ('mixed-codex', 'p1', 'Mixed Codex', 'codex', '2026-11-16T10:05:00Z', ?1)",
                [r#"{"modelSelection":{"provider":"codex","model":"gpt-6.2-sol"}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_threads VALUES \
                 ('mixed-codex', 'pt-a', 'codex', '2026-11-16T10:01:00Z', ?1)",
                [r#"{"nativeThreadRef":{"nativeId":"codex-sess-a"}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_threads VALUES \
                 ('mixed-codex', 'pt-b', 'codex', '2026-11-16T10:03:00Z', ?1)",
                [r#"{"nativeThreadRef":{"nativeId":"codex-sess-b"}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            // Turn for Session A (covered by native JSONL -> MUST be skipped, never double-counted).
            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
                 ('mixed-codex', 'turn-a1', 'pt-a', 'completed', '2026-11-16T10:00:00Z', '2026-11-16T10:00:02Z', ?1)",
                [r#"{"driver":"codex","providerThreadId":"pt-a","turnTokenUsage":{"inputTokens":1500,"cachedInputTokens":500,"outputTokens":100}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            // Turn for Session B (missing native JSONL -> MUST be included!).
            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
                 ('mixed-codex', 'turn-b1', 'pt-b', 'completed', '2026-11-16T10:02:00Z', '2026-11-16T10:02:04Z', ?1)",
                [r#"{"driver":"codex","providerThreadId":"pt-b","turnTokenUsage":{"inputTokens":3000,"cachedInputTokens":1000,"outputTokens":200,"reasoningTokens":40}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            // Duplicate row with identical provider_turn_id 'turn-b1' -> MUST be deduplicated.
            conn.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
                 ('mixed-codex', 'turn-b1', 'pt-b', 'completed', '2026-11-16T10:02:00Z', '2026-11-16T10:02:04Z', ?1)",
                [r#"{"driver":"codex","providerThreadId":"pt-b","turnTokenUsage":{"inputTokens":3000,"cachedInputTokens":1000,"outputTokens":200,"reasoningTokens":40}}"#],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        }

        let paths = TelemetryPaths {
            statev2_db: state_db,
            model_rates_path: root.join("rates.json"),
            muse_sessions_root: root.join("muse"),
            muse_index_db: root.join("muse-index.db"),
            codex_sessions_root: root.join("codex"),
            agy_providers_root: root.join("agy"),
            devin_sessions_db: root.join("devin.db"),
        };
        let mut agg = TelemetryAggregator::new(paths);
        let snap = agg.aggregate_thread(Some("mixed-codex"))?;
        assert!(snap.ok);
        assert_eq!(snap.source, "native");
        // Session A (native): uncached=1000, cached=500, output=100, reasoning=20
        // Session B (turn fallback, deduped): uncached=2000, cached=1000, output=200, reasoning=40
        assert_eq!(snap.uncached, 3_000);
        assert_eq!(snap.cached, 1_500);
        assert_eq!(snap.input, 4_500);
        assert_eq!(snap.output, 300);
        assert_eq!(snap.reasoning, 60);
        assert_eq!(snap.step_count, 2);

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn open_readonly_sqlite_never_creates_shm_in_source_directory() -> T3Result<()> {
        let root = unique_temp_dir("p22-zero-shm");
        fs::create_dir_all(&root)?;

        // Case 1: WAL-header DB with no active -wal and special URI chars ('#', '?', space) in filename.
        let wal_clean_db = root.join("ext #1?wal.sqlite");
        {
            let conn =
                Connection::open(&wal_clean_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT);
                 INSERT INTO items VALUES (1, 'hello');
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        }
        let clean_wal = sidecar_path(&wal_clean_db, "-wal");
        let clean_shm = sidecar_path(&wal_clean_db, "-shm");
        let _ = fs::remove_file(&clean_wal);
        let _ = fs::remove_file(&clean_shm);
        assert!(!clean_shm.exists());

        let opened = open_readonly_sqlite(&wal_clean_db)?
            .ok_or_else(|| T3Error::Other("expected Some(Connection)".to_owned()))?;
        let val: String = opened
            .query_row("SELECT val FROM items WHERE id = 1", [], |r| r.get(0))
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        assert_eq!(val, "hello");
        assert!(
            !clean_shm.exists(),
            "immutable open MUST NOT create -shm for WAL-header sqlite"
        );
        drop(opened);

        // Case 2: WAL-mode DB with non-empty -wal and deleted -shm MUST NOT create -shm in source dir.
        let writer_dir = root.join("writer");
        let readonly_probe_dir = root.join("probe");
        fs::create_dir_all(&writer_dir)?;
        fs::create_dir_all(&readonly_probe_dir)?;

        let src_db = writer_dir.join("active.sqlite");
        let probe_db = readonly_probe_dir.join("active.sqlite");
        let probe_wal = sidecar_path(&probe_db, "-wal");
        let probe_shm = sidecar_path(&probe_db, "-shm");
        {
            let conn = Connection::open(&src_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE kv (k TEXT PRIMARY KEY, v TEXT);
                 INSERT INTO kv VALUES ('a', '1');",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            let src_wal = sidecar_path(&src_db, "-wal");
            assert!(
                fs::metadata(&src_wal)?.len() > 0,
                "expected non-empty -wal while writer holds uncheckpointed frames"
            );
            fs::copy(&src_db, &probe_db)?;
            fs::copy(&src_wal, &probe_wal)?;
        }
        assert!(!probe_shm.exists());
        assert!(fs::metadata(&probe_wal)?.len() > 0);

        let res = open_readonly_sqlite(&probe_db);
        assert!(
            res.is_err(),
            "opening non-empty -wal without -shm must fail closed rather than creating -shm"
        );
        assert!(
            !probe_shm.exists(),
            "open_readonly_sqlite MUST NOT create -shm in source directory"
        );

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn antigravity_conv_db_skips_oversized_metadata_blob_via_sql_length_bound() -> T3Result<()> {
        let root = unique_temp_dir("p23-sql-blob");
        fs::create_dir_all(&root)?;
        let agy_db = root.join("conv.db");
        {
            let conn = Connection::open(&agy_db).map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute_batch(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB);",
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;

            let mut usage = Vec::new();
            usage.extend_from_slice(&encode_varint_field(2, 500));
            usage.extend_from_slice(&encode_varint_field(3, 100));
            let small_meta = encode_bytes_field(9, &usage);

            let huge_blob = vec![0x78_u8; MAX_PROTO_BYTES + 256];
            conn.execute(
                "INSERT INTO steps (idx, step_type, metadata) VALUES (1, 15, ?1)",
                [small_meta],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
            conn.execute(
                "INSERT INTO steps (idx, step_type, metadata) VALUES (2, 15, ?1)",
                [huge_blob],
            )
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        }

        let summary = read_antigravity_conv_db(&agy_db, Some("gemini-4-neon"), None)?
            .ok_or_else(|| T3Error::Other("expected summary".to_owned()))?;
        assert_eq!(summary.step_count, 1);
        assert_eq!(summary.uncached, 500);
        assert_eq!(summary.output, 100);
        assert!(!summary.has_pending_unfinished_call_after_last_usage);

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn telemetry_aggregator_reprices_cached_jsonl_when_rates_file_refreshes_on_disk() -> T3Result<()>
    {
        let root = unique_temp_dir("p21-rates-disk");
        fs::create_dir_all(&root)?;
        let rates_path = root.join("usage-model-rates.json");
        let muse_log = root.join("session.jsonl");

        fs::write(
            &rates_path,
            r#"{"custom-refresh-model":{"input_cost_per_token":0.000002,"output_cost_per_token":0.000004}}"#,
        )?;
        fs::write(
            &muse_log,
            concat!(
                r#"{"recorded_at":1760000000000000,"payload":{"event":{"kind":"model_completed","model":"custom-refresh-model","usage":{"input_tokens":1000000,"output_tokens":500000}}}}"#,
                "\n"
            ),
        )?;

        let paths = TelemetryPaths {
            statev2_db: root.join("statev2.sqlite"),
            model_rates_path: rates_path.clone(),
            muse_sessions_root: root.join("muse"),
            muse_index_db: root.join("muse-index.db"),
            codex_sessions_root: root.join("codex"),
            agy_providers_root: root.join("agy"),
            devin_sessions_db: root.join("devin.db"),
        };
        let mut agg = TelemetryAggregator::new(paths);

        let first = agg
            .tail_jsonl(&muse_log, JsonlFormat::Muse, None)?
            .ok_or_else(|| T3Error::Other("expected first summary".to_owned()))?;
        // 1M * $2/1M + 0.5M * $4/1M = $4.0
        assert!((first.usd - 4.0).abs() < 1e-9);

        // Atomically replace rates file on disk with new pricing (different inode & length).
        let rates_tmp = root.join("usage-model-rates.json.new");
        fs::write(
            &rates_tmp,
            r#"{"document":{"custom-refresh-model":{"input_cost_per_token":0.000008,"output_cost_per_token":0.000016}}}"#,
        )?;
        fs::rename(&rates_tmp, &rates_path)?;

        let second = agg
            .tail_jsonl(&muse_log, JsonlFormat::Muse, None)?
            .ok_or_else(|| T3Error::Other("expected second summary".to_owned()))?;
        // 1M * $8/1M + 0.5M * $16/1M = $16.0
        assert!((second.usd - 16.0).abs() < 1e-9);

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }
}
