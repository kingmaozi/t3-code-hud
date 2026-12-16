use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use t3_core::{FlockGuard, SafePathGuard};

use crate::manifest::PluginItem;
use crate::state::{
    COMPANION_ID, Entry, MEMORY_ID, PluginSource, STATE_FILE, State, StateStatus, TrustLevel,
    legacy_memory_enabled, lock, now_iso,
};
use crate::tree::{
    TreeJournal, TreeTransaction, open_directory, required_directory, user_directory,
};
use crate::{PluginError, PluginManifest, PluginResult, validate_plugin_id};

const PLUGINS: &str = "plugins";

/// Install from the catalog or from a local directory. Set the admin bit only
/// after the caller is authenticated for local installation.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallRequest {
    pub id: Option<String>,
    pub source_path: Option<String>,
    pub input: Option<String>,
    pub url: Option<String>,
    #[serde(skip)]
    pub trusted_local_admin: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustCheckRequest {
    pub id: String,
    pub expected_revision: u64,
    pub expected_version: Option<String>,
    pub expected_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginListing {
    #[serde(flatten)]
    pub manifest: PluginManifest,
    pub installed: bool,
    pub enabled: bool,
    pub revision: u64,
    pub installed_at: Option<String>,
    pub source: PluginSource,
    pub trust_level: TrustLevel,
    pub plugin_dir: PathBuf,
    pub has_ui: bool,
    pub has_backend: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginList {
    pub ok: bool,
    pub state_status: StateStatus,
    pub plugins_dir: PathBuf,
    pub state_file: PathBuf,
    pub installed: Vec<PluginListing>,
    pub catalog: Vec<PluginListing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMutation {
    pub ok: bool,
    pub id: String,
    pub installed: bool,
    pub enabled: bool,
    pub revision: u64,
    pub ui_sha256: Option<String>,
    pub plugin: Option<PluginListing>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallResult {
    pub ok: bool,
    pub id: String,
    pub uninstalled: bool,
    pub revision: u64,
    pub data_preserved: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginsDirectory {
    pub ok: bool,
    pub plugins_dir: PathBuf,
    pub opened: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUiScript {
    pub id: String,
    pub version: String,
    pub code: String,
    pub sha256: String,
    pub revision: u64,
    pub source: PluginSource,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustCheckResult {
    pub ok: bool,
    pub id: String,
    pub source: PluginSource,
    pub version: String,
    pub revision: u64,
    pub sha256: String,
    pub script: PluginUiScript,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiBundle {
    pub ok: bool,
    pub plugins: Vec<PluginUiScript>,
    /// The single-plugin RPC includes this field, including when it is null.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<Option<PluginUiScript>>,
}

#[derive(Debug)]
pub struct PluginHost {
    hub_dir: PathBuf,
    builtin_dir: PathBuf,
}

impl PluginHost {
    #[must_use]
    pub fn new(hub_dir: impl Into<PathBuf>, builtin_plugins_dir: impl Into<PathBuf>) -> Self {
        let host = Self {
            hub_dir: hub_dir.into(),
            builtin_dir: builtin_plugins_dir.into(),
        };
        if let Ok(Some(hub)) = open_directory(&host.hub_dir, false)
            && matches!(TreeJournal::read(&hub), Ok(Some(_)))
        {
            // Preserve the infallible constructor. Operations retry under lock
            // and report recovery errors to the caller.
            let _ = host.lock_recovered(&hub);
        }
        host
    }

    pub fn list(&self) -> PluginResult<PluginList> {
        let hub = open_directory(&self.hub_dir, false)?;
        let _lock = hub
            .as_ref()
            .map(|hub| self.lock_recovered(hub))
            .transpose()?;
        let builtin = self.builtin(hub.as_ref())?;
        let user = open_user(hub.as_ref())?;
        let state = self.read_state(hub.as_ref(), builtin.as_ref());
        let (status, state, failure) = match state {
            Ok((status, state)) => (status, state, None),
            Err(error) => (StateStatus::Corrupt, State::default(), Some(error)),
        };
        let mut items = scan_catalog(builtin.as_ref(), user.as_ref())?;
        if failure.is_none()
            && let Some(root) = builtin.as_ref().or(hub.as_ref())
        {
            register_companion(&mut items, root)?;
        }
        let catalog: Vec<_> = items.values().map(|item| listing(item, &state)).collect();
        let installed = catalog
            .iter()
            .filter(|item| item.installed)
            .cloned()
            .collect();
        Ok(PluginList {
            ok: failure.is_none(),
            state_status: status,
            plugins_dir: self.hub_dir.join(PLUGINS),
            state_file: self.hub_dir.join(STATE_FILE),
            installed,
            catalog,
            code: failure.as_ref().map(|error| error.code),
            error: failure.map(|error| error.error),
        })
    }

    pub fn install(&self, request: InstallRequest) -> PluginResult<PluginMutation> {
        let id = nonempty(request.id.as_deref());
        let source = nonempty(
            request
                .source_path
                .as_deref()
                .or(request.input.as_deref())
                .or(request.url.as_deref()),
        );
        let target = source
            .or(id)
            .ok_or_else(|| PluginError::new("MISSING_PLUGIN_TARGET", "missing_plugin_target"))?;
        if remote_target(target) {
            return Err(PluginError::new(
                "REMOTE_INSTALL_REJECTED",
                "local_dir_or_catalog_only",
            ));
        }
        if source.is_some() && !request.trusted_local_admin {
            return Err(admin_required());
        }
        if let Some(id) = id {
            require_valid_id(id)?;
        }
        let source = source.map(expand_home).transpose()?;

        let hub = required_directory(&self.hub_dir, true)?;
        let _lock = self.lock_recovered(&hub)?;
        let builtin = self.builtin(Some(&hub))?;
        let (_, mut state) = self.read_state(Some(&hub), builtin.as_ref())?;
        if let Some(source) = source {
            let source = open_directory(&source, false)?
                .ok_or_else(|| PluginError::new("SOURCE_DIR_NOT_FOUND", "source_dir_not_found"))?;
            let item = PluginItem::read(&source, Path::new(""), false)?;
            if id.is_some_and(|id| id != item.manifest.id) {
                return Err(id_mismatch());
            }
            return self.install_local(
                &hub,
                builtin.as_ref(),
                &mut state,
                &source,
                &item.manifest.id,
            );
        }

        let user = open_user(Some(&hub))?;
        let mut catalog = scan_catalog(builtin.as_ref(), user.as_ref())?;
        register_companion(&mut catalog, builtin.as_ref().unwrap_or(&hub))?;
        let item = id
            .and_then(|id| catalog.get(id))
            .ok_or_else(|| PluginError::new("PLUGIN_NOT_FOUND", "plugin_not_found"))?;
        if item.source == PluginSource::Official {
            let now = now_iso()?;
            let result = register_install(&mut state, item, &now)?;
            state.write(&hub, &now)?;
            return Ok(result);
        }
        if !request.trusted_local_admin {
            return Err(admin_required());
        }
        if item.from_builtin {
            return Err(not_trusted("plugin_not_trusted"));
        }
        let source = required_directory(&item.guard.anchor().join(&item.directory), false)?;
        self.install_local(
            &hub,
            builtin.as_ref(),
            &mut state,
            &source,
            &item.manifest.id,
        )
    }

    fn install_local(
        &self,
        hub: &SafePathGuard,
        builtin: Option<&SafePathGuard>,
        state: &mut State,
        source: &SafePathGuard,
        id: &str,
    ) -> PluginResult<PluginMutation> {
        if id == COMPANION_ID
            || scan_catalog(builtin, None)?
                .get(id)
                .is_some_and(|item| item.source == PluginSource::Official)
        {
            return Err(PluginError::new(
                "OFFICIAL_PLUGIN_SHADOW_DENIED",
                "cannot_shadow_official_plugin",
            ));
        }

        let user = ensure_user(hub)?;
        let mut transaction = TreeTransaction::new(&user)?;
        let stage = transaction.copy_from(source)?;
        let staged = PluginItem::read(stage, Path::new("next"), false)?;
        if staged.manifest.id != id {
            return Err(id_mismatch());
        }

        let now = now_iso()?;
        let mut result = register_install(state, &staged, &now)?;
        if let Some(plugin) = &mut result.plugin {
            plugin.plugin_dir = user.anchor().join(id);
        }
        transaction.finish(hub, id, result.revision, true, || state.write(hub, &now))?;
        Ok(result)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> PluginResult<PluginMutation> {
        let id = id.trim();
        require_valid_id(id)?;
        let hub = required_directory(&self.hub_dir, true)?;
        let _lock = self.lock_recovered(&hub)?;
        let builtin = self.builtin(Some(&hub))?;
        let (_, mut state) = self.read_state(Some(&hub), builtin.as_ref())?;
        if !state.plugins.get(id).is_some_and(|entry| entry.installed) {
            return Err(PluginError::new(
                "PLUGIN_NOT_INSTALLED",
                "plugin_not_installed",
            ));
        }
        let user = open_user(Some(&hub))?;
        let mut catalog = scan_catalog(builtin.as_ref(), user.as_ref())?;
        register_companion(&mut catalog, builtin.as_ref().unwrap_or(&hub))?;
        let revision = state.bump_revision(id)?;
        let now = now_iso()?;
        let Some(entry) = state.plugins.get_mut(id) else {
            return Err(PluginError::new(
                "PLUGIN_NOT_INSTALLED",
                "plugin_not_installed",
            ));
        };
        entry.enabled = enabled;
        entry.revision = revision;
        entry.updated_at = Some(now.clone());
        let result = PluginMutation {
            ok: true,
            id: id.to_owned(),
            installed: true,
            enabled,
            revision,
            ui_sha256: entry.ui_sha256.clone(),
            plugin: catalog.get(id).map(|item| listing(item, &state)),
        };
        state.write(&hub, &now)?;
        Ok(result)
    }

    pub fn uninstall(&self, id: &str) -> PluginResult<UninstallResult> {
        let id = id.trim();
        require_valid_id(id)?;
        let hub = required_directory(&self.hub_dir, true)?;
        let _lock = self.lock_recovered(&hub)?;
        let builtin = self.builtin(Some(&hub))?;
        let (_, mut state) = self.read_state(Some(&hub), builtin.as_ref())?;
        let revision = state.bump_revision(id)?;
        let local = state
            .plugins
            .remove(id)
            .is_some_and(|entry| entry.source == Some(PluginSource::Local));
        let now = now_iso()?;
        if local && let Some(user) = open_user(Some(&hub))? {
            let mut transaction = TreeTransaction::new(&user)?;
            transaction.finish(&hub, id, revision, false, || state.write(&hub, &now))?;
        } else {
            state.write(&hub, &now)?;
        }
        Ok(UninstallResult {
            ok: true,
            id: id.to_owned(),
            uninstalled: true,
            revision,
            data_preserved: true,
        })
    }

    /// Prepare the directory for a caller that can open the platform file manager.
    pub fn open_dir(&self) -> PluginResult<PluginsDirectory> {
        let hub = required_directory(&self.hub_dir, true)?;
        let _lock = lock(&hub, true)?;
        self.builtin(Some(&hub))?;
        let plugins = ensure_user(&hub)?;
        Ok(PluginsDirectory {
            ok: true,
            plugins_dir: plugins.anchor().to_owned(),
            opened: false,
        })
    }

    pub fn verify_trust(&self, request: &TrustCheckRequest) -> PluginResult<TrustCheckResult> {
        self.verify_trusted_for_cdp_inject(
            &request.id,
            request.expected_revision,
            request.expected_version.as_deref(),
            request.expected_hash.as_deref(),
        )
    }

    pub fn verify_trusted_for_cdp_inject(
        &self,
        id: &str,
        expected_revision: u64,
        expected_version: Option<&str>,
        expected_hash: Option<&str>,
    ) -> PluginResult<TrustCheckResult> {
        require_valid_id(id)?;
        let hub = open_directory(&self.hub_dir, false)?;
        let _lock = hub
            .as_ref()
            .map(|hub| self.lock_recovered(hub))
            .transpose()?;
        let builtin = self.builtin(hub.as_ref())?;
        let (status, state) = self.read_state(hub.as_ref(), builtin.as_ref())?;
        let user = open_user(hub.as_ref())?;
        let catalog = scan_catalog(builtin.as_ref(), user.as_ref())?;
        let script = verify_script(
            &state,
            status,
            catalog.get(id),
            id,
            expected_revision,
            expected_version,
            expected_hash,
        )?;
        Ok(TrustCheckResult {
            ok: true,
            id: script.id.clone(),
            source: script.source,
            version: script.version.clone(),
            revision: script.revision,
            sha256: script.sha256.clone(),
            script,
        })
    }

    #[must_use]
    pub fn is_trusted_for_cdp_inject(
        &self,
        id: &str,
        expected_revision: u64,
        expected_version: Option<&str>,
        expected_hash: Option<&str>,
    ) -> bool {
        self.verify_trusted_for_cdp_inject(id, expected_revision, expected_version, expected_hash)
            .is_ok()
    }

    pub fn get_ui_bundle(&self, id: Option<&str>) -> PluginResult<UiBundle> {
        if let Some(id) = id {
            require_valid_id(id)?;
        }
        let hub = open_directory(&self.hub_dir, false)?;
        let _lock = hub
            .as_ref()
            .map(|hub| self.lock_recovered(hub))
            .transpose()?;
        let builtin = self.builtin(hub.as_ref())?;
        let (status, state) = self.read_state(hub.as_ref(), builtin.as_ref())?;
        let user = open_user(hub.as_ref())?;
        let catalog = scan_catalog(builtin.as_ref(), user.as_ref())?;
        let plugins: Vec<_> = catalog
            .iter()
            .filter(|(candidate, _)| id.is_none_or(|id| id == candidate.as_str()))
            .filter_map(|(id, item)| {
                verify_script(
                    &state,
                    status,
                    Some(item),
                    id,
                    state.revision(id),
                    None,
                    None,
                )
                .ok()
            })
            .collect();
        let plugin = id.map(|_| plugins.first().cloned());
        Ok(UiBundle {
            ok: true,
            plugins,
            plugin,
        })
    }

    /// Memory and embedding RPCs fail closed when the plugin state is unreadable.
    #[must_use]
    pub fn is_memory_plugin_enabled(&self) -> bool {
        self.plugin_enabled(MEMORY_ID).unwrap_or_default()
    }

    #[must_use]
    pub fn is_companion_plugin_enabled(&self) -> bool {
        self.plugin_enabled(COMPANION_ID).unwrap_or_default()
    }

    fn plugin_enabled(&self, id: &str) -> PluginResult<bool> {
        let hub = open_directory(&self.hub_dir, false)?;
        let _lock = hub.as_ref().map(|hub| lock(hub, false)).transpose()?;
        let builtin = self.builtin(hub.as_ref())?;
        let (_, state) = self.read_state(hub.as_ref(), builtin.as_ref())?;
        Ok(enabled_entry(&state, id)
            .is_some_and(|e| id != COMPANION_ID || e.source == Some(PluginSource::Official)))
    }

    fn lock_recovered(&self, hub: &SafePathGuard) -> PluginResult<FlockGuard> {
        let lock = lock(hub, true)?;
        if let Some(journal) = TreeJournal::read(hub)? {
            self.builtin(Some(hub))?;
            let user = open_user(Some(hub))?
                .ok_or_else(|| PluginError::new("DIRECTORY_NOT_FOUND", "dir_not_found"))?;
            journal.recover(hub, &user)?;
        }
        Ok(lock)
    }

    fn builtin(&self, hub: Option<&SafePathGuard>) -> PluginResult<Option<SafePathGuard>> {
        let builtin = open_directory(&self.builtin_dir, false)?;
        if let (Some(builtin), Some(hub)) = (&builtin, hub) {
            let user = hub.anchor().join(PLUGINS);
            if user.starts_with(builtin.anchor()) || builtin.anchor().starts_with(&user) {
                return Err(PluginError::new(
                    "PLUGIN_ROOTS_OVERLAP",
                    "plugin_roots_overlap",
                ));
            }
        }
        Ok(builtin)
    }

    fn read_state(
        &self,
        hub: Option<&SafePathGuard>,
        builtin: Option<&SafePathGuard>,
    ) -> PluginResult<(StateStatus, State)> {
        if let Some(state) = State::read(hub)? {
            return Ok((StateStatus::Ok, state));
        }
        let mut state = State::default();
        if legacy_memory_enabled(hub)
            && let Some(builtin) = builtin
            && let Ok(item) = PluginItem::read(builtin, Path::new(MEMORY_ID), true)
            && item.manifest.id == MEMORY_ID
            && item.source == PluginSource::Official
        {
            let revision = state.bump_revision(MEMORY_ID)?;
            let mut extra = BTreeMap::new();
            extra.insert("legacyDetected".to_owned(), Value::Bool(true));
            state.plugins.insert(
                MEMORY_ID.to_owned(),
                Entry {
                    installed: true,
                    enabled: true,
                    source: Some(PluginSource::Official),
                    trust_level: Some(TrustLevel::Official),
                    admin_approved: true,
                    version: Some(item.manifest.version),
                    revision,
                    ui_sha256: None,
                    installed_at: None,
                    updated_at: None,
                    extra,
                },
            );
        }
        Ok((StateStatus::Missing, state))
    }
}

fn register_install(
    state: &mut State,
    item: &PluginItem,
    now: &str,
) -> PluginResult<PluginMutation> {
    let id = &item.manifest.id;
    let ui_sha256 = item.read_ui()?.map(|(_, sha256)| sha256);
    let revision = state.bump_revision(id)?;
    let previous = state.plugins.remove(id);
    let (installed_at, extra) = previous
        .map(|entry| (entry.installed_at, entry.extra))
        .unwrap_or_default();
    state.plugins.insert(
        id.clone(),
        Entry {
            installed: true,
            enabled: true,
            source: Some(item.source),
            trust_level: Some(match item.source {
                PluginSource::Official => TrustLevel::Official,
                PluginSource::Local => TrustLevel::LocalAdmin,
            }),
            admin_approved: true,
            version: Some(item.manifest.version.clone()),
            revision,
            ui_sha256: ui_sha256.clone(),
            installed_at: installed_at.or_else(|| Some(now.to_owned())),
            updated_at: Some(now.to_owned()),
            extra,
        },
    );
    Ok(PluginMutation {
        ok: true,
        id: id.clone(),
        installed: true,
        enabled: true,
        revision,
        ui_sha256,
        plugin: Some(listing(item, state)),
    })
}

fn listing(item: &PluginItem, state: &State) -> PluginListing {
    let entry = state.plugins.get(&item.manifest.id);
    let installed_entry = entry.filter(|entry| entry.installed);
    let trust_level = if item.source == PluginSource::Official {
        TrustLevel::Official
    } else {
        entry
            .and_then(|entry| entry.trust_level)
            .unwrap_or(TrustLevel::Local)
    };
    PluginListing {
        manifest: item.manifest.clone(),
        installed: installed_entry.is_some(),
        enabled: installed_entry.is_some_and(|entry| entry.enabled),
        revision: state.revision(&item.manifest.id),
        installed_at: installed_entry.and_then(|entry| entry.installed_at.clone()),
        source: item.source,
        trust_level,
        plugin_dir: item.guard.anchor().join(&item.directory),
        has_ui: item.has_ui,
        has_backend: item.has_backend,
    }
}

// Backend-only builds have no on-disk UI manifest. An official bundled
// manifest, when present, supersedes this catalog entry.
fn register_companion(
    items: &mut BTreeMap<String, PluginItem>,
    root: &SafePathGuard,
) -> PluginResult<()> {
    if !items.contains_key(COMPANION_ID) {
        let manifest: PluginManifest = serde_json::from_value(serde_json::json!({
            "id":COMPANION_ID,"name":"Companion","displayName":"Companion","official":true,
            "version":env!("CARGO_PKG_VERSION"),"category":"assistant","icon":"rabbit"
        }))
        .map_err(|_| PluginError::new("INVALID_MANIFEST", "invalid_companion_manifest"))?;
        items.insert(
            COMPANION_ID.into(),
            PluginItem {
                manifest,
                guard: root.clone(),
                directory: COMPANION_ID.into(),
                source: PluginSource::Official,
                from_builtin: true,
                has_ui: false,
                has_backend: true,
            },
        );
    }
    Ok(())
}

fn scan_catalog(
    builtin: Option<&SafePathGuard>,
    user: Option<&SafePathGuard>,
) -> PluginResult<BTreeMap<String, PluginItem>> {
    let mut catalog = BTreeMap::<String, PluginItem>::new();
    for (guard, is_builtin) in [(builtin, true), (user, false)] {
        let Some(guard) = guard else {
            continue;
        };
        let mut directories = Vec::new();
        for entry in fs::read_dir(guard.anchor()).map_err(PluginError::filesystem)? {
            let entry = entry.map_err(PluginError::filesystem)?;
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with('.')
                && entry.file_type().map_err(PluginError::filesystem)?.is_dir()
            {
                directories.push(name);
            }
        }
        directories.sort_unstable();
        for directory in directories {
            let Ok(item) = PluginItem::read(guard, Path::new(&directory), is_builtin) else {
                continue;
            };
            let id = &item.manifest.id;
            if id == COMPANION_ID && item.source != PluginSource::Official {
                continue;
            }
            let prefer_user = !is_builtin && directory == std::ffi::OsStr::new(id);
            if catalog
                .get(id)
                .is_none_or(|current| prefer_user && current.source != PluginSource::Official)
            {
                catalog.insert(id.clone(), item);
            }
        }
    }
    Ok(catalog)
}

fn verify_script(
    state: &State,
    status: StateStatus,
    item: Option<&PluginItem>,
    id: &str,
    expected_revision: u64,
    expected_version: Option<&str>,
    expected_hash: Option<&str>,
) -> PluginResult<PluginUiScript> {
    let entry = enabled_entry(state, id).ok_or_else(|| {
        not_trusted(if status == StateStatus::Missing {
            "plugin_not_installed"
        } else {
            "plugin_not_enabled"
        })
    })?;
    let revision = state.revision(id);
    if revision != expected_revision {
        let mut error = PluginError::new("REVISION_STALE", "revision_stale");
        error.revision = Some(revision);
        return Err(error);
    }
    let item = item.filter(|item| item.has_ui).ok_or_else(ui_not_found)?;
    let trusted = match item.source {
        PluginSource::Official => item.from_builtin && entry.source == Some(PluginSource::Official),
        PluginSource::Local => {
            !item.from_builtin && entry.source == Some(PluginSource::Local) && entry.admin_approved
        }
    };
    if !trusted {
        return Err(not_trusted("plugin_not_trusted"));
    }

    let local = item.source == PluginSource::Local;
    let version = item.manifest.version.as_str();
    if expected_version.is_some_and(|expected| expected != version)
        || (local && entry.version.as_deref() != Some(version))
    {
        return Err(PluginError::new(
            "PLUGIN_VERSION_MISMATCH",
            "version_mismatch",
        ));
    }
    let (code, sha256) = item.read_ui()?.ok_or_else(ui_not_found)?;
    if expected_hash.is_some_and(|expected| expected != sha256)
        || (local && entry.ui_sha256.as_deref() != Some(sha256.as_str()))
    {
        return Err(PluginError::new("PLUGIN_HASH_MISMATCH", "ui_hash_mismatch"));
    }
    Ok(PluginUiScript {
        id: id.to_owned(),
        version: version.to_owned(),
        code,
        sha256,
        revision,
        source: item.source,
    })
}

fn enabled_entry<'a>(state: &'a State, id: &str) -> Option<&'a Entry> {
    state
        .plugins
        .get(id)
        .filter(|entry| entry.installed && entry.enabled)
}

fn open_user(hub: Option<&SafePathGuard>) -> PluginResult<Option<SafePathGuard>> {
    hub.map(|hub| user_directory(hub, Path::new(PLUGINS), false))
        .transpose()
        .map(Option::flatten)
}

fn ensure_user(hub: &SafePathGuard) -> PluginResult<SafePathGuard> {
    user_directory(hub, Path::new(PLUGINS), true)?
        .ok_or_else(|| PluginError::new("DIRECTORY_NOT_FOUND", "dir_not_found"))
}

fn require_valid_id(id: &str) -> PluginResult<()> {
    if validate_plugin_id(id) {
        Ok(())
    } else {
        Err(PluginError::invalid_id())
    }
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn remote_target(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    if target.contains("://") || lower.starts_with("git@") || lower.starts_with("github.com/") {
        return true;
    }
    target.split_once('/').is_some_and(|(owner, repo)| {
        let repo_component = |part: &str| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        };
        repo_component(owner) && repo_component(repo) && !Path::new(target).exists()
    })
}

fn expand_home(source: &str) -> PluginResult<PathBuf> {
    if source == "~" || source.starts_with("~/") {
        let home = std::env::home_dir()
            .ok_or_else(|| PluginError::new("SOURCE_DIR_NOT_FOUND", "source_dir_not_found"))?;
        return Ok(home.join(source.strip_prefix("~/").unwrap_or_default()));
    }
    Ok(PathBuf::from(source))
}

const fn admin_required() -> PluginError {
    PluginError::new(
        "LOCAL_INSTALL_REQUIRES_ADMIN",
        "local_plugin_requires_trusted_cli",
    )
}

const fn id_mismatch() -> PluginError {
    PluginError::new("PLUGIN_ID_MISMATCH", "staged_manifest_id_mismatch")
}

const fn not_trusted(reason: &'static str) -> PluginError {
    PluginError::new("PLUGIN_NOT_TRUSTED", reason)
}

const fn ui_not_found() -> PluginError {
    PluginError::new("PLUGIN_UI_NOT_FOUND", "plugin_ui_not_found")
}
