use std::fs::{self, DirBuilder, Metadata};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

use serde::{Deserialize, Serialize};
use t3_core::{SafePathGuard, T3Error, copy_tree_safe};

use crate::state::State;
use crate::{
    MAX_FILE_BYTES, MAX_PLUGIN_TREE_DEPTH, MAX_PLUGIN_TREE_FILES, PluginError, PluginResult,
    is_missing, validate_plugin_id,
};

static STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const JOURNAL_FILE: &str = ".plugin-tx.json";
const MAX_JOURNAL_BYTES: u64 = 4096;

pub(crate) fn open_directory(path: &Path, create: bool) -> PluginResult<Option<SafePathGuard>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !create {
                return Ok(None);
            }
            private_directory(path, true)?;
            fs::symlink_metadata(path).map_err(PluginError::filesystem)?
        }
        Err(error) => return Err(PluginError::filesystem(error)),
    };
    if metadata.is_symlink() {
        return Err(PluginError::new("SYMLINK_ESCAPE", "symlink_escape"));
    }
    if !metadata.is_dir() {
        return Err(PluginError::new(
            "UNSAFE_PLUGIN_DIRECTORY",
            "unsafe_plugin_directory",
        ));
    }

    let guard = SafePathGuard::new(path).map_err(PluginError::filesystem)?;
    if !matches_directory(&metadata, &guard) {
        return Err(PluginError::new(
            "UNSAFE_PLUGIN_DIRECTORY",
            "unsafe_plugin_directory",
        ));
    }
    Ok(Some(guard))
}

pub(crate) fn required_directory(path: &Path, create: bool) -> PluginResult<SafePathGuard> {
    open_directory(path, create)?
        .ok_or_else(|| PluginError::new("DIRECTORY_NOT_FOUND", "dir_not_found"))
}

#[cfg(unix)]
pub(crate) fn user_directory(
    hub: &SafePathGuard,
    path: &Path,
    create: bool,
) -> PluginResult<Option<SafePathGuard>> {
    let (_, dev, ino) = match hub.open_verified_dir(path, create) {
        Ok(dir) => dir,
        Err(error) if crate::is_missing(&error) && !create => return Ok(None),
        Err(error) => return Err(PluginError::filesystem(error)),
    };
    let guard = required_directory(&hub.anchor().join(path), false)?;
    if (guard.dev(), guard.ino()) != (dev, ino) {
        return Err(PluginError::new(
            "UNSAFE_PLUGIN_DIRECTORY",
            "unsafe_plugin_directory",
        ));
    }
    Ok(Some(guard))
}

#[cfg(not(unix))]
pub(crate) fn user_directory(
    hub: &SafePathGuard,
    path: &Path,
    create: bool,
) -> PluginResult<Option<SafePathGuard>> {
    let path = hub
        .assert_no_symlink_segments(path, true)
        .map_err(PluginError::filesystem)?;
    open_directory(&path, create)
}

fn matches_directory(metadata: &Metadata, guard: &SafePathGuard) -> bool {
    if !metadata.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        (metadata.dev(), metadata.ino()) == (guard.dev(), guard.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = guard;
        true
    }
}

fn check_live_root(guard: &SafePathGuard) -> PluginResult<()> {
    let mut ancestors = guard.anchor().ancestors();
    if ancestors.all(|path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()))
        && fs::symlink_metadata(guard.anchor())
            .is_ok_and(|metadata| matches_directory(&metadata, guard))
    {
        Ok(())
    } else {
        Err(PluginError::new(
            "UNSAFE_PLUGIN_DIRECTORY",
            "unsafe_plugin_directory",
        ))
    }
}

fn private_directory(path: &Path, recursive: bool) -> PluginResult<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path).map_err(PluginError::filesystem)
}

/// A private sibling stage used while holding the state lock. The previous
/// installation stays recoverable until the state file has been committed.
pub(crate) struct TreeTransaction<'a> {
    root: &'a SafePathGuard,
    stage: SafePathGuard,
    stage_dir: String,
    journaled: bool,
}

impl<'a> TreeTransaction<'a> {
    pub fn new(root: &'a SafePathGuard) -> PluginResult<Self> {
        check_live_root(root)?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(PluginError::filesystem)?;
        let seq = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let stage_dir = format!(".stage-{}-{}-{seq}", std::process::id(), time.as_nanos());
        let stage_path = root.anchor().join(&stage_dir);
        private_directory(&stage_path, false)?;
        let stage = required_directory(&stage_path, false)?;
        Ok(Self {
            root,
            stage,
            stage_dir,
            journaled: false,
        })
    }

    pub fn copy_from(&self, source: &SafePathGuard) -> PluginResult<&SafePathGuard> {
        check_live_root(self.root)?;
        check_live_root(&self.stage)?;
        check_live_root(source)?;
        let next = self.stage.anchor().join("next");
        private_directory(&next, false)?;
        copy_tree_safe(
            source.anchor(),
            &next,
            MAX_PLUGIN_TREE_FILES,
            MAX_FILE_BYTES,
            MAX_PLUGIN_TREE_DEPTH,
        )
        .map_err(copy_error)?;
        check_live_root(source)?;
        check_live_root(&self.stage)?;
        Ok(&self.stage)
    }

    pub fn finish(
        &mut self,
        hub: &SafePathGuard,
        id: &str,
        revision: u64,
        replace: bool,
        commit: impl FnOnce() -> PluginResult<()>,
    ) -> PluginResult<()> {
        check_live_root(self.root)?;
        check_live_root(&self.stage)?;
        let has_previous = exists_directory(self.root, id)?;
        let dest = (self.root, id);
        let staged = (&self.stage, if replace { "next" } else { "previous" });
        let journal = TreeJournal {
            id: id.to_owned(),
            revision,
            operation: if replace {
                TreeOperation::Install
            } else {
                TreeOperation::Uninstall
            },
            stage_dir: self.stage_dir.clone(),
            backup_dir: has_previous.then(|| format!("{}/{}", self.stage_dir, staged.1)),
            replacement: if replace {
                directory_identity(&self.stage, "next")?
            } else {
                None
            },
        };
        sync_directories(self.root, &self.stage)?;
        journal.write(hub)?;
        self.journaled = true;

        let (from, to) = if replace {
            (staged, dest)
        } else {
            (dest, staged)
        };
        let result = (|| {
            if replace || has_previous {
                move_entry(from, to, replace && has_previous)?;
                sync_directories(self.root, &self.stage)?;
            }
            commit()
        })();
        if let Err(error) = result {
            if let Err(rollback_error) = journal.recover(hub, self.root) {
                return Err(
                    PluginError::new("PLUGIN_ROLLBACK_FAILED", "plugin_rollback_failed")
                        .with_detail(format!("{error}; rollback: {rollback_error}")),
                );
            }
            return Err(error);
        }

        // A committed mutation stays successful if cleanup needs another attempt.
        let _ = journal.cleanup(hub, self.root, Some(&self.stage));
        Ok(())
    }
}

impl Drop for TreeTransaction<'_> {
    fn drop(&mut self) {
        if !self.journaled && check_live_root(&self.stage).is_ok() {
            let _ = fs::remove_dir_all(self.stage.anchor());
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum TreeOperation {
    Install,
    Uninstall,
}

#[derive(Deserialize, PartialEq, Serialize)]
struct DirectoryIdentity {
    dev: u64,
    ino: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TreeJournal {
    operation: TreeOperation,
    id: String,
    revision: u64,
    stage_dir: String,
    backup_dir: Option<String>,
    replacement: Option<DirectoryIdentity>,
}

impl TreeJournal {
    pub fn read(hub: &SafePathGuard) -> PluginResult<Option<Self>> {
        let bytes = match hub.read_regular_limited(JOURNAL_FILE, MAX_JOURNAL_BYTES) {
            Ok(bytes) => bytes,
            Err(error) if is_missing(&error) => return Ok(None),
            Err(error) => return Err(journal_error().with_detail(error)),
        };
        let journal: Self =
            serde_json::from_slice(&bytes).map_err(|error| journal_error().with_detail(error))?;
        let valid_stage = journal
            .stage_dir
            .strip_prefix(".stage-")
            .is_some_and(|name| {
                let mut parts = name.split('-');
                parts.clone().count() == 3
                    && parts.all(|part| {
                        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                    })
            });
        let install = journal.operation == TreeOperation::Install;
        let backup_leaf = if install { "next" } else { "previous" };
        if !valid_stage
            || !validate_plugin_id(&journal.id)
            || journal.revision == 0
            || journal
                .backup_dir
                .as_ref()
                .is_some_and(|backup| *backup != format!("{}/{backup_leaf}", journal.stage_dir))
            || journal.replacement.is_some() != (cfg!(unix) && install)
        {
            return Err(journal_error());
        }
        Ok(Some(journal))
    }

    fn write(&self, hub: &SafePathGuard) -> PluginResult<()> {
        let bytes = serde_json::to_vec(self).map_err(PluginError::filesystem)?;
        hub.atomic_write_0600(JOURNAL_FILE, &bytes)
            .map_err(PluginError::filesystem)
    }

    pub fn recover(&self, hub: &SafePathGuard, root: &SafePathGuard) -> PluginResult<()> {
        let state = State::read(Some(hub))?.unwrap_or_default();
        let install = self.operation == TreeOperation::Install;
        let stage = user_directory(root, Path::new(&self.stage_dir), false)?;
        if !state.tree_commit_matches(&self.id, self.revision, install) {
            if state.revision(&self.id) >= self.revision {
                return Err(journal_error());
            }
            self.restore_tree(root, stage.as_ref())?;
        }
        self.cleanup(hub, root, stage.as_ref())
    }

    fn restore_tree(
        &self,
        root: &SafePathGuard,
        stage: Option<&SafePathGuard>,
    ) -> PluginResult<()> {
        let dest = (root, self.id.as_str());
        let has_destination = exists_directory(root, &self.id)?;
        let had_previous = self.backup_dir.is_some();
        match self.operation {
            TreeOperation::Install => {
                // An upgrade exchanges two directories atomically. The new tree's
                // identity tells an interrupted exchange from an untouched stage.
                let published = if let Some(replacement) = &self.replacement {
                    directory_identity(root, &self.id)?.as_ref() == Some(replacement)
                } else {
                    has_destination && !had_previous
                };
                if published {
                    let stage = stage.ok_or_else(journal_error)?;
                    if exists_directory(stage, "next")? != had_previous {
                        return Err(journal_error());
                    }
                    move_entry(dest, (stage, "next"), had_previous)?;
                } else if had_previous != has_destination {
                    return Err(journal_error());
                }
            }
            TreeOperation::Uninstall => {
                if let Some(stage) = stage
                    && exists_directory(stage, "previous")?
                {
                    if has_destination || !had_previous {
                        return Err(journal_error());
                    }
                    move_entry((stage, "previous"), dest, false)?;
                } else if had_previous != has_destination {
                    return Err(journal_error());
                }
            }
        }
        if let Some(stage) = stage {
            sync_directories(root, stage)?;
        }
        Ok(())
    }

    fn cleanup(
        &self,
        hub: &SafePathGuard,
        root: &SafePathGuard,
        stage: Option<&SafePathGuard>,
    ) -> PluginResult<()> {
        if let Some(stage) = stage {
            check_live_root(stage)?;
            fs::remove_dir_all(stage.anchor()).map_err(PluginError::filesystem)?;
        }
        sync_directory(root)?;
        hub.remove_file_safe(JOURNAL_FILE)
            .map_err(PluginError::filesystem)
    }
}

fn journal_error() -> PluginError {
    PluginError::new("PLUGIN_JOURNAL_INVALID", "plugin_journal_invalid")
}

#[cfg(unix)]
fn directory_identity(root: &SafePathGuard, name: &str) -> PluginResult<Option<DirectoryIdentity>> {
    match root.open_verified_dir(Path::new(name), false) {
        Ok((_, dev, ino)) => Ok(Some(DirectoryIdentity { dev, ino })),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(PluginError::filesystem(error)),
    }
}

#[cfg(not(unix))]
fn directory_identity(
    _root: &SafePathGuard,
    _name: &str,
) -> PluginResult<Option<DirectoryIdentity>> {
    Ok(None)
}

fn sync_directories(root: &SafePathGuard, stage: &SafePathGuard) -> PluginResult<()> {
    sync_directory(stage)?;
    sync_directory(root)
}

#[cfg(unix)]
fn sync_directory(guard: &SafePathGuard) -> PluginResult<()> {
    let (directory, _, _) = guard
        .open_verified_dir(Path::new(""), false)
        .map_err(PluginError::filesystem)?;
    fs::File::from(directory)
        .sync_all()
        .map_err(PluginError::filesystem)
}

#[cfg(not(unix))]
fn sync_directory(_guard: &SafePathGuard) -> PluginResult<()> {
    Ok(())
}

#[cfg(unix)]
fn exists_directory(root: &SafePathGuard, name: &str) -> PluginResult<bool> {
    match root.open_verified_dir(Path::new(name), false) {
        Ok(_) => Ok(true),
        Err(error) if crate::is_missing(&error) => Ok(false),
        Err(error) => Err(PluginError::new(
            "UNSAFE_PLUGIN_DESTINATION",
            "unsafe_plugin_destination",
        )
        .with_detail(error)),
    }
}

#[cfg(not(unix))]
fn exists_directory(root: &SafePathGuard, name: &str) -> PluginResult<bool> {
    match fs::symlink_metadata(root.anchor().join(name)) {
        Ok(metadata) if metadata.is_dir() && !metadata.is_symlink() => Ok(true),
        Ok(_) => Err(PluginError::new(
            "UNSAFE_PLUGIN_DESTINATION",
            "unsafe_plugin_destination",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(PluginError::filesystem(error)),
    }
}

#[cfg(unix)]
fn move_entry(
    from: (&SafePathGuard, &str),
    to: (&SafePathGuard, &str),
    exchange: bool,
) -> PluginResult<()> {
    use std::ffi::{CString, c_char, c_int};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn renameat(from_fd: c_int, from: *const c_char, to_fd: c_int, to: *const c_char) -> c_int;
    }

    let (from_directory, from_leaf) = from
        .0
        .open_parent_dirfd(Path::new(from.1), false)
        .map_err(PluginError::filesystem)?;
    let (to_directory, to_leaf) =
        to.0.open_parent_dirfd(Path::new(to.1), false)
            .map_err(PluginError::filesystem)?;
    let from_name = CString::new(from_leaf.as_bytes()).map_err(PluginError::filesystem)?;
    let to_name = CString::new(to_leaf.as_bytes()).map_err(PluginError::filesystem)?;
    if exchange {
        return exchange_entries(&from_directory, &from_name, &to_directory, &to_name);
    }
    // SAFETY: The directory descriptors and NUL-terminated names remain live
    // for the call. The names are single components validated by the host.
    let result = unsafe {
        renameat(
            from_directory.as_raw_fd(),
            from_name.as_ptr(),
            to_directory.as_raw_fd(),
            to_name.as_ptr(),
        )
    };
    rename_result(result)
}

#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
fn exchange_entries(
    from_directory: &std::os::fd::OwnedFd,
    from: &std::ffi::CStr,
    to_directory: &std::os::fd::OwnedFd,
    to: &std::ffi::CStr,
) -> PluginResult<()> {
    use std::ffi::{c_char, c_int, c_uint};
    use std::os::fd::AsRawFd;

    // Both platform APIs expose the same C signature and exchange flag value.
    // Use an atomic exchange so a published plugin directory is never absent
    // during an upgrade, and the old tree remains available for rollback.
    unsafe extern "C" {
        #[cfg_attr(target_os = "macos", link_name = "renameatx_np")]
        #[cfg_attr(target_os = "linux", link_name = "renameat2")]
        fn exchange_at(
            from_fd: c_int,
            from: *const c_char,
            to_fd: c_int,
            to: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }
    const EXCHANGE: c_uint = 2;
    // SAFETY: Both owned directory descriptors remain live. CStr supplies
    // valid NUL-terminated names for the duration of this call.
    let result = unsafe {
        exchange_at(
            from_directory.as_raw_fd(),
            from.as_ptr(),
            to_directory.as_raw_fd(),
            to.as_ptr(),
            EXCHANGE,
        )
    };
    rename_result(result)
}

// Older musl toolchains provide syscall but lack the renameat2 wrapper.
#[cfg(all(
    target_os = "linux",
    target_env = "musl",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
fn exchange_entries(
    from_directory: &std::os::fd::OwnedFd,
    from: &std::ffi::CStr,
    to_directory: &std::os::fd::OwnedFd,
    to: &std::ffi::CStr,
) -> PluginResult<()> {
    use std::ffi::{c_long, c_uint};
    use std::os::fd::AsRawFd;

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
    }
    #[cfg(target_arch = "aarch64")]
    const RENAMEAT2: c_long = 276;
    #[cfg(target_arch = "x86_64")]
    const RENAMEAT2: c_long = 316;
    const RENAME_EXCHANGE: c_uint = 2;
    // SAFETY: These are the Linux renameat2 arguments in syscall order. The
    // file descriptors and NUL-terminated names stay valid for the call.
    let result = unsafe {
        syscall(
            RENAMEAT2,
            from_directory.as_raw_fd(),
            from.as_ptr(),
            to_directory.as_raw_fd(),
            to.as_ptr(),
            RENAME_EXCHANGE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(PluginError::filesystem(io::Error::last_os_error()))
    }
}

#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        all(target_os = "linux", target_env = "gnu"),
        all(
            target_os = "linux",
            target_env = "musl",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ))
))]
fn exchange_entries(
    _from_directory: &std::os::fd::OwnedFd,
    _from: &std::ffi::CStr,
    _to_directory: &std::os::fd::OwnedFd,
    _to: &std::ffi::CStr,
) -> PluginResult<()> {
    Err(exchange_unsupported())
}

#[cfg(unix)]
fn rename_result(result: std::ffi::c_int) -> PluginResult<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(PluginError::filesystem(io::Error::last_os_error()))
    }
}

#[cfg(not(any(
    target_os = "macos",
    all(target_os = "linux", target_env = "gnu"),
    all(
        target_os = "linux",
        target_env = "musl",
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
)))]
fn exchange_unsupported() -> PluginError {
    PluginError::new("PLUGIN_EXCHANGE_UNSUPPORTED", "plugin_exchange_unsupported")
}

#[cfg(not(unix))]
fn move_entry(
    from: (&SafePathGuard, &str),
    to: (&SafePathGuard, &str),
    exchange: bool,
) -> PluginResult<()> {
    if exchange {
        return Err(exchange_unsupported());
    }
    check_live_root(from.0)?;
    check_live_root(to.0)?;
    fs::rename(from.0.anchor().join(from.1), to.0.anchor().join(to.1))
        .map_err(PluginError::filesystem)
}

fn copy_error(error: T3Error) -> PluginError {
    match &error {
        T3Error::SymlinkEscape { .. } => PluginError::new("SYMLINK_ESCAPE", "symlink_escape"),
        T3Error::FileTooLarge { .. } => PluginError::new("FILE_TOO_LARGE", "file_too_large"),
        // t3-core currently conveys tree bounds through T3Error::Other.
        T3Error::Other(detail) if detail.starts_with("directory depth ") => {
            PluginError::new("PLUGIN_TREE_TOO_DEEP", "plugin_tree_too_deep")
        }
        T3Error::Other(detail) if detail.starts_with("file count ") => {
            PluginError::new("TOO_MANY_PLUGIN_FILES", "too_many_plugin_files")
        }
        _ => PluginError::new("PLUGIN_COPY_FAILED", "copy_failed"),
    }
    .with_detail(error)
}
