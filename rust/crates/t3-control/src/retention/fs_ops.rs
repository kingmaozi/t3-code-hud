//! Unix dirfd-anchored (`openat`/`fstatat`/`mkdirat`/`renameat`/`unlinkat`) retention
//! primitives with staging-directory TOCTOU isolation and cooperative cancellation.

#[cfg(test)]
use super::TestHookStage;
use super::{
    BucketSpec, PruneContext, RetentionBucketResult, Timestamp, is_cancelled, is_expired,
    is_path_excluded,
};
use std::ffi::{CStr, CString};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use t3_core::{SafePathGuard, T3Error, T3Result};

const MAX_RECURSION_DEPTH: usize = 32;
const STAGE_DIR_PREFIX: &str = ".t3-prune-stage-";
const STAGE_TARGET_NAME: &CStr = c"target";
const MAX_STAGE_ATTEMPTS: usize = 32;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EntryIdentity {
    dev: u64,
    ino: u64,
    mtime_secs: i64,
    mtime_nanos: i64,
    file_type: u32,
}

impl EntryIdentity {
    #[allow(
        clippy::unnecessary_cast,
        reason = "libc::stat integer field widths differ between macOS and Linux targets"
    )]
    fn from_stat(st: &libc::stat) -> Self {
        Self {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            mtime_secs: st.st_mtime as i64,
            mtime_nanos: st.st_mtime_nsec as i64,
            file_type: (st.st_mode & libc::S_IFMT) as u32,
        }
    }

    const fn timestamp(self) -> Timestamp {
        Timestamp::new(self.mtime_secs, self.mtime_nanos)
    }
}

struct Candidate {
    name: String,
    c_name: CString,
    identity: EntryIdentity,
    is_dir: bool,
}

#[derive(Default)]
struct TreeStats {
    symlinks: usize,
    other: usize,
    too_deep: bool,
    cancelled: bool,
}

enum OpenDir {
    Fd(OwnedFd),
    Symlink,
    NotFound,
    NotDir,
}

struct DirStream(NonNull<libc::DIR>);

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an exclusively owned `DIR*` stream opened by `fdopendir`.
        let _ = unsafe { libc::closedir(self.0.as_ptr()) };
    }
}

pub(super) fn prune_bucket(
    root_guard: &SafePathGuard,
    (id, rel_path, name_prefix, allow_dirs): BucketSpec,
    ctx: &PruneContext<'_>,
    cancelled: &mut bool,
) -> RetentionBucketResult {
    let bucket_path = root_guard.anchor().join(rel_path);
    let mut res = RetentionBucketResult {
        bucket: id.to_owned(),
        path: bucket_path.clone(),
        ..Default::default()
    };
    let bucket_fd = match root_guard.open_verified_dir(Path::new(rel_path), false) {
        Ok((fd, _, _)) => fd,
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return res,
        Err(T3Error::SymlinkEscape { .. }) => {
            res.exists = true;
            res.skipped_symlinks = 1;
            res.skipped_reason = Some("symlink_bucket_root".to_owned());
            return res;
        }
        Err(T3Error::InvalidProjectScope(_)) => {
            res.exists = true;
            res.skipped_other = 1;
            res.skipped_reason = Some("not_a_directory".to_owned());
            return res;
        }
        Err(e) => {
            res.errors.push(e.to_string());
            return res;
        }
    };
    res.exists = true;

    if is_cancelled(ctx.cancel) {
        *cancelled = true;
        res.skipped_reason = Some("cancelled".to_owned());
        return res;
    }

    let entries = match read_dir_entries(bucket_fd.as_fd()) {
        Ok(n) => n,
        Err(e) => {
            res.errors.push(e.to_string());
            return res;
        }
    };

    let mut candidates = Vec::new();
    for (name, c_name) in entries {
        if is_cancelled(ctx.cancel) {
            *cancelled = true;
            res.skipped_reason = Some("cancelled".to_owned());
            return res;
        }
        if name.starts_with(STAGE_DIR_PREFIX) {
            continue;
        }
        if name_prefix.is_some_and(|p| !name.starts_with(p)) {
            continue;
        }
        if is_path_excluded(&bucket_path.join(&name), ctx.excluded) {
            res.skipped_excluded += 1;
            continue;
        }
        let st = match fstatat_nofollow(bucket_fd.as_fd(), &c_name) {
            Ok(Some(s)) => s,
            Ok(None) => continue,
            Err(e) => {
                res.errors.push(format!("{name}: {e}"));
                continue;
            }
        };
        let is_dir = match st.st_mode & libc::S_IFMT {
            libc::S_IFLNK => {
                res.skipped_symlinks += 1;
                continue;
            }
            libc::S_IFREG => false,
            libc::S_IFDIR if allow_dirs => true,
            _ => {
                res.skipped_other += 1;
                continue;
            }
        };
        candidates.push(Candidate {
            name,
            c_name,
            identity: EntryIdentity::from_stat(&st),
            is_dir,
        });
    }

    candidates.sort_by(|a, b| {
        b.identity
            .mtime_secs
            .cmp(&a.identity.mtime_secs)
            .then_with(|| b.identity.mtime_nanos.cmp(&a.identity.mtime_nanos))
            .then_with(|| b.name.cmp(&a.name))
    });
    res.scanned = candidates.len();

    for (rank, entry) in candidates.into_iter().enumerate() {
        if is_cancelled(ctx.cancel) {
            *cancelled = true;
            break;
        }
        if rank < ctx.policy.keep_recent
            || !is_expired(ctx.now, entry.identity.timestamp(), ctx.max_age_secs)
        {
            res.kept += 1;
            continue;
        }
        let outcome = if ctx.policy.dry_run {
            dry_run_candidate(bucket_fd.as_fd(), &entry, ctx.cancel, cancelled, &mut res)
        } else {
            stage_and_prune_candidate(
                bucket_fd.as_fd(),
                &bucket_path,
                &entry,
                ctx,
                cancelled,
                &mut res,
            )
        };
        if let Err(e) = outcome {
            res.errors.push(format!("{}: {e}", entry.name));
        }
        if *cancelled {
            break;
        }
    }
    res
}

fn dry_run_candidate(
    bucket_fd: BorrowedFd<'_>,
    cand: &Candidate,
    cancel: Option<&AtomicBool>,
    cancelled: &mut bool,
    res: &mut RetentionBucketResult,
) -> T3Result<()> {
    let Some(st) = fstatat_nofollow(bucket_fd, &cand.c_name)? else {
        return Ok(());
    };
    if EntryIdentity::from_stat(&st) != cand.identity {
        record_identity_mismatch(&st, &cand.name, "changed during dry-run", res);
        return Ok(());
    }
    if !cand.is_dir {
        let bytes = u64::try_from(st.st_size).unwrap_or(0);
        res.would_prune += 1;
        res.would_free_bytes = res.would_free_bytes.saturating_add(bytes);
        res.would_prune_items.push(cand.name.clone());
        return Ok(());
    }

    let child_fd = match openat_dir_nofollow(bucket_fd, &cand.c_name)? {
        OpenDir::Fd(fd) => fd,
        OpenDir::Symlink => {
            res.skipped_symlinks += 1;
            return Ok(());
        }
        OpenDir::NotFound => return Ok(()),
        OpenDir::NotDir => {
            res.skipped_other += 1;
            return Ok(());
        }
    };
    let fd_stat = fstat_fd(child_fd.as_fd())?;
    if EntryIdentity::from_stat(&fd_stat) != cand.identity {
        record_identity_mismatch(&fd_stat, &cand.name, "changed during dry-run", res);
        return Ok(());
    }
    let mut would_bytes = 0u64;
    let stats = walk_dir_tree(child_fd.as_fd(), 0, false, &mut would_bytes, cancel)?;
    if stats.cancelled {
        *cancelled = true;
        return Ok(());
    }
    if stats.symlinks > 0 || stats.other > 0 || stats.too_deep {
        res.skipped_symlinks += stats.symlinks;
        res.skipped_other += stats.other + usize::from(stats.too_deep);
        return Ok(());
    }
    res.would_prune += 1;
    res.would_free_bytes = res.would_free_bytes.saturating_add(would_bytes);
    res.would_prune_items.push(cand.name.clone());
    Ok(())
}

fn stage_and_prune_candidate(
    bucket_fd: BorrowedFd<'_>,
    _bucket_path: &Path,
    cand: &Candidate,
    ctx: &PruneContext<'_>,
    cancelled: &mut bool,
    res: &mut RetentionBucketResult,
) -> T3Result<()> {
    #[cfg(test)]
    if let Some(cb) = ctx.hook {
        cb(TestHookStage::BeforePreCheck, _bucket_path, &cand.name);
    }

    // Step 1: Re-verify identity at bucket_fd before creating stage dir.
    let Some(pre_st) = fstatat_nofollow(bucket_fd, &cand.c_name)? else {
        return Ok(());
    };
    if EntryIdentity::from_stat(&pre_st) != cand.identity {
        record_identity_mismatch(&pre_st, &cand.name, "changed before staging", res);
        return Ok(());
    }

    #[cfg(test)]
    if let Some(cb) = ctx.hook {
        cb(
            TestHookStage::AfterPreCheckBeforeRename,
            _bucket_path,
            &cand.name,
        );
    }

    // Step 2: Create isolated 0700 stage dir inside bucket_fd and atomically renameat candidate in.
    let (stage_c_name, stage_fd) = create_stage_dir(bucket_fd)?;
    match renameat_checked(bucket_fd, &cand.c_name, stage_fd.as_fd(), STAGE_TARGET_NAME) {
        Ok(true) => {}
        Ok(false) => {
            drop(stage_fd);
            let _ = unlinkat_ok(bucket_fd, &stage_c_name, libc::AT_REMOVEDIR);
            return Ok(());
        }
        Err(err) => {
            drop(stage_fd);
            let _ = unlinkat_ok(bucket_fd, &stage_c_name, libc::AT_REMOVEDIR);
            return Err(err);
        }
    }

    // Step 3: Re-verify identity inside stage_fd; restore immediately if raced.
    let Some(staged_st) = fstatat_nofollow(stage_fd.as_fd(), STAGE_TARGET_NAME)? else {
        drop(stage_fd);
        let _ = unlinkat_ok(bucket_fd, &stage_c_name, libc::AT_REMOVEDIR);
        return Ok(());
    };
    if EntryIdentity::from_stat(&staged_st) != cand.identity {
        restore_staged_entry(
            bucket_fd,
            stage_fd,
            &stage_c_name,
            &cand.c_name,
            &cand.name,
            res,
        );
        record_identity_mismatch(&staged_st, &cand.name, "changed in race; restored", res);
        return Ok(());
    }

    // Step 4: Confirmed identical inside isolated stage dir -> delete safely.
    if !cand.is_dir {
        let file_bytes = u64::try_from(staged_st.st_size).unwrap_or(0);
        if unlinkat_ok(stage_fd.as_fd(), STAGE_TARGET_NAME, 0)? {
            res.freed_bytes = res.freed_bytes.saturating_add(file_bytes);
            res.pruned += 1;
            res.pruned_items.push(cand.name.clone());
        }
        drop(stage_fd);
        let _ = unlinkat_ok(bucket_fd, &stage_c_name, libc::AT_REMOVEDIR);
        return Ok(());
    }

    let target_fd = match openat_dir_nofollow(stage_fd.as_fd(), STAGE_TARGET_NAME)? {
        OpenDir::Fd(fd) => fd,
        OpenDir::Symlink => {
            restore_staged_entry(
                bucket_fd,
                stage_fd,
                &stage_c_name,
                &cand.c_name,
                &cand.name,
                res,
            );
            res.skipped_symlinks += 1;
            return Ok(());
        }
        OpenDir::NotFound => {
            drop(stage_fd);
            let _ = unlinkat_ok(bucket_fd, &stage_c_name, libc::AT_REMOVEDIR);
            return Ok(());
        }
        OpenDir::NotDir => {
            restore_staged_entry(
                bucket_fd,
                stage_fd,
                &stage_c_name,
                &cand.c_name,
                &cand.name,
                res,
            );
            res.skipped_other += 1;
            return Ok(());
        }
    };
    let open_st = fstat_fd(target_fd.as_fd())?;
    if EntryIdentity::from_stat(&open_st) != cand.identity {
        drop(target_fd);
        restore_staged_entry(
            bucket_fd,
            stage_fd,
            &stage_c_name,
            &cand.c_name,
            &cand.name,
            res,
        );
        record_identity_mismatch(&open_st, &cand.name, "changed on open; restored", res);
        return Ok(());
    }

    // Pass 1: Read-only anti-symlink/special/depth verification before deleting anything.
    let mut verified_bytes = 0u64;
    let verify_stats = walk_dir_tree(target_fd.as_fd(), 0, false, &mut verified_bytes, ctx.cancel)?;
    if verify_stats.cancelled {
        drop(target_fd);
        restore_staged_entry(
            bucket_fd,
            stage_fd,
            &stage_c_name,
            &cand.c_name,
            &cand.name,
            res,
        );
        *cancelled = true;
        return Ok(());
    }
    if verify_stats.symlinks > 0 || verify_stats.other > 0 || verify_stats.too_deep {
        drop(target_fd);
        restore_staged_entry(
            bucket_fd,
            stage_fd,
            &stage_c_name,
            &cand.c_name,
            &cand.name,
            res,
        );
        res.skipped_symlinks += verify_stats.symlinks;
        res.skipped_other += verify_stats.other + usize::from(verify_stats.too_deep);
        return Ok(());
    }

    // Pass 2: Recursive deletion directly accumulating `res.freed_bytes` on every unlinkat.
    let del_stats = walk_dir_tree(target_fd.as_fd(), 0, true, &mut res.freed_bytes, ctx.cancel)?;
    if del_stats.cancelled {
        *cancelled = true;
        return Ok(());
    }
    if del_stats.symlinks > 0 || del_stats.other > 0 || del_stats.too_deep {
        res.skipped_symlinks += del_stats.symlinks;
        res.skipped_other += del_stats.other + usize::from(del_stats.too_deep);
        return Ok(());
    }

    drop(target_fd);
    if unlinkat_ok(stage_fd.as_fd(), STAGE_TARGET_NAME, libc::AT_REMOVEDIR)? {
        res.pruned += 1;
        res.pruned_items.push(cand.name.clone());
    }
    drop(stage_fd);
    let _ = unlinkat_ok(bucket_fd, &stage_c_name, libc::AT_REMOVEDIR);
    Ok(())
}

fn record_identity_mismatch(
    observed: &libc::stat,
    name: &str,
    reason: &str,
    res: &mut RetentionBucketResult,
) {
    res.skipped_changed += 1;
    if (observed.st_mode & libc::S_IFMT) == libc::S_IFLNK {
        res.skipped_symlinks += 1;
    } else {
        res.skipped_other += 1;
    }
    res.warnings.push(format!("{name}: skipped ({reason})"));
}

fn create_stage_dir(bucket_fd: BorrowedFd<'_>) -> T3Result<(CString, OwnedFd)> {
    let pid = std::process::id();
    for _ in 0..MAX_STAGE_ATTEMPTS {
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_name = format!("{STAGE_DIR_PREFIX}{pid}-{seq}");
        let stage_c = CString::new(stage_name.as_str())
            .map_err(|_| T3Error::Other("nul byte in stage dir name".to_owned()))?;
        // SAFETY: `bucket_fd` is a valid open dirfd and `stage_c` is a NUL-terminated single segment.
        let rc = unsafe { libc::mkdirat(bucket_fd.as_raw_fd(), stage_c.as_ptr(), 0o700) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(T3Error::Io(err));
        }
        match openat_dir_nofollow(bucket_fd, &stage_c)? {
            OpenDir::Fd(fd) => return Ok((stage_c, fd)),
            _ => {
                let _ = unlinkat_ok(bucket_fd, &stage_c, libc::AT_REMOVEDIR);
                return Err(T3Error::Other(
                    "failed to open newly created retention staging directory".to_owned(),
                ));
            }
        }
    }
    Err(T3Error::Other(
        "exhausted attempts creating retention staging directory".to_owned(),
    ))
}

fn restore_staged_entry(
    bucket_fd: BorrowedFd<'_>,
    stage_fd: OwnedFd,
    stage_c_name: &CStr,
    orig_c_name: &CStr,
    name: &str,
    res: &mut RetentionBucketResult,
) {
    match renameat_checked(stage_fd.as_fd(), STAGE_TARGET_NAME, bucket_fd, orig_c_name) {
        Ok(_) => {
            drop(stage_fd);
            let _ = unlinkat_ok(bucket_fd, stage_c_name, libc::AT_REMOVEDIR);
        }
        Err(err) => {
            drop(stage_fd);
            res.warnings.push(format!(
                "{name}: failed to restore staged entry back to bucket: {err}"
            ));
        }
    }
}

fn renameat_checked(
    old_dir: BorrowedFd<'_>,
    old_name: &CStr,
    new_dir: BorrowedFd<'_>,
    new_name: &CStr,
) -> T3Result<bool> {
    // SAFETY: `old_dir` and `new_dir` are valid open dirfds and both names are NUL-terminated.
    let rc = unsafe {
        libc::renameat(
            old_dir.as_raw_fd(),
            old_name.as_ptr(),
            new_dir.as_raw_fd(),
            new_name.as_ptr(),
        )
    };
    if rc == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::NotFound {
        return Ok(false);
    }
    Err(T3Error::Io(err))
}

fn fstat_fd(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `fd` is a valid open descriptor and `st` is writable.
    if unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded and initialized `st`.
    Ok(unsafe { st.assume_init() })
}

fn fstatat_nofollow(parent: BorrowedFd<'_>, c_name: &CStr) -> io::Result<Option<libc::stat>> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    let (fd, ptr) = (parent.as_raw_fd(), c_name.as_ptr());
    // SAFETY: `fd` is a valid open dirfd, `ptr` is NUL-terminated, `st` is writable.
    if unsafe { libc::fstatat(fd, ptr, st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        let err = io::Error::last_os_error();
        return (err.kind() == io::ErrorKind::NotFound)
            .then_some(None)
            .ok_or(err);
    }
    // SAFETY: `fstatat` succeeded and initialized `st`.
    Ok(Some(unsafe { st.assume_init() }))
}

fn openat_dir_nofollow(parent: BorrowedFd<'_>, c_name: &CStr) -> io::Result<OpenDir> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    loop {
        // SAFETY: `parent` is a valid open dirfd, `c_name` is NUL-terminated, no `O_CREAT`.
        let raw = unsafe { libc::openat(parent.as_raw_fd(), c_name.as_ptr(), flags) };
        if raw >= 0 {
            // SAFETY: `raw` is a newly opened owned descriptor returned by `openat`.
            return Ok(OpenDir::Fd(unsafe { OwnedFd::from_raw_fd(raw) }));
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::ELOOP) => return Ok(OpenDir::Symlink),
            Some(libc::ENOENT) => return Ok(OpenDir::NotFound),
            Some(libc::ENOTDIR) => {
                return Ok(match fstatat_nofollow(parent, c_name) {
                    Ok(Some(s)) if (s.st_mode & libc::S_IFMT) == libc::S_IFLNK => OpenDir::Symlink,
                    _ => OpenDir::NotDir,
                });
            }
            _ => return Err(err),
        }
    }
}

fn unlinkat_ok(parent: BorrowedFd<'_>, c_name: &CStr, flags: libc::c_int) -> T3Result<bool> {
    // SAFETY: `parent` is a valid open dirfd and `c_name` is NUL-terminated.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), c_name.as_ptr(), flags) } == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    (err.kind() == io::ErrorKind::NotFound)
        .then_some(false)
        .ok_or(T3Error::Io(err))
}

fn read_dir_entries(dir: BorrowedFd<'_>) -> T3Result<Vec<(String, CString)>> {
    let raw_fd = dir.try_clone_to_owned()?.into_raw_fd();
    // SAFETY: `raw_fd` is an owned open directory fd transferred to `fdopendir`.
    let Some(nn) = NonNull::new(unsafe { libc::fdopendir(raw_fd) }) else {
        let err = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so ownership of `raw_fd` remains ours to close.
        let _ = unsafe { libc::close(raw_fd) };
        return Err(T3Error::Io(err));
    };
    let stream = DirStream(nn);
    // SAFETY: `stream.0` is a valid open `DIR*` stream; rewind because `dup` shares file offset.
    unsafe {
        libc::rewinddir(stream.0.as_ptr());
    }
    let mut names = Vec::new();
    loop {
        clear_errno();
        // SAFETY: `stream.0` is an active, exclusively owned `DIR*` stream.
        let entry = unsafe { libc::readdir(stream.0.as_ptr()) };
        if entry.is_null() {
            let err = io::Error::last_os_error();
            return match err.raw_os_error().unwrap_or(0) {
                0 => Ok(names),
                _ => Err(T3Error::Io(err)),
            };
        }
        // SAFETY: `entry` is non-null and `d_name` is NUL-terminated per POSIX.
        let c_str = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let b = c_str.to_bytes();
        if b != b"." && b != b".." && !b.contains(&b'/') {
            names.push((String::from_utf8_lossy(b).into_owned(), c_str.to_owned()));
        }
    }
}

fn clear_errno() {
    #[cfg(target_os = "macos")]
    // SAFETY: `__error()` returns a valid thread-local pointer to `errno`.
    unsafe {
        *libc::__error() = 0;
    }
    #[cfg(target_os = "linux")]
    // SAFETY: `__errno_location()` returns a valid thread-local pointer to `errno`.
    unsafe {
        *libc::__errno_location() = 0;
    }
}

fn walk_dir_tree(
    dir: BorrowedFd<'_>,
    depth: usize,
    delete: bool,
    byte_acc: &mut u64,
    cancel: Option<&AtomicBool>,
) -> T3Result<TreeStats> {
    let mut st_out = TreeStats::default();
    if is_cancelled(cancel) {
        st_out.cancelled = true;
        return Ok(st_out);
    }
    if depth >= MAX_RECURSION_DEPTH {
        st_out.too_deep = true;
        return Ok(st_out);
    }
    let entries = read_dir_entries(dir)?;
    let mut subdirs = Vec::new();

    for (_, c_name) in entries {
        if is_cancelled(cancel) {
            st_out.cancelled = true;
            return Ok(st_out);
        }
        let Some(st) = fstatat_nofollow(dir, &c_name)? else {
            continue;
        };
        match st.st_mode & libc::S_IFMT {
            libc::S_IFLNK => st_out.symlinks += 1,
            libc::S_IFREG => {
                let sz = u64::try_from(st.st_size).unwrap_or(0);
                if delete {
                    if unlinkat_ok(dir, &c_name, 0)? {
                        *byte_acc = byte_acc.saturating_add(sz);
                    }
                } else {
                    *byte_acc = byte_acc.saturating_add(sz);
                }
            }
            libc::S_IFDIR => subdirs.push(c_name),
            _ => st_out.other += 1,
        }
    }

    for c_name in subdirs {
        if is_cancelled(cancel) {
            st_out.cancelled = true;
            return Ok(st_out);
        }
        match openat_dir_nofollow(dir, &c_name)? {
            OpenDir::Fd(child) => {
                let child_stats =
                    walk_dir_tree(child.as_fd(), depth + 1, delete, byte_acc, cancel)?;
                drop(child);
                if child_stats.cancelled {
                    st_out.cancelled = true;
                    return Ok(st_out);
                }
                if child_stats.symlinks > 0 || child_stats.other > 0 || child_stats.too_deep {
                    st_out.symlinks += child_stats.symlinks;
                    st_out.other += child_stats.other;
                    st_out.too_deep |= child_stats.too_deep;
                } else if delete {
                    let _ = unlinkat_ok(dir, &c_name, libc::AT_REMOVEDIR)?;
                }
            }
            OpenDir::Symlink => st_out.symlinks += 1,
            OpenDir::NotFound => {}
            OpenDir::NotDir => st_out.other += 1,
        }
    }
    Ok(st_out)
}
