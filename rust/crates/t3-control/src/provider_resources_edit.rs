//! Lossless config editors, anti-symlink atomic snapshot I/O, JSONC parser,
//! and skill toggle primitives for [`crate::provider_resources`].
//!
//! Strictly preserves unmanaged auth, model, and routing settings; refuses
//! symlinks and out-of-root paths; verifies file fingerprints before commit.

use crate::format_iso_utc;
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::{SafePathGuard, T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

/// Disabled skills directory name inside a provider's skills folder.
pub const DISABLED_SKILLS_DIRNAME: &str = ".disabled-skills";
/// Maximum config file size read or edited (2 MiB).
pub const MAX_PROVIDER_CONFIG_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: i64,
    pub mode: u32,
}

#[cfg(unix)]
pub(crate) fn fingerprint_of(meta: &fs::Metadata) -> FileFingerprint {
    FileFingerprint {
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.len(),
        mtime_secs: meta.mtime(),
        mtime_nanos: meta.mtime_nsec(),
        mode: meta.permissions().mode() & 0o777,
    }
}

#[cfg(not(unix))]
pub(crate) fn fingerprint_of(meta: &fs::Metadata) -> FileFingerprint {
    FileFingerprint {
        dev: 0,
        ino: 0,
        size: meta.len(),
        mtime_secs: 0,
        mtime_nanos: 0,
        mode: 0o600,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ConfigSnapshot {
    pub exists: bool,
    pub real_path: PathBuf,
    pub fingerprint: Option<FileFingerprint>,
    pub text: Option<String>,
}

pub(crate) fn is_inside_roots(path: &Path, roots: &[PathBuf], allow_equal: bool) -> bool {
    roots.iter().any(|root| {
        if allow_equal && path == root {
            return true;
        }
        path.starts_with(root) && path != root
    })
}

pub(crate) fn normalize_target_path(file: &Path, roots: &[PathBuf]) -> T3Result<PathBuf> {
    if file.as_os_str().is_empty()
        || file.to_string_lossy().contains('\0')
        || file.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(T3Error::InvalidProjectScope(
            "无效的配置文件路径".to_owned(),
        ));
    }
    if !file.is_absolute() {
        return Err(T3Error::InvalidProjectScope(
            "无效的配置文件路径".to_owned(),
        ));
    }
    match fs::symlink_metadata(file) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: file.to_path_buf(),
                });
            }
            if !meta.file_type().is_file() {
                return Err(T3Error::InvalidProjectScope(format!(
                    "目标路径不是常规文件: {}",
                    file.display()
                )));
            }
            let real = fs::canonicalize(file)?;
            if !is_inside_roots(&real, roots, false) {
                return Err(T3Error::SymlinkEscape { path: real });
            }
            Ok(real)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut cur = file.to_path_buf();
            let mut suffix = Vec::new();
            while let Some(parent) = cur.parent() {
                if let Some(name) = cur.file_name() {
                    suffix.push(name.to_os_string());
                }
                cur = parent.to_path_buf();
                if let Ok(meta) = fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                        return Err(T3Error::SymlinkEscape { path: cur });
                    }
                    let mut real = fs::canonicalize(&cur)?;
                    for seg in suffix.into_iter().rev() {
                        real.push(seg);
                    }
                    if !is_inside_roots(&real, roots, false) {
                        return Err(T3Error::SymlinkEscape { path: real });
                    }
                    return Ok(real);
                }
            }
            Err(T3Error::InvalidProjectScope(format!(
                "无法确定目标安全目录: {}",
                file.display()
            )))
        }
        Err(err) => Err(T3Error::Io(err)),
    }
}

/// Reads a regular config file safely (`O_NOFOLLOW`, rejecting symlinks and out-of-root paths)
/// together with its pre-commit stat fingerprint.
pub(crate) fn read_config_snapshot(file: &Path, roots: &[PathBuf]) -> T3Result<ConfigSnapshot> {
    let real = normalize_target_path(file, roots)?;
    let Some(parent) = real.parent() else {
        return Err(T3Error::InvalidProjectScope(
            "无效的配置文件路径".to_owned(),
        ));
    };
    let Some(leaf) = real.file_name() else {
        return Err(T3Error::InvalidProjectScope(
            "无效的配置文件路径".to_owned(),
        ));
    };
    let guard = match SafePathGuard::open_existing_dir_no_follow(parent) {
        Ok(g) => g,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(ConfigSnapshot {
                exists: false,
                real_path: real,
                fingerprint: None,
                text: None,
            });
        }
        Err(err) => return Err(err),
    };
    let opened = match guard.open_regular_nofollow(Path::new(leaf)) {
        Ok(f) => f,
        Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(ConfigSnapshot {
                exists: false,
                real_path: real,
                fingerprint: None,
                text: None,
            });
        }
        Err(err) => return Err(err),
    };
    let meta = opened.metadata()?;
    if !meta.is_file() || meta.len() > MAX_PROVIDER_CONFIG_BYTES {
        return Ok(ConfigSnapshot {
            exists: true,
            real_path: real,
            fingerprint: Some(fingerprint_of(&meta)),
            text: None,
        });
    }
    let fp = fingerprint_of(&meta);
    let mut bytes = Vec::new();
    let mut limited = opened.take(MAX_PROVIDER_CONFIG_BYTES.saturating_add(1));
    limited.read_to_end(&mut bytes)?;
    if (bytes.len() as u64) > MAX_PROVIDER_CONFIG_BYTES {
        return Ok(ConfigSnapshot {
            exists: true,
            real_path: real,
            fingerprint: Some(fp),
            text: None,
        });
    }
    let text = String::from_utf8(bytes).ok();
    Ok(ConfigSnapshot {
        exists: true,
        real_path: real,
        fingerprint: Some(fp),
        text,
    })
}

/// Writes `content` atomically to `file` inside `roots` with anti-symlink dirfd pinning
/// and pre-commit fingerprint verification.
pub(crate) fn write_text_atomic_safe(
    file: &Path,
    content: &str,
    roots: &[PathBuf],
    expected_fp: Option<FileFingerprint>,
    explicit_mode: Option<u32>,
) -> T3Result<()> {
    let real = normalize_target_path(file, roots)?;
    let Some(parent) = real.parent() else {
        return Err(T3Error::InvalidProjectScope(
            "无效的配置文件路径".to_owned(),
        ));
    };
    let Some(leaf) = real.file_name() else {
        return Err(T3Error::InvalidProjectScope(
            "无效的配置文件路径".to_owned(),
        ));
    };

    let guard = SafePathGuard::open_or_create_dir_no_follow(parent)?;
    let canonical_parent = fs::canonicalize(guard.anchor())?;
    if !is_inside_roots(&canonical_parent, roots, true) {
        return Err(T3Error::SymlinkEscape {
            path: canonical_parent,
        });
    }

    // Verify file fingerprint right before commit to prevent clobbering concurrent external edits.
    let current_meta = match fs::symlink_metadata(&real) {
        Ok(m) => {
            if m.file_type().is_symlink() || !m.file_type().is_file() {
                return Err(T3Error::SymlinkEscape { path: real });
            }
            Some(m)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(T3Error::Io(err)),
    };

    match (expected_fp, current_meta.as_ref()) {
        (Some(prev), Some(cur)) if fingerprint_of(cur) == prev => {}
        (None, None) => {}
        _ => {
            return Err(T3Error::Protocol(format!(
                "检测到外部并发修改，已中止写入: {}",
                file.display()
            )));
        }
    }

    let mode = explicit_mode
        .or_else(|| expected_fp.map(|fp| fp.mode))
        .unwrap_or(0o600);
    guard.write_atomic_private(Path::new(leaf), content.as_bytes(), mode)
}

/// Parses plain JSON or JSONC (comments + trailing commas) into a top-level JSON object.
pub(crate) fn parse_json_object(text: &str, jsonc: bool) -> Option<Map<String, Value>> {
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized = if jsonc {
        strip_jsonc(stripped)
    } else {
        stripped.to_owned()
    };
    match serde_json::from_str::<Value>(&normalized).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn copy_quoted_string(chars: &[char], idx: &mut usize, out: &mut String) {
    out.push('"');
    *idx += 1;
    let mut esc = false;
    while *idx < chars.len() {
        let c = chars[*idx];
        out.push(c);
        *idx += 1;
        if esc {
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            break;
        }
    }
}

fn strip_jsonc(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut cleaned = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '"' => copy_quoted_string(&chars, &mut i, &mut cleaned),
            '/' if chars.get(i + 1) == Some(&'/') => {
                i += 2;
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    if chars[i] == '\n' {
                        cleaned.push('\n');
                    }
                    i += 1;
                }
                i = (i + 2).min(chars.len());
            }
            ch => {
                cleaned.push(ch);
                i += 1;
            }
        }
    }

    let nc: Vec<char> = cleaned.chars().collect();
    let mut out = String::with_capacity(cleaned.len());
    let mut j = 0;
    while j < nc.len() {
        match nc[j] {
            '"' => copy_quoted_string(&nc, &mut j, &mut out),
            ',' => {
                let mut k = j + 1;
                while k < nc.len() && nc[k].is_whitespace() {
                    k += 1;
                }
                if !matches!(nc.get(k), Some('}' | ']')) {
                    out.push(',');
                }
                j += 1;
            }
            ch => {
                out.push(ch);
                j += 1;
            }
        }
    }
    out
}

pub(crate) fn to_pretty_json(obj: &Map<String, Value>) -> T3Result<String> {
    let mut text = serde_json::to_string_pretty(&Value::Object(obj.clone()))
        .map_err(|e| T3Error::Protocol(format!("serialize JSON failed: {e}")))?;
    text.push('\n');
    Ok(text)
}

/// Losslessly toggles `enabled` inside Codex `[<prefix>.<id>]` via `toml_edit`.
/// Preserves all comments, formatting, auth, model, and unrelated tables.
pub(crate) fn edit_codex_toml_table(
    text: &str,
    prefix: &str,
    id: &str,
    enabled: bool,
) -> Option<String> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().ok()?;
    let table = doc.get_mut(prefix)?.as_table_like_mut()?;
    let entry = table.get_mut(id)?.as_table_like_mut()?;
    entry.insert("enabled", toml_edit::value(enabled));
    Some(doc.to_string())
}

/// Expands `~` and normalizes a skill path to `<skill_dir>/SKILL.md`.
pub(crate) fn skill_md_location(raw: &str, home_dir: &Path) -> PathBuf {
    let expanded = if raw == "~" {
        home_dir.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home_dir.join(rest)
    } else {
        PathBuf::from(raw)
    };
    if expanded.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
        expanded
    } else {
        expanded.join("SKILL.md")
    }
}

pub(crate) fn skill_match_keys(raw: &str, home_dir: &Path) -> Vec<PathBuf> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let md = skill_md_location(raw.trim(), home_dir);
    let mut keys = Vec::new();
    if let Some(dir) = md.parent() {
        keys.push(dir.to_path_buf());
        if let Ok(canon) = fs::canonicalize(dir)
            && !keys.contains(&canon)
        {
            keys.push(canon);
        }
    }
    if let Ok(canon_md) = fs::canonicalize(&md)
        && let Some(dir) = canon_md.parent()
    {
        let p = dir.to_path_buf();
        if !keys.contains(&p) {
            keys.push(p);
        }
    }
    keys
}

/// Losslessly updates or appends a `[[skills.config]]` entry in Codex `config.toml`.
pub(crate) fn edit_codex_skill_config(
    text: &str,
    skill_path: &Path,
    enabled: bool,
    home_dir: &Path,
) -> Option<String> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().ok()?;
    let target_str = skill_path.to_string_lossy();
    let target_keys = skill_match_keys(&target_str, home_dir);

    let mut matched = false;
    if let Some(skills_tbl) = doc.get_mut("skills").and_then(|i| i.as_table_like_mut())
        && let Some(arr) = skills_tbl
            .get_mut("config")
            .and_then(|i| i.as_array_of_tables_mut())
    {
        for tbl in arr.iter_mut() {
            let matches_entry = tbl.get("path").and_then(|v| v.as_str()).is_some_and(|p| {
                skill_match_keys(p, home_dir)
                    .iter()
                    .any(|k| target_keys.contains(k))
            });
            if matches_entry {
                tbl.insert("enabled", toml_edit::value(enabled));
                matched = true;
            }
        }
    }

    if !matched {
        if doc.get("skills").is_none() {
            let mut skills_tbl = toml_edit::Table::new();
            skills_tbl.set_implicit(true);
            doc.insert("skills", toml_edit::Item::Table(skills_tbl));
        }
        let skills_tbl = doc.get_mut("skills")?.as_table_like_mut()?;
        if skills_tbl.get("config").is_none() {
            skills_tbl.insert(
                "config",
                toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()),
            );
        }
        let arr = skills_tbl.get_mut("config")?.as_array_of_tables_mut()?;
        let mut new_tbl = toml_edit::Table::new();
        let full_md = skill_md_location(&target_str, home_dir);
        new_tbl.insert(
            "path",
            toml_edit::value(full_md.to_string_lossy().into_owned()),
        );
        new_tbl.insert("enabled", toml_edit::value(enabled));
        arr.push(new_tbl);
    }

    Some(doc.to_string())
}

/// Edits standard `mcpServers.<id>` (`antigravity`, `muse`, `devin`) without touching other keys.
pub(crate) fn edit_standard_mcp(text: &str, id: &str, enabled: bool) -> Option<String> {
    let mut obj = parse_json_object(text, false)?;
    let servers = obj.get_mut("mcpServers")?.as_object_mut()?;
    let cfg = servers.get_mut(id)?.as_object_mut()?;
    if enabled {
        cfg.remove("disabled");
        if cfg.get("enabled").and_then(Value::as_bool) == Some(false) {
            cfg.insert("enabled".to_owned(), Value::Bool(true));
        }
        clear_disabled_mcpjson(&mut obj, id);
    } else {
        cfg.insert("disabled".to_owned(), Value::Bool(true));
    }
    to_pretty_json(&obj).ok()
}

/// Edits OpenCode `mcp.<id>.enabled` without touching auth/model/provider settings.
pub(crate) fn edit_opencode_mcp(
    text: &str,
    id: &str,
    enabled: bool,
    is_jsonc: bool,
) -> Option<String> {
    let mut obj = parse_json_object(text, is_jsonc)?;
    let servers = obj.get_mut("mcp")?.as_object_mut()?;
    let cfg = servers.get_mut(id)?.as_object_mut()?;
    cfg.insert("enabled".to_owned(), Value::Bool(enabled));
    if enabled {
        cfg.remove("disabled");
    }
    to_pretty_json(&obj).ok()
}

/// Edits Claude `enabledPlugins.<id>` or Muse `plugins.<id>.enabled`.
pub(crate) fn edit_json_plugin(
    text: &str,
    provider: &str,
    id: &str,
    enabled: bool,
) -> Option<String> {
    let mut obj = parse_json_object(text, false)?;
    match provider {
        "claude" => {
            let plugins = obj.get_mut("enabledPlugins")?.as_object_mut()?;
            if !plugins.contains_key(id) {
                return None;
            }
            plugins.insert(id.to_owned(), Value::Bool(enabled));
            to_pretty_json(&obj).ok()
        }
        "muse" => {
            let plugins = obj.get_mut("plugins")?.as_object_mut()?;
            let entry = plugins.get_mut(id)?.as_object_mut()?;
            entry.insert("enabled".to_owned(), Value::Bool(enabled));
            to_pretty_json(&obj).ok()
        }
        _ => None,
    }
}

pub(crate) fn clear_disabled_mcpjson(obj: &mut Map<String, Value>, id: &str) {
    if let Some(Value::Array(arr)) = obj.get_mut("disabledMcpjsonServers") {
        arr.retain(|v| v.as_str() != Some(id));
    }
}

pub(crate) fn clean_claude_server_cfg(cfg: &Value) -> Value {
    let mut cloned = cfg.clone();
    if let Some(map) = cloned.as_object_mut() {
        map.remove("disabled");
        if map.get("enabled").and_then(Value::as_bool) == Some(false) {
            map.remove("enabled");
        }
    }
    cloned
}

/// Toggles a Claude MCP server by stashing disabled configs in `stash_path` (`0600`)
/// and removing/restoring from `mcpServers`, preserving all unrelated config keys.
pub(crate) fn toggle_claude_mcp(
    files: &[PathBuf],
    stash_path: &Path,
    id: &str,
    enabled: bool,
    requested_source: Option<&Path>,
    roots: &[PathBuf],
    stash_roots: &[PathBuf],
) -> T3Result<Vec<String>> {
    let stash_snap = read_config_snapshot(stash_path, stash_roots)?;
    let mut stash: Map<String, Value> = match (&stash_snap.exists, &stash_snap.text) {
        (false, _) => Map::new(),
        (true, Some(txt)) => parse_json_object(txt, false)
            .ok_or_else(|| T3Error::Protocol("暂存文件 JSON 损坏，已中止写入".to_owned()))?,
        (true, None) => {
            return Err(T3Error::Protocol("暂存文件不可读，已中止写入".to_owned()));
        }
    };

    let mut targets: Vec<PathBuf> = files.to_vec();
    if enabled {
        for (file_key, servers) in &stash {
            if servers
                .get(id)
                .and_then(|e| e.get("provider"))
                .and_then(Value::as_str)
                == Some("claude")
            {
                let p = PathBuf::from(file_key);
                if !targets.iter().any(|existing| existing == &p) {
                    targets.push(p);
                }
            }
        }
    }

    if let Some(req) = requested_source {
        let req_real = fs::canonicalize(req).unwrap_or_else(|_| req.to_path_buf());
        let ok = targets
            .iter()
            .any(|f| f == req || fs::canonicalize(f).ok().as_ref() == Some(&req_real));
        if !ok {
            return Err(T3Error::InvalidProjectScope(
                "未找到 Claude Code MCP 配置文件".to_owned(),
            ));
        }
    }

    let mut synced = Vec::new();
    let mut stash_dirty = false;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let now_str = format_iso_utc(now_ms);

    for file in targets {
        let snap = read_config_snapshot(&file, roots)?;
        let real_key = snap.real_path.to_string_lossy().into_owned();
        let stashed_cfg = stash
            .get(&real_key)
            .and_then(|m| m.get(id))
            .filter(|e| e.get("provider").and_then(Value::as_str) == Some("claude"))
            .and_then(|e| e.get("config"))
            .cloned();

        let mut obj = if snap.exists {
            let Some(ref txt) = snap.text else {
                continue;
            };
            let Some(parsed) = parse_json_object(txt, false) else {
                return Err(T3Error::Protocol(format!(
                    "配置文件损坏或不可读: {}",
                    file.display()
                )));
            };
            parsed
        } else if enabled && stashed_cfg.is_some() {
            Map::new()
        } else {
            continue;
        };

        let existing_cfg = obj
            .get("mcpServers")
            .and_then(Value::as_object)
            .and_then(|m| m.get(id))
            .filter(|v| v.is_object())
            .cloned();

        if existing_cfg.is_none() && !(enabled && stashed_cfg.is_some()) {
            continue;
        }

        if enabled {
            let chosen = existing_cfg.or(stashed_cfg).unwrap_or_else(|| json!({}));
            let servers = obj
                .entry("mcpServers".to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(servers_map) = servers.as_object_mut() else {
                return Err(T3Error::Protocol("mcpServers 字段不是对象".to_owned()));
            };
            servers_map.insert(id.to_owned(), clean_claude_server_cfg(&chosen));
            clear_disabled_mcpjson(&mut obj, id);
            if let Some(Value::Object(file_map)) = stash.get_mut(&real_key) {
                if file_map.remove(id).is_some() {
                    stash_dirty = true;
                }
                if file_map.is_empty() {
                    stash.remove(&real_key);
                }
            }
        } else if let Some(cfg) = existing_cfg {
            let file_entry = stash
                .entry(real_key.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(file_map) = file_entry.as_object_mut() {
                file_map.insert(
                    id.to_owned(),
                    json!({
                        "provider": "claude",
                        "config": clean_claude_server_cfg(&cfg),
                        "disabledAt": now_str,
                    }),
                );
                stash_dirty = true;
            }
            if let Some(servers_map) = obj.get_mut("mcpServers").and_then(Value::as_object_mut) {
                servers_map.remove(id);
            }
        }

        if stash_dirty && !enabled {
            let stash_text = to_pretty_json(&stash)?;
            write_text_atomic_safe(
                stash_path,
                &stash_text,
                stash_roots,
                stash_snap.fingerprint,
                Some(0o600),
            )?;
            stash_dirty = false;
        }

        let updated_text = to_pretty_json(&obj)?;
        write_text_atomic_safe(&file, &updated_text, roots, snap.fingerprint, None)?;
        synced.push(file.to_string_lossy().into_owned());
    }

    if stash_dirty {
        let latest_stash_snap = read_config_snapshot(stash_path, stash_roots)?;
        let stash_text = to_pretty_json(&stash)?;
        write_text_atomic_safe(
            stash_path,
            &stash_text,
            stash_roots,
            latest_stash_snap.fingerprint,
            Some(0o600),
        )?;
    }

    if synced.is_empty() {
        return Err(T3Error::InvalidProjectScope(format!(
            "未找到 MCP 条目: {id}"
        )));
    }
    Ok(synced)
}

/// Safely moves a skill folder between `<dir>/<id>` and `<dir>/.disabled-skills/<id>`
/// after verifying all roots and rejecting symlinked `.disabled-skills` or out-of-root escapes.
pub(crate) fn move_skill_entry(
    dir: &Path,
    id: &str,
    enabled: bool,
    roots: &[PathBuf],
) -> T3Result<bool> {
    let dir_meta = fs::symlink_metadata(dir)?;
    if !dir_meta.file_type().is_dir() && !dir_meta.file_type().is_symlink() {
        return Err(T3Error::InvalidProjectScope(format!(
            "拒绝操作无效的技能目录: {}",
            dir.display()
        )));
    }
    let safe_dir = fs::canonicalize(dir)?;
    if !safe_dir.is_dir() || !is_inside_roots(&safe_dir, roots, false) {
        return Err(T3Error::SymlinkEscape { path: safe_dir });
    }

    let dis_dir = safe_dir.join(DISABLED_SKILLS_DIRNAME);
    let dis_exists = match fs::symlink_metadata(&dis_dir) {
        Ok(m) => {
            if m.file_type().is_symlink() || !m.file_type().is_dir() {
                return Err(T3Error::SymlinkEscape { path: dis_dir });
            }
            true
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(err) => return Err(T3Error::Io(err)),
    };

    let active_path = safe_dir.join(id);
    let inactive_path = dis_dir.join(id);

    let (src, dest) = if enabled {
        if !dis_exists
            || fs::symlink_metadata(&inactive_path).is_err()
            || fs::symlink_metadata(&active_path).is_ok()
        {
            return Ok(false);
        }
        (inactive_path, active_path)
    } else {
        if fs::symlink_metadata(&active_path).is_err()
            || (dis_exists && fs::symlink_metadata(&inactive_path).is_ok())
        {
            return Ok(false);
        }
        if !dis_exists {
            fs::create_dir(&dis_dir)?;
            #[cfg(unix)]
            {
                let _ = fs::set_permissions(&dis_dir, fs::Permissions::from_mode(0o700));
            }
            let check = fs::symlink_metadata(&dis_dir)?;
            if check.file_type().is_symlink() || !check.file_type().is_dir() {
                return Err(T3Error::SymlinkEscape { path: dis_dir });
            }
        }
        (active_path, inactive_path)
    };

    let src_meta = fs::symlink_metadata(&src)?;
    if !src_meta.file_type().is_dir() && !src_meta.file_type().is_symlink() {
        return Err(T3Error::InvalidProjectScope(format!(
            "目标技能条目不是目录或符号链接: {}",
            src.display()
        )));
    }
    let real_src = fs::canonicalize(&src)?;
    if !real_src.is_dir() || !is_inside_roots(&real_src, roots, false) {
        return Err(T3Error::SymlinkEscape { path: real_src });
    }
    if fs::symlink_metadata(&dest).is_ok() {
        return Ok(false);
    }

    fs::rename(&src, &dest)?;
    Ok(true)
}
