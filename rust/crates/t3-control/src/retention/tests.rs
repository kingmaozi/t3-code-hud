use super::*;
use std::cell::Cell;
use std::ffi::CString;
use std::os::unix::{
    ffi::OsStrExt,
    fs::{PermissionsExt, symlink},
};
use std::sync::atomic::AtomicUsize;

struct Tmp(PathBuf);

impl Drop for Tmp {
    fn drop(&mut self) {
        cleanup_test_tree(&self.0);
    }
}

fn cleanup_test_tree(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        let _ = fs::remove_file(path);
        return;
    }
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            cleanup_test_tree(&entry.path());
        }
    }
    let _ = fs::remove_dir(path);
}

fn tmp(tag: &str) -> T3Result<Tmp> {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = env::temp_dir().join(format!("t3-ret-{tag}-{}-{n}", std::process::id()));
    cleanup_test_tree(&p);
    fs::create_dir_all(&p)?;
    Ok(Tmp(fs::canonicalize(&p)?))
}

fn mtime_ns(path: &Path, secs: i64, nanos: i64) -> T3Result<()> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| T3Error::Other("nul".into()))?;
    let ts = [libc::timespec {
        tv_sec: secs,
        tv_nsec: nanos,
    }; 2];
    // SAFETY: `c` is NUL-terminated and `ts` is a valid 2-element `timespec` array.
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c.as_ptr(),
            ts.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    (rc == 0)
        .then_some(())
        .ok_or_else(|| T3Error::Io(io::Error::last_os_error()))
}

fn mtime(path: &Path, secs: i64) -> T3Result<()> {
    mtime_ns(path, secs, 0)
}

fn put(p: &Path, b: &[u8], t: i64) -> T3Result<()> {
    fs::write(p, b)?;
    mtime(p, t)
}

fn put_ns(p: &Path, b: &[u8], secs: i64, nanos: i64) -> T3Result<()> {
    fs::write(p, b)?;
    mtime_ns(p, secs, nanos)
}

#[test]
fn retention_matrix_dry_run_bytes_and_zero_touch_protected_files() -> T3Result<()> {
    let root = tmp("matrix")?;
    let t3 = root.0.join(".t3");
    let (hud, bak, ret) = (
        t3.join("hud-plugin"),
        t3.join("hub/backups"),
        t3.join("hub/retired-agents"),
    );
    for d in [&hud, &bak, &ret, &t3.join("hub/memory")] {
        fs::create_dir_all(d)?;
    }
    let now: u64 = 1_800_000_000;
    let (old, fresh) = (
        (now - 10 * SECONDS_PER_DAY) as i64,
        (now - 2 * SECONDS_PER_DAY) as i64,
    );
    let core = [
        "hub/memory/vault.sqlite",
        "hud-plugin/config.json",
        "hud-plugin/renderer-ui.js",
        "hub/subagents.json",
        "hub/orchestration-config.json",
        "hub/dots-policy.json",
    ];
    for r in core {
        put(&t3.join(r), b"keep", old - 10_000)?;
    }
    for i in 1..=8i64 {
        put(&bak.join(format!("f-{i}.json")), b"{}", fresh + i * 60)?;
        if i <= 7 {
            let p = hud.join(format!(".backup-d-{i}"));
            fs::create_dir_all(p.join("s"))?;
            fs::write(p.join("s/a.js"), b"12345")?; // 5 bytes each
            mtime(&p, old + i * 60)?;
        }
        if i <= 4 {
            put(&ret.join(format!("f-{i}.md")), b"fresh", fresh + i * 60)?;
        }
        if i <= 3 {
            put(&ret.join(format!("o-{i}.md")), b"old!", old + i * 60)?; // 4 bytes each
        }
    }
    let sub = ret.join("keep-dir");
    fs::create_dir_all(&sub)?;
    put(&sub.join("n.txt"), b"stay", old)?;
    mtime(&sub, old)?;

    // Expected: 2 hud dirs (5 * 2 = 10B) + 2 retired files (4 * 2 = 8B) = 4 items, 18 bytes.
    let dry = run_retention_prune(
        &t3,
        &RetentionPolicy {
            dry_run: true,
            ..Default::default()
        },
        Some(now),
    )?;
    assert!(dry.ok && !dry.cancelled);
    assert_eq!(dry.total_pruned, 0);
    assert_eq!(dry.total_freed_bytes, 0);
    assert_eq!(dry.total_would_prune, 4);
    assert_eq!(dry.total_would_free_bytes, 18);
    assert_eq!(
        dry.buckets[0].would_prune_items,
        vec![".backup-d-2", ".backup-d-1"]
    );
    assert_eq!(dry.buckets[2].would_prune_items, vec!["o-2.md", "o-1.md"]);
    assert!(hud.join(".backup-d-1/s/a.js").exists());
    assert!(ret.join("o-1.md").exists());

    let rep = run_retention_prune(&t3, &RetentionPolicy::default(), Some(now))?;
    assert!(rep.ok && !rep.cancelled);
    assert_eq!(rep.total_would_prune, 0);
    assert_eq!(rep.total_would_free_bytes, 0);
    assert_eq!(rep.total_pruned, 4);
    assert_eq!(rep.total_freed_bytes, 18);
    assert_eq!(
        (
            rep.buckets[0].kept,
            rep.buckets[0].pruned,
            rep.buckets[0].freed_bytes
        ),
        (5, 2, 10)
    );
    assert!(
        !hud.join(".backup-d-1").exists()
            && !hud.join(".backup-d-2").exists()
            && hud.join(".backup-d-3").exists()
    );
    assert_eq!((rep.buckets[1].kept, rep.buckets[1].pruned), (8, 0));
    let b2 = &rep.buckets[2];
    assert_eq!(
        (b2.kept, b2.pruned, b2.freed_bytes, b2.skipped_other),
        (5, 2, 8, 1)
    );
    assert!(
        !ret.join("o-1.md").exists() && ret.join("o-3.md").exists() && sub.join("n.txt").exists()
    );
    for r in core {
        assert_eq!(fs::read(t3.join(r))?, b"keep");
    }
    Ok(())
}

#[test]
fn retention_blocks_bucket_top_level_nested_and_root_symlinks() -> T3Result<()> {
    let root = tmp("symlinks")?;
    let out_dir = root.0.join("out/dir");
    fs::create_dir_all(&out_dir)?;
    let (sec, dsec) = (root.0.join("out/sec.txt"), out_dir.join("in.txt"));
    let now: u64 = 1_800_000_000;
    let old = (now - 30 * SECONDS_PER_DAY) as i64;
    put(&sec, b"sec", old)?;
    put(&dsec, b"dsec", old)?;

    let t3 = root.0.join(".t3");
    fs::create_dir_all(t3.join("hud-plugin"))?;
    fs::create_dir_all(t3.join("hub/retired-agents"))?;
    symlink(&out_dir, t3.join("hub/backups"))?;
    symlink(&sec, t3.join("hud-plugin/.backup-top-link"))?;
    symlink(&sec, t3.join("hub/retired-agents/link.md"))?;
    let nested = t3.join("hud-plugin/.backup-nested");
    fs::create_dir_all(&nested)?;
    fs::write(nested.join("local.txt"), b"local")?;
    symlink(&sec, nested.join("esc-f"))?;
    symlink(&out_dir, nested.join("esc-d"))?;
    mtime(&nested, old)?;

    let pol = RetentionPolicy {
        keep_recent: 0,
        max_age_days: 7,
        dry_run: false,
        excluded_paths: Vec::new(),
    };
    let rep = run_retention_prune(&t3, &pol, Some(now))?;
    assert!(rep.ok && rep.total_pruned == 0 && rep.total_skipped_symlinks == 5);
    assert_eq!(
        rep.buckets[1].skipped_reason.as_deref(),
        Some("symlink_bucket_root")
    );
    assert_eq!(fs::read(&sec)?, b"sec");
    assert_eq!(fs::read(&dsec)?, b"dsec");
    // Restored cleanly back to its original path after staging check detected nested symlinks.
    assert!(nested.join("local.txt").exists());

    let sym_root = root.0.join("sym-t3");
    symlink(&t3, &sym_root)?;
    assert!(matches!(
        run_retention_prune(&sym_root, &pol, Some(now)),
        Err(T3Error::SymlinkEscape { .. })
    ));
    Ok(())
}

#[test]
fn retention_toctou_swap_before_and_during_staging_preserves_replacement_dir() -> T3Result<()> {
    for target_stage in [
        TestHookStage::BeforePreCheck,
        TestHookStage::AfterPreCheckBeforeRename,
    ] {
        let root = tmp("toctou")?;
        let t3 = root.0.join(".t3");
        let bak = t3.join("hub/backups");
        fs::create_dir_all(&bak)?;

        let now: u64 = 1_800_000_000;
        let old = (now - 20 * SECONDS_PER_DAY) as i64;
        let target_dir = bak.join("victim-backup");
        fs::create_dir_all(&target_dir)?;
        put(&target_dir.join("stale.txt"), b"stale", old)?;
        mtime(&target_dir, old)?;

        let moved_aside = root.0.join("moved-aside");
        let swapped = Cell::new(false);
        let hook = |stage: TestHookStage, bucket_path: &Path, name: &str| {
            if stage == target_stage && name == "victim-backup" && !swapped.get() {
                swapped.set(true);
                let orig = bucket_path.join(name);
                if fs::rename(&orig, &moved_aside).is_ok()
                    && fs::create_dir_all(&orig).is_ok()
                    && fs::write(orig.join("fresh-data.txt"), b"precious-new-content").is_ok()
                {
                    let _ = mtime(&orig, now as i64);
                }
            }
        };

        let pol = RetentionPolicy {
            keep_recent: 0,
            max_age_days: 7,
            dry_run: false,
            excluded_paths: Vec::new(),
        };
        let rep = run_retention_prune_internal(
            &t3,
            &pol,
            Timestamp::new(now as i64, 0),
            None,
            DEFAULT_LOCK_WAIT_TIMEOUT,
            Some(&hook),
        )?;

        assert!(swapped.get());
        assert!(rep.ok);
        assert_eq!(rep.total_pruned, 0);
        assert_eq!(rep.buckets[1].skipped_changed, 1);
        assert!(!rep.warnings.is_empty());
        assert_eq!(
            fs::read(target_dir.join("fresh-data.txt"))?,
            b"precious-new-content"
        );
        // No leftover `.t3-prune-stage-*` directories in bucket.
        for entry in fs::read_dir(&bak)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with(".t3-prune-stage-"),
                "leftover stage dir: {name}"
            );
        }
    }
    Ok(())
}

#[test]
fn retention_exclusive_lock_serializes_and_honors_cancel() -> T3Result<()> {
    let root = tmp("lock")?;
    let t3 = root.0.join(".t3");
    let bak = t3.join("hub/backups");
    fs::create_dir_all(&bak)?;

    let now: u64 = 1_800_000_000;
    let old = (now - 15 * SECONDS_PER_DAY) as i64;
    put(&bak.join("old.bak"), b"abcdef", old)?;

    let root_guard = SafePathGuard::open_existing_dir_no_follow(&t3)?;
    let held = FlockGuard::try_lock_exclusive_in_guard(
        &root_guard,
        Path::new("hub/.retention-prune.lock"),
    )?;

    let pol = RetentionPolicy {
        keep_recent: 0,
        max_age_days: 7,
        dry_run: false,
        excluded_paths: Vec::new(),
    };
    let busy = run_retention_prune_internal(
        &t3,
        &pol,
        Timestamp::new(now as i64, 0),
        None,
        Duration::from_millis(60),
        None,
    );
    assert!(matches!(busy, Err(T3Error::LockBusy { .. })));

    let cancel = AtomicBool::new(true);
    let cancelled = run_retention_prune_internal(
        &t3,
        &pol,
        Timestamp::new(now as i64, 0),
        Some(&cancel),
        Duration::from_secs(2),
        None,
    )?;
    assert!(cancelled.cancelled);
    assert_eq!(cancelled.total_pruned, 0);
    assert!(bak.join("old.bak").exists());

    drop(held);
    let ok = run_retention_prune(&t3, &pol, Some(now))?;
    assert!(ok.ok && !ok.cancelled && ok.total_pruned == 1 && ok.total_freed_bytes == 6);
    assert!(!bak.join("old.bak").exists());
    Ok(())
}

#[test]
fn retention_excluded_paths_handles_bidirectional_overlap_and_component_boundaries() -> T3Result<()>
{
    let root = tmp("excl")?;
    let t3 = root.0.join(".t3");
    let bak = t3.join("hub/backups");
    let ret = t3.join("hub/retired-agents");
    fs::create_dir_all(&bak)?;
    fs::create_dir_all(&ret)?;

    let now: u64 = 1_800_000_000;
    let old = (now - 40 * SECONDS_PER_DAY) as i64;

    // 1. Exact match excluded (`active-vault`)
    let active_vault = bak.join("active-vault");
    fs::create_dir_all(&active_vault)?;
    put(&active_vault.join("index.sqlite"), b"db", old)?;
    mtime(&active_vault, old)?;

    // 2. Candidate is ancestor of excluded file (`nested-holder/sub/db.sqlite`)
    let nested_holder = bak.join("nested-holder");
    fs::create_dir_all(nested_holder.join("sub"))?;
    let nested_db = nested_holder.join("sub/db.sqlite");
    put(&nested_db, b"nested-db", old)?;
    mtime(&nested_holder, old)?;

    // 3. Sibling sharing string prefix (`active-vault-old`) MUST NOT be excluded!
    let sibling_prefix = bak.join("active-vault-old");
    fs::create_dir_all(&sibling_prefix)?;
    put(&sibling_prefix.join("dump.bin"), b"1234", old)?;
    mtime(&sibling_prefix, old)?;

    // 4. Whole retired-agents dir excluded -> candidate is descendant of excluded path
    put(&ret.join("retired-1.md"), b"keep-me", old)?;

    let pol = RetentionPolicy {
        keep_recent: 0,
        max_age_days: 7,
        dry_run: false,
        excluded_paths: vec![active_vault.clone(), nested_db, ret.clone()],
    };
    let rep = run_retention_prune(&t3, &pol, Some(now))?;
    assert!(rep.ok);
    assert_eq!(rep.total_pruned, 1);
    assert_eq!(rep.buckets[1].pruned_items, vec!["active-vault-old"]);
    assert_eq!(rep.buckets[1].skipped_excluded, 2);
    assert_eq!(rep.buckets[2].pruned, 0);
    assert_eq!(rep.buckets[2].skipped_excluded, 1);
    assert!(active_vault.join("index.sqlite").exists());
    assert!(nested_holder.join("sub/db.sqlite").exists());
    assert!(!sibling_prefix.exists());
    assert!(ret.join("retired-1.md").exists());
    Ok(())
}

#[test]
fn retention_partial_permission_error_preserves_freed_bytes() -> T3Result<()> {
    // Skip only if running as root (uid 0 bypasses 0500 permissions).
    // SAFETY: `getuid()` has no preconditions and always succeeds.
    if unsafe { libc::getuid() } == 0 {
        return Ok(());
    }
    let root = tmp("partial")?;
    let t3 = root.0.join(".t3");
    let bak = t3.join("hub/backups");
    let target = bak.join("partial-dir");
    let ro_sub = target.join("ro-sub");
    fs::create_dir_all(&ro_sub)?;

    let now: u64 = 1_800_000_000;
    let old = (now - 20 * SECONDS_PER_DAY) as i64;
    fs::write(target.join("deletable.bin"), vec![b'a'; 123])?;
    fs::write(ro_sub.join("locked.bin"), vec![b'b'; 456])?;
    fs::set_permissions(&ro_sub, fs::Permissions::from_mode(0o500))?;
    mtime(&target, old)?;

    let pol = RetentionPolicy {
        keep_recent: 0,
        max_age_days: 7,
        dry_run: false,
        excluded_paths: Vec::new(),
    };
    let rep = run_retention_prune(&t3, &pol, Some(now))?;

    // Restore permission immediately for cleanup.
    let _ = fs::set_permissions(&ro_sub, fs::Permissions::from_mode(0o700));

    assert!(!rep.ok);
    assert!(!rep.errors.is_empty());
    assert_eq!(rep.total_pruned, 0);
    assert_eq!(rep.total_freed_bytes, 123);
    assert_eq!(rep.buckets[1].freed_bytes, 123);
    Ok(())
}

#[test]
fn retention_subsecond_sorting_exact_boundaries_future_and_overflow() -> T3Result<()> {
    let root = tmp("subsec")?;
    let t3 = root.0.join(".t3");
    let bak = t3.join("hub/backups");
    fs::create_dir_all(&bak)?;

    let now_secs: u64 = 1_800_000_000;
    let old_sec = (now_secs - 10 * SECONDS_PER_DAY) as i64;

    // 1. Same second, different nanosecond ordering (keep_recent=1 must keep highest nsec).
    put_ns(&bak.join("z-older-ns.txt"), b"11", old_sec, 100_000_000)?;
    put_ns(&bak.join("a-newer-ns.txt"), b"22", old_sec, 900_000_000)?;

    let rep_ns = run_retention_prune(
        &t3,
        &RetentionPolicy {
            keep_recent: 1,
            max_age_days: 7,
            dry_run: false,
            excluded_paths: Vec::new(),
        },
        Some(now_secs),
    )?;
    assert!(rep_ns.ok);
    assert_eq!(rep_ns.buckets[1].pruned_items, vec!["z-older-ns.txt"]);
    assert!(bak.join("a-newer-ns.txt").exists());
    assert!(!bak.join("z-older-ns.txt").exists());
    fs::remove_file(bak.join("a-newer-ns.txt"))?;

    // 2. Exact boundary (= max_age_days * 86_400 kept), +1s pruned, +1ns pruned, future kept.
    let exact_cutoff = (now_secs - 7 * SECONDS_PER_DAY) as i64;
    put_ns(&bak.join("exact-boundary.txt"), b"eb", exact_cutoff, 0)?;
    put_ns(&bak.join("plus-one-sec.txt"), b"p1s", exact_cutoff - 1, 0)?;
    put_ns(
        &bak.join("plus-one-ns.txt"),
        b"p1n",
        exact_cutoff - 1,
        999_999_999,
    )?;
    put_ns(&bak.join("future.txt"), b"fut", now_secs as i64 + 3600, 0)?;

    let rep_edge = run_retention_prune(
        &t3,
        &RetentionPolicy {
            keep_recent: 0,
            max_age_days: 7,
            dry_run: false,
            excluded_paths: Vec::new(),
        },
        Some(now_secs),
    )?;
    assert!(rep_edge.ok);
    assert_eq!(rep_edge.total_pruned, 2);
    assert!(bak.join("exact-boundary.txt").exists());
    assert!(bak.join("future.txt").exists());
    assert!(!bak.join("plus-one-sec.txt").exists());
    assert!(!bak.join("plus-one-ns.txt").exists());

    // 3. max_age_days=0 with keep_recent=0 prunes past files but keeps future files.
    let rep_zero = run_retention_prune(
        &t3,
        &RetentionPolicy {
            keep_recent: 0,
            max_age_days: 0,
            dry_run: false,
            excluded_paths: Vec::new(),
        },
        Some(now_secs),
    )?;
    assert!(rep_zero.ok);
    assert_eq!(rep_zero.buckets[1].pruned_items, vec!["exact-boundary.txt"]);
    assert!(bak.join("future.txt").exists());

    // 4. Overflow in max_age_days * 86_400 must fail closed.
    let overflow = run_retention_prune(
        &t3,
        &RetentionPolicy {
            keep_recent: 0,
            max_age_days: 213_503_982_334_602,
            dry_run: true,
            excluded_paths: Vec::new(),
        },
        Some(now_secs),
    );
    assert!(matches!(overflow, Err(T3Error::Protocol(_))));
    Ok(())
}

#[test]
fn retention_cooperative_cancel_stops_mid_bucket() -> T3Result<()> {
    let root = tmp("cancel")?;
    let t3 = root.0.join(".t3");
    let bak = t3.join("hub/backups");
    fs::create_dir_all(&bak)?;

    let now: u64 = 1_800_000_000;
    let old = (now - 20 * SECONDS_PER_DAY) as i64;
    for i in 1..=4i64 {
        put(&bak.join(format!("old-{i}.bak")), b"1234", old + i * 60)?;
    }

    let cancel = AtomicBool::new(false);
    let calls = Cell::new(0usize);
    let hook = |stage: TestHookStage, _bucket: &Path, _name: &str| {
        if stage == TestHookStage::BeforePreCheck {
            let n = calls.get() + 1;
            calls.set(n);
            if n == 1 {
                // Cancel after first candidate starts so remaining candidates stop.
                cancel.store(true, Ordering::Release);
            }
        }
    };

    let rep = run_retention_prune_internal(
        &t3,
        &RetentionPolicy {
            keep_recent: 0,
            max_age_days: 7,
            dry_run: false,
            excluded_paths: Vec::new(),
        },
        Timestamp::new(now as i64, 0),
        Some(&cancel),
        DEFAULT_LOCK_WAIT_TIMEOUT,
        Some(&hook),
    )?;
    assert!(rep.ok);
    assert!(rep.cancelled);
    assert_eq!(rep.total_pruned, 1);
    assert!(bak.join("old-1.bak").exists());
    Ok(())
}
