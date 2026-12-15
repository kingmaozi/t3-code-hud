//! Managed Markdown block validation, lossless block composition, symlink
//! guards, and atomic file primitives for `t3-hub sync`.

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use t3_core::{SafePathGuard, T3Error, T3Result, sha256_hex};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

/// Opening marker for the Hub-managed orchestration directive block.
pub const ORCHESTRATOR_START: &str = "<!-- T3_HUB_ORCHESTRATOR_START -->";
/// Closing marker for the Hub-managed orchestration directive block.
pub const ORCHESTRATOR_END: &str = "<!-- T3_HUB_ORCHESTRATOR_END -->";

/// Opening marker for the global subagent routing table block.
pub const GLOBAL_SUBAGENTS_START: &str = "<!-- t3-hub-subagents:start -->";
/// Closing marker for the global subagent routing table block.
pub const GLOBAL_SUBAGENTS_END: &str = "<!-- t3-hub-subagents:end -->";

/// Opening marker for the project subagent routing table block.
pub const PROJECT_SUBAGENTS_START: &str = "<!-- t3-hub-project-subagents:start -->";
/// Closing marker for the project subagent routing table block.
pub const PROJECT_SUBAGENTS_END: &str = "<!-- t3-hub-project-subagents:end -->";

/// The three managed block marker pairs recognized in host rule documents.
pub const MANAGED_BLOCK_PAIRS: [(&str, &str); 3] = [
    (ORCHESTRATOR_START, ORCHESTRATOR_END),
    (GLOBAL_SUBAGENTS_START, GLOBAL_SUBAGENTS_END),
    (PROJECT_SUBAGENTS_START, PROJECT_SUBAGENTS_END),
];

/// Subagent table markers forbidden inside custom orchestrator directives.
pub const RESERVED_ROLE_MARKERS: [&str; 4] = [
    GLOBAL_SUBAGENTS_START,
    GLOBAL_SUBAGENTS_END,
    PROJECT_SUBAGENTS_START,
    PROJECT_SUBAGENTS_END,
];

/// Maximum size in bytes accepted when reading host rule / skill / agent files (2 MiB).
pub const MAX_RULE_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Default permissions for newly created Markdown rule / skill / agent files.
pub const DEFAULT_MARKDOWN_MODE: u32 = 0o644;

/// CAS snapshot of a target file prior to or immediately after a sync write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    /// Whether the file existed at snapshot time.
    pub exists: bool,
    /// Filesystem device identifier (`Some` on Unix when `exists == true`).
    pub dev: Option<u64>,
    /// Filesystem inode number (`Some` on Unix when `exists == true`).
    pub ino: Option<u64>,
    /// POSIX permission bits (`0o777` mask, `Some` on Unix when `exists == true`).
    pub mode: Option<u32>,
    /// SHA-256 hex digest of the file bytes (empty digest when `exists == false`).
    pub sha256: String,
    /// Validated UTF-8 text contents (empty when `exists == false`).
    pub text: String,
}

impl FileSnapshot {
    /// Returns a snapshot representing a non-existent file.
    #[must_use]
    pub fn missing() -> Self {
        Self {
            exists: false,
            dev: None,
            ino: None,
            mode: None,
            sha256: sha256_hex(b""),
            text: String::new(),
        }
    }

    /// Returns `true` when `self` still matches the expected CAS identity.
    #[must_use]
    pub fn matches_cas(&self, expected: &Self) -> bool {
        if self.exists != expected.exists {
            return false;
        }
        if !self.exists {
            return true;
        }
        self.dev == expected.dev && self.ino == expected.ino && self.sha256 == expected.sha256
    }
}

fn validate_single_pair(text: &str, start: &str, end: &str) -> T3Result<Option<(usize, usize)>> {
    let s_idx = text.find(start);
    let e_idx = text.find(end);
    match (s_idx, e_idx) {
        (None, None) => Ok(None),
        (Some(s), Some(e)) => {
            if e < s
                || text[s + start.len()..].contains(start)
                || text[e + end.len()..].contains(end)
            {
                return Err(T3Error::Protocol(format!(
                    "managed block markers are incomplete, reversed, or duplicated: {start} / {end}"
                )));
            }
            Ok(Some((s, e + end.len())))
        }
        _ => Err(T3Error::Protocol(format!(
            "managed block markers are incomplete (half-pair): {start} / {end}"
        ))),
    }
}

/// Returns the exact marked span, excluding surrounding user prose and line endings.
pub(super) fn marked_span<'a>(text: &'a str, start: &str, end: &str) -> T3Result<Option<&'a str>> {
    Ok(validate_single_pair(text, start, end)?.map(|(s, e)| &text[s..e]))
}

/// Validates every pair in [`MANAGED_BLOCK_PAIRS`] inside `text`.
///
/// Rejects half-pairs, reversed markers, duplicate start/end markers, and
/// nested or overlapping managed blocks.
pub fn validate_all_managed_blocks(text: &str) -> T3Result<()> {
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(MANAGED_BLOCK_PAIRS.len());
    for (start, end) in MANAGED_BLOCK_PAIRS {
        if let Some(range) = validate_single_pair(text, start, end)? {
            ranges.push(range);
        }
    }
    ranges.sort_by_key(|&(s, _)| s);
    for pair in ranges.windows(2) {
        if pair[1].0 < pair[0].1 {
            return Err(T3Error::Protocol(
                "managed blocks must not be nested or overlapping".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Replaces only the byte slice bounded by `start_marker..=end_marker` inside
/// `existing`, preserving every byte outside the markers verbatim.
///
/// - When the markers are absent and `block` is `Some(b)` (non-empty), appends
///   `b` separated by at most one blank line while keeping `existing` intact.
/// - When the resulting document is byte-for-byte identical to `existing`,
///   returns `Ok(None)` so callers skip unnecessary writes (idempotent no-op).
/// - Validates all managed blocks before and after composition.
pub fn compose_managed_block(
    existing: &str,
    block: Option<&str>,
    start_marker: &str,
    end_marker: &str,
) -> T3Result<Option<String>> {
    validate_all_managed_blocks(existing)?;
    let pair_range = validate_single_pair(existing, start_marker, end_marker)?;
    let block_non_empty = block.filter(|b| !b.is_empty());

    let next = match (pair_range, block_non_empty) {
        (None, None) => return Ok(None),
        (None, Some(b)) => {
            let mut out = String::with_capacity(existing.len() + b.len() + 2);
            out.push_str(existing);
            if !existing.is_empty() {
                if !existing.ends_with('\n') {
                    out.push('\n');
                }
                if !existing.ends_with("\n\n") {
                    out.push('\n');
                }
            }
            out.push_str(b);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out
        }
        (Some((s_idx, e_end)), None) => {
            let before = &existing[..s_idx];
            let mut after = &existing[e_end..];
            if let Some(stripped) = after.strip_prefix("\r\n") {
                after = stripped;
            } else if let Some(stripped) = after.strip_prefix('\n') {
                after = stripped;
            }
            let mut out = String::with_capacity(before.len() + after.len());
            out.push_str(before);
            out.push_str(after);
            out
        }
        (Some((s_idx, e_end)), Some(b)) => {
            let before = &existing[..s_idx];
            let after = &existing[e_end..];
            let b_core = b.trim_end_matches(['\r', '\n']);
            let mut out = String::with_capacity(before.len() + b_core.len() + after.len() + 1);
            out.push_str(before);
            out.push_str(b_core);
            if after.is_empty() {
                out.push('\n');
            } else {
                out.push_str(after);
            }
            out
        }
    };

    validate_all_managed_blocks(&next)?;
    if next == existing {
        Ok(None)
    } else {
        Ok(Some(next))
    }
}

/// Composes the Hub orchestrator directive block while enforcing legacy
/// `<SUBAGENT-STOP>` boundary safety.
///
/// Rejects documents that contain a known `<SUBAGENT-STOP>` header outside
/// `T3_HUB_ORCHESTRATOR_START/END` markers, and strips any legacy duplicate
/// stop header placed immediately adjacent to an existing orchestrator block.
pub fn compose_orchestrator_block(
    existing: &str,
    directive: Option<&str>,
    known_stop_headers: &[&str],
) -> T3Result<Option<String>> {
    validate_all_managed_blocks(existing)?;
    let pair_range = validate_single_pair(existing, ORCHESTRATOR_START, ORCHESTRATOR_END)?;

    if pair_range.is_none() {
        if known_stop_headers.iter().any(|h| existing.contains(h)) {
            return Err(T3Error::Protocol(
                "found legacy <SUBAGENT-STOP> directive without managed boundary markers"
                    .to_owned(),
            ));
        }
        return compose_managed_block(existing, directive, ORCHESTRATOR_START, ORCHESTRATOR_END);
    }

    // Strip any legacy adjacent stop header placed directly before ORCHESTRATOR_START.
    let Some((s_idx, _)) = pair_range else {
        return Ok(None);
    };
    let mut prefix = &existing[..s_idx];
    let mut stripped_any = false;
    loop {
        let mut removed_round = false;
        for header in known_stop_headers {
            if let Some(without_lf) = prefix.strip_suffix('\n')
                && let Some(rest) = without_lf.strip_suffix(header)
            {
                prefix = rest;
                removed_round = true;
                stripped_any = true;
            }
        }
        if !removed_round {
            break;
        }
    }

    if !stripped_any {
        return compose_managed_block(existing, directive, ORCHESTRATOR_START, ORCHESTRATOR_END);
    }

    let mut cleaned = String::with_capacity(prefix.len() + existing.len() - s_idx);
    cleaned.push_str(prefix);
    cleaned.push_str(&existing[s_idx..]);
    match compose_managed_block(&cleaned, directive, ORCHESTRATOR_START, ORCHESTRATOR_END)? {
        Some(updated) => Ok(if updated == existing {
            None
        } else {
            Some(updated)
        }),
        None => Ok(if cleaned == existing {
            None
        } else {
            Some(cleaned)
        }),
    }
}

#[cfg(target_os = "macos")]
fn is_macos_system_alias(link_path: &Path) -> bool {
    if link_path != Path::new("/tmp") && link_path != Path::new("/var") {
        return false;
    }
    let Ok(real) = fs::canonicalize(link_path) else {
        return false;
    };
    (link_path == Path::new("/tmp") && real == Path::new("/private/tmp"))
        || (link_path == Path::new("/var") && real == Path::new("/private/var"))
}

#[cfg(not(target_os = "macos"))]
fn is_macos_system_alias(_link_path: &Path) -> bool {
    false
}

/// Rejects relative paths, `..` traversal, interior NUL bytes, and any symlink
/// along the existing prefix or leaf of `path` (allowing only macOS `/tmp` and
/// `/var` system aliases).
pub fn assert_no_symlink_path(path: &Path) -> T3Result<()> {
    if !path.is_absolute() {
        return Err(T3Error::InvalidProjectScope(format!(
            "sync path must be absolute: {}",
            path.display()
        )));
    }
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(T3Error::InvalidProjectScope(format!(
            "sync path contains NUL byte: {}",
            path.display()
        )));
    }

    let mut current = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                current.push(Path::new("/"));
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(T3Error::PathOutsideRoot {
                    path: path.to_path_buf(),
                    root: PathBuf::from("/"),
                });
            }
            Component::Normal(seg) => {
                current.push(seg);
                match fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() && !is_macos_system_alias(&current) {
                            return Err(T3Error::SymlinkEscape { path: current });
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        return Ok(());
                    }
                    Err(err) => return Err(T3Error::Io(err)),
                }
            }
        }
    }
    Ok(())
}

fn split_parent_and_leaf(path: &Path) -> T3Result<(&Path, &std::ffi::OsStr)> {
    let parent = path.parent().ok_or_else(|| {
        T3Error::InvalidProjectScope(format!("path has no parent directory: {}", path.display()))
    })?;
    let leaf = path.file_name().ok_or_else(|| {
        T3Error::InvalidProjectScope(format!("path has no leaf filename: {}", path.display()))
    })?;
    Ok((parent, leaf))
}

/// Reads a regular file snapshot with symlink rejection, dirfd-pinned
/// `O_NOFOLLOW` open, bounded byte reading, and strict UTF-8 validation.
pub fn read_file_snapshot(path: &Path) -> T3Result<FileSnapshot> {
    read_file_snapshot_limited(path, MAX_RULE_FILE_BYTES)
}

/// Reads a regular file snapshot bounded to `max_bytes`.
pub fn read_file_snapshot_limited(path: &Path, max_bytes: u64) -> T3Result<FileSnapshot> {
    assert_no_symlink_path(path)?;
    let (parent, leaf) = split_parent_and_leaf(path)?;

    let guard = match SafePathGuard::open_existing_dir_no_follow(parent) {
        Ok(g) => g,
        Err(T3Error::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(FileSnapshot::missing());
        }
        Err(err) => return Err(err),
    };

    let mut file = match guard.open_regular_nofollow(Path::new(leaf)) {
        Ok(f) => f,
        Err(T3Error::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(FileSnapshot::missing());
        }
        Err(err) => return Err(err),
    };

    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a regular file: {}", path.display()),
        )));
    }
    if meta.len() > max_bytes {
        return Err(T3Error::FileTooLarge {
            path: path.to_path_buf(),
            actual: meta.len(),
            limit: max_bytes,
        });
    }

    let mut bytes = Vec::with_capacity(usize::try_from(meta.len().min(64 * 1024)).unwrap_or(0));
    file.by_ref()
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(T3Error::FileTooLarge {
            path: path.to_path_buf(),
            actual: bytes.len() as u64,
            limit: max_bytes,
        });
    }

    let sha256 = sha256_hex(&bytes);
    let text = String::from_utf8(bytes).map_err(|err| {
        T3Error::Protocol(format!(
            "file is not valid UTF-8 ({}): {err}",
            path.display()
        ))
    })?;

    #[cfg(unix)]
    let (dev, ino, mode) = (
        Some(meta.dev()),
        Some(meta.ino()),
        Some(meta.permissions().mode() & 0o777),
    );
    #[cfg(not(unix))]
    let (dev, ino, mode) = (None, None, None);

    Ok(FileSnapshot {
        exists: true,
        dev,
        ino,
        mode,
        sha256,
        text,
    })
}

/// Returns ancestor directories of `path` that do not yet exist (top-down order)
/// so transactional rollback can clean up newly created empty directories.
pub fn collect_missing_ancestor_dirs(path: &Path) -> T3Result<Vec<PathBuf>> {
    assert_no_symlink_path(path)?;
    let (parent, _) = split_parent_and_leaf(path)?;
    let mut missing = Vec::new();
    let mut cur = parent;
    loop {
        match fs::symlink_metadata(cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() && !is_macos_system_alias(cur) {
                    return Err(T3Error::SymlinkEscape {
                        path: cur.to_path_buf(),
                    });
                }
                if !meta.file_type().is_dir() && !is_macos_system_alias(cur) {
                    return Err(T3Error::Io(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        format!("ancestor is not a directory: {}", cur.display()),
                    )));
                }
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                missing.push(cur.to_path_buf());
                match cur.parent() {
                    Some(next) if next != cur => cur = next,
                    _ => break,
                }
            }
            Err(err) => return Err(T3Error::Io(err)),
        }
    }
    missing.reverse();
    Ok(missing)
}

/// Atomically writes `content` to `path` via dirfd-anchored `O_EXCL 0600` temp
/// file + `fsync` + permission restoration (`mode`) + `renameat`, rejecting
/// payloads exceeding `MAX_RULE_FILE_BYTES`, symlink segments, non-regular
/// target leaves, and concurrent post-publish replacement.
pub fn safe_write_atomic(path: &Path, content: &[u8], mode: u32) -> T3Result<FileSnapshot> {
    let published = super::fs_cas::publish_atomic_with_cas(path, content, mode, None, None)?;
    let readback = read_file_snapshot(path)?;
    if !readback.matches_cas(&published) {
        return Err(T3Error::Protocol(format!(
            "post-write CAS conflict: {} was modified or replaced externally after publish",
            path.display()
        )));
    }
    Ok(published)
}

/// Safely removes a regular file at `path` via dirfd-anchored `O_NOFOLLOW`
/// verification + `unlinkat`, rejecting symlinks and directories.
pub fn safe_remove_file(path: &Path) -> T3Result<()> {
    assert_no_symlink_path(path)?;
    let (parent, leaf) = split_parent_and_leaf(path)?;
    let guard = SafePathGuard::open_existing_dir_no_follow(parent)?;
    guard.remove_file_safe(Path::new(leaf))
}
