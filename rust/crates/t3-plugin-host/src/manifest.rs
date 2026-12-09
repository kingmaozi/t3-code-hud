use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use t3_core::{SafePathGuard, T3Error, sha256_hex};

use crate::{PluginError, PluginResult, is_missing, state::PluginSource};

pub const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
pub const MAX_UI_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_PLUGIN_TREE_FILES: usize = 256;
pub const MAX_PLUGIN_TREE_DEPTH: usize = 16;

/// Public manifest fields, normalized when read from a plugin directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifest {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub official: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub description_en: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub repo_url: String,
    #[serde(default)]
    pub slots: Vec<String>,
    pub backend: Option<String>,
    pub ui: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Check the exact ID syntax used for catalog keys and on-disk directories.
#[must_use]
pub fn validate_plugin_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    let is_alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    id.len() <= 64
        && bytes.next().is_some_and(is_alphanumeric)
        && bytes.all(|byte| is_alphanumeric(byte) || matches!(byte, b'-' | b'_'))
}

impl PluginManifest {
    /// Read and validate a plugin manifest below a trusted filesystem anchor.
    pub fn read(guard: &SafePathGuard, directory: &Path) -> PluginResult<Self> {
        read_manifest(guard, directory).map(|(manifest, _, _)| manifest)
    }
}

fn read_manifest(
    guard: &SafePathGuard,
    directory: &Path,
) -> PluginResult<(PluginManifest, bool, bool)> {
    let bytes = guard
        .read_regular_limited(directory.join("plugin.json"), MAX_MANIFEST_BYTES)
        .map_err(manifest_read_error)?;
    if bytes
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
        != Some(b'{')
    {
        let code = if serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_ok() {
            "invalid_manifest_object"
        } else {
            "invalid_manifest_json"
        };
        return Err(PluginError::new("INVALID_MANIFEST", code));
    }
    let mut manifest: PluginManifest = serde_json::from_slice(&bytes).map_err(|error| {
        if error.is_data() {
            PluginError::new("INVALID_MANIFEST", "invalid_manifest_object").with_detail(error)
        } else {
            PluginError::new("INVALID_MANIFEST", "invalid_manifest_json").with_detail(error)
        }
    })?;
    if !validate_plugin_id(&manifest.id) {
        return Err(PluginError::invalid_id());
    }

    normalize(&mut manifest.name, &manifest.id);
    normalize(&mut manifest.display_name, &manifest.name);
    normalize(&mut manifest.version, "0.0.0");
    normalize(&mut manifest.category, "general");
    normalize(&mut manifest.icon, "puzzle");

    let has_ui = check_file(guard, directory, manifest.ui.as_deref(), "ui")?;
    let has_backend = check_file(guard, directory, manifest.backend.as_deref(), "backend")?;
    Ok((manifest, has_ui, has_backend))
}

fn normalize(value: &mut String, fallback: &str) {
    let trimmed = value.trim();
    if trimmed != value || trimmed.is_empty() {
        *value = if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.to_owned()
        };
    }
}

fn manifest_read_error(error: T3Error) -> PluginError {
    match error {
        T3Error::SymlinkEscape { .. } => PluginError::new("SYMLINK_ESCAPE", "symlink_escape"),
        T3Error::FileTooLarge { .. } => PluginError::new("FILE_TOO_LARGE", "file_too_large"),
        _ if is_missing(&error) => PluginError::new("MANIFEST_NOT_FOUND", "manifest_not_found"),
        _ => PluginError::new("INVALID_MANIFEST", "invalid_manifest_json").with_detail(error),
    }
}

fn check_file(
    guard: &SafePathGuard,
    directory: &Path,
    reference: Option<&str>,
    field: &'static str,
) -> PluginResult<bool> {
    let Some(reference) = reference.filter(|value| !value.is_empty()) else {
        return Ok(false);
    };
    let path = Path::new(reference);
    let mut err = if reference.contains(['\\', '\0'])
        || reference.as_bytes().get(1) == Some(&b':')
        || path.components().any(|part| {
            matches!(
                part,
                Component::Prefix(_) | Component::ParentDir | Component::RootDir
            )
        })
        || !path
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
    {
        PluginError::new("PATH_TRAVERSAL", "path_traversal")
    } else {
        match guard.open_regular_nofollow(directory.join(path)) {
            Ok(_) => return Ok(true),
            Err(error) if is_missing(&error) => return Ok(false),
            Err(T3Error::SymlinkEscape { .. }) => {
                PluginError::new("SYMLINK_ESCAPE", "symlink_escape")
            }
            Err(error) => {
                PluginError::new("INVALID_PLUGIN_FILE", "invalid_plugin_file").with_detail(error)
            }
        }
    };
    err.field = Some(field);
    Err(err)
}

pub(crate) struct PluginItem {
    pub manifest: PluginManifest,
    pub guard: SafePathGuard,
    pub directory: std::path::PathBuf,
    pub source: PluginSource,
    pub from_builtin: bool,
    pub has_ui: bool,
    pub has_backend: bool,
}

impl PluginItem {
    pub fn read(guard: &SafePathGuard, directory: &Path, builtin: bool) -> PluginResult<Self> {
        let (mut manifest, has_ui, has_backend) = read_manifest(guard, directory)?;
        manifest.official &= builtin;
        let source = if manifest.official {
            PluginSource::Official
        } else {
            PluginSource::Local
        };
        Ok(Self {
            manifest,
            guard: guard.clone(),
            directory: directory.to_owned(),
            source,
            from_builtin: builtin,
            has_ui,
            has_backend,
        })
    }

    pub fn read_ui(&self) -> PluginResult<Option<(String, String)>> {
        let Some(path) = self.manifest.ui.as_ref().filter(|_| self.has_ui) else {
            return Ok(None);
        };
        let bytes = self
            .guard
            .read_regular_limited(self.directory.join(path), MAX_UI_BYTES)
            .map_err(|error| match error {
                T3Error::FileTooLarge { .. } => {
                    PluginError::new("FILE_TOO_LARGE", "file_too_large").with_detail(error)
                }
                T3Error::SymlinkEscape { .. } => {
                    PluginError::new("SYMLINK_ESCAPE", "symlink_escape").with_detail(error)
                }
                _ => PluginError::new("PLUGIN_UI_NOT_FOUND", "plugin_ui_not_found")
                    .with_detail(error),
            })?;
        let code = String::from_utf8(bytes).map_err(|error| {
            PluginError::new("INVALID_PLUGIN_UI", "invalid_plugin_ui").with_detail(error)
        })?;
        let sha256 = sha256_hex(code.as_bytes());
        Ok(Some((code, sha256)))
    }
}
