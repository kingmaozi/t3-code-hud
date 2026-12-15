//! OS kernel-level advisory file locks (`flock`) with dirfd-anchored opening and RAII cleanup.

use crate::error::{T3Error, T3Result};
use crate::fs_guard::SafePathGuard;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::io::AsRawFd;

/// Check a lock owner without spawning a process. Uncertain owners remain protected.
#[must_use]
pub fn pid_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else {
            return true;
        };
        if pid <= 0 {
            return true;
        }
        // SAFETY: positive PID selects a single process and signal 0 only probes existence.
        (unsafe { libc::kill(pid, 0) } == 0)
            || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Lock sharing mode for [`FlockGuard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    /// Exclusive write lock (`LOCK_EX`).
    Exclusive,
    /// Shared read lock (`LOCK_SH`).
    Shared,
}

/// RAII guard owning an OS kernel `flock` lock on a file descriptor.
///
/// The lock is automatically released on [`Drop`], and the OS kernel reclaims
/// it immediately if the owning process terminates abnormally (including `SIGKILL`).
#[derive(Debug)]
pub struct FlockGuard {
    file: File,
    path: PathBuf,
    mode: LockMode,
}

impl FlockGuard {
    /// Acquires a blocking kernel lock on `path` by anchoring its parent directory
    /// through [`SafePathGuard`] and opening the lock file with `openat(...,
    /// O_CREAT | O_RDWR | O_NOFOLLOW | O_CLOEXEC, 0o600)`.
    pub fn acquire(path: impl AsRef<Path>, mode: LockMode) -> T3Result<Self> {
        Self::acquire_path_internal(path.as_ref(), mode, false)
    }

    /// Attempts to acquire a kernel lock without blocking, returning
    /// [`T3Error::LockBusy`] if another handle holds a conflicting lock.
    pub fn try_acquire(path: impl AsRef<Path>, mode: LockMode) -> T3Result<Self> {
        Self::acquire_path_internal(path.as_ref(), mode, true)
    }

    /// Acquires a blocking kernel lock at `rel_path` strictly inside an existing
    /// dirfd-anchored [`SafePathGuard`].
    pub fn acquire_in_guard(
        guard: &SafePathGuard,
        rel_path: impl AsRef<Path>,
        mode: LockMode,
    ) -> T3Result<Self> {
        let rel = rel_path.as_ref();
        let display_path = guard.anchor().join(rel);
        Self::acquire_in_guard_internal(guard, rel, display_path, mode, false)
    }

    /// Attempts to acquire a non-blocking kernel lock at `rel_path` strictly inside
    /// an existing dirfd-anchored [`SafePathGuard`].
    pub fn try_acquire_in_guard(
        guard: &SafePathGuard,
        rel_path: impl AsRef<Path>,
        mode: LockMode,
    ) -> T3Result<Self> {
        let rel = rel_path.as_ref();
        let display_path = guard.anchor().join(rel);
        Self::acquire_in_guard_internal(guard, rel, display_path, mode, true)
    }

    /// Acquires a blocking exclusive (`LOCK_EX`) lock on `path`.
    pub fn lock_exclusive(path: impl AsRef<Path>) -> T3Result<Self> {
        Self::acquire(path, LockMode::Exclusive)
    }

    /// Attempts to acquire a non-blocking exclusive (`LOCK_EX | LOCK_NB`) lock.
    pub fn try_lock_exclusive(path: impl AsRef<Path>) -> T3Result<Self> {
        Self::try_acquire(path, LockMode::Exclusive)
    }

    /// Acquires a blocking exclusive (`LOCK_EX`) lock at `rel_path` inside `guard`.
    pub fn lock_exclusive_in_guard(
        guard: &SafePathGuard,
        rel_path: impl AsRef<Path>,
    ) -> T3Result<Self> {
        Self::acquire_in_guard(guard, rel_path, LockMode::Exclusive)
    }

    /// Attempts to acquire a non-blocking exclusive (`LOCK_EX | LOCK_NB`) lock inside `guard`.
    pub fn try_lock_exclusive_in_guard(
        guard: &SafePathGuard,
        rel_path: impl AsRef<Path>,
    ) -> T3Result<Self> {
        Self::try_acquire_in_guard(guard, rel_path, LockMode::Exclusive)
    }

    /// Acquires a blocking shared (`LOCK_SH`) lock on `path`.
    pub fn lock_shared(path: impl AsRef<Path>) -> T3Result<Self> {
        Self::acquire(path, LockMode::Shared)
    }

    /// Attempts to acquire a non-blocking shared (`LOCK_SH | LOCK_NB`) lock.
    pub fn try_lock_shared(path: impl AsRef<Path>) -> T3Result<Self> {
        Self::try_acquire(path, LockMode::Shared)
    }

    /// Acquires a blocking shared (`LOCK_SH`) lock at `rel_path` inside `guard`.
    pub fn lock_shared_in_guard(
        guard: &SafePathGuard,
        rel_path: impl AsRef<Path>,
    ) -> T3Result<Self> {
        Self::acquire_in_guard(guard, rel_path, LockMode::Shared)
    }

    /// Attempts to acquire a non-blocking shared (`LOCK_SH | LOCK_NB`) lock inside `guard`.
    pub fn try_lock_shared_in_guard(
        guard: &SafePathGuard,
        rel_path: impl AsRef<Path>,
    ) -> T3Result<Self> {
        Self::try_acquire_in_guard(guard, rel_path, LockMode::Shared)
    }

    /// Returns the lock file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the acquired [`LockMode`].
    #[must_use]
    pub fn mode(&self) -> LockMode {
        self.mode
    }

    fn acquire_path_internal(path: &Path, mode: LockMode, non_blocking: bool) -> T3Result<Self> {
        let Some(file_name) = path.file_name() else {
            return Err(T3Error::InvalidProjectScope(format!(
                "lock path must include a filename: {}",
                path.display()
            )));
        };
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };

        // Reject direct symlink parent directories before anchoring.
        let parent_lstat = fs::symlink_metadata(parent)?;
        if parent_lstat.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape {
                path: parent.to_path_buf(),
            });
        }
        if !parent_lstat.file_type().is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "lock parent path is not a directory: {}",
                parent.display()
            )));
        }

        let guard = SafePathGuard::new(parent)?;
        Self::acquire_in_guard_internal(
            &guard,
            Path::new(file_name),
            path.to_path_buf(),
            mode,
            non_blocking,
        )
    }

    #[cfg(unix)]
    fn acquire_in_guard_internal(
        guard: &SafePathGuard,
        rel_path: &Path,
        display_path: PathBuf,
        mode: LockMode,
        non_blocking: bool,
    ) -> T3Result<Self> {
        let file = guard.open_lock_file_in_guard(rel_path, &display_path)?;

        let base_op = match mode {
            LockMode::Exclusive => libc::LOCK_EX,
            LockMode::Shared => libc::LOCK_SH,
        };
        let op = if non_blocking {
            base_op | libc::LOCK_NB
        } else {
            base_op
        };

        let fd = file.as_raw_fd();
        loop {
            // SAFETY: `fd` is a valid open file descriptor owned by `file` for the
            // duration of this call, and `op` is a valid combination of `LOCK_*` flags.
            let rc = unsafe { libc::flock(fd, op) };
            if rc == 0 {
                return Ok(Self {
                    file,
                    path: display_path,
                    mode,
                });
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(code)
                    if non_blocking && (code == libc::EWOULDBLOCK || code == libc::EAGAIN) =>
                {
                    return Err(T3Error::LockBusy { path: display_path });
                }
                _ => return Err(T3Error::Io(err)),
            }
        }
    }

    #[cfg(not(unix))]
    fn acquire_in_guard_internal(
        _guard: &SafePathGuard,
        _rel_path: &Path,
        _display_path: PathBuf,
        _mode: LockMode,
        _non_blocking: bool,
    ) -> T3Result<Self> {
        Err(T3Error::Other(
            "FlockGuard is only supported on Unix platforms".to_owned(),
        ))
    }
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let fd = self.file.as_raw_fd();
            // SAFETY: `fd` is still open until `self.file` is dropped after this block.
            let _ = unsafe { libc::flock(fd, libc::LOCK_UN) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("t3-core-lock-{label}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exclusive_lock_blocks_and_releases_on_drop() {
        let dir = TestDir::new("excl");
        let lock_path = dir.0.join("vault.lock");

        let guard = FlockGuard::try_lock_exclusive(&lock_path).unwrap();
        assert_eq!(guard.mode(), LockMode::Exclusive);
        assert_eq!(guard.path(), lock_path.as_path());

        let second = FlockGuard::try_lock_exclusive(&lock_path);
        assert!(matches!(second, Err(T3Error::LockBusy { .. })));

        let shared = FlockGuard::try_lock_shared(&lock_path);
        assert!(matches!(shared, Err(T3Error::LockBusy { .. })));

        drop(guard);

        let reacquired = FlockGuard::try_lock_exclusive(&lock_path).unwrap();
        assert_eq!(reacquired.mode(), LockMode::Exclusive);
    }

    #[test]
    fn shared_locks_allow_multiple_readers_but_block_writers() {
        let dir = TestDir::new("shared");
        let lock_path = dir.0.join("reader.lock");

        let r1 = FlockGuard::try_lock_shared(&lock_path).unwrap();
        let r2 = FlockGuard::try_lock_shared(&lock_path).unwrap();

        assert!(matches!(
            FlockGuard::try_lock_exclusive(&lock_path),
            Err(T3Error::LockBusy { .. })
        ));

        drop(r1);
        assert!(matches!(
            FlockGuard::try_lock_exclusive(&lock_path),
            Err(T3Error::LockBusy { .. })
        ));

        drop(r2);
        let w = FlockGuard::try_lock_exclusive(&lock_path).unwrap();
        assert_eq!(w.mode(), LockMode::Exclusive);
    }

    #[test]
    fn concurrent_threads_serialize_with_blocking_flock() {
        let dir = TestDir::new("concurrent");
        let lock_path = Arc::new(dir.0.join("tx.lock"));
        let active_holders = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let p = Arc::clone(&lock_path);
            let active = Arc::clone(&active_holders);
            let max_seen = Arc::clone(&max_concurrent);
            handles.push(thread::spawn(move || {
                let _guard = FlockGuard::lock_exclusive(p.as_path()).unwrap();
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                max_seen.fetch_max(now, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(15));
                active.fetch_sub(1, Ordering::SeqCst);
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
    }

    #[cfg(unix)]
    #[test]
    fn acquire_in_guard_blocks_symlinks_and_parent_escape() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new("in-guard");
        let outside = TestDir::new("in-guard-out");
        let outside_file = outside.0.join("hijack.lock");
        std::fs::write(&outside_file, b"").unwrap();

        symlink(&outside_file, dir.0.join("evil.lock")).unwrap();
        symlink(&outside.0, dir.0.join("evil-dir")).unwrap();

        let safe = SafePathGuard::new(&dir.0).unwrap();

        // Symlink leaf rejected
        assert!(matches!(
            FlockGuard::acquire_in_guard(&safe, Path::new("evil.lock"), LockMode::Exclusive),
            Err(T3Error::SymlinkEscape { .. })
        ));
        // Intermediate symlink dir rejected
        assert!(matches!(
            FlockGuard::acquire_in_guard(
                &safe,
                Path::new("evil-dir/vault.lock"),
                LockMode::Exclusive
            ),
            Err(T3Error::SymlinkEscape { .. })
        ));
        // Parent escape rejected
        assert!(matches!(
            FlockGuard::acquire_in_guard(&safe, Path::new("../hijack.lock"), LockMode::Exclusive),
            Err(T3Error::PathOutsideRoot { .. })
        ));
        // Symlink parent rejected by path-based `acquire` too
        assert!(matches!(
            FlockGuard::acquire(dir.0.join("evil-dir/vault.lock"), LockMode::Exclusive),
            Err(T3Error::SymlinkEscape { .. })
        ));

        // Legitimate lock inside guard works and enforces exclusion
        let lock = FlockGuard::try_lock_exclusive_in_guard(&safe, Path::new("vault.lock")).unwrap();
        assert!(matches!(
            FlockGuard::try_lock_exclusive_in_guard(&safe, Path::new("vault.lock")),
            Err(T3Error::LockBusy { .. })
        ));
        drop(lock);
    }
}
