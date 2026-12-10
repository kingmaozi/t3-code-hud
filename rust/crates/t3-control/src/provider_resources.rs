//! Local provider MCP / Skills / Plugins discovery and safe toggle manager
//! (`providerResources:list` & `providerResources:toggle`).
//!
//! Aligned with `src/hub-provider-resources.cjs` and `src/hub-drawer-ui.js`:
//! - Discovers MCP, Skills, and Plugins across Codex, Antigravity, Claude Code,
//!   Muse, OpenCode, and Devin (plus `.t3/userdata/providers/*` instances).
//! - Redacts credentials/secrets in summaries.
//! - Uses anti-symlink dirfd-anchored atomic writes and lossless TOML/JSON
//!   updates without modifying unmanaged auth, model, or routing settings.

use crate::provider_resources_edit::{
    DISABLED_SKILLS_DIRNAME, edit_codex_skill_config, edit_codex_toml_table, edit_json_plugin,
    edit_opencode_mcp, edit_standard_mcp, move_skill_entry, parse_json_object,
    read_config_snapshot, skill_match_keys, toggle_claude_mcp, write_text_atomic_safe,
};
pub use crate::provider_resources_scan::ProviderResourceItem;
use crate::provider_resources_scan::{
    PROVIDERS, ProviderLayout, discover_all_layouts, extract_json_mcp_rows,
    extract_json_plugin_rows, merge_file_rows, new_file_row, parse_codex_toml_resources,
    provider_label, scan_skills_dir, sort_resources, summarize_mcp,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use t3_core::{T3Error, T3Result};

/// Configuration anchoring [`ProviderResourcesManager`] strictly within user-owned directories.
#[derive(Debug, Clone)]
pub struct ProviderResourcesConfig {
    /// User home directory (`$HOME`).
    pub home_dir: PathBuf,
    /// T3 Hub data directory (`~/.t3/hub`) used for Claude disabled-MCP stash.
    pub hub_dir: PathBuf,
    /// T3 Code userdata directory (`~/.t3/userdata` or `T3CODE_HOME`).
    pub t3_userdata_dir: PathBuf,
    /// Optional XDG config home override (`~/.config`).
    pub xdg_config_home: Option<PathBuf>,
    /// Optional XDG data home override (`~/.local/share`).
    pub xdg_data_home: Option<PathBuf>,
}

impl ProviderResourcesConfig {
    /// Creates a config rooted at `home_dir` with standard XDG and T3 defaults.
    #[must_use]
    pub fn new(
        home_dir: impl AsRef<Path>,
        hub_dir: Option<PathBuf>,
        t3_userdata_dir: Option<PathBuf>,
    ) -> Self {
        let home = home_dir.as_ref().to_path_buf();
        let hub = hub_dir.unwrap_or_else(|| home.join(".t3").join("hub"));
        let userdata = t3_userdata_dir.unwrap_or_else(|| home.join(".t3").join("userdata"));
        Self {
            home_dir: home,
            hub_dir: hub,
            t3_userdata_dir: userdata,
            xdg_config_home: None,
            xdg_data_home: None,
        }
    }
}

/// Manager implementing `providerResources:list` and `providerResources:toggle`.
#[derive(Debug, Clone)]
pub struct ProviderResourcesManager {
    home: PathBuf,
    config_dir: PathBuf,
    data_dir: PathBuf,
    t3_userdata_dir: PathBuf,
    stash_path: PathBuf,
    roots: Vec<PathBuf>,
    stash_roots: Vec<PathBuf>,
}

impl ProviderResourcesManager {
    /// Creates a new [`ProviderResourcesManager`] with verified root boundaries.
    #[must_use]
    pub fn new(cfg: ProviderResourcesConfig) -> Self {
        let home = fs::canonicalize(&cfg.home_dir).unwrap_or(cfg.home_dir);
        let config_dir = cfg
            .xdg_config_home
            .map(|p| fs::canonicalize(&p).unwrap_or(p))
            .unwrap_or_else(|| home.join(".config"));
        let data_dir = cfg
            .xdg_data_home
            .map(|p| fs::canonicalize(&p).unwrap_or(p))
            .unwrap_or_else(|| home.join(".local").join("share"));
        let t3_userdata_dir = fs::canonicalize(&cfg.t3_userdata_dir).unwrap_or(cfg.t3_userdata_dir);
        let hub_dir = fs::canonicalize(&cfg.hub_dir).unwrap_or(cfg.hub_dir);
        let stash_path = hub_dir.join("disabled-cli-mcps.json");

        let mut roots = vec![home.clone()];
        for extra in [&config_dir, &data_dir, &t3_userdata_dir] {
            if !roots.contains(extra) {
                roots.push(extra.clone());
            }
        }
        let mut stash_roots = roots.clone();
        if !stash_roots.contains(&hub_dir) {
            stash_roots.push(hub_dir);
        }

        Self {
            home,
            config_dir,
            data_dir,
            t3_userdata_dir,
            stash_path,
            roots,
            stash_roots,
        }
    }

    /// Scans all supported local providers and returns `{ ok: true, providers: [...] }`.
    #[must_use]
    pub fn list_provider_resources(&self) -> Value {
        let layouts = discover_all_layouts(
            &self.home,
            &self.config_dir,
            &self.data_dir,
            &self.t3_userdata_dir,
            &self.roots,
        );
        let mut out_providers = Vec::with_capacity(PROVIDERS.len());

        for (id, label) in PROVIDERS {
            let layout = layouts.get(id);
            let mut mcp_rows = Vec::new();
            let mut plugin_rows = Vec::new();
            let mut codex_skill_indexes: Vec<HashMap<PathBuf, bool>> = Vec::new();

            if let Some(lay) = layout {
                if id == "codex" {
                    for file in &lay.mcp {
                        if let Some(text) = self.read_safe_text(file) {
                            let parsed = parse_codex_toml_resources(&text, &self.home);
                            for mut item in parsed.mcp {
                                item.source_file = Some(file.to_string_lossy().into_owned());
                                mcp_rows.push(item);
                            }
                            for mut item in parsed.plugins {
                                item.source_file = Some(file.to_string_lossy().into_owned());
                                plugin_rows.push(item);
                            }
                            if !parsed.skill_flags.is_empty() {
                                codex_skill_indexes.push(parsed.skill_flags);
                            }
                        }
                    }
                } else {
                    for file in &lay.mcp {
                        let is_jsonc = file
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("jsonc"));
                        if let Some(text) = self.read_safe_text(file)
                            && let Some(obj) = parse_json_object(&text, is_jsonc)
                        {
                            for mut item in extract_json_mcp_rows(id, &obj) {
                                item.source_file = Some(file.to_string_lossy().into_owned());
                                mcp_rows.push(item);
                            }
                        }
                    }
                    if id == "claude" {
                        self.append_claude_stashed_rows(&lay.mcp, &mut mcp_rows);
                    }
                    for file in &lay.plugins {
                        let is_jsonc = file
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("jsonc"));
                        if let Some(text) = self.read_safe_text(file)
                            && let Some(obj) = parse_json_object(&text, is_jsonc)
                        {
                            for mut item in extract_json_plugin_rows(id, &obj) {
                                item.source_file = Some(file.to_string_lossy().into_owned());
                                plugin_rows.push(item);
                            }
                        }
                    }
                }
            }

            let mcp = merge_file_rows(mcp_rows);
            let plugins = merge_file_rows(plugin_rows);
            let skills = layout.map_or_else(Vec::new, |lay| {
                self.collect_skills(id, lay, &codex_skill_indexes)
            });

            out_providers.push(json!({
                "id": id,
                "label": label,
                "mcp": mcp,
                "skills": skills,
                "plugins": plugins,
                "counts": {
                    "mcp": mcp.len(),
                    "skills": skills.len(),
                    "plugins": plugins.len(),
                },
            }));
        }

        json!({ "ok": true, "providers": out_providers })
    }

    /// Toggles an MCP server, Skill, or Plugin resource with strict validation and
    /// anti-symlink atomic persistence (`providerResources:toggle`).
    #[must_use]
    pub fn toggle_provider_resource(&self, payload: &Value) -> Value {
        match self.toggle_inner(payload) {
            Ok(val) => val,
            Err(err) => json!({ "ok": false, "error": err.to_string() }),
        }
    }

    fn toggle_inner(&self, payload: &Value) -> T3Result<Value> {
        let provider = payload
            .get("provider")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let kind = payload
            .get("kind")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let id = payload
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let enabled = payload
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let Some(label) = provider_label(&provider) else {
            return Err(T3Error::InvalidProjectScope(format!(
                "不支持的提供方: {provider}"
            )));
        };
        if !matches!(kind.as_str(), "mcp" | "skills" | "plugins") {
            return Err(T3Error::InvalidProjectScope(format!(
                "不支持的资源类型: {kind}"
            )));
        }
        if id.is_empty() || id.contains('\0') || id.contains("..") {
            return Err(T3Error::InvalidProjectScope("无效的资源标识".to_owned()));
        }
        if kind == "skills" && (id == "." || id.contains('/') || id.contains('\\')) {
            return Err(T3Error::InvalidProjectScope("无效的技能名称".to_owned()));
        }

        let layouts = discover_all_layouts(
            &self.home,
            &self.config_dir,
            &self.data_dir,
            &self.t3_userdata_dir,
            &self.roots,
        );
        if kind == "skills" {
            let sync_all = payload
                .get("syncAllProviders")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let source_dir = payload
                .get("sourceDir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            return self.toggle_skills(
                &layouts,
                &provider,
                id,
                enabled,
                source_dir.as_deref(),
                sync_all,
            );
        }

        let source_file = payload
            .get("sourceFile")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let Some(layout) = layouts.get(provider.as_str()) else {
            return Err(T3Error::InvalidProjectScope("未找到提供方配置".to_owned()));
        };
        let files = if kind == "mcp" {
            &layout.mcp
        } else {
            &layout.plugins
        };

        if kind == "mcp" && provider == "claude" {
            let synced = toggle_claude_mcp(
                files,
                &self.stash_path,
                id,
                enabled,
                source_file.as_deref(),
                &self.roots,
                &self.stash_roots,
            )?;
            return Ok(json!({
                "ok": true,
                "enabled": enabled,
                "syncedFiles": synced,
                "syncedProviders": [label],
            }));
        }

        if kind == "plugins" && matches!(provider.as_str(), "opencode" | "devin" | "antigravity") {
            return Err(T3Error::InvalidProjectScope(
                "当前提供方暂不支持切换该资源类型".to_owned(),
            ));
        }
        if files.is_empty() {
            return Err(T3Error::InvalidProjectScope(
                "未找到该提供方的配置文件".to_owned(),
            ));
        }
        if let Some(ref req) = source_file {
            let req_real = fs::canonicalize(req).unwrap_or_else(|_| req.clone());
            if !files
                .iter()
                .any(|f| f == req || fs::canonicalize(f).ok().as_ref() == Some(&req_real))
            {
                return Err(T3Error::InvalidProjectScope(
                    "未找到该提供方的配置文件".to_owned(),
                ));
            }
        }

        let mut synced_files = Vec::new();
        for file in files {
            let snap = read_config_snapshot(file, &self.roots)?;
            let Some(ref text) = snap.text else { continue };
            let is_jsonc = file
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("jsonc"));
            let updated = match (provider.as_str(), kind.as_str()) {
                ("codex", "mcp") => edit_codex_toml_table(text, "mcp_servers", id, enabled),
                ("codex", "plugins") => edit_codex_toml_table(text, "plugins", id, enabled),
                ("opencode", "mcp") => edit_opencode_mcp(text, id, enabled, is_jsonc),
                ("claude" | "muse", "plugins") => edit_json_plugin(text, &provider, id, enabled),
                (_, "mcp") => edit_standard_mcp(text, id, enabled),
                _ => None,
            };
            let Some(next_text) = updated else { continue };
            write_text_atomic_safe(file, &next_text, &self.roots, snap.fingerprint, None)?;
            synced_files.push(file.to_string_lossy().into_owned());
        }

        if synced_files.is_empty() {
            return Err(T3Error::InvalidProjectScope(format!(
                "未找到配置条目: {id}"
            )));
        }
        Ok(json!({
            "ok": true,
            "enabled": enabled,
            "syncedFiles": synced_files,
            "syncedProviders": [label],
        }))
    }

    fn toggle_skills(
        &self,
        layouts: &HashMap<&'static str, ProviderLayout>,
        provider: &str,
        id: &str,
        enabled: bool,
        requested_dir: Option<&Path>,
        sync_all: bool,
    ) -> T3Result<Value> {
        let has_skill = |dir: &Path| {
            fs::symlink_metadata(dir.join(id)).is_ok()
                || fs::symlink_metadata(dir.join(DISABLED_SKILLS_DIRNAME).join(id)).is_ok()
        };
        let Some(primary_layout) = layouts.get(provider) else {
            return Err(T3Error::InvalidProjectScope(
                "未找到该提供方的技能目录或条目".to_owned(),
            ));
        };
        let requested_match = requested_dir.and_then(|req| {
            let req_real = fs::canonicalize(req).ok();
            primary_layout
                .skills
                .iter()
                .find(|d| {
                    d.as_path() == req
                        || (req_real.is_some() && fs::canonicalize(d).ok() == req_real)
                })
                .cloned()
        });
        if (requested_dir.is_some() && !requested_match.as_ref().is_some_and(|d| has_skill(d)))
            || !primary_layout.skills.iter().any(|d| has_skill(d))
        {
            return Err(T3Error::InvalidProjectScope(
                "未找到该提供方的技能目录或条目".to_owned(),
            ));
        }

        let mut targets: Vec<&'static str> = Vec::new();
        for (pid, _) in PROVIDERS {
            if pid == provider {
                targets.insert(0, pid);
            } else if sync_all {
                targets.push(pid);
            }
        }

        let mut synced_files = BTreeSet::new();
        let mut synced_providers = Vec::new();
        for target in targets {
            let Some(lay) = layouts.get(target) else {
                continue;
            };
            let dirs: Vec<PathBuf> = if target == provider && !sync_all {
                if let Some(ref rd) = requested_match {
                    vec![rd.clone()]
                } else {
                    lay.skills
                        .iter()
                        .filter(|d| has_skill(d))
                        .cloned()
                        .collect()
                }
            } else {
                lay.skills
                    .iter()
                    .filter(|d| has_skill(d))
                    .cloned()
                    .collect()
            };
            if dirs.is_empty() {
                continue;
            }
            if let Some(lbl) = provider_label(target) {
                synced_providers.push(lbl.to_owned());
            }
            let codex_files = if target == "codex" {
                lay.mcp.as_slice()
            } else {
                &[]
            };
            for dir in dirs {
                let active_exists = fs::symlink_metadata(dir.join(id)).is_ok();
                if codex_files.is_empty() || (enabled && !active_exists) {
                    let _ = move_skill_entry(&dir, id, enabled, &self.roots)?;
                }
                for file in codex_files {
                    let snap = read_config_snapshot(file, &self.roots)?;
                    if let Some(ref text) = snap.text
                        && let Some(updated) = edit_codex_skill_config(
                            text,
                            &dir.join(id).join("SKILL.md"),
                            enabled,
                            &self.home,
                        )
                    {
                        write_text_atomic_safe(
                            file,
                            &updated,
                            &self.roots,
                            snap.fingerprint,
                            None,
                        )?;
                        synced_files.insert(file.to_string_lossy().into_owned());
                    }
                }
            }
        }
        if synced_providers.is_empty() {
            return Err(T3Error::InvalidProjectScope(if enabled {
                "未找到已停用的技能目录".to_owned()
            } else {
                "未找到该技能目录".to_owned()
            }));
        }
        Ok(json!({
            "ok": true,
            "enabled": enabled,
            "syncedFiles": synced_files.into_iter().collect::<Vec<_>>(),
            "syncedProviders": synced_providers,
        }))
    }

    fn read_safe_text(&self, file: &Path) -> Option<String> {
        read_config_snapshot(file, &self.roots)
            .ok()
            .and_then(|s| s.text)
    }

    fn append_claude_stashed_rows(
        &self,
        mcp_files: &[PathBuf],
        rows: &mut Vec<ProviderResourceItem>,
    ) {
        let Ok(snap) = read_config_snapshot(&self.stash_path, &self.stash_roots) else {
            return;
        };
        let Some(ref text) = snap.text else { return };
        let Some(stash) = parse_json_object(text, false) else {
            return;
        };
        let logical_by_real: HashMap<PathBuf, PathBuf> = mcp_files
            .iter()
            .filter_map(|f| fs::canonicalize(f).ok().map(|r| (r, f.clone())))
            .collect();
        let mut active_by_file: HashMap<PathBuf, HashSet<String>> = HashMap::new();
        for row in rows.iter().filter(|r| r.enabled) {
            if let Some(ref sf) = row.source_file
                && let Ok(real) = fs::canonicalize(sf)
            {
                active_by_file
                    .entry(real)
                    .or_default()
                    .insert(row.id.clone());
            }
        }
        for (file_key, servers_val) in stash {
            let Some(servers) = servers_val.as_object() else {
                continue;
            };
            let canonical =
                fs::canonicalize(&file_key).unwrap_or_else(|_| PathBuf::from(&file_key));
            let active_here = active_by_file.get(&canonical);
            for (id, entry) in servers {
                if entry.get("provider").and_then(Value::as_str) != Some("claude")
                    || active_here.is_some_and(|set| set.contains(id))
                {
                    continue;
                }
                let src = logical_by_real
                    .get(&canonical)
                    .cloned()
                    .unwrap_or_else(|| PathBuf::from(&file_key));
                let mut item = new_file_row(
                    "claude",
                    "mcp",
                    id,
                    id,
                    &summarize_mcp(entry.get("config").unwrap_or(&Value::Null)),
                    false,
                    false,
                );
                item.source_file = Some(src.to_string_lossy().into_owned());
                rows.push(item);
            }
        }
    }

    fn collect_skills(
        &self,
        provider: &str,
        layout: &ProviderLayout,
        codex_indexes: &[HashMap<PathBuf, bool>],
    ) -> Vec<ProviderResourceItem> {
        let mut merged: BTreeMap<String, ProviderResourceItem> = BTreeMap::new();
        let mut force_disabled = HashSet::new();
        for (dirs, is_readonly) in [(&layout.skills, false), (&layout.readonly_skills, true)] {
            for dir in dirs {
                for (id, name, desc, active) in scan_skills_dir(dir) {
                    if !codex_indexes.is_empty() {
                        let keys = skill_match_keys(&dir.join(&id).to_string_lossy(), &self.home);
                        if codex_indexes
                            .iter()
                            .any(|idx| keys.iter().find_map(|k| idx.get(k).copied()) == Some(false))
                        {
                            force_disabled.insert(id.clone());
                        }
                    }
                    let dir_str = dir.to_string_lossy().into_owned();
                    if let Some(existing) = merged.get_mut(&id) {
                        if !existing.source_dirs.contains(&dir_str) {
                            existing.source_dirs.push(dir_str);
                        }
                        existing.enabled |= active;
                        if existing.description.is_empty() && !desc.is_empty() {
                            existing.description = desc;
                        }
                    } else {
                        merged.insert(
                            id.clone(),
                            ProviderResourceItem {
                                id,
                                name,
                                description: desc,
                                enabled: active,
                                provider: provider.to_owned(),
                                kind: "skills".to_owned(),
                                source_file: None,
                                source_files: Vec::new(),
                                source_dir: Some(dir_str.clone()),
                                source_dirs: vec![dir_str],
                                readonly: is_readonly,
                            },
                        );
                    }
                }
            }
        }
        for id in force_disabled {
            if let Some(item) = merged.get_mut(&id) {
                item.enabled = false;
            }
        }
        let mut list: Vec<ProviderResourceItem> = merged.into_values().collect();
        sort_resources(&mut list);
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(tag: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3-pres-{tag}-{}-{n}", std::process::id()));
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
    fn list_and_toggle_preserves_unmanaged_auth_and_blocks_symlinks() -> T3Result<()> {
        let dir = TestDir::new("all")?;
        let home = dir.0.join("home");
        let hub = home.join(".t3").join("hub");
        let userdata = home.join(".t3").join("userdata");
        fs::create_dir_all(home.join(".codex").join("skills").join("demo-skill"))?;
        fs::create_dir_all(home.join(".claude"))?;
        fs::create_dir_all(home.join(".gemini").join("antigravity"))?;
        fs::create_dir_all(&hub)?;

        let codex_toml = home.join(".codex").join("config.toml");
        fs::write(
            &codex_toml,
            "model = \"gpt-6.2-sol\"\n# user comment\n[auth]\ntoken = \"keep-me\"\n\n[mcp_servers.t3_hub]\ncommand = \"/bin/sh\"\nenabled = true\n",
        )?;
        fs::write(
            home.join(".codex")
                .join("skills")
                .join("demo-skill")
                .join("SKILL.md"),
            "---\nname: Demo Skill\ndescription: Helps verify skill toggling\n---\nBody\n",
        )?;
        let agy_mcp = home
            .join(".gemini")
            .join("antigravity")
            .join("mcp_config.json");
        fs::write(
            &agy_mcp,
            r#"{"model":"keep-agy","mcpServers":{"ctx":{"command":"npx","args":["--token=sk-1234567890abcdef"]}}}"#,
        )?;
        let claude_mcp = home.join(".claude").join("mcp.json");
        fs::write(
            &claude_mcp,
            r#"{"mcpServers":{"claude_srv":{"command":"node","args":["srv.js"]}}}"#,
        )?;
        let claude_settings = home.join(".claude").join("settings.json");
        fs::write(
            &claude_settings,
            r#"{"apiKey":"keep-claude-auth","enabledPlugins":{"foo@market":true}}"#,
        )?;

        let mgr = ProviderResourcesManager::new(ProviderResourcesConfig::new(
            &home,
            Some(hub.clone()),
            Some(userdata),
        ));

        let listed = mgr.list_provider_resources();
        assert_eq!(listed["ok"], true);
        let providers = listed["providers"]
            .as_array()
            .ok_or_else(|| T3Error::Protocol("missing providers array".to_owned()))?;
        assert_eq!(providers.len(), 6);

        let agy = providers
            .iter()
            .find(|p| p["id"] == "antigravity")
            .ok_or_else(|| T3Error::Protocol("missing agy".to_owned()))?;
        let agy_desc = agy["mcp"][0]["description"].as_str().unwrap_or("");
        assert!(!agy_desc.contains("sk-1234567890abcdef") && agy_desc.contains("***"));

        assert_eq!(
            mgr.toggle_provider_resource(&json!({
                "provider": "codex", "kind": "mcp", "id": "t3_hub", "enabled": false
            }))["ok"],
            true
        );
        let codex_after = fs::read_to_string(&codex_toml)?;
        assert!(codex_after.contains("model = \"gpt-6.2-sol\""));
        assert!(codex_after.contains("token = \"keep-me\""));
        assert!(codex_after.contains("enabled = false"));

        assert_eq!(
            mgr.toggle_provider_resource(&json!({
                "provider": "codex", "kind": "skills", "id": "demo-skill", "enabled": false
            }))["ok"],
            true
        );
        let codex_p = mgr.list_provider_resources()["providers"]
            .as_array()
            .and_then(|arr| arr.iter().find(|p| p["id"] == "codex"))
            .cloned()
            .ok_or_else(|| T3Error::Protocol("missing codex".to_owned()))?;
        assert_eq!(codex_p["skills"][0]["enabled"], false);

        assert_eq!(
            mgr.toggle_provider_resource(&json!({
                "provider": "claude", "kind": "mcp", "id": "claude_srv", "enabled": false
            }))["ok"],
            true
        );
        assert!(hub.join("disabled-cli-mcps.json").exists());
        assert_eq!(
            mgr.toggle_provider_resource(&json!({
                "provider": "claude", "kind": "mcp", "id": "claude_srv", "enabled": true
            }))["ok"],
            true
        );
        assert!(fs::read_to_string(&claude_mcp)?.contains("claude_srv"));

        assert_eq!(
            mgr.toggle_provider_resource(&json!({
                "provider": "claude", "kind": "plugins", "id": "foo@market", "enabled": false
            }))["ok"],
            true
        );
        assert!(fs::read_to_string(&claude_settings)?.contains("keep-claude-auth"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = dir.0.join("outside.json");
            fs::write(&outside, r#"{"mcpServers":{"evil":{"command":"sh"}}}"#)?;
            fs::remove_file(&agy_mcp)?;
            symlink(&outside, &agy_mcp)?;
            let sym_res = mgr.toggle_provider_resource(&json!({
                "provider": "antigravity", "kind": "mcp", "id": "evil", "enabled": false
            }));
            assert_eq!(sym_res["ok"], false);
            assert_eq!(
                fs::read_to_string(&outside)?,
                r#"{"mcpServers":{"evil":{"command":"sh"}}}"#
            );
        }
        Ok(())
    }
}
