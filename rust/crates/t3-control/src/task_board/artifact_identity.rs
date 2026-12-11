use std::fs;
use std::path::{Component, Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use t3_core::{T3Error, T3Result};

use super::types::{ArtifactAccessRequest, ArtifactEntityEntry, ArtifactIdentity};

const DANGEROUS_EXEC_EXTS: &[&str] = &[
    ".app",
    ".command",
    ".sh",
    ".bash",
    ".zsh",
    ".ksh",
    ".csh",
    ".pkg",
    ".dmg",
    ".mpkg",
    ".tool",
    ".workflow",
    ".scpt",
    ".applescript",
    ".action",
    ".jar",
    ".exe",
    ".bat",
    ".cmd",
    ".msi",
];

const SAFE_DOC_EXTS: &[&str] = &[
    ".md",
    ".markdown",
    ".txt",
    ".json",
    ".yaml",
    ".yml",
    ".toml",
    ".xml",
    ".csv",
    ".tsv",
    ".html",
    ".htm",
    ".css",
    ".js",
    ".ts",
    ".jsx",
    ".tsx",
    ".py",
    ".rb",
    ".go",
    ".rs",
    ".java",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".webp",
    ".svg",
    ".pdf",
    ".docx",
    ".xlsx",
    ".pptx",
    ".rtf",
];

/// Returns `true` if the path extension or Unix executable mode classifies the
/// file as a dangerous executable requiring safe degradation.
#[must_use]
pub fn is_dangerous_executable(path: &Path, unix_mode: Option<u32>, is_dir: bool) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    if DANGEROUS_EXEC_EXTS.contains(&ext.as_str()) {
        return true;
    }
    if !is_dir
        && let Some(mode) = unix_mode
        && (mode & 0o111) != 0
        && !SAFE_DOC_EXTS.contains(&ext.as_str())
    {
        return true;
    }
    false
}

pub(super) fn is_strictly_inside(root: &Path, target: &Path) -> bool {
    match target.strip_prefix(root) {
        Ok(rel) => {
            !rel.as_os_str().is_empty()
                && !rel.components().any(|c| {
                    matches!(
                        c,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
        }
        Err(_) => false,
    }
}

/// Captures a symlink-free `(dev, ino)` entity chain from `anchor_dir` through `file`.
pub fn capture_artifact_identity(
    root: &Path,
    file: &Path,
    anchor_dir: Option<&Path>,
) -> T3Result<ArtifactIdentity> {
    if !root.is_absolute() || !file.is_absolute() {
        return Err(T3Error::InvalidProjectScope(
            "artifact root and file must be absolute".to_owned(),
        ));
    }
    if !is_strictly_inside(root, file) {
        return Err(T3Error::PathOutsideRoot {
            path: file.to_path_buf(),
            root: root.to_path_buf(),
        });
    }
    let anchor = anchor_dir.unwrap_or(root);
    if anchor != root && !is_strictly_inside(anchor, root) {
        return Err(T3Error::PathOutsideRoot {
            path: root.to_path_buf(),
            root: anchor.to_path_buf(),
        });
    }

    let rel = file
        .strip_prefix(anchor)
        .map_err(|_| T3Error::PathOutsideRoot {
            path: file.to_path_buf(),
            root: anchor.to_path_buf(),
        })?;

    let real_anchor = fs::canonicalize(anchor)?;
    let real_root = if anchor == root {
        real_anchor.clone()
    } else {
        let rel_root = root
            .strip_prefix(anchor)
            .map_err(|_| T3Error::PathOutsideRoot {
                path: root.to_path_buf(),
                root: anchor.to_path_buf(),
            })?;
        real_anchor.join(rel_root)
    };

    let mut chain_paths = vec![anchor.to_path_buf()];
    let mut cur = anchor.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                chain_paths.push(cur.clone());
            }
            Component::CurDir => {}
            _ => {
                return Err(T3Error::PathOutsideRoot {
                    path: file.to_path_buf(),
                    root: anchor.to_path_buf(),
                });
            }
        }
    }

    let total = chain_paths.len();
    let mut entries = Vec::with_capacity(total);
    for (idx, seg_path) in chain_paths.iter().enumerate() {
        let meta = fs::symlink_metadata(seg_path)?;
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape {
                path: seg_path.clone(),
            });
        }
        let is_last = idx + 1 == total;
        if !is_last && !meta.is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "artifact ancestor is not a directory: {}",
                seg_path.display()
            )));
        }
        if is_last && !meta.is_file() && !meta.is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "unsupported artifact entry type: {}",
                seg_path.display()
            )));
        }
        let seg_rel = seg_path
            .strip_prefix(anchor)
            .map_err(|_| T3Error::PathOutsideRoot {
                path: seg_path.clone(),
                root: anchor.to_path_buf(),
            })?;
        let expected_real = real_anchor.join(seg_rel);
        if fs::canonicalize(seg_path)? != expected_real {
            return Err(T3Error::SymlinkEscape {
                path: seg_path.clone(),
            });
        }
        let (dev, ino) = meta_dev_ino(&meta);
        entries.push(ArtifactEntityEntry {
            path: seg_path.clone(),
            dev,
            ino,
            directory: meta.is_dir(),
        });
    }

    // Re-verify stability across all entries.
    for entry in &entries {
        let meta = fs::symlink_metadata(&entry.path)?;
        let (dev, ino) = meta_dev_ino(&meta);
        if meta.file_type().is_symlink()
            || dev != entry.dev
            || ino != entry.ino
            || meta.is_dir() != entry.directory
        {
            return Err(T3Error::Other(
                "artifact entity changed during verification".to_owned(),
            ));
        }
    }

    Ok(ArtifactIdentity {
        anchor: anchor.to_path_buf(),
        root: root.to_path_buf(),
        real_root,
        entries,
    })
}

#[cfg(unix)]
pub(super) fn meta_dev_ino(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
pub(super) fn meta_dev_ino(_meta: &fs::Metadata) -> (u64, u64) {
    (0, 0)
}

#[cfg(unix)]
pub(super) fn meta_unix_mode(meta: &fs::Metadata) -> Option<u32> {
    Some(meta.mode() & 0o777)
}

#[cfg(not(unix))]
pub(super) fn meta_unix_mode(_meta: &fs::Metadata) -> Option<u32> {
    None
}

pub(super) struct VerifiedArtifactTarget {
    pub(super) target: PathBuf,
    pub(super) trusted_root: PathBuf,
    pub(super) anchor: Option<PathBuf>,
    pub(super) identity: ArtifactIdentity,
    pub(super) leaf_dev: u64,
    pub(super) leaf_ino: u64,
    pub(super) ext_lower: String,
    pub(super) is_dir: bool,
    pub(super) is_exec: bool,
}

pub(super) fn validate_artifact_request(req: &ArtifactAccessRequest) -> T3Result<()> {
    if req.path.is_empty()
        || req.path.contains('\0')
        || !Path::new(&req.path).is_absolute()
        || req.path.split(['/', '\\']).any(|seg| seg == "..")
    {
        return Err(T3Error::InvalidProjectScope("无效的产物路径".to_owned()));
    }
    if req.project_root.is_empty()
        || req.project_root.contains('\0')
        || !Path::new(&req.project_root).is_absolute()
        || req.thread_id.is_empty()
        || req.thread_id == "__NEW__"
    {
        return Err(T3Error::InvalidProjectScope(
            "请先打开产物所属的会话".to_owned(),
        ));
    }
    Ok(())
}
