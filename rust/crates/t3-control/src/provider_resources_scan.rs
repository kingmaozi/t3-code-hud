//! Read-only discovery, TOML/JSON/Skill frontmatter parsing, merging, and secret
//! redaction helpers for [`crate::provider_resources`].

use crate::provider_resources_edit::{DISABLED_SKILLS_DIRNAME, is_inside_roots, skill_match_keys};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Supported providers in deterministic display order.
pub(crate) const PROVIDERS: [(&str, &str); 6] = [
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
    ("claude", "Claude Code"),
    ("muse", "Muse"),
    ("opencode", "OpenCode"),
    ("devin", "Devin"),
];

/// Resource row returned inside each provider's `mcp`, `skills`, or `plugins` array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderResourceItem {
    /// Resource identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Redacted summary or frontmatter description.
    pub description: String,
    /// Whether the resource is currently enabled.
    pub enabled: bool,
    /// Owning provider ID (`codex`, `antigravity`, `claude`, `muse`, `opencode`, `devin`).
    pub provider: String,
    /// Resource kind (`mcp`, `skills`, `plugins`).
    pub kind: String,
    /// Primary config file path (for `mcp` / `plugins`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_file: Option<String>,
    /// All config files declaring this item (for `mcp` / `plugins`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_files: Vec<String>,
    /// Primary directory path (for `skills`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<String>,
    /// All skill directories containing this skill.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_dirs: Vec<String>,
    /// `true` when the item cannot be toggled by T3 Hub.
    #[serde(default, skip_serializing_if = "is_false")]
    pub readonly: bool,
}

const fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Default)]
pub(crate) struct ProviderLayout {
    pub mcp: Vec<PathBuf>,
    pub skills: Vec<PathBuf>,
    pub readonly_skills: Vec<PathBuf>,
    pub plugins: Vec<PathBuf>,
}

pub(crate) struct ParsedCodexToml {
    pub mcp: Vec<ProviderResourceItem>,
    pub plugins: Vec<ProviderResourceItem>,
    pub skill_flags: HashMap<PathBuf, bool>,
}

pub(crate) fn provider_label(id: &str) -> Option<&'static str> {
    PROVIDERS
        .iter()
        .find_map(|(k, lbl)| (*k == id).then_some(*lbl))
}

pub(crate) fn list_child_dirs(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if let Ok(ft) = entry.file_type()
            && (ft.is_dir() || ft.is_symlink())
        {
            names.push(name);
        }
    }
    names.sort();
    names
}

pub(crate) fn filter_safe_files(candidates: Vec<PathBuf>, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen_real = HashSet::new();
    let mut out = Vec::new();
    for path in candidates {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Ok(real) = fs::canonicalize(&path) else {
            continue;
        };
        if is_inside_roots(&real, roots, false) && seen_real.insert(real) {
            out.push(path);
        }
    }
    out
}

pub(crate) fn filter_safe_dirs(candidates: Vec<PathBuf>, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for path in candidates {
        if !seen.insert(path.clone()) {
            continue;
        }
        let Ok(real) = fs::canonicalize(&path) else {
            continue;
        };
        if real.is_dir() && is_inside_roots(&real, roots, false) {
            out.push(path);
        }
    }
    out
}

pub(crate) fn discover_all_layouts(
    home: &Path,
    config_dir: &Path,
    data_dir: &Path,
    t3_userdata_dir: &Path,
    roots: &[PathBuf],
) -> HashMap<&'static str, ProviderLayout> {
    let instances = |driver: &str| -> Vec<PathBuf> {
        let base = t3_userdata_dir.join("providers").join(driver);
        list_child_dirs(&base)
            .into_iter()
            .map(|name| base.join(name))
            .collect()
    };
    let codex_inst = instances("codex");
    let agy_inst = instances("antigravity");
    let claude_inst = instances("claudeAgent");
    let muse_inst = instances("muse");
    let shared_skills = home.join(".agents").join("skills");
    let mut map = HashMap::new();

    let mut codex_mcp = vec![home.join(".codex").join("config.toml")];
    codex_mcp.extend(codex_inst.iter().map(|d| d.join("config.toml")));
    let mut codex_skills = vec![home.join(".codex").join("skills"), shared_skills.clone()];
    codex_skills.extend(codex_inst.iter().map(|d| d.join("skills")));
    let codex_files = filter_safe_files(codex_mcp, roots);
    map.insert(
        "codex",
        ProviderLayout {
            plugins: codex_files.clone(),
            mcp: codex_files,
            skills: filter_safe_dirs(codex_skills, roots),
            readonly_skills: Vec::new(),
        },
    );

    let mut agy_mcp: Vec<PathBuf> = agy_inst
        .iter()
        .map(|d| d.join("config").join("mcp_config.json"))
        .collect();
    agy_mcp.push(
        home.join(".gemini")
            .join("antigravity")
            .join("mcp_config.json"),
    );
    let mut agy_skills: Vec<PathBuf> = agy_inst
        .iter()
        .map(|d| d.join("config").join("skills"))
        .collect();
    agy_skills.push(home.join(".gemini").join("antigravity").join("skills"));
    map.insert(
        "antigravity",
        ProviderLayout {
            mcp: filter_safe_files(agy_mcp, roots),
            skills: filter_safe_dirs(agy_skills, roots),
            readonly_skills: Vec::new(),
            plugins: Vec::new(),
        },
    );

    let mut claude_mcp = vec![
        home.join(".claude").join("mcp.json"),
        home.join(".claude.json"),
        home.join(".claude").join("settings.json"),
    ];
    for d in &claude_inst {
        claude_mcp.push(d.join("mcp.json"));
        claude_mcp.push(d.join(".claude.json"));
        claude_mcp.push(d.join("settings.json"));
    }
    let mut claude_skills = vec![home.join(".claude").join("skills")];
    claude_skills.extend(claude_inst.iter().map(|d| d.join("skills")));
    let mut claude_plugins = vec![home.join(".claude").join("settings.json")];
    claude_plugins.extend(claude_inst.iter().map(|d| d.join("settings.json")));
    map.insert(
        "claude",
        ProviderLayout {
            mcp: filter_safe_files(claude_mcp, roots),
            skills: filter_safe_dirs(claude_skills, roots),
            readonly_skills: Vec::new(),
            plugins: filter_safe_files(claude_plugins, roots),
        },
    );

    let mut muse_mcp = vec![
        config_dir.join("muse").join("settings.json"),
        config_dir.join("muse").join("mcp.json"),
        home.join(".muse").join("mcp.json"),
        home.join(".muse").join("settings.json"),
    ];
    for d in &muse_inst {
        muse_mcp.push(d.join("settings.json"));
        muse_mcp.push(d.join("mcp.json"));
    }
    let mut muse_skills = vec![
        config_dir.join("muse").join("skills"),
        shared_skills.clone(),
        home.join(".muse").join("skills"),
    ];
    muse_skills.extend(muse_inst.iter().map(|d| d.join("skills")));
    let mut muse_plugins = vec![
        data_dir.join("muse").join("plugins").join("installed.json"),
        home.join(".muse").join("plugins").join("installed.json"),
    ];
    muse_plugins.extend(
        muse_inst
            .iter()
            .map(|d| d.join("plugins").join("installed.json")),
    );
    map.insert(
        "muse",
        ProviderLayout {
            mcp: filter_safe_files(muse_mcp, roots),
            skills: filter_safe_dirs(muse_skills, roots),
            readonly_skills: Vec::new(),
            plugins: filter_safe_files(muse_plugins, roots),
        },
    );

    let oc_mcp = filter_safe_files(
        vec![
            config_dir.join("opencode").join("opencode.json"),
            config_dir.join("opencode").join("opencode.jsonc"),
            home.join(".opencode").join("opencode.json"),
            home.join(".opencode").join("opencode.jsonc"),
        ],
        roots,
    );
    map.insert(
        "opencode",
        ProviderLayout {
            plugins: oc_mcp.clone(),
            mcp: oc_mcp,
            skills: filter_safe_dirs(
                vec![
                    config_dir.join("opencode").join("skills"),
                    home.join(".opencode").join("skills"),
                ],
                roots,
            ),
            readonly_skills: Vec::new(),
        },
    );

    let devin_cache = data_dir
        .join("devin")
        .join("cli")
        .join("plugins")
        .join("cache");
    let mut devin_readonly = Vec::new();
    for pkg_name in list_child_dirs(&devin_cache) {
        let pkg_dir = devin_cache.join(pkg_name);
        for ver_name in list_child_dirs(&pkg_dir) {
            devin_readonly.push(pkg_dir.join(ver_name).join("skills"));
        }
    }
    map.insert(
        "devin",
        ProviderLayout {
            mcp: filter_safe_files(
                vec![
                    config_dir.join("devin").join("mcp_config.json"),
                    home.join(".devin").join("mcp_config.json"),
                ],
                roots,
            ),
            skills: filter_safe_dirs(
                vec![
                    config_dir.join("devin").join("skills"),
                    home.join(".devin").join("skills"),
                    data_dir.join("devin").join("skills"),
                    shared_skills,
                ],
                roots,
            ),
            readonly_skills: filter_safe_dirs(devin_readonly, roots),
            plugins: filter_safe_files(
                vec![
                    data_dir
                        .join("devin")
                        .join("cli")
                        .join("plugins")
                        .join("lock.json"),
                ],
                roots,
            ),
        },
    );
    map
}

pub(crate) fn scan_skills_dir(dir: &Path) -> Vec<(String, String, String, bool)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let disabled_dir = dir.join(DISABLED_SKILLS_DIRNAME);

    for (root, active) in [(dir, true), (disabled_dir.as_path(), false)] {
        if !active {
            let Ok(meta) = fs::symlink_metadata(root) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                continue;
            }
        }
        for id in list_child_dirs(root) {
            if !seen.insert(id.clone()) {
                continue;
            }
            let (fm_name, fm_desc) = read_skill_frontmatter(&root.join(&id).join("SKILL.md"));
            let name = if fm_name.is_empty() {
                id.clone()
            } else {
                fm_name
            };
            out.push((id, name, fm_desc, active));
        }
    }
    out
}

fn read_skill_frontmatter(md_path: &Path) -> (String, String) {
    let Ok(file) = fs::File::open(md_path) else {
        return (String::new(), String::new());
    };
    let mut buf = Vec::new();
    if file.take(4096).read_to_end(&mut buf).is_err() {
        return (String::new(), String::new());
    }
    let text = String::from_utf8_lossy(&buf);
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (String::new(), String::new());
    };
    let end = rest
        .find("\n---")
        .or_else(|| rest.find("\r\n---"))
        .unwrap_or(0);
    if end == 0 {
        return (String::new(), String::new());
    }
    let mut name = String::new();
    let mut desc = String::new();
    for line in rest[..end].lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("name:") {
            name = unquote_yaml(val);
        } else if let Some(val) = trimmed.strip_prefix("description:") {
            desc = unquote_yaml(val).chars().take(140).collect();
        }
    }
    (name, desc)
}

fn unquote_yaml(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_owned()
    } else {
        t.to_owned()
    }
}

pub(crate) fn parse_codex_toml_resources(text: &str, home_dir: &Path) -> ParsedCodexToml {
    let mut out = ParsedCodexToml {
        mcp: Vec::new(),
        plugins: Vec::new(),
        skill_flags: HashMap::new(),
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return out;
    };
    if let Some(tbl) = doc.get("mcp_servers").and_then(|i| i.as_table_like()) {
        for (key, item) in tbl.iter() {
            let Some(sub) = item.as_table_like() else {
                continue;
            };
            let enabled = sub.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let raw_desc = sub
                .get("url")
                .or_else(|| sub.get("command"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            out.mcp.push(new_file_row(
                "codex",
                "mcp",
                key,
                key,
                &redact_summary(raw_desc),
                enabled,
                false,
            ));
        }
    }
    if let Some(tbl) = doc.get("plugins").and_then(|i| i.as_table_like()) {
        for (key, item) in tbl.iter() {
            let Some(sub) = item.as_table_like() else {
                continue;
            };
            let enabled = sub.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
            let (name, desc) = split_catalog_id(key);
            out.plugins.push(new_file_row(
                "codex", "plugins", key, &name, &desc, enabled, false,
            ));
        }
    }
    if let Some(skills_tbl) = doc.get("skills").and_then(|i| i.as_table_like())
        && let Some(arr) = skills_tbl
            .get("config")
            .and_then(|i| i.as_array_of_tables())
    {
        for tbl in arr.iter() {
            if let Some(path_str) = tbl.get("path").and_then(|v| v.as_str()) {
                let enabled = tbl.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
                for key in skill_match_keys(path_str, home_dir) {
                    out.skill_flags.insert(key, enabled);
                }
            }
        }
    }
    out
}

pub(crate) fn extract_json_mcp_rows(
    provider: &str,
    obj: &Map<String, Value>,
) -> Vec<ProviderResourceItem> {
    let is_opencode = provider == "opencode";
    let key = if is_opencode { "mcp" } else { "mcpServers" };
    let Some(servers) = obj.get(key).and_then(Value::as_object) else {
        return Vec::new();
    };
    let disabled_set: HashSet<&str> = if is_opencode {
        HashSet::new()
    } else {
        obj.get("disabledMcpjsonServers")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for (id, cfg) in servers {
        if !cfg.is_object() {
            continue;
        }
        let disabled_flag = cfg.get("disabled").and_then(Value::as_bool) == Some(true);
        let enabled_flag = cfg.get("enabled").and_then(Value::as_bool) != Some(false);
        let enabled = !disabled_flag && enabled_flag && !disabled_set.contains(id.as_str());
        out.push(new_file_row(
            provider,
            "mcp",
            id,
            id,
            &summarize_mcp(cfg),
            enabled,
            false,
        ));
    }
    out
}

pub(crate) fn extract_json_plugin_rows(
    provider: &str,
    obj: &Map<String, Value>,
) -> Vec<ProviderResourceItem> {
    let mut out = Vec::new();
    match provider {
        "claude" => {
            if let Some(map) = obj.get("enabledPlugins").and_then(Value::as_object) {
                for (id, val) in map {
                    let (name, desc) = split_catalog_id(id);
                    out.push(new_file_row(
                        "claude",
                        "plugins",
                        id,
                        &name,
                        &desc,
                        val.as_bool() != Some(false),
                        false,
                    ));
                }
            }
        }
        "muse" => {
            if let Some(map) = obj.get("plugins").and_then(Value::as_object) {
                for (id, item) in map {
                    if !item.is_object() {
                        continue;
                    }
                    let name = item
                        .get("display_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(id);
                    let desc = item
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.chars().take(140).collect::<String>())
                        .unwrap_or_else(|| {
                            item.get("version")
                                .and_then(Value::as_str)
                                .map(|v| format!("v{v}"))
                                .unwrap_or_default()
                        });
                    let enabled = item.get("enabled").and_then(Value::as_bool) != Some(false);
                    out.push(new_file_row(
                        "muse", "plugins", id, name, &desc, enabled, false,
                    ));
                }
            }
        }
        "opencode" => {
            let arr = obj
                .get("plugin")
                .and_then(Value::as_array)
                .or_else(|| obj.get("plugins").and_then(Value::as_array));
            if let Some(items) = arr {
                for val in items {
                    if let Some(id) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        let (name, desc) = split_catalog_id(id);
                        out.push(new_file_row(
                            "opencode",
                            "plugins",
                            id,
                            &name,
                            &redact_summary(&desc),
                            true,
                            true,
                        ));
                    }
                }
            }
        }
        "devin" => {
            if let Some(resolved) = obj.get("resolved").and_then(Value::as_array) {
                for item in resolved {
                    let Some(name) = item
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let mut parts = Vec::new();
                    if let Some(src) = item
                        .get("spec")
                        .and_then(|s| s.get("source"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        parts.push(src.to_owned());
                    }
                    if let Some(ver) = item
                        .get("version_dir")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        parts.push(format!("v{ver}"));
                    }
                    out.push(new_file_row(
                        "devin",
                        "plugins",
                        name,
                        name,
                        &parts.join(" · "),
                        true,
                        true,
                    ));
                }
            }
        }
        _ => {}
    }
    out
}

pub(crate) fn new_file_row(
    provider: &str,
    kind: &str,
    id: &str,
    name: &str,
    desc: &str,
    enabled: bool,
    readonly: bool,
) -> ProviderResourceItem {
    ProviderResourceItem {
        id: id.to_owned(),
        name: name.to_owned(),
        description: desc.to_owned(),
        enabled,
        provider: provider.to_owned(),
        kind: kind.to_owned(),
        source_file: None,
        source_files: Vec::new(),
        source_dir: None,
        source_dirs: Vec::new(),
        readonly,
    }
}

fn split_catalog_id(id: &str) -> (String, String) {
    match id.split_once('@') {
        Some((name, rest)) if !name.is_empty() => (name.to_owned(), rest.to_owned()),
        _ => (id.to_owned(), String::new()),
    }
}

pub(crate) fn merge_file_rows(rows: Vec<ProviderResourceItem>) -> Vec<ProviderResourceItem> {
    let mut merged: BTreeMap<String, ProviderResourceItem> = BTreeMap::new();
    for mut item in rows {
        let sf = item.source_file.clone().unwrap_or_default();
        if let Some(prev) = merged.get_mut(&item.id) {
            if !sf.is_empty() && !prev.source_files.contains(&sf) {
                prev.source_files.push(sf.clone());
            }
            if item.enabled && !prev.enabled {
                prev.enabled = true;
                if !sf.is_empty() {
                    prev.source_file = Some(sf);
                }
                if !item.description.is_empty() {
                    prev.description = item.description;
                }
            } else if prev.description.is_empty() && !item.description.is_empty() {
                prev.description = item.description;
            }
            if prev.readonly && !item.readonly {
                prev.readonly = false;
            }
        } else {
            if !sf.is_empty() {
                item.source_files = vec![sf];
            }
            merged.insert(item.id.clone(), item);
        }
    }
    let mut list: Vec<ProviderResourceItem> = merged.into_values().collect();
    sort_resources(&mut list);
    list
}

pub(crate) fn sort_resources(list: &mut [ProviderResourceItem]) {
    list.sort_by(|a, b| b.enabled.cmp(&a.enabled).then_with(|| a.name.cmp(&b.name)));
}

pub(crate) fn summarize_mcp(cfg: &Value) -> String {
    let Some(obj) = cfg.as_object() else {
        return String::new();
    };
    if let Some(url) = obj.get("url").and_then(Value::as_str) {
        return redact_summary(url);
    }
    let mut parts = Vec::new();
    match obj.get("command") {
        Some(Value::String(cmd)) if !cmd.is_empty() => {
            parts.push(cmd.clone());
            if let Some(args) = obj.get("args").and_then(Value::as_array) {
                for a in args.iter().take(2).filter_map(Value::as_str) {
                    if !a.is_empty() {
                        parts.push(a.to_owned());
                    }
                }
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr.iter().take(3).filter_map(Value::as_str) {
                if !item.is_empty() {
                    parts.push(item.to_owned());
                }
            }
        }
        _ => {}
    }
    redact_summary(&parts.join(" "))
}

pub(crate) fn redact_summary(raw: &str) -> String {
    let mut s = raw.to_owned();
    if let Some(scheme_pos) = s.find("//") {
        let after = &s[scheme_pos + 2..];
        if let Some(at_pos) = after.find('@') {
            let creds = &after[..at_pos];
            if creds.contains(':') && !creds.contains('/') {
                let mut rebuilt = String::with_capacity(s.len());
                rebuilt.push_str(&s[..scheme_pos + 2]);
                rebuilt.push_str("***:***");
                rebuilt.push_str(&after[at_pos..]);
                s = rebuilt;
            }
        }
    }
    let redacted_tokens: Vec<String> = s
        .split_whitespace()
        .scan(false, |redact_next, tok| {
            if *redact_next {
                *redact_next = false;
                return Some("***".to_owned());
            }
            let lower = tok.to_ascii_lowercase();
            for prefix in [
                "--api-key=",
                "--api_key=",
                "--token=",
                "--secret=",
                "--password=",
                "-token=",
            ] {
                if lower.starts_with(prefix) {
                    return Some(format!("{}***", &tok[..prefix.len()]));
                }
            }
            if matches!(
                lower.as_str(),
                "--api-key" | "--api_key" | "--token" | "--secret" | "--password"
            ) {
                *redact_next = true;
                return Some(tok.to_owned());
            }
            if tok.len() >= 14
                && (tok.starts_with("sk-")
                    || tok.starts_with("ghp_")
                    || tok.starts_with("gho_")
                    || tok.starts_with("ctx7sk"))
            {
                return Some("***".to_owned());
            }
            Some(tok.to_owned())
        })
        .collect();
    redacted_tokens.join(" ").chars().take(90).collect()
}
