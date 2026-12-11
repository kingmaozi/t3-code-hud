//! Non-Unix fallback filesystem guard helpers for [`super::SafePathGuard`].

use super::{MAX_TEMP_ATTEMPTS, SafePathGuard, TEMP_SEQ};
use crate::error::{T3Error, T3Result};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn resolve_anchor_dir_non_unix(anchor: &Path) -> T3Result<PathBuf> {
    let canonical = fs::canonicalize(anchor)?;
    let meta = fs::metadata(&canonical)?;
    if !meta.is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "anchor path is not a directory: {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

pub(super) fn walk_abs_dir_no_follow_non_unix(
    abs_path: &Path,
    create_missing: bool,
) -> T3Result<SafePathGuard> {
    if abs_path.as_os_str().is_empty() {
        return Err(T3Error::InvalidProjectScope(
            "directory path must not be empty".to_owned(),
        ));
    }
    if abs_path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(T3Error::InvalidProjectScope(
            "directory path must not contain NUL bytes".to_owned(),
        ));
    }
    if !abs_path.is_absolute() {
        return Err(T3Error::InvalidProjectScope(format!(
            "directory path must be absolute: {}",
            abs_path.display()
        )));
    }

    let mut cur = PathBuf::new();
    for comp in abs_path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(T3Error::PathOutsideRoot {
                    path: abs_path.to_path_buf(),
                    root: PathBuf::from("/"),
                });
            }
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(T3Error::SymlinkEscape { path: cur });
                        }
                        if !meta.file_type().is_dir() {
                            return Err(T3Error::Io(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                format!("path segment is not a directory: {}", cur.display()),
                            )));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        if !create_missing {
                            return Err(T3Error::Io(err));
                        }
                        fs::create_dir(&cur)?;
                    }
                    Err(err) => return Err(T3Error::Io(err)),
                }
            }
        }
    }

    SafePathGuard::new(&cur)
}

fn extract_relative_components_non_unix<'a>(
    raw_anchor: &Path,
    canonical_anchor: &Path,
    target: &'a Path,
) -> T3Result<Vec<Component<'a>>> {
    let rel = if target.is_relative() {
        target
    } else if let Ok(stripped) = target.strip_prefix(canonical_anchor) {
        stripped
    } else if let Ok(stripped) = target.strip_prefix(raw_anchor) {
        stripped
    } else {
        return Err(T3Error::PathOutsideRoot {
            path: target.to_path_buf(),
            root: canonical_anchor.to_path_buf(),
        });
    };
    Ok(rel.components().collect())
}

pub(super) fn assert_no_symlink_segments_non_unix(
    raw_anchor: &Path,
    canonical_anchor: &Path,
    target: &Path,
    allow_missing_leaf: bool,
) -> T3Result<PathBuf> {
    let components = extract_relative_components_non_unix(raw_anchor, canonical_anchor, target)?;
    let mut current = canonical_anchor.to_path_buf();
    for (idx, comp) in components.iter().enumerate() {
        let is_last = idx + 1 == components.len();
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                current.push(seg);
                match fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(T3Error::SymlinkEscape { path: current });
                        }
                        if !is_last && !meta.file_type().is_dir() {
                            return Err(T3Error::Io(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                format!("path segment is not a directory: {}", current.display()),
                            )));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        if !(allow_missing_leaf && is_last) {
                            return Err(T3Error::Io(err));
                        }
                    }
                    Err(err) => return Err(T3Error::Io(err)),
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(T3Error::PathOutsideRoot {
                    path: target.to_path_buf(),
                    root: canonical_anchor.to_path_buf(),
                });
            }
        }
    }
    Ok(current)
}

pub(super) fn open_regular_no_follow_non_unix(path: &Path) -> T3Result<(File, fs::Metadata)> {
    let lstat_meta = fs::symlink_metadata(path)?;
    if lstat_meta.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: path.to_path_buf(),
        });
    }
    if !lstat_meta.file_type().is_file() {
        return Err(T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a regular file: {}", path.display()),
        )));
    }
    let file = File::open(path)?;
    let fstat_meta = file.metadata()?;
    if !fstat_meta.file_type().is_file() {
        return Err(T3Error::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "opened descriptor is not a regular file: {}",
                path.display()
            ),
        )));
    }
    Ok((file, fstat_meta))
}

pub(super) struct TempFileGuardNonUnix {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuardNonUnix {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuardNonUnix {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) fn create_private_temp_file_non_unix(
    parent: &Path,
) -> T3Result<(File, PathBuf, TempFileGuardNonUnix)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".t3tmp.{pid}.{nanos:x}.{seq:x}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => {
                let guard = TempFileGuardNonUnix::new(tmp_path.clone());
                return Ok((file, tmp_path, guard));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(T3Error::Io(err)),
        }
    }
    Err(T3Error::Other(format!(
        "failed to allocate unique temp file in {}",
        parent.display()
    )))
}

pub(super) fn ensure_parents_no_symlinks_non_unix(
    raw_anchor: &Path,
    canonical_anchor: &Path,
    target: &Path,
) -> T3Result<PathBuf> {
    let components = extract_relative_components_non_unix(raw_anchor, canonical_anchor, target)?;
    if components.is_empty() {
        return Err(T3Error::InvalidProjectScope(format!(
            "cannot overwrite anchor directory itself: {}",
            canonical_anchor.display()
        )));
    }
    let mut current = canonical_anchor.to_path_buf();
    let last_idx = components.len().saturating_sub(1);
    for (idx, comp) in components.iter().enumerate() {
        let is_leaf = idx == last_idx;
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                current.push(seg);
                if !is_leaf {
                    match fs::symlink_metadata(&current) {
                        Ok(meta) if meta.file_type().is_symlink() => {
                            return Err(T3Error::SymlinkEscape { path: current });
                        }
                        Ok(meta) if !meta.file_type().is_dir() => {
                            return Err(T3Error::Io(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                format!("parent segment is not a directory: {}", current.display()),
                            )));
                        }
                        Ok(_) => {}
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            fs::create_dir(&current)?;
                        }
                        Err(err) => return Err(T3Error::Io(err)),
                    }
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(T3Error::PathOutsideRoot {
                    path: target.to_path_buf(),
                    root: canonical_anchor.to_path_buf(),
                });
            }
        }
    }
    Ok(current)
}
