//! Project subagents configuration path resolution, preserving compatibility
//! with both `<project_root>/.t3/hub/subagents.json` and the legacy Hub store
//! `<hub_dir>/project-subagents/<slug>-<sha256(canonical)[..20]>.json`
//! (`src/hub-subagents.cjs:1324`).

use super::blocks::assert_no_symlink_path;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use t3_core::{T3Error, T3Result, sha256_hex};

/// Legacy subdirectory under `<hub_dir>` storing per-project subagent JSON files.
pub const LEGACY_PROJECT_SUBAGENTS_DIR: &str = "project-subagents";

/// Slugifies a project directory name identically to `slugify` in `src/hub-subagents.cjs`.
fn slugify(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "project".to_owned();
    }

    let mut stage = String::with_capacity(trimmed.len());
    let mut prev_ws = false;
    for ch in trimmed.chars() {
        let cp = ch as u32;
        if ch == '/' || ch == '\\' || cp <= 0x1F || cp == 0x7F {
            stage.push('-');
            prev_ws = false;
        } else if ch.is_whitespace() {
            if !prev_ws {
                stage.push('-');
                prev_ws = true;
            }
        } else {
            prev_ws = false;
            if ch.is_alphabetic() || ch.is_numeric() || ch == '_' || ch == '-' {
                stage.push(ch);
            }
        }
    }

    let mut collapsed = String::with_capacity(stage.len());
    let mut prev_dash = false;
    for ch in stage.chars() {
        if ch == '-' {
            if !prev_dash {
                collapsed.push('-');
                prev_dash = true;
            }
        } else {
            prev_dash = false;
            collapsed.push(ch);
        }
    }
    let clean = collapsed.trim_matches('-');
    if clean.is_empty() {
        "project".to_owned()
    } else {
        clean.to_owned()
    }
}

/// Computes the canonical project slug from `project_root` (matching
/// `slugFromProjectRoot` in `src/hub-subagents.cjs:700`).
#[must_use]
pub fn slug_from_project_root(project_root: &Path) -> String {
    let base = project_root
        .file_name()
        .map(|s| s.to_string_lossy())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| project_root.to_string_lossy());
    slugify(&base)
}

/// Resolves the canonical path of `project_root` even if trailing segments do
/// not yet exist (matching `rawCanonicalPath` in `src/hub-subagents.cjs:1308`).
pub(super) fn raw_canonical_path(project_root: &Path) -> T3Result<PathBuf> {
    assert_no_symlink_path(project_root)?;
    let mut cur = project_root.to_path_buf();
    let mut suffix: Vec<OsString> = Vec::new();
    loop {
        match fs::canonicalize(&cur) {
            Ok(mut real) => {
                for seg in suffix.into_iter().rev() {
                    real.push(seg);
                }
                return Ok(real);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let Some(name) = cur.file_name().map(ToOwned::to_owned) else {
                    return Err(T3Error::Io(err));
                };
                let Some(parent) = cur.parent() else {
                    return Err(T3Error::Io(err));
                };
                if parent == cur {
                    return Err(T3Error::Io(err));
                }
                suffix.push(name);
                cur = parent.to_path_buf();
            }
            Err(err) => return Err(T3Error::Io(err)),
        }
    }
}

fn raw_project_role_path_for(hub_dir: &Path, canonical: &Path) -> T3Result<PathBuf> {
    let project_dir = hub_dir.join(LEGACY_PROJECT_SUBAGENTS_DIR);
    let digest = sha256_hex(canonical.to_string_lossy().as_bytes());
    let hash_prefix = digest.get(..20).unwrap_or(digest.as_str());
    let slug = slug_from_project_root(canonical);
    let filename = format!("{slug}-{hash_prefix}.json");
    let full = project_dir.join(&filename);
    assert_no_symlink_path(&full)?;
    Ok(full)
}

fn raw_project_orchestration_file_for(hub_dir: &Path, canonical: &Path) -> T3Result<PathBuf> {
    let project_dir = hub_dir.join(LEGACY_PROJECT_SUBAGENTS_DIR);
    let digest = sha256_hex(canonical.to_string_lossy().as_bytes());
    let hash_prefix = digest.get(..20).unwrap_or(digest.as_str());
    let slug = slug_from_project_root(canonical);
    let dir = project_dir.join(format!("{slug}-{hash_prefix}"));
    let file = dir.join("orchestration.json");
    assert_no_symlink_path(&file)?;
    Ok(file)
}

fn entry_exists_no_symlink(path: &Path) -> T3Result<bool> {
    assert_no_symlink_path(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: path.to_path_buf(),
                });
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(T3Error::Io(err)),
    }
}

fn infer_stop_home(hub_dir: &Path) -> Option<PathBuf> {
    // When `hub_dir` is `<home>/.t3/hub`, stop ancestor walks before `<home>`
    // just as `resolveCanonicalProjectRoot` in `src/hub-subagents.cjs:1356`.
    let t3_dir = hub_dir.parent()?;
    if t3_dir.file_name().and_then(|s| s.to_str()) != Some(".t3") {
        return None;
    }
    let home = t3_dir.parent()?;
    raw_canonical_path(home)
        .ok()
        .or_else(|| Some(home.to_path_buf()))
}

/// Resolves the canonical project root for legacy Hub project configuration
/// lookup (matching `resolveCanonicalProjectRoot` in `src/hub-subagents.cjs:1339`).
pub(super) fn resolve_canonical_project_root(
    hub_dir: &Path,
    project_root: &Path,
) -> T3Result<PathBuf> {
    let start = raw_canonical_path(project_root)?;
    let stop_home = infer_stop_home(hub_dir);
    let mut current = start.clone();

    loop {
        let orch_file = raw_project_orchestration_file_for(hub_dir, &current)?;
        if entry_exists_no_symlink(&orch_file)? {
            return Ok(current);
        }
        let role_file = raw_project_role_path_for(hub_dir, &current)?;
        if entry_exists_no_symlink(&role_file)? {
            return Ok(current);
        }
        let git_path = current.join(".git");
        if entry_exists_no_symlink(&git_path)? {
            return Ok(current);
        }

        let Some(parent) = current.parent() else {
            break;
        };
        if parent == current {
            break;
        }
        if let Some(ref home) = stop_home
            && start != *home
            && parent == home.as_path()
        {
            break;
        }
        current = parent.to_path_buf();
    }

    Ok(start)
}

/// Computes the legacy Hub project subagents JSON path for `project_root`:
/// `<hub_dir>/project-subagents/<slug>-<sha256(canonical)[..20]>.json`.
pub fn legacy_project_subagents_path(hub_dir: &Path, project_root: &Path) -> T3Result<PathBuf> {
    assert_no_symlink_path(hub_dir)?;
    let canonical = resolve_canonical_project_root(hub_dir, project_root)?;
    raw_project_role_path_for(hub_dir, &canonical)
}
