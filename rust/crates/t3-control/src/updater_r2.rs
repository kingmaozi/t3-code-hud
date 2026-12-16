//! Signed update feeds. The manifest selects the asset, never the trust roots.
use super::{
    HttpRequest, HttpTransport, MAX_ASSET_BYTES, ParsedUrl, ReleaseAssetInfo, ReleaseLookup,
    SafePathGuard, UpdateApplyResult, UpdateCheckStatus, UpdateErrorCode, UpdateFailure, is_newer,
    is_stable,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use flate2::bufread::GzDecoder;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path};
use std::time::Duration;

const DEFAULT_UPDATE_FEED_URL: &str = "https://dl.bri-king.com/t3-hub";
const DEFAULT_UPDATE_CHANNEL: &str = "stable";
const DEFAULT_UPDATE_PUBLIC_KEY: &str = "6qHOlWJ95/VnHfq0YacY5ZvvxQwAqGGZfusJ+6Lowyo=";
const MANIFEST_LIMIT: usize = 256 * 1024;
const ARCHIVE_LIMIT: usize = 64 * 1024 * 1024;
const EXPANDED_LIMIT: u64 = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 8192;
const PAX_LIMIT: u64 = 64 * 1024;

pub(crate) const CONFIG_FIELDS: [(&str, &str); 5] = [
    ("allowUnsignedGithub", "T3_HUB_ALLOW_UNSIGNED_GITHUB"),
    ("updateFeedUrl", "T3_HUB_UPDATE_FEED_URL"),
    ("updateChannel", "T3_HUB_UPDATE_CHANNEL"),
    ("updatePublicKey", "T3_HUB_UPDATE_PUBLIC_KEY"),
    ("updateAllowedHosts", "T3_HUB_UPDATE_ALLOWED_HOSTS"),
];

type Result<T> = std::result::Result<T, UpdateFailure>;
fn invalid<E>(_: E) -> UpdateFailure {
    UpdateFailure::invalid()
}

fn valid_host(host: &str) -> bool {
    if let Some(ip) = host.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return ip.parse::<std::net::Ipv6Addr>().is_ok();
    }
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn https(raw: &str) -> Result<ParsedUrl> {
    let url = ParsedUrl::parse(raw).map_err(invalid)?;
    // curl's URL globbing must not turn a single validated URL into several transfers.
    if url.scheme != "https"
        || url.has_userinfo
        || !valid_host(&url.host)
        || raw.contains(['#', '\\', '"', '{', '}'])
        || raw.chars().any(char::is_whitespace)
        || url.path_and_query.contains(['[', ']'])
    {
        return Err(UpdateFailure::invalid());
    }
    Ok(url)
}

fn public_key(encoded: &str) -> Result<VerifyingKey> {
    let bytes: [u8; 32] = STANDARD
        .decode(encoded)
        .map_err(invalid)?
        .try_into()
        .map_err(invalid)?;
    let key = VerifyingKey::from_bytes(&bytes).map_err(invalid)?;
    if key.is_weak() {
        return Err(UpdateFailure::invalid());
    }
    Ok(key)
}

pub(crate) fn validate_patch(patch: &Map<String, Value>) -> Result<()> {
    for (field, _) in CONFIG_FIELDS {
        let Some(value) = patch.get(field) else {
            continue;
        };
        let string = || value.as_str().ok_or_else(UpdateFailure::invalid);
        match field {
            "allowUnsignedGithub" if value.is_boolean() => {}
            "updateFeedUrl" => {
                let raw = string()?;
                if !raw.is_empty() && https(raw)?.path_and_query.contains('?') {
                    return Err(UpdateFailure::invalid());
                }
            }
            "updateChannel" if matches!(string()?, "stable" | "beta") => {}
            "updatePublicKey" => {
                public_key(string()?)?;
            }
            "updateAllowedHosts"
                if value.as_array().is_some_and(|hosts| {
                    hosts.iter().all(|h| h.as_str().is_some_and(valid_host))
                }) => {}
            _ => return Err(UpdateFailure::invalid()),
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Feed {
    base: String,
    pub(super) channel: String,
    key: VerifyingKey,
    hosts: Vec<String>,
}

pub fn custom_feed_configured(plugin_dir: &Path) -> Result<bool> {
    Feed::read(plugin_dir).map(|feed| feed.is_some())
}

impl Feed {
    pub(super) fn read(plugin_dir: &Path) -> Result<Option<Self>> {
        let mut config = crate::read_plugin_config(plugin_dir).map_err(invalid)?;
        for (field, var) in CONFIG_FIELDS {
            if let Some(raw) = std::env::var_os(var) {
                let raw = raw.into_string().map_err(invalid)?;
                let value = if field == "allowUnsignedGithub" {
                    Value::Bool(raw.parse::<bool>().map_err(invalid)?)
                } else if field != "updateAllowedHosts" {
                    Value::String(raw)
                } else if raw.trim_start().starts_with('[') {
                    serde_json::from_str(&raw).map_err(invalid)?
                } else {
                    Value::Array(
                        raw.split(',')
                            .map(str::trim)
                            .filter(|h| !h.is_empty())
                            .map(Value::from)
                            .collect(),
                    )
                };
                config.insert(field.to_owned(), value);
            }
        }
        Self::parse(&config)
    }

    fn parse(config: &Map<String, Value>) -> Result<Option<Self>> {
        let (base, default_key) = match config.get("updateFeedUrl") {
            None => (DEFAULT_UPDATE_FEED_URL, Some(DEFAULT_UPDATE_PUBLIC_KEY)),
            Some(value) => (value.as_str().ok_or_else(UpdateFailure::invalid)?, None),
        };
        validate_patch(config)?;
        if base.is_empty() {
            // An empty URL alone must never downgrade signature verification.
            return if config.get("allowUnsignedGithub") == Some(&Value::Bool(true)) {
                Ok(None)
            } else {
                Err(UpdateFailure::invalid())
            };
        }
        let mut hosts = vec![https(base)?.host];
        if let Some(list) = config.get("updateAllowedHosts").and_then(Value::as_array) {
            hosts.extend(
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_ascii_lowercase),
            );
        }
        Ok(Some(Self {
            base: base.trim_end_matches('/').to_owned(),
            channel: config
                .get("updateChannel")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_UPDATE_CHANNEL)
                .to_owned(),
            key: public_key(
                config
                    .get("updatePublicKey")
                    .and_then(Value::as_str)
                    .or(default_key)
                    .ok_or_else(UpdateFailure::invalid)?,
            )?,
            hosts,
        }))
    }

    fn allowed(&self, raw: &str) -> Result<ParsedUrl> {
        let url = https(raw)?;
        if !self.hosts.contains(&url.host) {
            return Err(UpdateFailure::invalid());
        }
        Ok(url)
    }

    pub(super) fn download(
        &self,
        transport: &impl HttpTransport,
        raw: &str,
        max: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        let mut url = self.allowed(raw)?;
        let unavailable = || {
            UpdateFailure::new(
                UpdateErrorCode::UpdateUnavailable,
                "Update feed unavailable.",
            )
        };
        for _ in 0..4 {
            let req = HttpRequest::get(url.to_url_string(), timeout, max)
                .with_header("User-Agent", "T3-Code-HUD-Updater");
            let response = transport.request(&req).map_err(|_| unavailable())?;
            if response.body.len() > max {
                return Err(UpdateFailure::invalid());
            }
            if (300..400).contains(&response.status) {
                let location = response
                    .header("location")
                    .ok_or_else(UpdateFailure::invalid)?;
                let next = url.resolve_location(location).map_err(invalid)?;
                if next.has_userinfo {
                    return Err(UpdateFailure::invalid());
                }
                url = self.allowed(&next.to_url_string())?;
            } else if response.is_success() {
                return Ok(response.body);
            } else {
                return Err(unavailable());
            }
        }
        Err(UpdateFailure::invalid())
    }

    fn verify(&self, bytes: &[u8]) -> Result<Manifest> {
        let mut document: Value = serde_json::from_slice(bytes).map_err(invalid)?;
        let signature = document
            .as_object_mut()
            .and_then(|obj| obj.remove("signature"))
            .ok_or_else(UpdateFailure::invalid)?;
        let raw = STANDARD
            .decode(signature.as_str().ok_or_else(UpdateFailure::invalid)?)
            .map_err(invalid)?;
        let sig = Signature::from_slice(&raw).map_err(invalid)?;
        self.key
            .verify_strict(&canonical_json(&document)?, &sig)
            .map_err(invalid)?;
        let manifest: Manifest = serde_json::from_value(document).map_err(invalid)?;
        if manifest.schema != 2
            || manifest.channel != self.channel
            || !is_stable(&manifest.version)
            || !manifest.version.is_ascii()
            || !is_stable(&manifest.min_native_version)
            || !manifest.min_native_version.is_ascii()
            || !manifest.published_at.is_ascii()
            || crate::parse_iso_utc_ms(&manifest.published_at).is_none()
            || (manifest.hot_bundle.is_none() && manifest.full_archive.is_empty())
        {
            return Err(UpdateFailure::invalid());
        }
        for (asset, max) in manifest
            .hot_bundle
            .iter()
            .map(|a| (a, MAX_ASSET_BYTES))
            .chain(manifest.full_archive.values().map(|a| (a, ARCHIVE_LIMIT)))
        {
            self.allowed(&asset.url)?;
            if asset.bytes == 0
                || asset.bytes > max
                || asset.sha256.len() != 64
                || !asset.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(UpdateFailure::invalid());
            }
        }
        Ok(manifest)
    }

    pub(super) fn lookup(
        &self,
        transport: &impl HttpTransport,
        current: &str,
        native: Option<&str>,
    ) -> Result<ReleaseLookup> {
        let url = format!("{}/channels/{}/latest.json", self.base, self.channel);
        let bytes = self.download(transport, &url, MANIFEST_LIMIT, Duration::from_secs(5))?;
        let mut m = self.verify(&bytes)?;
        let newer = is_newer(&m.version, current);
        let hot = m.hot_bundle.is_some()
            && native
                .is_some_and(|v| v == m.min_native_version || is_newer(v, &m.min_native_version));
        let asset = if !newer {
            None
        } else if hot {
            m.hot_bundle
        } else {
            m.full_archive.remove(&platform())
        };
        let status = if !newer {
            UpdateCheckStatus::Current
        } else if asset.is_some() {
            UpdateCheckStatus::Available
        } else {
            UpdateCheckStatus::Unsupported
        };
        Ok(ReleaseLookup {
            status,
            mode: asset
                .as_ref()
                .map(|_| if hot { "hot" } else { "staged" }.to_owned()),
            current_version: current.to_owned(),
            available_version: newer.then_some(m.version),
            min_native_version: Some(m.min_native_version),
            release_url: None,
            asset: asset.map(|a| ReleaseAssetInfo {
                url: a.url,
                size: a.bytes,
                digest: a.sha256.to_ascii_lowercase(),
            }),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema: u32,
    channel: String,
    version: String,
    min_native_version: String,
    published_at: String,
    #[serde(rename = "notes")]
    _notes: Option<String>,
    hot_bundle: Option<Asset>,
    #[serde(default)]
    full_archive: BTreeMap<String, Asset>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    url: String,
    sha256: String,
    bytes: usize,
}

// serde_json uses recursively sorted BTreeMaps without preserve_order.
// Sort explicitly so feature unification cannot silently change the wire format.
fn canonical_json(value: &Value) -> Result<Vec<u8>> {
    let mut sorted = value.clone();
    sorted.sort_all_objects();
    serde_json::to_vec(&sorted).map_err(invalid)
}

fn platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    format!("{os}-{arch}")
}

fn extract(bytes: &[u8], guard: &SafePathGuard, version: &str) -> Result<()> {
    // Raw entries prevent implicit PAX/GNU path overrides or sparse expansion.
    // Bound the entire tar stream, including headers, padding and trailing data.
    let mut input = GzDecoder::new(bytes).take(EXPANDED_LIMIT + 1);
    let mut archive = tar::Archive::new(&mut input);
    let mut seen = HashSet::new();
    let expected_root = format!("t3-hub-v{version}-{}", platform());
    let mut prefixed = None;
    for (index, entry) in archive.entries().map_err(invalid)?.raw(true).enumerate() {
        let mut entry = entry.map_err(invalid)?;
        let kind = entry.header().entry_type();
        let path = entry.path().map_err(invalid)?.into_owned();
        let name = path.to_str().ok_or_else(UpdateFailure::invalid)?;
        if index >= MAX_ENTRIES
            || name.contains(['\\', ':'])
            || name.chars().any(char::is_control)
            || path.components().count() > 32
            || path
                .components()
                .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            || entry.size() > EXPANDED_LIMIT
        {
            return Err(UpdateFailure::invalid());
        }
        if kind.is_pax_local_extensions() || kind.is_pax_global_extensions() {
            if entry.size() > PAX_LIMIT {
                return Err(UpdateFailure::invalid());
            }
            let mut metadata = Vec::new();
            entry.read_to_end(&mut metadata).map_err(invalid)?;
            // The byte sequence "path=" also catches "linkpath=" without decoding values.
            if metadata.len() as u64 != entry.size()
                || metadata.windows(b"path=".len()).any(|key| key == b"path=")
            {
                return Err(UpdateFailure::invalid());
            }
            continue;
        }
        let relative = path.strip_prefix(".").unwrap_or(&path);
        if relative.as_os_str().is_empty() && kind.is_dir() && entry.size() == 0 {
            continue;
        }
        let stripped = relative.strip_prefix(&expected_root);
        let has_prefix = stripped.is_ok();
        if *prefixed.get_or_insert(has_prefix) != has_prefix {
            return Err(UpdateFailure::invalid());
        }
        let relative = stripped.unwrap_or(relative);
        if kind.is_dir() && entry.size() == 0 {
            if !relative.as_os_str().is_empty() {
                SafePathGuard::open_or_create_dir_no_follow(&guard.anchor().join(relative))
                    .map_err(invalid)?;
            }
            continue;
        }
        if !kind.is_file()
            || relative.as_os_str().is_empty()
            || !seen.insert(relative.to_owned())
            || fs::symlink_metadata(guard.anchor().join(relative)).is_ok()
        {
            return Err(UpdateFailure::invalid());
        }
        let mut contents = Vec::new();
        entry.read_to_end(&mut contents).map_err(invalid)?;
        if contents.len() as u64 != entry.size() {
            return Err(UpdateFailure::invalid());
        }
        let mode = if entry.header().mode().map_err(invalid)? & 0o111 != 0 {
            0o700
        } else {
            0o600
        };
        guard
            .write_atomic_private(relative, &contents, mode)
            .map_err(invalid)?;
    }
    // Finish the gzip stream (including the CRC) and reject hidden trailing archives.
    let mut tail = [0; 8192];
    loop {
        let n = input.read(&mut tail).map_err(invalid)?;
        if n == 0 {
            break;
        }
        if tail[..n].iter().any(|&b| b != 0) {
            return Err(UpdateFailure::invalid());
        }
    }
    if input.limit() == 0 || !input.into_inner().into_inner().is_empty() {
        return Err(UpdateFailure::invalid());
    }
    let manifest = match fs::symlink_metadata(guard.anchor().join("hud-release.json")) {
        Ok(_) => "hud-release.json",
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "package.json",
        Err(_) => return Err(UpdateFailure::invalid()),
    };
    let meta = guard
        .read_regular_limited(manifest, 64 * 1024)
        .map_err(invalid)?;
    let stamp: Value = serde_json::from_slice(&meta).map_err(invalid)?;
    if stamp["version"] != version
        || guard
            .open_regular_nofollow("scripts/upgrade-hud.cjs")
            .map_err(invalid)?
            .metadata()
            .map_err(invalid)?
            .len()
            == 0
    {
        return Err(UpdateFailure::invalid());
    }
    Ok(())
}

fn staging_error<E>(_: E) -> UpdateFailure {
    UpdateFailure::new(
        UpdateErrorCode::UpdateFailed,
        "Cannot publish staged HUD release.",
    )
}

impl Feed {
    pub(super) fn stage(
        &self,
        hub: &Path,
        bytes: &[u8],
        digest: &str,
        version: &str,
        current: String,
        minimum: Option<String>,
    ) -> Result<UpdateApplyResult> {
        let staging = SafePathGuard::open_or_create_dir_no_follow(&hub.join("staged"))
            .map_err(staging_error)?;
        let target = staging
            .assert_no_symlink_segments(format!("v{version}"), true)
            .map_err(invalid)?;
        if target.try_exists().map_err(staging_error)? {
            return Err(UpdateFailure::new(
                UpdateErrorCode::UpdateChanged,
                "Staging directory already exists. Review it before retrying.",
            ));
        }
        let temp = staging
            .anchor()
            .join(format!(".incoming-{}", crate::format_lock_owner_name()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&temp).map_err(staging_error)?;
        let mut cleanup = crate::TempDirCleanup(Some(temp.clone()));
        let guard = SafePathGuard::open_existing_dir_no_follow(&temp).map_err(staging_error)?;
        extract(bytes, &guard, version)?;
        let dir = target.to_str().ok_or_else(UpdateFailure::invalid)?;
        let command = format!(
            "node '{}/scripts/upgrade-hud.cjs' --apply",
            dir.replace('\'', "'\\''")
        );
        let ready = json!({
            "version": version, "channel": self.channel, "sha256": digest,
            "extractedDir": dir, "applyCommand": command,
        });
        fs::rename(&temp, &target).map_err(staging_error)?;
        cleanup.0 = Some(target.clone());
        staging
            .atomic_write_0600("staged-ready.json", ready.to_string().as_bytes())
            .map_err(staging_error)?;
        cleanup.0 = None;
        Ok(UpdateApplyResult {
            ok: true,
            status: Some("staged".to_owned()),
            mode: Some("staged".to_owned()),
            channel: Some(self.channel.clone()),
            min_native_version: minimum,
            current_version: Some(current),
            staged_version: Some(version.to_owned()),
            staged_dir: Some(dir.to_owned()),
            apply_command: Some(command),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        HudUpdater, HudUpdaterConfig, MockHttpTransport, MockUpdaterRuntime,
        UnavailableUpdaterRuntime, read_installed_version, update_hud_config_patch,
    };
    use ed25519_dalek::{Signer, SigningKey};
    use flate2::{Compression, write::GzEncoder};
    use std::path::PathBuf;
    use std::process::Command;
    use t3_core::{T3Result, sha256_hex};

    struct Fixture {
        root: PathBuf,
        plugin: PathBuf,
        key: SigningKey,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Fixture {
        fn new() -> T3Result<Self> {
            let root = std::env::temp_dir().join(crate::format_lock_owner_name());
            fs::create_dir(&root)?;
            let root = fs::canonicalize(root)?;
            let plugin = root.join("hud-plugin");
            fs::create_dir_all(plugin.join("run"))?;
            fs::write(plugin.join("hud-release.json"), br#"{"version":"1.0.0"}"#)?;
            let mut seed = [0; 32];
            fs::File::open("/dev/urandom")?.read_exact(&mut seed)?;
            let key = SigningKey::from_bytes(&seed);
            fs::write(
                plugin.join("config.json"),
                json!({
                    "updateFeedUrl":"https://updates.example.com/hud/",
                    "updatePublicKey":STANDARD.encode(key.verifying_key().to_bytes()),
                    "updateAllowedHosts":["cdn.example.com"]
                })
                .to_string(),
            )?;
            Ok(Self { root, plugin, key })
        }

        fn updater(&self) -> HudUpdater<MockHttpTransport> {
            HudUpdater::new(
                HudUpdaterConfig::with_plugin_dir(&self.plugin),
                MockHttpTransport::new(),
            )
        }

        fn sign(&self, mut value: Value) -> Result<Value> {
            let sig = self.key.sign(&canonical_json(&value)?);
            value["signature"] = json!(STANDARD.encode(sig.to_bytes()));
            Ok(value)
        }
    }

    fn manifest() -> Value {
        json!({"schema":2,"channel":"stable","version":"2.0.0","minNativeVersion":"1.0.0",
            "publishedAt":"2026-12-15T13:30:00Z","notes":"升级\n🦀",
            "hotBundle":{"url":"https://cdn.example.com/hot","bytes":3,"sha256":sha256_hex(b"{}\n")}})
    }

    #[test]
    fn default_feed_pins_the_official_key_only_for_an_implicit_url() -> T3Result<()> {
        let f = Fixture::new()?;
        fs::remove_file(f.plugin.join("config.json"))?;
        let feed = Feed::read(&f.plugin)?.ok_or_else(UpdateFailure::invalid)?;
        assert_eq!(feed.base, "https://dl.bri-king.com/t3-hub");
        assert_eq!(feed.channel, "stable");
        assert_eq!(feed.hosts, ["dl.bri-king.com"]);
        assert_eq!(
            STANDARD.encode(feed.key.to_bytes()),
            "6qHOlWJ95/VnHfq0YacY5ZvvxQwAqGGZfusJ+6Lowyo="
        );

        let parse =
            |value: Value| Feed::parse(value.as_object().ok_or_else(UpdateFailure::invalid)?);
        assert_eq!(parse(json!({}))?, Some(feed));
        assert!(parse(json!({"updateFeedUrl":""})).is_err());
        assert!(parse(json!({"updateFeedUrl":"","allowUnsignedGithub":"true"})).is_err());
        assert_eq!(
            parse(json!({"updateFeedUrl":"","allowUnsignedGithub":true}))?,
            None
        );
        let custom = parse(json!({
            "updateChannel":"beta", "updateAllowedHosts":["cdn.example.com"],
            "updatePublicKey":STANDARD.encode(f.key.verifying_key().to_bytes())
        }))?
        .ok_or_else(UpdateFailure::invalid)?;
        assert_eq!(custom.channel, "beta");
        assert_eq!(custom.hosts, ["dl.bri-king.com", "cdn.example.com"]);
        assert_eq!(custom.key, f.key.verifying_key());
        for invalid_config in [
            json!({"updateFeedUrl":"https://third-party.example.com"}),
            json!({"updateFeedUrl":DEFAULT_UPDATE_FEED_URL}),
            json!({"updateFeedUrl":null}),
            json!({"updatePublicKey":"invalid"}),
            json!({"updateChannel":"nightly"}),
            json!({"updateAllowedHosts":["*"]}),
        ] {
            assert_eq!(
                parse(invalid_config).err().map(|e| e.code),
                Some(UpdateErrorCode::UpdateInvalid)
            );
        }
        Ok(())
    }

    #[test]
    fn environment_overrides_file_without_mutating_process_state() -> T3Result<()> {
        if let Some(path) = std::env::var_os("T3_TEST_R2_ENV_DIR") {
            if std::env::var("T3_HUB_UPDATE_FEED_URL").as_deref() == Ok("") {
                assert!(Feed::read(Path::new(&path)).is_err());
                return Ok(());
            }
            let feed = Feed::read(Path::new(&path))?.ok_or_else(UpdateFailure::invalid)?;
            assert_eq!(feed.channel, "beta");
            assert_eq!(feed.base, "https://env.example.com");
            assert_eq!(
                feed.hosts,
                ["env.example.com", "a.example.com", "b.example.com"]
            );
            return Ok(());
        }
        let f = Fixture::new()?;
        fs::write(
            f.plugin.join("config.json"),
            r#"{"updateFeedUrl":"http://invalid","updatePublicKey":"invalid"}"#,
        )?;
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg("environment_overrides_file_without_mutating_process_state")
            .env("T3_TEST_R2_ENV_DIR", &f.plugin)
            .env("T3_HUB_UPDATE_FEED_URL", "")
            .env("T3_HUB_UPDATE_ALLOWED_HOSTS", "[invalid");
        let opt_out = cmd.output()?;
        assert!(
            opt_out.status.success()
                && String::from_utf8_lossy(&opt_out.stdout).contains("1 passed")
        );
        let child = cmd
            .env("T3_HUB_UPDATE_FEED_URL", "https://env.example.com")
            .env("T3_HUB_UPDATE_CHANNEL", "beta")
            .env(
                "T3_HUB_UPDATE_PUBLIC_KEY",
                STANDARD.encode(f.key.verifying_key().to_bytes()),
            )
            .env(
                "T3_HUB_UPDATE_ALLOWED_HOSTS",
                "a.example.com, b.example.com",
            )
            .output()?;
        assert!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed")
        );
        Ok(())
    }

    #[test]
    fn signed_hot_reload_failure_restores_the_previous_installation() -> T3Result<()> {
        let f = Fixture::new()?;
        let updater = f.updater();
        let bytes = json!({"schema":1,"version":"2.0.0","files":{
            "hud-release.cjs":"// release","hub-bridge.cjs":"// new",
            "rust-daemon-bridge.cjs":"// rust","renderer-base.js":"// base",
            "hub-drawer-ui.js":"// drawer"
        }})
        .to_string()
        .into_bytes();
        let mut m = manifest();
        m["hotBundle"]["sha256"] = json!(sha256_hex(&bytes));
        m["hotBundle"]["bytes"] = json!(bytes.len());
        updater.transport.push_json(200, &f.sign(m)?);
        updater.transport.push_response(200, vec![], bytes);
        fs::write(f.plugin.join("hub-bridge.cjs"), "// old")?;
        let runtime = MockUpdaterRuntime::default();
        runtime.set_fail_next_reloads(1);
        let applied = updater.apply("2.0.0", false, &runtime);
        assert_eq!(applied.code, Some(UpdateErrorCode::UpdateFailed));
        assert_eq!(runtime.reloaded_hashes().len(), 2);
        assert_eq!(read_installed_version(&f.plugin).as_deref(), Some("1.0.0"));
        assert_eq!(
            fs::read_to_string(f.plugin.join("hub-bridge.cjs"))?,
            "// old"
        );
        assert!(!f.plugin.join("run/hud-update-pending.json").exists());
        Ok(())
    }

    #[test]
    fn node_release_and_rust_interoperate_in_both_directions() -> T3Result<()> {
        let f = Fixture::new()?;
        let mut node = Command::new("node");
        node.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &f.root);
        let result = node.arg("-e").arg(r#"
            const crypto = require('node:crypto');
            const { execFileSync } = require('node:child_process');
            const { canonicalJson, publish } = require('./scripts/r2-publish-release.cjs');
            const {signature, ...payload} = JSON.parse(process.argv[1]);
            const key = crypto.createPublicKey({format:'jwk', key:{kty:'OKP', crv:'Ed25519', x:process.argv[2]}});
            if (!crypto.verify(null, Buffer.from(canonicalJson(payload)), key, Buffer.from(signature,'base64'))) process.exit(1);
            const generated = JSON.parse(execFileSync(process.execPath, ['scripts/r2-keygen.cjs','--out-dir',process.env.HOME+'/keys']));
            publish(['--private-key-path', generated.privateKeyPath, '--out-dir',process.env.HOME+'/out','--dry-run',
                '--channel','beta','--notes','中文 "quote" 🦀\n','--min-native-version','1.0.0',
                '--public-base-url','https://updates.example.com/hud']).then(() => console.log(generated.publicKeyBase64));
        "#).arg(f.sign(manifest())?.to_string())
            .arg(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(f.key.verifying_key().to_bytes())).output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let key = String::from_utf8_lossy(&result.stdout);
        fs::write(
            f.plugin.join("config.json"),
            json!({"updateChannel":"beta",
            "updateFeedUrl":"https://updates.example.com/hud","updatePublicKey":key.trim()})
            .to_string(),
        )?;
        let updater = f.updater();
        let manifest = fs::read(f.root.join("out/latest.json"))?;
        let bundle = fs::read(f.root.join("out/t3-hub-update.json"))?;
        for _ in 0..2 {
            updater
                .transport
                .push_response(200, vec![], manifest.clone());
        }
        updater.transport.push_response(200, vec![], bundle);
        let check = updater.check(true);
        assert_eq!(check.mode.as_deref(), Some("hot"), "{check:?}");
        assert_eq!(check.channel.as_deref(), Some("beta"));
        assert_eq!(updater.check(true).cached, Some(true));
        let version = check.available_version.as_deref().unwrap_or_default();
        let runtime = MockUpdaterRuntime::default();
        let applied = updater.apply(version, true, &runtime);
        assert_eq!(applied.status.as_deref(), Some("updated"), "{applied:?}");
        assert_eq!(applied.mode.as_deref(), Some("hot"));
        assert_eq!(runtime.reloaded_hashes().len(), 1);
        assert_eq!(read_installed_version(&f.plugin).as_deref(), Some(version));
        assert!(f.plugin.join("plugins/t3-hub-memory/plugin.json").is_file());
        let requests = updater.transport.recorded_requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requests[0].url,
            "https://updates.example.com/hud/channels/beta/latest.json"
        );
        assert_eq!(requests[0].max_bytes, MANIFEST_LIMIT);
        assert!(requests.iter().all(|r| !r.allow_redirects));
        Ok(())
    }

    #[test]
    fn fail_closed_on_bad_metadata_signature_redirects_and_config_changes() -> T3Result<()> {
        let f = Fixture::new()?;
        let updater = f.updater();
        let signed = f.sign(manifest())?;
        let http = &updater.transport;
        for (key, value) in [
            ("version", json!("2.0.1")),
            ("notes", json!("changed")),
            (
                "hotBundle",
                json!({"url":"https://cdn.example.com/other","bytes":3,"sha256":sha256_hex(b"{}\n")}),
            ),
            (
                "hotBundle",
                json!({"url":"https://cdn.example.com/hot","bytes":3,"sha256":"a".repeat(64)}),
            ),
            ("signature", Value::Null),
        ] {
            let mut changed = signed.clone();
            changed[key] = value;
            http.push_json(200, &changed);
            assert_eq!(
                updater.check(false).code,
                Some(UpdateErrorCode::UpdateInvalid)
            );
        }
        for (pointer, value) in [
            ("/schema", json!(1)),
            ("/channel", json!("beta")),
            ("/version", json!("2.1.0-beta")),
            ("/minNativeVersion", json!("dev")),
            ("/hotBundle/bytes", json!(MAX_ASSET_BYTES + 1)),
            ("/hotBundle/url", json!("https://elsewhere.example.com/x")),
            ("/hotBundle/url", json!("http://cdn.example.com/x")),
            ("/hotBundle/url", json!("https://user@cdn.example.com/x")),
        ] {
            let mut changed = manifest();
            if let Some(field) = changed.pointer_mut(pointer) {
                *field = value;
            }
            http.push_json(200, &f.sign(changed)?);
            assert_eq!(
                updater.check(false).code,
                Some(UpdateErrorCode::UpdateInvalid)
            );
        }
        http.push_response(200, vec![], vec![b' '; MANIFEST_LIMIT + 1]);
        assert_eq!(
            updater.check(false).code,
            Some(UpdateErrorCode::UpdateInvalid)
        );
        for location in [
            "//evil.example.com/x",
            "http://cdn.example.com/x",
            "https://user@cdn.example.com/x",
        ] {
            http.push_response(302, vec![("Location".into(), location.into())], vec![]);
            assert_eq!(
                updater.check(false).code,
                Some(UpdateErrorCode::UpdateInvalid)
            );
        }
        http.push_response(
            302,
            vec![("Location".into(), "https://cdn.example.com/x".into())],
            vec![],
        );
        http.push_json(200, &signed);
        assert_eq!(updater.check(false).mode.as_deref(), Some("hot"));
        http.push_json(200, &signed);
        http.push_response(200, vec![], b"xxx");
        let runtime = MockUpdaterRuntime::default();
        assert_eq!(
            updater.apply("2.0.0", false, &runtime).code,
            Some(UpdateErrorCode::UpdateInvalid)
        );
        assert!(runtime.reloaded_hashes().is_empty());
        update_hud_config_patch(
            &f.plugin,
            &Map::from_iter([("updateChannel".into(), json!("beta"))]),
        )?;
        http.push_json(200, &signed);
        assert_eq!(
            updater.check(true).code,
            Some(UpdateErrorCode::UpdateInvalid)
        );
        let count = http.recorded_requests().len();
        for cfg in [
            json!({"updateFeedUrl":"http://updates.example.com"}),
            json!({"updateFeedUrl":"https://updates.example.com"}),
            json!({"updateFeedUrl":"https://updates.example.com","updatePublicKey":"not-a-key"}),
        ] {
            fs::write(f.plugin.join("config.json"), cfg.to_string())?;
            assert_eq!(
                updater.check(true).code,
                Some(UpdateErrorCode::UpdateInvalid)
            );
            assert_eq!(
                updater
                    .apply("2.0.0", false, &UnavailableUpdaterRuntime)
                    .code,
                Some(UpdateErrorCode::UpdateInvalid)
            );
        }
        assert_eq!(http.recorded_requests().len(), count);
        Ok(())
    }

    fn archive(extra: Option<(&str, tar::EntryType)>) -> T3Result<Vec<u8>> {
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (name, content) in [
            ("scripts/upgrade-hud.cjs", "// offline"),
            ("hud-release.json", r#"{"version":"2.0.0"}"#),
        ] {
            let mut header = tar::Header::new_ustar();
            header.set_mode(0o755);
            header.set_size(content.len() as u64);
            tar.append_data(&mut header, name, content.as_bytes())?;
        }
        if let Some((name, kind)) = extra {
            let mut header = tar::Header::new_ustar();
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_mode(0o600);
            header.set_size(0);
            header.set_entry_type(kind);
            header.set_cksum();
            tar.append(&header, std::io::empty())?;
        }
        Ok(tar.into_inner()?.finish()?)
    }

    fn release_archive(
        package_version: &str,
        extra: (&str, tar::EntryType, &[u8]),
    ) -> T3Result<Vec<u8>> {
        use tar::EntryType::{Directory, Regular};
        let root = format!("t3-hub-v2.0.0-{}", platform());
        let package = json!({"version": package_version}).to_string();
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (name, kind, content) in [
            (root.as_str(), Directory, &[][..]),
            extra,
            (&format!("{root}/package.json"), Regular, package.as_bytes()),
            (
                &format!("{root}/scripts/upgrade-hud.cjs"),
                Regular,
                b"// offline",
            ),
        ] {
            let mut header = tar::Header::new_ustar();
            header.set_mode(0o755);
            header.set_size(content.len() as u64);
            header.set_entry_type(kind);
            tar.append_data(&mut header, name, content)?;
        }
        Ok(tar.into_inner()?.finish()?)
    }

    fn assert_release_staged(f: &Fixture, bytes: &[u8]) -> T3Result<()> {
        let feed = Feed::read(&f.plugin)?.ok_or_else(UpdateFailure::invalid)?;
        let hub = f.root.join("hub");
        let result = feed.stage(
            &hub,
            bytes,
            &sha256_hex(bytes),
            "2.0.0",
            "1.0.0".into(),
            None,
        )?;
        assert_eq!(result.status.as_deref(), Some("staged"));
        let staged = hub.join("staged/v2.0.0");
        assert_eq!(
            fs::read(staged.join("scripts/upgrade-hud.cjs"))?,
            b"// offline"
        );
        assert!(staged.join("package.json").is_file());
        assert!(!staged.join("hud-release.json").exists());
        assert_eq!(fs::read_dir(staged)?.count(), 2);
        Ok(())
    }

    #[test]
    fn prefixed_release_with_pax_times_stages_at_version_root() -> T3Result<()> {
        for kind in [tar::EntryType::XHeader, tar::EntryType::XGlobalHeader] {
            let bytes = release_archive(
                "2.0.0",
                ("PaxHeader", kind, b"30 mtime=1700000000.123456789\n"),
            )?;
            assert_release_staged(&Fixture::new()?, &bytes)?;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_tar_release_stages_at_version_root() -> T3Result<()> {
        let f = Fixture::new()?;
        let name = format!("t3-hub-v2.0.0-{}", platform());
        let root = f.root.join(&name);
        fs::create_dir_all(root.join("scripts"))?;
        fs::write(root.join("package.json"), br#"{"version":"2.0.0"}"#)?;
        fs::write(root.join("scripts/upgrade-hud.cjs"), "// offline")?;
        let output = Command::new("/usr/bin/tar")
            .current_dir(&f.root)
            .env("COPYFILE_DISABLE", "1")
            .args(["-czf", "release.tar.gz", &name])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_release_staged(&f, &fs::read(f.root.join("release.tar.gz"))?)
    }

    #[test]
    fn prefixed_release_rejects_overrides_links_mixed_layouts_and_wrong_versions() -> T3Result<()> {
        use tar::EntryType::*;
        let f = Fixture::new()?;
        let feed = Feed::read(&f.plugin)?.ok_or_else(UpdateFailure::invalid)?;
        let hub = f.root.join("hub");
        let root = format!("t3-hub-v2.0.0-{}", platform());
        let oversized = vec![b' '; 64 * 1024 + 1];
        for (version, extra) in [
            ("2.0.0", ("PaxHeader", XHeader, &b"18 path=../escape\n"[..])),
            (
                "2.0.0",
                ("PaxHeader", XGlobalHeader, b"22 linkpath=../escape\n"),
            ),
            ("2.0.0", ("PaxHeader", XHeader, &oversized)),
            ("2.0.0", (&format!("{root}/link"), Symlink, b"")),
            ("2.0.0", ("flat.txt", Regular, b"flat")),
            (
                "2.0.0",
                (
                    &format!("{root}/hud-release.json"),
                    Regular,
                    br#"{"version":"1.0.0"}"#,
                ),
            ),
            ("2.0.1", (&format!("{root}/README"), Regular, b"readme")),
        ] {
            let bytes = release_archive(version, extra)?;
            let result = feed.stage(&hub, &bytes, "", "2.0.0", "1.0.0".into(), None);
            assert_eq!(
                result.err().map(|e| e.code),
                Some(UpdateErrorCode::UpdateInvalid),
                "{}",
                extra.0
            );
            assert_eq!(fs::read_dir(hub.join("staged"))?.count(), 0);
        }
        Ok(())
    }

    #[test]
    fn staged_archive_is_atomic_private_and_never_reloads() -> T3Result<()> {
        let f = Fixture::new()?;
        let updater = f.updater();
        let bytes = archive(None)?;
        let mut m = manifest();
        m["minNativeVersion"] = json!("1.0.1");
        m["fullArchive"] = json!({(platform()):{"url":"https://updates.example.com/full","bytes":bytes.len(),"sha256":sha256_hex(&bytes)}});
        let signed = f.sign(m.clone())?;
        updater.transport.push_json(200, &signed);
        let check = updater.check(false);
        assert_eq!(check.mode.as_deref(), Some("staged"));
        assert_eq!(check.status, Some(UpdateCheckStatus::Available));
        m["hotBundle"] = Value::Null;
        m["minNativeVersion"] = json!("1.0.0");
        updater.transport.push_json(200, &f.sign(m)?);
        updater.transport.push_response(200, vec![], bytes.clone());
        let applied = updater.apply("2.0.0", true, &UnavailableUpdaterRuntime);
        assert_eq!(applied.status.as_deref(), Some("staged"), "{applied:?}");
        assert_eq!(applied.current_version.as_deref(), Some("1.0.0"));
        let staging = f.root.join("hub/staged");
        let ready = staging.join("staged-ready.json");
        let data: Value = serde_json::from_slice(&fs::read(&ready)?).map_err(invalid)?;
        assert_eq!(data["sha256"], sha256_hex(&bytes));
        assert_eq!(data["extractedDir"], json!(staging.join("v2.0.0")));
        assert_eq!(data["applyCommand"], json!(applied.apply_command));
        assert!(staging.join("v2.0.0/scripts/upgrade-hud.cjs").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(ready.metadata()?.permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(read_installed_version(&f.plugin).as_deref(), Some("1.0.0"));
        assert!(!f.plugin.join("backups").exists());
        Ok(())
    }

    #[test]
    fn bad_archive_never_publishes_or_escapes() -> T3Result<()> {
        use tar::EntryType::*;
        let f = Fixture::new()?;
        let feed = Feed::read(&f.plugin)?.ok_or_else(UpdateFailure::invalid)?;
        let hub = f.root.join("hub");
        let staging = hub.join("staged");
        fs::create_dir_all(&staging)?;
        fs::write(staging.join("staged-ready.json"), "old")?;
        for extra in [
            ("../escape", Regular),
            ("/absolute", Regular),
            ("symlink", Symlink),
            ("hardlink", Link),
            ("dev", Block),
            ("fifo", Fifo),
            ("hud-release.json", Regular),
        ] {
            let bad = archive(Some(extra))?;
            assert!(
                feed.stage(&hub, &bad, "", "2.0.0", "1.0.0".into(), None)
                    .is_err()
            );
        }
        assert!(
            feed.stage(&hub, &archive(None)?, "", "2.0.1", "1.0.0".into(), None)
                .is_err()
        );
        let mut truncated = archive(None)?;
        truncated.pop();
        assert!(
            feed.stage(&hub, &truncated, "", "2.0.0", "1.0.0".into(), None)
                .is_err()
        );
        let mut trailing = archive(None)?;
        trailing.extend_from_slice(&archive(None)?);
        assert!(
            feed.stage(&hub, &trailing, "", "2.0.0", "1.0.0".into(), None)
                .is_err()
        );
        assert_eq!(fs::read_dir(&staging)?.count(), 1);
        assert_eq!(
            fs::read_to_string(staging.join("staged-ready.json"))?,
            "old"
        );
        Ok(())
    }
}
