use std::error::Error;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{
    InstallRequest, MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_PLUGIN_TREE_DEPTH,
    MAX_PLUGIN_TREE_FILES, MAX_UI_BYTES, PluginError, PluginHost, PluginManifest, PluginSource,
    StateStatus, TrustCheckRequest, TrustLevel, validate_plugin_id,
};
use serde_json::{Value, json};
use t3_core::SafePathGuard;

type TestResult = Result<(), Box<dyn Error>>;
static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    base: PathBuf,
    hub: PathBuf,
    builtin: PathBuf,
    host: PluginHost,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let seq = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let base =
            std::env::temp_dir().join(format!("t3-plugin-test-{}-{now}-{seq}", std::process::id()));
        fs::create_dir(&base)?;
        let hub = base.join("hub");
        let builtin = base.join("builtin");
        let host = PluginHost::new(&hub, &builtin);
        let fixture = Self {
            base,
            hub,
            builtin,
            host,
        };
        fs::create_dir(&fixture.hub)?;
        fs::create_dir(&fixture.builtin)?;
        Ok(fixture)
    }

    fn local(&self, id: &str) -> Result<PathBuf, Box<dyn Error>> {
        let directory = self.base.join(id);
        make_plugin(&directory, id, false)?;
        Ok(directory)
    }

    fn installed(&self, id: &str) -> PathBuf {
        self.hub.join("plugins").join(id)
    }

    fn state(&self) -> PathBuf {
        self.hub.join("installed-plugins.json")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn make_plugin(dir: &Path, id: &str, official: bool) -> TestResult {
    fs::create_dir(dir)?;
    write_json(
        &dir.join("plugin.json"),
        &json!({ "id": id, "official": official, "ui": "./ui.js" }),
    )?;
    fs::write(dir.join("ui.js"), "hello\n")?;
    Ok(())
}

fn write_json(path: &Path, value: &Value) -> TestResult {
    fs::write(path, serde_json::to_vec(value)?)?;
    Ok(())
}

fn by_id(id: &str) -> InstallRequest {
    InstallRequest {
        id: Some(id.to_owned()),
        ..InstallRequest::default()
    }
}

fn local_request(path: &Path) -> InstallRequest {
    InstallRequest {
        source_path: Some(path.to_string_lossy().into_owned()),
        trusted_local_admin: true,
        ..InstallRequest::default()
    }
}

fn assert_code<T: std::fmt::Debug>(result: Result<T, PluginError>, code: &str) {
    assert!(
        matches!(&result, Err(error) if error.code == code),
        "expected {code}, got {result:?}"
    );
}

#[test]
fn reads_bundled_memory_manifest_and_normalizes_defaults() -> TestResult {
    let fixture = Fixture::new()?;
    let path = fixture.local("default-plugin")?;
    let parsed = PluginManifest::read(&SafePathGuard::new(path)?, Path::new(""))?;
    assert_eq!(parsed.name, "default-plugin");
    assert_eq!(parsed.display_name, parsed.name);
    assert_eq!(parsed.version, "0.0.0");
    assert_eq!(parsed.category, "general");
    assert_eq!(parsed.icon, "puzzle");

    let memory_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../plugins");
    let memory = PluginManifest::read(
        &SafePathGuard::new(memory_root)?,
        Path::new("t3-hub-memory"),
    )?;
    assert!(memory.official);
    assert_eq!(memory.display_name, "T3 Hub 记忆引擎");
    assert_eq!(memory.backend.as_deref(), Some("./backend.cjs"));
    assert_eq!(memory.ui.as_deref(), Some("./ui.js"));
    assert_eq!(memory.slots.len(), 3);
    assert_eq!(memory.capabilities.len(), 4);
    Ok(())
}

#[test]
fn validates_plugin_id_contract() {
    assert!(validate_plugin_id("a"));
    assert!(validate_plugin_id("a0-0_0"));
    assert!(validate_plugin_id(&"a".repeat(64)));
    for bad in ["", " a", "a ", "Foo", "a/b", "é", "-a", "a..b", "a\n"] {
        assert!(!validate_plugin_id(bad), "{bad:?}");
    }
    assert!(!validate_plugin_id(&"a".repeat(65)));
}

#[test]
fn rejects_manifest_types_and_path_traversal() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("manifest-check")?;
    for candidate in [
        json!({"id": "manifest-check", "official": "true"}),
        json!({"id": "manifest-check", "capabilities": ["one", 2]}),
        json!({"id": "manifest-check", "ui": 3}),
        json!(["manifest-check"]),
    ] {
        write_json(&source.join("plugin.json"), &candidate)?;
        assert_code(
            fixture.host.install(local_request(&source)),
            "INVALID_MANIFEST",
        );
    }
    for path in [
        "/ui.js",
        "../ui.js",
        "sub/../ui.js",
        r"C:/ui.js",
        r"nested\ui.js",
    ] {
        write_json(
            &source.join("plugin.json"),
            &json!({"id": "manifest-check", "backend": path}),
        )?;
        let error = fixture
            .host
            .install(local_request(&source))
            .err()
            .ok_or("unsafe path accepted")?;
        assert_eq!(error.code, "PATH_TRAVERSAL", "{path}");
        assert_eq!(error.field, Some("backend"));
    }
    Ok(())
}

#[test]
fn installs_official_from_builtin_and_checks_expected_ui_identity() -> TestResult {
    let fixture = Fixture::new()?;
    make_plugin(&fixture.builtin.join("bundled-name"), "sample", true)?;
    let catalog = fixture.host.list()?;
    assert_eq!(catalog.state_status, StateStatus::Missing);
    assert!(catalog.installed.is_empty());
    assert!(catalog.catalog[0].manifest.official);

    let installed = fixture.host.install(by_id("sample"))?;
    assert_eq!(installed.revision, 1);
    assert!(!fixture.installed("sample").exists());
    let request = TrustCheckRequest {
        id: "sample".to_owned(),
        expected_revision: 1,
        expected_version: Some("0.0.0".to_owned()),
        expected_hash: installed.ui_sha256,
    };
    let trust = fixture.host.verify_trust(&request)?;
    assert_eq!(trust.source, PluginSource::Official);
    assert_eq!(trust.script.code, "hello\n");
    assert_code(
        fixture
            .host
            .verify_trusted_for_cdp_inject("sample", 1, Some("wrong"), None),
        "PLUGIN_VERSION_MISMATCH",
    );
    assert_code(
        fixture
            .host
            .verify_trusted_for_cdp_inject("sample", 1, None, Some("wrong")),
        "PLUGIN_HASH_MISMATCH",
    );
    Ok(())
}

#[test]
fn installs_local_with_admin_pins_hash_and_strips_official_claim() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.base.join("source");
    make_plugin(&source, "sample", true)?;
    let install = fixture.host.install(local_request(&source))?;
    assert_eq!(install.revision, 1);
    let hash = t3_core::sha256_hex(b"hello\n");
    assert_eq!(install.ui_sha256.as_deref(), Some(hash.as_str()));
    let response =
        fixture
            .host
            .verify_trusted_for_cdp_inject("sample", 1, Some("0.0.0"), Some(&hash))?;
    assert_eq!(response.script.source, PluginSource::Local);
    let list = fixture.host.list()?;
    assert_eq!(list.installed[0].trust_level, TrustLevel::LocalAdmin);
    assert!(!list.installed[0].manifest.official);
    assert!(fixture.installed("sample").join("plugin.json").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(fixture.state())?.permissions().mode() & 0o777,
            0o600
        );
    }
    Ok(())
}

#[test]
fn rejects_non_admin_local_install_and_untrusted_serialized_admin_flag() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    let request: InstallRequest = serde_json::from_value(json!({
        "sourcePath": source,
        "trustedLocalAdmin": true,
        "_trustedLocalAdmin": true,
    }))?;
    assert!(!request.trusted_local_admin);
    assert_code(
        fixture.host.install(request),
        "LOCAL_INSTALL_REQUIRES_ADMIN",
    );
    fs::create_dir(fixture.hub.join("plugins"))?;
    make_plugin(&fixture.installed("manual"), "manual", false)?;
    assert_code(
        fixture.host.install(by_id("manual")),
        "LOCAL_INSTALL_REQUIRES_ADMIN",
    );
    assert!(!fixture.state().exists());
    Ok(())
}

#[test]
fn rejects_remote_targets_and_official_shadowing() -> TestResult {
    let fixture = Fixture::new()?;
    for target in [
        "https://example.test/example",
        "git@example.test:sample",
        "owner/repo",
    ] {
        let request = InstallRequest {
            url: Some(target.to_owned()),
            ..InstallRequest::default()
        };
        assert_code(fixture.host.install(request), "REMOTE_INSTALL_REJECTED");
    }
    make_plugin(&fixture.builtin.join("sample"), "sample", true)?;
    let source = fixture.local("sample")?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "OFFICIAL_PLUGIN_SHADOW_DENIED",
    );
    assert!(!fixture.state().exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_at_the_source_and_anywhere_in_the_install_tree() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    let link = fixture.base.join("source-link");
    symlink(&source, &link)?;
    assert_code(fixture.host.install(local_request(&link)), "SYMLINK_ESCAPE");

    let extra = source.join("extra");
    symlink(source.join("ui.js"), &extra)?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "SYMLINK_ESCAPE",
    );
    fs::remove_file(extra)?;

    let real = source.join("real");
    fs::create_dir(&real)?;
    fs::write(real.join("ui.js"), "other")?;
    symlink(&real, source.join("linked-directory"))?;
    write_json(
        &source.join("plugin.json"),
        &json!({"id": "sample", "ui": "linked-directory/ui.js"}),
    )?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "SYMLINK_ESCAPE",
    );
    assert!(!fixture.state().exists());
    assert!(!fixture.installed("sample").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_install_destination_and_preserves_its_target() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    fs::create_dir(fixture.hub.join("plugins"))?;
    symlink(&source, fixture.installed("sample"))?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "UNSAFE_PLUGIN_DESTINATION",
    );
    assert!(!fixture.state().exists());
    assert!(fs::symlink_metadata(fixture.installed("sample"))?.is_symlink());
    assert_eq!(fs::read_to_string(source.join("ui.js"))?, "hello\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_state_without_following_or_replacing_it() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new()?;
    let outside = fixture.base.join("outside.json");
    fs::write(&outside, "{}")?;
    symlink(&outside, fixture.state())?;
    assert_eq!(fixture.host.list()?.code, Some("PLUGIN_STATE_CORRUPT"));
    assert_code(fixture.host.uninstall("sample"), "PLUGIN_STATE_CORRUPT");
    assert!(fs::symlink_metadata(fixture.state())?.is_symlink());
    assert_eq!(fs::read_to_string(outside)?, "{}");
    Ok(())
}

#[test]
fn rejects_trees_deeper_than_sixteen_directories() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    let mut nested = source.clone();
    for _ in 0..MAX_PLUGIN_TREE_DEPTH {
        nested.push("d");
    }
    fs::create_dir_all(&nested)?;
    assert!(fixture.host.install(local_request(&source))?.ok);
    fs::create_dir(nested.join("too-deep"))?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "PLUGIN_TREE_TOO_DEEP",
    );
    assert!(
        fixture
            .host
            .is_trusted_for_cdp_inject("sample", 1, None, None)
    );
    Ok(())
}

#[test]
fn rejects_trees_with_more_than_256_regular_files() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    for sequence in 2..MAX_PLUGIN_TREE_FILES {
        fs::write(source.join(sequence.to_string()), [])?;
    }
    assert!(fixture.host.install(local_request(&source))?.ok);
    fs::write(source.join("overflow"), [])?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "TOO_MANY_PLUGIN_FILES",
    );
    assert!(!fixture.installed("sample").join("overflow").exists());
    Ok(())
}

#[test]
fn rejects_oversized_manifest_ui_and_other_files() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    let plugin_json = source.join("plugin.json");
    let manifest = fs::read(&plugin_json)?;
    fs::File::options()
        .write(true)
        .open(&plugin_json)?
        .set_len(MAX_MANIFEST_BYTES + 1)?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "FILE_TOO_LARGE",
    );
    fs::write(plugin_json, manifest)?;

    let ui = source.join("ui.js");
    fs::File::options()
        .write(true)
        .open(&ui)?
        .set_len(MAX_UI_BYTES + 1)?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "FILE_TOO_LARGE",
    );
    fs::write(ui, "restore")?;

    fs::File::create(source.join("large-file"))?.set_len(MAX_FILE_BYTES + 1)?;
    assert_code(
        fixture.host.install(local_request(&source)),
        "FILE_TOO_LARGE",
    );
    assert!(!fixture.state().exists());
    Ok(())
}

#[test]
fn enforces_maximum_recorded_revision_and_keeps_tombstones() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    fixture.host.install(local_request(&source))?;
    let mut state: Value = serde_json::from_slice(&fs::read(fixture.state())?)?;
    state["revisions"]["sample"] = json!(7);
    write_json(&fixture.state(), &state)?;
    let stale = fixture
        .host
        .verify_trusted_for_cdp_inject("sample", 1, None, None)
        .err()
        .ok_or("stale revision accepted")?;
    assert_eq!(stale.code, "REVISION_STALE");
    assert_eq!(stale.revision, Some(7));
    assert!(
        fixture
            .host
            .is_trusted_for_cdp_inject("sample", 7, None, None)
    );
    assert_eq!(fixture.host.set_enabled("sample", false)?.revision, 8);
    assert!(
        !fixture
            .host
            .is_trusted_for_cdp_inject("sample", 8, None, None)
    );
    assert_eq!(fixture.host.set_enabled("sample", true)?.revision, 9);
    assert_eq!(fixture.host.uninstall("sample")?.revision, 10);
    assert_eq!(fixture.host.install(local_request(&source))?.revision, 11);
    Ok(())
}

#[test]
fn rejects_tampered_ui_and_excludes_it_from_single_and_multi_bundles() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    fixture.host.install(local_request(&source))?;
    let ok = fixture.host.get_ui_bundle(Some("sample"))?;
    assert_eq!(ok.plugins.len(), 1);
    assert_eq!(
        ok.plugin.as_ref().and_then(Option::as_ref),
        ok.plugins.first()
    );
    fs::write(fixture.installed("sample").join("ui.js"), "other\n")?;
    assert_code(
        fixture
            .host
            .verify_trusted_for_cdp_inject("sample", 1, None, None),
        "PLUGIN_HASH_MISMATCH",
    );
    assert!(fixture.host.get_ui_bundle(None)?.plugins.is_empty());
    assert_eq!(
        fixture.host.get_ui_bundle(Some("sample"))?.plugin,
        Some(None)
    );
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn replaces_installed_tree_and_advances_pinned_version_and_hash() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    let obsolete = source.join("obsolete");
    fs::write(&obsolete, "old file")?;
    let first = fixture.host.install(local_request(&source))?;
    fs::remove_file(obsolete)?;
    write_json(
        &source.join("plugin.json"),
        &json!({"id": "sample", "version": "2.0.0", "ui": "ui.js"}),
    )?;
    fs::write(source.join("ui.js"), "new release")?;

    let second = fixture.host.install(local_request(&source))?;
    assert_eq!(second.revision, 2);
    assert_ne!(first.ui_sha256, second.ui_sha256);
    assert!(!fixture.installed("sample").join("obsolete").exists());
    let trusted = fixture.host.verify_trusted_for_cdp_inject(
        "sample",
        2,
        Some("2.0.0"),
        second.ui_sha256.as_deref(),
    )?;
    assert_eq!(trusted.script.code, "new release");
    Ok(())
}

#[test]
fn fails_closed_for_missing_local_pins_and_revoked_admin_approval() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    fixture.host.install(local_request(&source))?;
    let original: Value = serde_json::from_slice(&fs::read(fixture.state())?)?;
    for (field, value, code) in [
        ("version", Value::Null, "PLUGIN_VERSION_MISMATCH"),
        ("uiSha256", Value::Null, "PLUGIN_HASH_MISMATCH"),
        ("adminApproved", Value::Bool(false), "PLUGIN_NOT_TRUSTED"),
        ("source", json!("official"), "PLUGIN_NOT_TRUSTED"),
    ] {
        let mut modified = original.clone();
        modified["plugins"]["sample"][field] = value;
        write_json(&fixture.state(), &modified)?;
        assert_code(
            fixture
                .host
                .verify_trusted_for_cdp_inject("sample", 1, None, None),
            code,
        );
    }
    Ok(())
}

#[test]
fn backend_only_plugin_can_install_without_becoming_a_ui_script() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    write_json(
        &source.join("plugin.json"),
        &json!({"id": "sample", "backend": "./backend.cjs", "ui": "missing/ui.js"}),
    )?;
    fs::write(source.join("backend.cjs"), "hello")?;
    let installed = fixture.host.install(local_request(&source))?;
    assert!(installed.ui_sha256.is_none());
    let plugin = installed.plugin.ok_or("expected installed plugin")?;
    assert!(plugin.has_backend);
    assert!(!plugin.has_ui);
    assert_code(
        fixture
            .host
            .verify_trusted_for_cdp_inject("sample", 1, None, None),
        "PLUGIN_UI_NOT_FOUND",
    );
    Ok(())
}

#[test]
fn corrupt_state_is_explicit_and_cannot_be_overwritten() -> TestResult {
    let fixture = Fixture::new()?;
    make_plugin(
        &fixture.builtin.join("t3-hub-memory"),
        "t3-hub-memory",
        true,
    )?;
    for corrupt in [
        "{broken",
        "[]",
        "null",
        r#"{"plugins":[]}"#,
        r#"{"version":2}"#,
    ] {
        fs::write(fixture.state(), corrupt)?;
        let list = fixture.host.list()?;
        assert_eq!(list.state_status, StateStatus::Corrupt);
        assert_eq!(list.code, Some("PLUGIN_STATE_CORRUPT"));
        assert!(!list.ok);
        assert_eq!(list.catalog.len(), 1);
        assert!(list.installed.is_empty());
        assert_code(
            fixture.host.install(by_id("t3-hub-memory")),
            "PLUGIN_STATE_CORRUPT",
        );
        assert_code(
            fixture.host.set_enabled("t3-hub-memory", true),
            "PLUGIN_STATE_CORRUPT",
        );
        assert_code(
            fixture.host.uninstall("t3-hub-memory"),
            "PLUGIN_STATE_CORRUPT",
        );
        assert_code(fixture.host.get_ui_bundle(None), "PLUGIN_STATE_CORRUPT");
        assert_code(
            fixture
                .host
                .verify_trusted_for_cdp_inject("t3-hub-memory", 1, None, None),
            "PLUGIN_STATE_CORRUPT",
        );
        assert!(!fixture.host.is_memory_plugin_enabled());
        assert_eq!(fs::read_to_string(fixture.state())?, corrupt);
    }
    Ok(())
}

#[test]
fn synthesizes_legacy_memory_only_for_missing_state_and_enabled_access() -> TestResult {
    let fixture = Fixture::new()?;
    assert!(!fixture.host.is_memory_plugin_enabled());
    make_plugin(
        &fixture.builtin.join("t3-hub-memory"),
        "t3-hub-memory",
        true,
    )?;
    let access = fixture.hub.join("memory-access.json");
    for data in ["{}", r#"{"enabled":true}"#] {
        fs::write(&access, data)?;
        assert!(fixture.host.is_memory_plugin_enabled());
    }
    fs::remove_file(&access)?;
    let list = fixture.host.list()?;
    assert_eq!(list.state_status, StateStatus::Missing);
    assert_eq!(list.installed[0].revision, 1);
    assert!(
        fixture
            .host
            .is_trusted_for_cdp_inject("t3-hub-memory", 1, None, None)
    );
    assert!(!fixture.state().exists());

    fs::write(&access, r#"{"enabled":false}"#)?;
    assert!(!fixture.host.is_memory_plugin_enabled());
    assert!(fixture.host.get_ui_bundle(None)?.plugins.is_empty());
    fs::write(&access, r#"{"enabled":true}"#)?;
    assert_eq!(
        fixture.host.set_enabled("t3-hub-memory", false)?.revision,
        2
    );
    assert!(!fixture.host.is_memory_plugin_enabled());
    assert_eq!(fixture.host.set_enabled("t3-hub-memory", true)?.revision, 3);
    assert!(fixture.host.is_memory_plugin_enabled());
    Ok(())
}

#[test]
fn uninstall_preserves_user_data_builtin_and_original_local_source() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    let bundled = fixture.builtin.join("t3-hub-memory");
    make_plugin(&bundled, "t3-hub-memory", true)?;
    let data = fixture.hub.join("memory");
    fs::create_dir(&data)?;
    let note = data.join("record.md");
    fs::write(&note, "keep it")?;
    fixture.host.install(local_request(&source))?;
    assert!(fixture.host.uninstall("sample")?.data_preserved);
    assert!(!fixture.installed("sample").exists());
    assert!(source.is_dir());
    assert!(fixture.host.uninstall("t3-hub-memory")?.data_preserved);
    assert!(bundled.join("plugin.json").is_file());
    assert_eq!(fs::read_to_string(note)?, "keep it");
    assert!(!fixture.host.is_memory_plugin_enabled());
    Ok(())
}

#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn rolls_back_tree_upgrade_when_persisting_state_fails() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    fixture.host.install(local_request(&source))?;
    let mut state: Value = serde_json::from_slice(&fs::read(fixture.state())?)?;
    let overhead = serde_json::to_vec(&state)?.len();
    state["preserve"] = Value::String("x".repeat(MAX_MANIFEST_BYTES as usize - overhead - 20));
    write_json(&fixture.state(), &state)?;
    let previous_state = fs::read(fixture.state())?;
    fs::write(source.join("ui.js"), "replacement")?;

    assert_code(
        fixture.host.install(local_request(&source)),
        "PLUGIN_STATE_TOO_LARGE",
    );
    assert_eq!(fs::read(fixture.state())?, previous_state);
    assert_eq!(
        fs::read_to_string(fixture.installed("sample").join("ui.js"))?,
        "hello\n"
    );
    assert!(
        fixture
            .host
            .is_trusted_for_cdp_inject("sample", 1, None, None)
    );
    let directories = fs::read_dir(fixture.hub.join("plugins"))?.collect::<Result<Vec<_>, _>>()?;
    assert_eq!(directories.len(), 1);
    assert!(!fixture.hub.join(".plugin-tx.json").exists());
    Ok(())
}

#[cfg(unix)]
fn interrupted_install(fixture: &Fixture, had_previous: bool) -> TestResult {
    let plugins = fixture.hub.join("plugins");
    let stage = plugins.join(".stage-1-2-3");
    fs::create_dir_all(&stage)?;
    let next = stage.join("next");
    make_plugin(&next, "sample", false)?;
    fs::write(next.join("ui.js"), "replacement")?;
    let identity = fs::metadata(&next)?;
    let journal = json!({
        "operation": "install", "id": "sample",
        "revision": if had_previous { 2 } else { 1 },
        "stageDir": ".stage-1-2-3",
        "backupDir": had_previous.then_some(".stage-1-2-3/next"),
        "replacement": { "dev": identity.dev(), "ino": identity.ino() }
    });
    SafePathGuard::new(&fixture.hub)?
        .atomic_write_0600(".plugin-tx.json", &serde_json::to_vec(&journal)?)?;

    let target = fixture.installed("sample");
    if had_previous {
        fs::rename(&target, stage.join("old"))?;
    }
    fs::rename(&next, &target)?;
    if had_previous {
        fs::rename(stage.join("old"), next)?;
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn startup_rolls_back_an_interrupted_plugin_upgrade() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    fixture.host.install(local_request(&source))?;
    let state = fs::read(fixture.state())?;
    interrupted_install(&fixture, true)?;

    let reopened = PluginHost::new(&fixture.hub, &fixture.builtin);
    assert!(!fixture.hub.join(".plugin-tx.json").exists());
    assert!(!fixture.hub.join("plugins/.stage-1-2-3").exists());
    assert_eq!(fs::read(fixture.state())?, state);
    assert_eq!(
        fs::read_to_string(fixture.installed("sample").join("ui.js"))?,
        "hello\n"
    );
    assert!(reopened.is_trusted_for_cdp_inject("sample", 1, None, None));
    Ok(())
}

#[cfg(unix)]
#[test]
fn live_host_recovers_an_interrupted_first_install_before_listing() -> TestResult {
    let fixture = Fixture::new()?;
    interrupted_install(&fixture, false)?;

    let list = fixture.host.list()?;
    assert!(list.installed.is_empty());
    assert!(!fixture.installed("sample").exists());
    assert!(!fixture.hub.join("plugins/.stage-1-2-3").exists());
    assert!(!fixture.hub.join(".plugin-tx.json").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn startup_rolls_forward_a_committed_plugin_upgrade() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    fixture.host.install(local_request(&source))?;
    interrupted_install(&fixture, true)?;
    let mut state: Value = serde_json::from_slice(&fs::read(fixture.state())?)?;
    state["revisions"]["sample"] = json!(2);
    state["plugins"]["sample"]["revision"] = json!(2);
    state["plugins"]["sample"]["uiSha256"] = json!(t3_core::sha256_hex(b"replacement"));
    write_json(&fixture.state(), &state)?;

    let reopened = PluginHost::new(&fixture.hub, &fixture.builtin);
    assert!(!fixture.hub.join(".plugin-tx.json").exists());
    assert!(!fixture.hub.join("plugins/.stage-1-2-3").exists());
    assert_eq!(
        fs::read_to_string(fixture.installed("sample").join("ui.js"))?,
        "replacement"
    );
    assert!(reopened.is_trusted_for_cdp_inject("sample", 2, None, None));
    Ok(())
}

#[test]
fn startup_recovers_an_interrupted_uninstall_using_the_revision_tombstone() -> TestResult {
    for committed in [false, true] {
        let fixture = Fixture::new()?;
        let source = fixture.local("sample")?;
        fixture.host.install(local_request(&source))?;
        let stage = fixture.hub.join("plugins/.stage-1-2-3");
        fs::create_dir(&stage)?;
        let journal = json!({
            "operation": "uninstall", "id": "sample", "revision": 2,
            "stageDir": ".stage-1-2-3", "backupDir": ".stage-1-2-3/previous",
            "replacement": null
        });
        SafePathGuard::new(&fixture.hub)?
            .atomic_write_0600(".plugin-tx.json", &serde_json::to_vec(&journal)?)?;
        fs::rename(fixture.installed("sample"), stage.join("previous"))?;
        if committed {
            let mut state: Value = serde_json::from_slice(&fs::read(fixture.state())?)?;
            state["revisions"]["sample"] = json!(2);
            state["plugins"] = json!({});
            write_json(&fixture.state(), &state)?;
        }

        let reopened = PluginHost::new(&fixture.hub, &fixture.builtin);
        assert!(!fixture.hub.join(".plugin-tx.json").exists());
        assert!(!stage.exists());
        assert_eq!(fixture.installed("sample").is_dir(), !committed);
        assert_eq!(
            reopened.is_trusted_for_cdp_inject("sample", 1, None, None),
            !committed
        );
    }
    Ok(())
}

#[test]
fn concurrent_mutations_serialize_the_revision_updates() -> TestResult {
    let fixture = Fixture::new()?;
    let source = fixture.local("sample")?;
    fixture.host.install(local_request(&source))?;
    let mut revisions = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|index| {
                let host = &fixture.host;
                scope.spawn(move || host.set_enabled("sample", index % 2 == 0))
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join())
            .collect::<Vec<_>>()
    })
    .into_iter()
    .map(|joined| {
        joined
            .map_err(|_| "mutation thread failed")
            .and_then(|result| {
                result
                    .map(|response| response.revision)
                    .map_err(|_| "mutation failed")
            })
    })
    .collect::<Result<Vec<_>, _>>()?;
    revisions.sort_unstable();
    assert_eq!(revisions, (2..=9).collect::<Vec<_>>());
    assert_eq!(fixture.host.list()?.installed[0].revision, 9);
    Ok(())
}
