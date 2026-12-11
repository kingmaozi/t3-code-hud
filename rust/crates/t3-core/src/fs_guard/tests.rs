use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(unix)]
use std::ffi::CString;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("t3-core-fs-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn guard_rejects_missing_or_file_anchor() {
    let dir = TestDir::new("anchor");
    let missing = dir.0.join("does-not-exist");
    assert!(SafePathGuard::new(&missing).is_err());

    let file = dir.0.join("plain.txt");
    fs::write(&file, b"hello").unwrap();
    assert!(matches!(
        SafePathGuard::new(&file),
        Err(T3Error::InvalidProjectScope(_))
    ));
}

#[cfg(unix)]
#[test]
fn blocks_symlink_segment_and_leaf_escape() {
    use std::os::unix::fs::symlink;

    let root = TestDir::new("symlink");
    let outside = TestDir::new("outside");
    let secret = outside.0.join("secret.txt");
    fs::write(&secret, b"top-secret").unwrap();

    let link_file = root.0.join("escape-file");
    symlink(&secret, &link_file).unwrap();

    let link_dir = root.0.join("escape-dir");
    symlink(&outside.0, &link_dir).unwrap();

    let guard = SafePathGuard::new(&root.0).unwrap();

    assert!(matches!(
        guard.assert_no_symlink_segments("escape-file", false),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        guard.assert_no_symlink_segments("escape-file", true),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        guard.assert_no_symlink_segments("escape-dir/secret.txt", false),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        guard.read_regular_limited("escape-file", 1024),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        guard.write_atomic_private("escape-dir/pwn.txt", b"x", 0o600),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        guard.write_atomic_private("escape-file", b"x", 0o600),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        guard.remove_file_safe("escape-file"),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        guard.assert_no_symlink_segments("../outside/secret.txt", false),
        Err(T3Error::PathOutsideRoot { .. })
    ));
    assert!(matches!(
        guard.open_parent_dirfd(Path::new("sub/../secret.txt"), false),
        Err(T3Error::PathOutsideRoot { .. })
    ));
    assert!(matches!(
        guard.open_parent_dirfd(Path::new("/etc/passwd"), false),
        Err(T3Error::PathOutsideRoot { .. })
    ));
}

#[cfg(unix)]
#[test]
fn dirfd_anchor_survives_ancestor_directory_swap_toctou() {
    let base = TestDir::new("dirfd-swap");
    let real_anchor = base.0.join("real");
    let decoy_anchor = base.0.join("decoy");
    let moved_real = base.0.join("real-relocated");
    fs::create_dir(&real_anchor).unwrap();
    fs::create_dir(&decoy_anchor).unwrap();

    let guard = SafePathGuard::new(&real_anchor).unwrap();
    assert_ne!(guard.ino(), 0);

    // Swap the directory at the path level with an attacker-controlled decoy.
    fs::rename(&real_anchor, &moved_real).unwrap();
    fs::rename(&decoy_anchor, &real_anchor).unwrap();

    // Writes, reads, verified dir opens, and removals MUST stay pinned to the original inode.
    guard
        .atomic_write_0600("sub/pinned.txt", b"original-inode-only")
        .unwrap();
    assert_eq!(
        fs::read(moved_real.join("sub/pinned.txt")).unwrap(),
        b"original-inode-only"
    );
    assert!(!real_anchor.join("sub/pinned.txt").exists());

    let bytes = guard.read_regular_limited("sub/pinned.txt", 1024).unwrap();
    assert_eq!(bytes, b"original-inode-only");

    let (_sub_fd, sub_dev, sub_ino) = guard.open_verified_dir(Path::new("sub"), false).unwrap();
    let moved_sub_meta = fs::symlink_metadata(moved_real.join("sub")).unwrap();
    assert_eq!(sub_dev, moved_sub_meta.dev());
    assert_eq!(sub_ino, moved_sub_meta.ino());

    guard.remove_file_safe("sub/pinned.txt").unwrap();
    assert!(!moved_real.join("sub/pinned.txt").exists());
}

#[test]
fn read_regular_limited_enforces_size_limit() {
    let root = TestDir::new("read-limit");
    let guard = SafePathGuard::new(&root.0).unwrap();
    guard
        .write_atomic_private("data/payload.bin", b"0123456789", 0o600)
        .unwrap();

    let ok = guard.read_regular_limited("data/payload.bin", 10).unwrap();
    assert_eq!(ok, b"0123456789");

    let too_big = guard.read_regular_limited("data/payload.bin", 9);
    assert!(matches!(
        too_big,
        Err(T3Error::FileTooLarge {
            actual: 10,
            limit: 9,
            ..
        })
    ));
}

#[cfg(unix)]
#[test]
fn write_atomic_private_enforces_0600_mode_and_leaves_no_temp_files() {
    let root = TestDir::new("atomic-mode");
    let guard = SafePathGuard::new(&root.0).unwrap();

    guard
        .write_atomic_private("nested/dir/secret.json", br#"{"ok":true}"#, 0o600)
        .unwrap();

    let target = guard.anchor().join("nested/dir/secret.json");
    let meta = fs::symlink_metadata(&target).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    assert_eq!(fs::read(&target).unwrap(), br#"{"ok":true}"#);

    let entries: Vec<_> = fs::read_dir(target.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["secret.json"]);
}

#[test]
fn copy_tree_safe_enforces_depth_and_file_limits() {
    let src = TestDir::new("copy-src");
    let dst_ok = TestDir::new("copy-dst-ok");
    let dst_deep = TestDir::new("copy-dst-deep");
    let dst_many = TestDir::new("copy-dst-many");

    // Create depth 3: src/a/b/c/file.txt
    let deep_dir = src.0.join("a/b/c");
    fs::create_dir_all(&deep_dir).unwrap();
    fs::write(src.0.join("root.txt"), b"root").unwrap();
    fs::write(deep_dir.join("leaf.txt"), b"leaf").unwrap();

    let stats = copy_tree_safe(&src.0, &dst_ok.0, 10, 1024, 3).unwrap();
    assert_eq!(stats.files_copied, 2);
    assert_eq!(stats.bytes_copied, 8);
    assert_eq!(stats.dirs_created, 3);
    assert_eq!(fs::read(dst_ok.0.join("a/b/c/leaf.txt")).unwrap(), b"leaf");

    // Depth 2 must reject a/b/c (depth 3)
    let err_depth = copy_tree_safe(&src.0, &dst_deep.0, 10, 1024, 2);
    assert!(err_depth.is_err());

    // Max files = 1 must reject 2 files
    let err_files = copy_tree_safe(&src.0, &dst_many.0, 1, 1024, 5);
    assert!(err_files.is_err());
}

#[cfg(unix)]
#[test]
fn copy_tree_safe_rejects_symlinks_inside_tree() {
    use std::os::unix::fs::symlink;

    let src = TestDir::new("copy-sym-src");
    let dst = TestDir::new("copy-sym-dst");
    let outside = TestDir::new("copy-sym-out");
    fs::write(outside.0.join("x.txt"), b"x").unwrap();
    symlink(outside.0.join("x.txt"), src.0.join("bad-link")).unwrap();

    let err = copy_tree_safe(&src.0, &dst.0, 10, 1024, 3);
    assert!(matches!(err, Err(T3Error::SymlinkEscape { .. })));
}

#[cfg(unix)]
#[test]
fn read_regular_limited_rejects_fifo_without_blocking() {
    let root = TestDir::new("fifo");
    let fifo_path = root.0.join("trap.fifo");
    let c_path = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_path` is a valid NUL-terminated path string and `0o600` is a valid mode.
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0);

    let guard = SafePathGuard::new(&root.0).unwrap();
    let err = guard.read_regular_limited("trap.fifo", 1024);
    assert!(matches!(err, Err(T3Error::Io(_))));
}

#[cfg(unix)]
#[test]
fn open_or_create_dir_no_follow_creates_0700_pins_dirfd_and_rejects_symlinks() -> T3Result<()> {
    use std::os::unix::fs::symlink;

    let root = TestDir::new("open-or-create");
    let canonical_root = fs::canonicalize(&root.0)?;

    // 1. Creates nested missing directories with 0700 mode and pins dirfd + (dev, ino).
    let nested = canonical_root.join("level1/level2/target");
    let guard = SafePathGuard::open_or_create_dir_no_follow(&nested)?;
    assert_eq!(guard.anchor(), nested.as_path());
    let meta = fs::symlink_metadata(&nested)?;
    assert!(meta.file_type().is_dir());
    assert_eq!(meta.mode() & 0o777, 0o700);
    assert_eq!(guard.dev(), meta.dev());
    assert_eq!(guard.ino(), meta.ino());

    // 2. Survives subsequent directory swap TOCTOU (dirfd remains pinned to original inode).
    let decoy = canonical_root.join("decoy");
    let relocated = canonical_root.join("relocated");
    fs::create_dir(&decoy)?;
    fs::rename(&nested, &relocated)?;
    fs::rename(&decoy, &nested)?;
    guard.atomic_write_0600("pinned.txt", b"safe")?;
    assert_eq!(fs::read(relocated.join("pinned.txt"))?, b"safe");
    assert!(!nested.join("pinned.txt").exists());

    // 3. Rejects leaf symlink and intermediate symlink with SymlinkEscape.
    let real_dir = canonical_root.join("real-dir");
    fs::create_dir(&real_dir)?;
    let sym_dir = canonical_root.join("sym-dir");
    symlink(&real_dir, &sym_dir)?;
    assert!(matches!(
        SafePathGuard::open_or_create_dir_no_follow(&sym_dir),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(matches!(
        SafePathGuard::open_or_create_dir_no_follow(&sym_dir.join("child/grandchild")),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(!real_dir.join("child").exists());

    // 4. Rejects non-directory segment, relative path, and `..` traversal.
    let regular_file = canonical_root.join("plain-file");
    fs::write(&regular_file, b"x")?;
    assert!(SafePathGuard::open_or_create_dir_no_follow(&regular_file).is_err());
    assert!(SafePathGuard::open_or_create_dir_no_follow(&regular_file.join("sub")).is_err());
    assert!(SafePathGuard::open_or_create_dir_no_follow(Path::new("relative/dir")).is_err());
    assert!(matches!(
        SafePathGuard::open_or_create_dir_no_follow(&canonical_root.join("a/../b")),
        Err(T3Error::PathOutsideRoot { .. })
    ));

    // 5. `open_existing_dir_no_follow` does not create missing dirs and rejects symlinks.
    let missing_dir = canonical_root.join("must-not-create");
    assert!(SafePathGuard::open_existing_dir_no_follow(&missing_dir).is_err());
    assert!(!missing_dir.exists());
    assert!(matches!(
        SafePathGuard::open_existing_dir_no_follow(&sym_dir),
        Err(T3Error::SymlinkEscape { .. })
    ));

    // 6. On macOS, `/tmp/...` and `/var/...` aliases map to `/private/...` while user symlinks inside are still blocked.
    #[cfg(target_os = "macos")]
    {
        if let Ok(rel_var) = canonical_root.strip_prefix("/private/var") {
            let var_alias_target = Path::new("/var").join(rel_var).join("via-var-alias/nested");
            let var_guard = SafePathGuard::open_or_create_dir_no_follow(&var_alias_target)?;
            assert!(var_guard.anchor().starts_with("/private/var/"));
            assert!(var_guard.anchor().ends_with("via-var-alias/nested"));
        }

        let tmp_alias_base =
            PathBuf::from(format!("/tmp/t3-core-macos-alias-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_alias_base);
        let tmp_alias_target = tmp_alias_base.join("nested/out");
        let alias_guard = SafePathGuard::open_or_create_dir_no_follow(&tmp_alias_target)?;
        assert!(alias_guard.anchor().starts_with("/private/tmp/"));
        assert!(alias_guard.anchor().ends_with("nested/out"));

        let user_sym = tmp_alias_base.join("user-link");
        symlink(&real_dir, &user_sym)?;
        let sym_res = SafePathGuard::open_or_create_dir_no_follow(&user_sym.join("sub"));
        let _ = fs::remove_dir_all(&tmp_alias_base);
        assert!(matches!(sym_res, Err(T3Error::SymlinkEscape { .. })));
    }

    Ok(())
}
