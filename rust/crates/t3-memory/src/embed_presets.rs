//! Curated embedding model presets, strict model ID / local path validation,
//! and atomic `0600` persistence for `<hub_dir>/embed-config.json`.

use crate::embed_client::parse_loopback_url;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Keyword-only zero-RAM model identifier.
pub const FTS_MODEL_ID: &str = "fts5-zero-ram";
/// Fixed non-sensitive connectivity test probe string (never caller/project text).
pub const EMBED_TEST_PROBE_TEXT: &str = "T3 Hub embedding connectivity test.";
/// Default local embedding service port.
pub const DEFAULT_EMBED_PORT: u16 = 8001;
/// Persisted embedding configuration filename under `<hub_dir>`.
pub const EMBED_CONFIG_FILENAME: &str = "embed-config.json";
const EMBED_CONFIG_LOCK_FILE: &str = ".embed-config.lock";
const MAX_EMBED_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_MODEL_ID_LEN: usize = 256;

/// Curated local MLX embedding model preset descriptor.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedPreset {
    /// Preset identifier.
    pub id: &'static str,
    /// HuggingFace or FTS model identifier.
    pub model_id: &'static str,
    /// Human-readable label.
    pub label: &'static str,
    /// Output embedding dimension (`0` for FTS5).
    pub dim: usize,
    /// Estimated resident memory in MB.
    pub est_ram_mb: u32,
    /// Memory cap in MB.
    pub ceiling_mb: u32,
    /// Engine mode (`"mlx"` or `"fts5"`).
    pub mode: &'static str,
}

const fn preset(
    id: &'static str,
    label: &'static str,
    dim: usize,
    est_ram_mb: u32,
    ceiling_mb: u32,
    mode: &'static str,
) -> EmbedPreset {
    EmbedPreset {
        id,
        model_id: id,
        label,
        dim,
        est_ram_mb,
        ceiling_mb,
        mode,
    }
}

/// Curated preset whitelist aligned with `src/embed-manager.cjs` and `plugins/t3-hub-memory/ui.js`.
pub const CURATED_EMBED_PRESETS: &[EmbedPreset] = &[
    preset(
        "mlx-community/Octen-Embedding-4B-MLX-4bit",
        "Octen Embedding 4B · 4-bit",
        2560,
        2250,
        3060,
        "mlx",
    ),
    preset(
        "mlx-community/Qwen3-Embedding-4B-4bit-DWQ",
        "Qwen3 Embedding 4B · 4-bit DWQ",
        2560,
        2150,
        2932,
        "mlx",
    ),
    preset(
        "chulcher/Octen-Embedding-8B-mlx",
        "Octen Embedding 8B · MLX",
        4096,
        4480,
        5914,
        "mlx",
    ),
    preset(
        "mlx-community/Qwen3-Embedding-8B-4bit-DWQ",
        "Qwen3 Embedding 8B · 4-bit DWQ",
        4096,
        4300,
        5684,
        "mlx",
    ),
    preset(
        "Qwen/Qwen3-Embedding-0.6B",
        "Qwen3 Embedding 0.6B · BF16",
        1024,
        1200,
        1716,
        "mlx",
    ),
    preset(
        "mlx-community/bge-m3-mlx-fp16",
        "BGE-M3 · FP16",
        1024,
        1160,
        1665,
        "mlx",
    ),
    preset(
        "mlx-community/Qwen3-Embedding-0.6B-8bit",
        "Qwen3 Embedding 0.6B · 8-bit",
        1024,
        680,
        1050,
        "mlx",
    ),
    preset(
        "mlx-community/Qwen3-Embedding-0.6B-4bit-DWQ",
        "Qwen3 Embedding 0.6B · 4-bit DWQ",
        1024,
        380,
        666,
        "mlx",
    ),
    preset(
        "mlx-community/bge-m3-mlx-8bit",
        "BGE-M3 · 8-bit",
        1024,
        650,
        1012,
        "mlx",
    ),
    preset(
        "mlx-community/bge-m3-mlx-4bit",
        "BGE-M3 · 4-bit",
        1024,
        360,
        641,
        "mlx",
    ),
    preset(
        "mlx-community/embeddinggemma-300m-8bit",
        "EmbeddingGemma 300M · 8-bit",
        768,
        370,
        654,
        "mlx",
    ),
    preset(
        "mlx-community/embeddinggemma-300m-4bit",
        "EmbeddingGemma 300M · 4-bit",
        768,
        220,
        462,
        "mlx",
    ),
    preset(
        "mlx-community/snowflake-arctic-embed-l-v2.0-8bit",
        "Arctic Embed L v2 · 8-bit",
        1024,
        650,
        1012,
        "mlx",
    ),
    preset(
        "mlx-community/LFM2.5-Embedding-350M-4bit",
        "LFM2.5 Embedding 350M · 4-bit",
        1024,
        250,
        500,
        "mlx",
    ),
    preset(
        "mlx-community/nomicai-modernbert-embed-base-bf16",
        "Nomic ModernBERT · BF16",
        768,
        340,
        615,
        "mlx",
    ),
    preset(
        "mlx-community/embeddinggemma-2-8bit",
        "EmbeddingGemma 2 · 8-bit",
        768,
        1220,
        1742,
        "mlx",
    ),
    preset(
        FTS_MODEL_ID,
        "纯关键词零内存模式 (SQLite FTS5)",
        0,
        0,
        220,
        "fts5",
    ),
];

/// Persisted embedding selection stored at `<hub_dir>/embed-config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedPersistedConfig {
    /// Selected engine mode (`"mlx"` or `"fts5"`).
    pub mode: String,
    /// Selected model identifier.
    pub model_id: String,
    /// Custom model identifier if outside the curated presets.
    #[serde(default)]
    pub custom_model_id: Option<String>,
    /// Whether HuggingFace mirror acceleration is requested.
    #[serde(default)]
    pub use_mirror: bool,
    /// Optional validated loopback embedding URL override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional validated loopback port override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Last update RFC-3339 UTC timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl Default for EmbedPersistedConfig {
    fn default() -> Self {
        Self {
            mode: "fts5".to_owned(),
            model_id: FTS_MODEL_ID.to_owned(),
            custom_model_id: None,
            use_mirror: false,
            url: None,
            port: None,
            updated_at: None,
        }
    }
}

/// Validated model target produced by [`validate_embed_model_id`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidatedModelId {
    /// Keyword-only SQLite FTS5 mode.
    Fts5,
    /// Curated MLX preset from [`CURATED_EMBED_PRESETS`].
    Preset(String),
    /// Validated HuggingFace `org/repo` identifier.
    HuggingFace(String),
    /// Validated existing local model directory inside `home_dir`.
    LocalDir(String),
}

impl ValidatedModelId {
    /// Returns the normalized model ID string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Fts5 => FTS_MODEL_ID,
            Self::Preset(s) | Self::HuggingFace(s) | Self::LocalDir(s) => s.as_str(),
        }
    }

    /// Returns `true` when this target is in [`CURATED_EMBED_PRESETS`].
    #[must_use]
    pub const fn is_preset(&self) -> bool {
        matches!(self, Self::Fts5 | Self::Preset(_))
    }
}

/// Strictly validates a requested embedding `modelId` against the curated whitelist,
/// safe HuggingFace `org/repo` format, or verified local model directory inside `home_dir`.
pub fn validate_embed_model_id(raw: &str, home_dir: &Path) -> Result<ValidatedModelId, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("modelId required".to_owned());
    }
    if trimmed.len() > MAX_MODEL_ID_LEN
        || trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b == b'\0' || b.is_ascii_whitespace())
    {
        return Err("invalid modelId: forbidden characters or length".to_owned());
    }
    if trimmed == FTS_MODEL_ID || trimmed == "fts5-only" || trimmed == "keyword" {
        return Ok(ValidatedModelId::Fts5);
    }
    if CURATED_EMBED_PRESETS
        .iter()
        .any(|p| p.model_id == trimmed && p.mode == "mlx")
    {
        return Ok(ValidatedModelId::Preset(trimmed.to_owned()));
    }

    if trimmed.starts_with('/') || trimmed.starts_with("~/") {
        let candidate = if let Some(rest) = trimmed.strip_prefix("~/") {
            home_dir.join(rest)
        } else {
            PathBuf::from(trimmed)
        };
        if candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err("invalid local model path: parent traversal rejected".to_owned());
        }
        let canon_home =
            fs::canonicalize(home_dir).map_err(|_| "home directory is inaccessible".to_owned())?;
        let meta = fs::symlink_metadata(&candidate)
            .map_err(|_| format!("local model path does not exist: {trimmed}"))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(format!(
                "local model path must be a real directory: {trimmed}"
            ));
        }
        let canon_target = fs::canonicalize(&candidate)
            .map_err(|_| format!("local model path is inaccessible: {trimmed}"))?;
        if !canon_target.starts_with(&canon_home) {
            return Err("local model path outside home directory rejected".to_owned());
        }
        if !has_complete_local_model_files(&canon_target) {
            return Err(format!(
                "local model directory is incomplete (requires config.json and weights): {trimmed}"
            ));
        }
        return Ok(ValidatedModelId::LocalDir(
            canon_target.to_string_lossy().into_owned(),
        ));
    }

    if trimmed.contains("..")
        || trimmed.contains("://")
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.contains("//")
    {
        return Err(format!("invalid modelId: {trimmed}"));
    }
    let Some((org, repo)) = trimmed.split_once('/') else {
        return Err(format!(
            "invalid modelId (expected curated preset, org/repo, or local folder): {trimmed}"
        ));
    };
    let valid_org = !org.is_empty()
        && org
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    let valid_repo = !repo.is_empty()
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'/' | b'-'));
    if !valid_org || !valid_repo {
        return Err(format!(
            "invalid modelId (expected curated preset, org/repo, or local folder): {trimmed}"
        ));
    }
    Ok(ValidatedModelId::HuggingFace(trimmed.to_owned()))
}

fn has_complete_local_model_files(dir: &Path) -> bool {
    let ok_file = |name: &str| {
        fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.file_type().is_file() && m.len() > 0)
    };
    ok_file("config.json")
        && (ok_file("model.safetensors")
            || ok_file("model.safetensors.index.json")
            || ok_file("weights.npz"))
}

/// Reads `<hub_dir>/embed-config.json` safely without creating files or following symlinks.
#[must_use]
pub fn read_embed_config(hub_dir: &Path) -> EmbedPersistedConfig {
    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(hub_dir) else {
        return EmbedPersistedConfig::default();
    };
    let Ok(bytes) =
        guard.read_regular_limited(Path::new(EMBED_CONFIG_FILENAME), MAX_EMBED_CONFIG_BYTES)
    else {
        return EmbedPersistedConfig::default();
    };
    serde_json::from_slice::<EmbedPersistedConfig>(&bytes).unwrap_or_default()
}

/// Atomically persists `<hub_dir>/embed-config.json` with `0600` permissions under an exclusive flock.
pub fn write_embed_config(hub_dir: &Path, cfg: &EmbedPersistedConfig) -> T3Result<()> {
    write_embed_config_checked(hub_dir, cfg, || Ok(()))
}

pub(crate) fn write_embed_config_checked(
    hub_dir: &Path,
    cfg: &EmbedPersistedConfig,
    before_commit: impl FnOnce() -> T3Result<()>,
) -> T3Result<()> {
    match fs::symlink_metadata(hub_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(T3Error::SymlinkEscape {
                path: hub_dir.to_path_buf(),
            });
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(T3Error::InvalidProjectScope(format!(
                "hub directory is not a directory: {}",
                hub_dir.display()
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(hub_dir)?;
            #[cfg(unix)]
            {
                let _ = fs::set_permissions(hub_dir, fs::Permissions::from_mode(0o700));
            }
        }
        Err(err) => return Err(T3Error::Io(err)),
    }

    let guard = SafePathGuard::open_existing_dir_no_follow(hub_dir)?;
    let _lock = FlockGuard::lock_exclusive_in_guard(&guard, Path::new(EMBED_CONFIG_LOCK_FILE))?;
    // Re-read inside the write lock so unrelated settings survive model changes.
    let mut document = match guard
        .read_regular_limited(EMBED_CONFIG_FILENAME, MAX_EMBED_CONFIG_BYTES)
    {
        Ok(bytes) => serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes)
            .map_err(|e| T3Error::Protocol(format!("invalid embed-config.json: {e}")))?,
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(e) => return Err(e),
    };
    for key in ["url", "port", "updatedAt"] {
        document.remove(key);
    }
    if let serde_json::Value::Object(fields) =
        serde_json::to_value(cfg).map_err(|e| T3Error::Protocol(e.to_string()))?
    {
        document.extend(fields);
    }
    let mut encoded = serde_json::to_vec_pretty(&document)
        .map_err(|e| T3Error::Protocol(format!("serialize embed-config.json failed: {e}")))?;
    encoded.push(b'\n');
    if encoded.len() as u64 > MAX_EMBED_CONFIG_BYTES {
        return Err(T3Error::Protocol("embed-config.json too large".into()));
    }
    before_commit()?;
    guard.atomic_write_0600(Path::new(EMBED_CONFIG_FILENAME), &encoded)
}

pub(crate) fn port_from_embed_url(embed_url: &str, cfg: &EmbedPersistedConfig) -> u16 {
    if let Some(p) = cfg.port
        && p > 0
    {
        return p;
    }
    if let Some(ref u) = cfg.url
        && let Ok(ep) = parse_loopback_url(u)
    {
        return ep.socket_addr.port();
    }
    parse_loopback_url(embed_url)
        .map(|ep| ep.socket_addr.port())
        .unwrap_or(DEFAULT_EMBED_PORT)
}

fn sysctl(key: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", key])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn snapshot_complete(repo: &Path, dir: &Path) -> bool {
    let complete = |name: &str| {
        if name.is_empty()
            || name.ends_with(".incomplete")
            || name.contains('\\')
            || !Path::new(name)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return None;
        }
        let real = fs::canonicalize(dir.join(name)).ok()?;
        let meta = fs::metadata(&real).ok()?;
        (real.starts_with(repo)
            && !real.to_string_lossy().ends_with(".incomplete")
            && meta.is_file()
            && meta.len() > 0)
            .then_some(real)
    };
    if complete("config.json").is_none() {
        return false;
    }
    let index = "model.safetensors.index.json";
    match fs::symlink_metadata(dir.join(index)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            complete("model.safetensors").is_some() || complete("weights.npz").is_some()
        }
        Ok(_) => {
            let Some(file) = complete(index) else {
                return false;
            };
            let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(repo) else {
                return false;
            };
            let Ok(bytes) = guard.read_regular_limited(file, 8 * 1024 * 1024) else {
                return false;
            };
            let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                return false;
            };
            doc["weight_map"].as_object().is_some_and(|map| {
                !map.is_empty()
                    && map
                        .values()
                        .all(|v| v.as_str().and_then(complete).is_some())
            })
        }
        Err(_) => false,
    }
}

fn cached(home: &Path, model: &str) -> bool {
    if model == FTS_MODEL_ID {
        return true;
    }
    let repo = home
        .join(".cache/huggingface/hub")
        .join(format!("models--{}", model.replace('/', "--")));
    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(&repo) else {
        return false;
    };
    let snapshots = repo.join("snapshots");
    if guard
        .assert_no_symlink_segments("snapshots", false)
        .is_err()
    {
        return false;
    }
    match guard.read_regular_limited("refs/main", 1024) {
        Ok(bytes) => {
            let Ok(rev) = std::str::from_utf8(&bytes) else {
                return false;
            };
            let rev = rev.trim();
            !matches!(rev, "" | "." | "..")
                && rev
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                && snapshot_complete(&repo, &snapshots.join(rev))
        }
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => fs::read_dir(snapshots)
            .is_ok_and(|entries| {
                entries.flatten().any(|e| {
                    e.file_type().is_ok_and(|t| t.is_dir()) && snapshot_complete(&repo, &e.path())
                })
            }),
        Err(_) => false,
    }
}

pub(crate) fn preset_status(home: &Path) -> (serde_json::Value, Vec<serde_json::Value>) {
    let bytes = sysctl("hw.memsize")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let chip = sysctl("machdep.cpu.brand_string").unwrap_or_else(|| std::env::consts::ARCH.into());
    preset_profile(home, bytes.saturating_add(1 << 29) >> 30, &chip)
}

fn preset_profile(
    home: &Path,
    ram: u64,
    chip: &str,
) -> (serde_json::Value, Vec<serde_json::Value>) {
    use serde_json::json;
    let cached_ids: Vec<_> = CURATED_EMBED_PRESETS
        .iter()
        .filter(|p| cached(home, p.id))
        .map(|p| p.id)
        .collect();
    let octen = "mlx-community/Octen-Embedding-4B-MLX-4bit";
    let qwen = "mlx-community/Qwen3-Embedding-4B-4bit-DWQ";
    let small = "mlx-community/Qwen3-Embedding-0.6B-8bit";
    let bf16 = "Qwen/Qwen3-Embedding-0.6B";
    let (tier, primary, secondary) = match ram {
        64.. => {
            let (first, other) = if !cached_ids.contains(&octen) && cached_ids.contains(&qwen) {
                (qwen, octen)
            } else {
                (octen, qwen)
            };
            (
                "flagship",
                first,
                vec![other, bf16, small, "mlx-community/embeddinggemma-2-8bit"],
            )
        }
        32.. => (
            "workstation",
            small,
            vec![bf16, "mlx-community/bge-m3-mlx-8bit"],
        ),
        16.. => (
            "standard",
            "mlx-community/Qwen3-Embedding-0.6B-4bit-DWQ",
            vec!["mlx-community/bge-m3-mlx-4bit"],
        ),
        _ => (
            "compact",
            "mlx-community/embeddinggemma-300m-4bit",
            vec![FTS_MODEL_ID],
        ),
    };
    let hardware = json!({
        "chipModel": chip, "totalRamGb": ram, "tier": tier,
        "primaryModelId": primary, "secondaryModelIds": secondary,
        "recommendReason": format!("{chip} · {ram} GB 内存，推荐 {primary}"),
    });
    let presets = CURATED_EMBED_PRESETS
        .iter()
        .map(|p| {
            let mut item = json!(p);
            let preferred = p.id == primary;
            let alternate = secondary.contains(&p.id);
            item["downloaded"] = json!(cached_ids.contains(&p.id));
            item["recommended"] = json!(preferred);
            item["secondaryRecommended"] = json!(alternate);
            item["recommendBadge"] = if preferred {
                json!(format!("★ 本机 {ram}GB 首选"))
            } else if alternate {
                json!("备选")
            } else {
                json!("")
            };
            item
        })
        .collect();
    (hardware, presets)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_checks_authoritative_revision_and_all_shards_before_recommending() -> T3Result<()> {
        let home = fs::canonicalize(std::env::temp_dir())?
            .join(format!("t3-embed-cache-{}", std::process::id()));
        let repo =
            home.join(".cache/huggingface/hub/models--mlx-community--Qwen3-Embedding-4B-4bit-DWQ");
        let rev = repo.join("snapshots/new");
        fs::create_dir_all(&rev)?;
        fs::create_dir_all(repo.join("refs"))?;
        fs::write(repo.join("refs/main"), "new")?;
        fs::write(rev.join("config.json"), "{}")?;
        fs::write(
            rev.join("model.safetensors.index.json"),
            r#"{"weight_map":{"a":"first","b":"second"}}"#,
        )?;
        fs::write(rev.join("first"), "weights")?;
        assert_eq!(preset_profile(&home, 64, "Test").1[1]["downloaded"], false);
        fs::write(rev.join("second"), "weights")?;
        let (hw, presets) = preset_profile(&home, 64, "Test");
        assert_eq!(hw["primaryModelId"], presets[1]["modelId"]);
        assert_eq!(presets[1]["recommended"], true);
        assert_eq!(presets[1]["downloaded"], true);
        fs::write(repo.join("refs/main"), "newer")?;
        assert_eq!(preset_profile(&home, 32, "Test").1[1]["downloaded"], false);
        for (ram, tier) in [
            (8, "compact"),
            (16, "standard"),
            (32, "workstation"),
            (64, "flagship"),
        ] {
            assert_eq!(preset_profile(&home, ram, "Test").0["tier"], tier);
        }
        fs::remove_dir_all(home)?;
        Ok(())
    }
}
