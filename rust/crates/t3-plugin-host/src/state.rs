use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use t3_core::{FlockGuard, SafePathGuard};

use crate::{MAX_MANIFEST_BYTES, PluginError, PluginResult, is_missing};

pub(crate) const COMPANION_ID: &str = "t3-hub-companion";
pub(crate) const MEMORY_ID: &str = "t3-hub-memory";
pub(crate) const STATE_FILE: &str = "installed-plugins.json";
const LOCK_FILE: &str = "installed-plugins.lock";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StateStatus {
    Ok,
    Missing,
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginSource {
    Official,
    Local,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrustLevel {
    Official,
    LocalAdmin,
    LocalUntrusted,
    Local,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub enabled: bool,
    pub source: Option<PluginSource>,
    pub trust_level: Option<TrustLevel>,
    #[serde(default)]
    pub admin_approved: bool,
    pub version: Option<String>,
    #[serde(default)]
    pub revision: u64,
    pub ui_sha256: Option<String>,
    pub installed_at: Option<String>,
    pub updated_at: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct State {
    version: u32,
    updated_at: Option<String>,
    pub plugins: BTreeMap<String, Entry>,
    pub revisions: BTreeMap<String, u64>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: 1,
            updated_at: None,
            plugins: BTreeMap::new(),
            revisions: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl State {
    pub fn read(hub: Option<&SafePathGuard>) -> PluginResult<Option<Self>> {
        let Some(hub) = hub else {
            return Ok(None);
        };
        let bytes = match hub.read_regular_limited(STATE_FILE, MAX_MANIFEST_BYTES) {
            Ok(bytes) => bytes,
            Err(error) if is_missing(&error) => return Ok(None),
            Err(error) => return Err(PluginError::corrupt().with_detail(error)),
        };
        if !is_json_object(&bytes) {
            return Err(PluginError::corrupt());
        }
        let state: Self = serde_json::from_slice(&bytes)
            .map_err(|error| PluginError::corrupt().with_detail(error))?;
        if state.version != 1
            || state
                .plugins
                .keys()
                .chain(state.revisions.keys())
                .any(|id| !crate::validate_plugin_id(id))
        {
            return Err(PluginError::corrupt());
        }
        Ok(Some(state))
    }

    pub fn write(&mut self, hub: &SafePathGuard, now: &str) -> PluginResult<()> {
        self.updated_at = Some(now.to_owned());
        let mut data = serde_json::to_vec_pretty(self).map_err(PluginError::filesystem)?;
        data.push(b'\n');
        if data.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(PluginError::new(
                "PLUGIN_STATE_TOO_LARGE",
                "plugin_state_too_large",
            ));
        }
        hub.atomic_write_0600(STATE_FILE, &data)
            .map_err(PluginError::filesystem)
    }

    pub fn revision(&self, id: &str) -> u64 {
        let recorded = self.revisions.get(id).copied().unwrap_or_default();
        let installed = self.plugins.get(id).map_or(0, |entry| entry.revision);
        recorded.max(installed)
    }

    pub fn bump_revision(&mut self, id: &str) -> PluginResult<u64> {
        let next = self
            .revision(id)
            .checked_add(1)
            .ok_or_else(|| PluginError::new("REVISION_OVERFLOW", "revision_overflow"))?;
        self.revisions.insert(id.to_owned(), next);
        Ok(next)
    }

    pub fn tree_commit_matches(&self, id: &str, revision: u64, install: bool) -> bool {
        self.revision(id) == revision
            && if install {
                self.plugins.get(id).is_some_and(|entry| {
                    entry.installed
                        && entry.source == Some(PluginSource::Local)
                        && entry.revision == revision
                })
            } else {
                !self.plugins.contains_key(id)
            }
    }
}

pub(crate) fn lock(hub: &SafePathGuard, exclusive: bool) -> PluginResult<FlockGuard> {
    let path = Path::new(LOCK_FILE);
    if exclusive {
        FlockGuard::lock_exclusive_in_guard(hub, path)
    } else {
        FlockGuard::lock_shared_in_guard(hub, path)
    }
    .map_err(PluginError::filesystem)
}

pub(crate) fn legacy_memory_enabled(hub: Option<&SafePathGuard>) -> bool {
    #[derive(Deserialize)]
    struct MemoryAccess {
        enabled: Option<bool>,
    }

    let Some(hub) = hub else {
        return true;
    };
    match hub.read_regular_limited("memory-access.json", MAX_MANIFEST_BYTES) {
        Ok(bytes) => {
            is_json_object(&bytes)
                && serde_json::from_slice::<MemoryAccess>(&bytes)
                    .is_ok_and(|access| access.enabled != Some(false))
        }
        Err(error) => is_missing(&error),
    }
}

fn is_json_object(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
        == Some(b'{')
}

pub(crate) fn now_iso() -> PluginResult<String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(PluginError::filesystem)?;
    Ok(format_utc(elapsed))
}

fn format_utc(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    // Howard Hinnant's civil_from_days conversion for days since the Unix epoch.
    let shifted_days = seconds / 86_400 + 719_468;
    let era = shifted_days / 146_097;
    let day_of_era = shifted_days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = (march_month + 2) % 12 + 1;
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    let hour = seconds / 3600 % 24;
    let minute = seconds / 60 % 60;
    let second = seconds % 60;
    let millis = elapsed.subsec_millis();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_timestamp_matches_javascript_format() {
        assert_eq!(format_utc(Duration::ZERO), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_utc(Duration::from_millis(1_709_251_199_123)),
            "2024-02-29T23:59:59.123Z"
        );
    }
}
