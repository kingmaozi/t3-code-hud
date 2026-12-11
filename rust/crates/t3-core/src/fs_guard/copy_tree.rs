//! Depth-bounded, symlink-free directory tree copy (`copy_tree_safe`).

use super::{COPY_BUF_SIZE, CopyTreeStats};
use crate::error::{T3Error, T3Result};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

#[cfg(unix)]
use super::SafePathGuard;
#[cfg(unix)]
use super::unix_ops::{
    DirStream, c_segment, create_private_temp_file_at, fstatat_nofollow, fsync_dir_best_effort,
    open_child_dir_nofollow, open_regular_at, renameat_in_dir, verify_writable_leaf_at,
};
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(not(unix))]
use super::non_unix::{
    create_private_temp_file_non_unix, open_regular_no_follow_non_unix, resolve_anchor_dir_non_unix,
};

/// Safely copies a directory tree from `src` to `dst` using dirfd-anchored
/// iterative traversal, strict depth/file-count/file-size limits, symlink
/// rejection, and `openat(..., O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)` reads.
#[cfg(unix)]
pub fn copy_tree_safe(
    src: &Path,
    dst: &Path,
    max_files: usize,
    max_file_bytes: u64,
    max_depth: usize,
) -> T3Result<CopyTreeStats> {
    let src_lstat = fs::symlink_metadata(src)?;
    if src_lstat.file_type().is_symlink() {
        return Err(T3Error::SymlinkEscape {
            path: src.to_path_buf(),
        });
    }
    if !src_lstat.file_type().is_dir() {
        return Err(T3Error::InvalidProjectScope(format!(
            "copy source is not a directory: {}",
            src.display()
        )));
    }
    let src_guard = SafePathGuard::new(src)?;

    match fs::symlink_metadata(dst) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: dst.to_path_buf(),
                });
            }
            if !meta.file_type().is_dir() {
                return Err(T3Error::InvalidProjectScope(format!(
                    "copy destination is not a directory: {}",
                    dst.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dst)?;
            let created_meta = fs::symlink_metadata(dst)?;
            if created_meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: dst.to_path_buf(),
                });
            }
        }
        Err(err) => return Err(T3Error::Io(err)),
    }
    let dst_guard = SafePathGuard::new(dst)?;

    if dst_guard.anchor().starts_with(src_guard.anchor()) {
        return Err(T3Error::InvalidProjectScope(format!(
            "copy destination {} cannot be inside source {}",
            dst_guard.anchor().display(),
            src_guard.anchor().display()
        )));
    }

    let mut stats = CopyTreeStats::default();
    let src_root_fd = src_guard.anchor_fd.try_clone()?;
    let dst_root_fd = dst_guard.anchor_fd.try_clone()?;
    let mut stack: Vec<(OwnedFd, OwnedFd, PathBuf, usize)> =
        vec![(src_root_fd, dst_root_fd, PathBuf::new(), 0)];
    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];

    while let Some((cur_src_fd, cur_dst_fd, rel_dir, depth)) = stack.pop() {
        let mut stream = DirStream::open_from_dirfd(cur_src_fd.as_fd())?;
        let names = stream.read_names()?;
        drop(stream);

        for name in names {
            let entry_rel = rel_dir.join(&name);
            let entry_src = src_guard.anchor().join(&entry_rel);
            let entry_dst = dst_guard.anchor().join(&entry_rel);
            let c_name = c_segment(&name)?;

            let st = fstatat_nofollow(cur_src_fd.as_fd(), &c_name)?;
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFLNK {
                return Err(T3Error::SymlinkEscape { path: entry_src });
            }

            if ftype == libc::S_IFDIR {
                let next_depth = depth.saturating_add(1);
                if next_depth > max_depth {
                    return Err(T3Error::Other(format!(
                        "directory depth {next_depth} exceeds max_depth {max_depth} at {}",
                        entry_src.display()
                    )));
                }

                match fstatat_nofollow(cur_dst_fd.as_fd(), &c_name) {
                    Ok(dst_st) => {
                        let dst_type = dst_st.st_mode & libc::S_IFMT;
                        if dst_type == libc::S_IFLNK {
                            return Err(T3Error::SymlinkEscape { path: entry_dst });
                        }
                        if dst_type != libc::S_IFDIR {
                            return Err(T3Error::Io(io::Error::new(
                                io::ErrorKind::NotADirectory,
                                format!(
                                    "destination conflict is not a directory: {}",
                                    entry_dst.display()
                                ),
                            )));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        // SAFETY: `cur_dst_fd` is a valid open directory fd and `c_name` is a single-segment name.
                        let rc = unsafe {
                            libc::mkdirat(cur_dst_fd.as_raw_fd(), c_name.as_ptr(), 0o700)
                        };
                        if rc != 0 {
                            return Err(T3Error::Io(io::Error::last_os_error()));
                        }
                        stats.dirs_created = stats.dirs_created.saturating_add(1);
                    }
                    Err(err) => return Err(T3Error::Io(err)),
                }

                let next_src_fd =
                    open_child_dir_nofollow(cur_src_fd.as_fd(), &name, &entry_src, false)?;
                let next_dst_fd =
                    open_child_dir_nofollow(cur_dst_fd.as_fd(), &name, &entry_dst, false)?;
                stack.push((next_src_fd, next_dst_fd, entry_rel, next_depth));
            } else if ftype == libc::S_IFREG {
                if stats.files_copied >= max_files {
                    return Err(T3Error::Other(format!(
                        "file count exceeds max_files ({max_files}) at {}",
                        entry_src.display()
                    )));
                }

                let (mut src_file, src_fstat) =
                    open_regular_at(cur_src_fd.as_fd(), &name, &entry_src)?;
                if src_fstat.len() > max_file_bytes {
                    return Err(T3Error::FileTooLarge {
                        path: entry_src,
                        actual: src_fstat.len(),
                        limit: max_file_bytes,
                    });
                }

                verify_writable_leaf_at(cur_dst_fd.as_fd(), &c_name, &entry_dst)?;
                let (mut tmp_file, mut tmp_guard) =
                    create_private_temp_file_at(cur_dst_fd.as_fd(), &entry_dst)?;

                let mut copied: u64 = 0;
                loop {
                    let n = src_file.read(&mut copy_buf)?;
                    if n == 0 {
                        break;
                    }
                    copied = copied.saturating_add(n as u64);
                    if copied > max_file_bytes {
                        return Err(T3Error::FileTooLarge {
                            path: entry_src,
                            actual: copied,
                            limit: max_file_bytes,
                        });
                    }
                    tmp_file.write_all(&copy_buf[..n])?;
                }

                tmp_file.sync_all()?;
                let safe_mode = src_fstat.mode() & 0o777;
                tmp_file.set_permissions(fs::Permissions::from_mode(safe_mode))?;
                drop(tmp_file);

                verify_writable_leaf_at(cur_dst_fd.as_fd(), &c_name, &entry_dst)?;
                renameat_in_dir(cur_dst_fd.as_fd(), &tmp_guard.name, &c_name)?;
                tmp_guard.disarm();

                stats.files_copied = stats.files_copied.saturating_add(1);
                stats.bytes_copied = stats.bytes_copied.saturating_add(copied);
            } else {
                return Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsupported special file: {}", entry_src.display()),
                )));
            }
        }

        fsync_dir_best_effort(cur_dst_fd.as_fd());
    }

    Ok(stats)
}

/// Safely copies a directory tree from `src` to `dst` (non-Unix fallback).
#[cfg(not(unix))]
pub fn copy_tree_safe(
    src: &Path,
    dst: &Path,
    max_files: usize,
    max_file_bytes: u64,
    max_depth: usize,
) -> T3Result<CopyTreeStats> {
    let src_root = resolve_anchor_dir_non_unix(src)?;
    if !dst.exists() {
        fs::create_dir_all(dst)?;
    }
    let dst_root = resolve_anchor_dir_non_unix(dst)?;
    if dst_root.starts_with(&src_root) {
        return Err(T3Error::InvalidProjectScope(format!(
            "copy destination {} cannot be inside source {}",
            dst_root.display(),
            src_root.display()
        )));
    }
    let mut stats = CopyTreeStats::default();
    let mut stack = vec![(src_root.clone(), dst_root.clone(), 0usize)];
    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];
    while let Some((cur_src, cur_dst, depth)) = stack.pop() {
        for entry_res in fs::read_dir(&cur_src)? {
            let entry = entry_res?;
            let name = entry.file_name();
            let entry_src = cur_src.join(&name);
            let entry_dst = cur_dst.join(&name);
            let meta = fs::symlink_metadata(&entry_src)?;
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape { path: entry_src });
            }
            if meta.file_type().is_dir() {
                let next_depth = depth.saturating_add(1);
                if next_depth > max_depth {
                    return Err(T3Error::Other(format!(
                        "directory depth {next_depth} exceeds max_depth {max_depth}"
                    )));
                }
                if !entry_dst.exists() {
                    fs::create_dir(&entry_dst)?;
                    stats.dirs_created = stats.dirs_created.saturating_add(1);
                }
                stack.push((entry_src, entry_dst, next_depth));
            } else if meta.file_type().is_file() {
                if stats.files_copied >= max_files {
                    return Err(T3Error::Other(format!(
                        "file count exceeds max_files ({max_files})"
                    )));
                }
                let (mut src_file, src_meta) = open_regular_no_follow_non_unix(&entry_src)?;
                if src_meta.len() > max_file_bytes {
                    return Err(T3Error::FileTooLarge {
                        path: entry_src,
                        actual: src_meta.len(),
                        limit: max_file_bytes,
                    });
                }
                let (mut tmp_file, tmp_path, mut tmp_guard) =
                    create_private_temp_file_non_unix(&cur_dst)?;
                let mut copied: u64 = 0;
                loop {
                    let n = src_file.read(&mut copy_buf)?;
                    if n == 0 {
                        break;
                    }
                    copied = copied.saturating_add(n as u64);
                    if copied > max_file_bytes {
                        return Err(T3Error::FileTooLarge {
                            path: entry_src,
                            actual: copied,
                            limit: max_file_bytes,
                        });
                    }
                    tmp_file.write_all(&copy_buf[..n])?;
                }
                tmp_file.sync_all()?;
                drop(tmp_file);
                fs::rename(&tmp_path, &entry_dst)?;
                tmp_guard.disarm();
                stats.files_copied = stats.files_copied.saturating_add(1);
                stats.bytes_copied = stats.bytes_copied.saturating_add(copied);
            }
        }
    }
    Ok(stats)
}
