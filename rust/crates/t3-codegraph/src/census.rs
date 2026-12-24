//! Subproject-scoped file discovery, census filtering, and Git delta detection.

use crate::types::Language;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use t3_core::{SafePathGuard, T3Result};

/// Maximum individual source file size indexed (512 KiB).
pub const MAX_SOURCE_FILE_BYTES: u64 = 512 * 1024;

/// Maximum files indexed per project to protect against pathological vendor trees.
pub const MAX_INDEXED_FILES: usize = 8_000;

/// Maximum directory recursion depth when falling back to filesystem walk.
const MAX_WALK_DEPTH: usize = 16;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    ".venv",
    "venv",
    "__pycache__",
    "vendor",
    "coverage",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".idea",
    ".vscode",
];

const IGNORED_FILENAMES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lockb",
];

/// Validated candidate source file discovered inside a project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredFile {
    pub rel_path: String,
    pub lang: Language,
    pub size_bytes: u64,
    pub mtime_ns: i64,
}

/// Returns `true` if a relative path should be skipped by the census filter.
#[must_use]
pub fn is_ignored_rel_path(rel_path: &str) -> bool {
    if rel_path.is_empty() || rel_path.contains('\0') || rel_path.starts_with('/') {
        return true;
    }
    let path = Path::new(rel_path);
    for comp in path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return true,
            Component::CurDir => continue,
            Component::Normal(os) => {
                let name = os.to_string_lossy();
                if IGNORED_DIRS.contains(&name.as_ref()) {
                    return true;
                }
            }
        }
    }
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return true;
    };
    if IGNORED_FILENAMES.contains(&file_name) {
        return true;
    }
    if file_name.ends_with(".min.js")
        || file_name.ends_with(".min.mjs")
        || file_name.ends_with(".d.ts")
        || file_name.ends_with(".generated.ts")
        || file_name.ends_with(".pb.go")
    {
        return true;
    }
    false
}

/// Classifies a relative path into a supported [`Language`] if it passes census filters.
#[must_use]
pub fn classify_source_path(rel_path: &str) -> Option<Language> {
    if is_ignored_rel_path(rel_path) {
        return None;
    }
    let ext = Path::new(rel_path).extension()?.to_str()?;
    Language::from_extension(ext)
}

/// Reads current Git `HEAD` commit hash (or empty string if non-Git / unborn).
#[must_use]
pub fn read_git_head(project_root: &Path) -> String {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
    else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Returns relative paths of modified, untracked, and deleted files strictly cropped
/// to `project_root` via `git status --porcelain -z -- .`.
///
/// Returns `None` if `project_root` is not inside a Git worktree or `git` fails.
#[must_use]
pub fn git_dirty_paths_scoped(project_root: &Path) -> Option<(BTreeSet<String>, BTreeSet<String>)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args([
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=normal",
            "--",
            ".",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let prefix = git_subproject_prefix(project_root);
    let mut changed = BTreeSet::new();
    let mut deleted = BTreeSet::new();
    let entries: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
    let mut i = 0;
    while i < entries.len() {
        let entry = entries[i];
        i += 1;
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0] as char;
        let y = entry[1] as char;
        let raw_path = String::from_utf8_lossy(&entry[3..]).into_owned();
        // Renames/copies emit an extra NUL-separated source path entry right after.
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            if let Some(old_raw) = entries.get(i) {
                let old_str = String::from_utf8_lossy(old_raw);
                if let Some(rel_old) = strip_git_prefix(&old_str, &prefix) {
                    deleted.insert(rel_old);
                }
            }
            i += 1;
        }
        let Some(rel) = strip_git_prefix(&raw_path, &prefix) else {
            continue;
        };
        if x == 'D' || y == 'D' {
            deleted.insert(rel);
        } else {
            changed.insert(rel);
        }
    }
    Some((changed, deleted))
}

fn git_subproject_prefix(project_root: &Path) -> String {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--show-prefix"])
        .output()
    else {
        return String::new();
    };
    if !out.status.success() {
        return String::new();
    }
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn strip_git_prefix(raw: &str, prefix: &str) -> Option<String> {
    let normalized = raw.replace('\\', "/");
    let stripped = if prefix.is_empty() {
        normalized.as_str()
    } else {
        normalized.strip_prefix(prefix)?
    };
    let clean = stripped.trim_start_matches("./").trim_end_matches('/');
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_owned())
    }
}

/// Discovers all indexable source files inside `project_root`.
///
/// Uses `git ls-files -z --cached --others --exclude-standard -- .` when available
/// (respecting `.gitignore` and subproject scope), falling back to a bounded
/// symlink-safe filesystem traversal.
pub fn discover_source_files(project_root: &Path) -> T3Result<BTreeMap<String, DiscoveredFile>> {
    let guard = SafePathGuard::open_existing_dir_no_follow(project_root)?;
    let mut files = BTreeMap::new();

    if let Some(git_rel_paths) = git_ls_files_scoped(project_root) {
        for rel in git_rel_paths {
            if files.len() >= MAX_INDEXED_FILES {
                break;
            }
            if let Some(item) = inspect_candidate(&guard, &rel) {
                files.insert(rel, item);
            }
        }
        return Ok(files);
    }

    walk_dir_safe(&guard, Path::new(""), 0, &mut files);
    Ok(files)
}

/// Validates a single relative path inside `guard` and builds a [`DiscoveredFile`].
#[must_use]
pub fn inspect_candidate(guard: &SafePathGuard, rel_path: &str) -> Option<DiscoveredFile> {
    let lang = classify_source_path(rel_path)?;
    let full = guard.anchor().join(rel_path);
    let meta = fs::symlink_metadata(&full).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let size_bytes = meta.len();
    if size_bytes == 0 || size_bytes > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    // Confirm the path cannot escape via any intermediate symlink.
    if guard.open_regular_nofollow(Path::new(rel_path)).is_err() {
        return None;
    }
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(0));
    Some(DiscoveredFile {
        rel_path: rel_path.to_owned(),
        lang,
        size_bytes,
        mtime_ns,
    })
}

fn git_ls_files_scoped(project_root: &Path) -> Option<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ".",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut paths = Vec::new();
    for raw in out.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(raw).replace('\\', "/");
        let clean = s.trim_start_matches("./");
        if !clean.is_empty() && !is_ignored_rel_path(clean) {
            paths.push(clean.to_owned());
        }
    }
    paths.sort();
    paths.dedup();
    Some(paths)
}

fn walk_dir_safe(
    guard: &SafePathGuard,
    rel_dir: &Path,
    depth: usize,
    out: &mut BTreeMap<String, DiscoveredFile>,
) {
    if depth > MAX_WALK_DEPTH || out.len() >= MAX_INDEXED_FILES {
        return;
    }
    let abs_dir: PathBuf = if rel_dir.as_os_str().is_empty() {
        guard.anchor().to_path_buf()
    } else {
        guard.anchor().join(rel_dir)
    };
    let Ok(entries) = fs::read_dir(&abs_dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    for child in children {
        if out.len() >= MAX_INDEXED_FILES {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&child) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = child.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let next_rel = if rel_dir.as_os_str().is_empty() {
            PathBuf::from(name)
        } else {
            rel_dir.join(name)
        };
        let next_rel_str = next_rel.to_string_lossy().replace('\\', "/");
        if meta.file_type().is_dir() {
            if IGNORED_DIRS.contains(&name) {
                continue;
            }
            walk_dir_safe(guard, &next_rel, depth + 1, out);
        } else if meta.file_type().is_file()
            && let Some(item) = inspect_candidate(guard, &next_rel_str)
        {
            out.insert(next_rel_str, item);
        }
    }
}

/// Computes the coarse architectural module bucket for a relative file path.
///
/// Examples:
/// - `rust/crates/t3-memory/src/vault/search.rs` -> `rust/crates/t3-memory`
/// - `hud-ui/src/wiki-viz/Graph.tsx` -> `hud-ui/src/wiki-viz`
/// - `src/embed-server.py` -> `src`
#[must_use]
pub fn module_bucket_for_path(rel_path: &str) -> String {
    let parts: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() <= 1 {
        return "root".to_owned();
    }
    if parts.len() >= 3 && parts[0] == "rust" && parts[1] == "crates" {
        return format!("{}/{}/{}", parts[0], parts[1], parts[2]);
    }
    if parts.len() >= 4 && (parts[1] == "src" || parts[0] == "packages" || parts[0] == "apps") {
        return format!("{}/{}/{}", parts[0], parts[1], parts[2]);
    }
    if parts.len() >= 3 && parts[0] == "src" {
        return format!("{}/{}", parts[0], parts[1]);
    }
    parts[0].to_owned()
}
