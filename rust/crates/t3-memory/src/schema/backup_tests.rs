use super::super::sha256_stream::{STREAM_HASH_BUF_SIZE, hash_file_streaming};
use super::*;
use crate::schema::{VaultDb, put_meta};
use rusqlite::Connection;
use std::sync::atomic::{AtomicUsize, Ordering};
use t3_core::sha256_hex;

struct SandboxDir(PathBuf);

impl SandboxDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "t3-mem-sqlite-hardening-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for SandboxDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn writable_and_readonly_connections_enforce_all_hardened_pragmas() {
    let dir = SandboxDir::new("pragmas");
    let db_path = dir.0.join("index.sqlite");
    let rw = VaultDb::open(&db_path).unwrap();

    let jm: String = rw
        .conn()
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(jm.to_ascii_lowercase(), "wal");
    for (pragma, expected) in [
        ("PRAGMA synchronous;", 1_i64),
        ("PRAGMA busy_timeout;", 5000),
        ("PRAGMA foreign_keys;", 1),
        ("PRAGMA cache_size;", -64000),
        ("PRAGMA journal_size_limit;", 4_194_304),
    ] {
        let val: i64 = rw.conn().query_row(pragma, [], |r| r.get(0)).unwrap();
        assert_eq!(val, expected, "{pragma}");
    }

    let ro = VaultDb::open_readonly(&db_path).unwrap();
    for (pragma, expected) in [
        ("PRAGMA busy_timeout;", 5000_i64),
        ("PRAGMA query_only;", 1),
        ("PRAGMA foreign_keys;", 1),
        ("PRAGMA cache_size;", -64000),
    ] {
        let val: i64 = ro.conn().query_row(pragma, [], |r| r.get(0)).unwrap();
        assert_eq!(val, expected, "ro {pragma}");
    }
}

#[test]
fn vault_backups_table_is_strict_and_rejects_wrong_column_types() {
    let dir = SandboxDir::new("strict");
    let db = VaultDb::open(dir.0.join("index.sqlite")).unwrap();

    let table_sql: String = db
        .conn()
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='vault_backups'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(table_sql.to_ascii_uppercase().contains("STRICT"));

    assert!(
        db.conn()
            .execute(
                "INSERT INTO vault_backups(id, created_at_ms, backup_path, size_bytes, sha256)
                 VALUES ('bak_bad_ts', 'not-int', '/tmp/a.sqlite', 1024, 'abc')",
                [],
            )
            .is_err()
    );
    assert!(
        db.conn()
            .execute(
                "INSERT INTO vault_backups(id, created_at_ms, backup_path, size_bytes, sha256)
                 VALUES ('bak_bad_sz', 1700000000000, '/tmp/b.sqlite', 'not-sz', 'def')",
                [],
            )
            .is_err()
    );
    db.conn()
        .execute(
            "INSERT INTO vault_backups(id, created_at_ms, backup_path, size_bytes, sha256)
             VALUES ('bak_good', 1700000000000, '/tmp/c.sqlite', 4096, 'deadbeef')",
            [],
        )
        .unwrap();
}

#[test]
fn backup_vacuum_into_creates_verified_standalone_db_and_records_ledger() {
    let dir = SandboxDir::new("vacuum-ok");
    let db_path = dir.0.join("index.sqlite");
    let db = VaultDb::open(&db_path).unwrap();
    put_meta(db.conn(), "backup_probe", "hello-vacuum").unwrap();

    let backups_dir = dir.0.join("backups");
    let dest = backups_dir.join("snap'quote.sqlite");
    let receipt = db.backup_vacuum_into(&dest).unwrap();

    assert!(receipt.id.starts_with("bak_"));
    assert!(receipt.created_at_ms > 0);
    assert!(receipt.size_bytes > 0);
    assert_eq!(receipt.sha256.len(), 64);
    assert!(receipt.backup_path.exists());
    assert!(
        fs::read_dir(&backups_dir)
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().starts_with(".t3bak."))
    );

    #[cfg(unix)]
    {
        let mode = fs::metadata(&receipt.backup_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "backup file must have 0600 permissions");
    }

    let raw_bytes = fs::read(&receipt.backup_path).unwrap();
    assert_eq!(raw_bytes.len() as u64, receipt.size_bytes);
    assert_eq!(sha256_hex(&raw_bytes), receipt.sha256);

    let backup_conn = Connection::open(&receipt.backup_path).unwrap();
    let integrity: String = backup_conn
        .query_row("PRAGMA integrity_check;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let probe_val: String = backup_conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'backup_probe'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(probe_val, "hello-vacuum");

    let (logged_path, logged_size, logged_sha): (String, i64, String) = db
        .conn()
        .query_row(
            "SELECT backup_path, size_bytes, sha256 FROM vault_backups WHERE id = ?1",
            params![receipt.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(PathBuf::from(logged_path), receipt.backup_path);
    assert_eq!(logged_size as u64, receipt.size_bytes);
    assert_eq!(logged_sha, receipt.sha256);

    let dup = db.backup_vacuum_into(&dest).unwrap_err();
    assert!(matches!(
        dup,
        T3Error::Io(ref e) if e.kind() == ErrorKind::AlreadyExists
    ));
}

#[cfg(unix)]
#[test]
fn staging_dir_is_0700_raii_cleaned_and_linkat_refuses_overwrite() {
    let dir = SandboxDir::new("staging-0700");
    let parent_guard = SafePathGuard::open_or_create_dir_no_follow(&dir.0).unwrap();
    let (parent_dirfd, _, _) = parent_guard
        .open_verified_dir(Path::new("."), false)
        .unwrap();

    let staging_path: PathBuf;
    {
        let staging = create_private_staging_dir(&parent_guard, &parent_dirfd).unwrap();
        staging_path = parent_guard.anchor().join(&staging.dir_name);
        let mode = fs::metadata(&staging_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "private staging directory must be 0700");

        fs::write(staging_path.join(STAGING_FILE_NAME), b"staged-content").unwrap();
        let existing = parent_guard.anchor().join("existing.sqlite");
        fs::write(&existing, b"do-not-clobber").unwrap();

        let c_existing = unix_sys::c_segment(OsStr::new("existing.sqlite")).unwrap();
        let err = unix_sys::linkat_non_overwrite(
            staging.staging_dirfd.as_fd(),
            &staging.c_file_name,
            parent_dirfd.as_fd(),
            &c_existing,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            T3Error::Io(ref e) if e.kind() == ErrorKind::AlreadyExists
        ));
        assert_eq!(fs::read(&existing).unwrap(), b"do-not-clobber");
    }
    assert!(!staging_path.exists());
}

#[test]
fn ledger_write_lock_failure_reclaims_published_file_and_allows_immediate_retry() {
    let dir = SandboxDir::new("ledger-reclaim");
    let db_path = dir.0.join("index.sqlite");
    let db = VaultDb::open(&db_path).unwrap();
    put_meta(db.conn(), "reclaim_probe", "survives-retry").unwrap();
    db.conn()
        .execute_batch("PRAGMA busy_timeout = 10;")
        .unwrap();

    let dest = dir.0.join("backups").join("retryable.sqlite");
    let blocker = Connection::open(&db_path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let err = db.backup_vacuum_into(&dest).unwrap_err();
    assert!(matches!(err, T3Error::Sqlite(_)));
    assert!(
        !dest.exists(),
        "PublishedFileGuard must reclaim published backup on ledger write failure"
    );
    assert!(
        fs::read_dir(dir.0.join("backups"))
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().starts_with(".t3bak."))
    );

    blocker.execute_batch("ROLLBACK;").unwrap();
    drop(blocker);

    let receipt = db.backup_vacuum_into(&dest).unwrap();
    assert!(receipt.backup_path.exists());
    let ledger_count: i64 = db
        .conn()
        .query_row("SELECT COUNT(*) FROM vault_backups", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ledger_count, 1);
}

#[cfg(unix)]
#[test]
fn published_file_guard_never_deletes_external_file_with_different_inode() {
    let dir = SandboxDir::new("guard-ino");
    let parent_guard = SafePathGuard::open_or_create_dir_no_follow(&dir.0).unwrap();
    let (parent_dirfd, _, _) = parent_guard
        .open_verified_dir(Path::new("."), false)
        .unwrap();

    let target = parent_guard.anchor().join("replaced.sqlite");
    fs::write(&target, b"original-backup").unwrap();
    let orig_meta = fs::metadata(&target).unwrap();
    let c_leaf = unix_sys::c_segment(OsStr::new("replaced.sqlite")).unwrap();

    {
        let _guard = PublishedFileGuard::new(
            parent_guard.clone(),
            parent_dirfd.try_clone().unwrap(),
            OsString::from("replaced.sqlite"),
            c_leaf,
            orig_meta.dev(),
            orig_meta.ino(),
        );
        let external = parent_guard.anchor().join("external.tmp");
        fs::write(&external, b"external-file-must-survive").unwrap();
        fs::rename(&external, &target).unwrap();
        assert_ne!(fs::metadata(&target).unwrap().ino(), orig_meta.ino());
    }

    assert!(target.exists());
    assert_eq!(fs::read(&target).unwrap(), b"external-file-must-survive");
}

#[test]
fn streaming_sha256_matches_whole_file_sha256_across_chunk_and_block_boundaries() {
    let dir = SandboxDir::new("stream-sha");
    let sizes = [
        0usize,
        1,
        55,
        56,
        63,
        64,
        65,
        128,
        STREAM_HASH_BUF_SIZE - 1,
        STREAM_HASH_BUF_SIZE,
        STREAM_HASH_BUF_SIZE + 1,
        STREAM_HASH_BUF_SIZE * 3 + 777,
    ];

    for size in sizes {
        let mut payload = vec![0u8; size];
        for (idx, b) in payload.iter_mut().enumerate() {
            *b = ((idx.wrapping_mul(31).wrapping_add(17)) & 0xff) as u8;
        }
        let path = dir.0.join(format!("blob-{size}.bin"));
        fs::write(&path, &payload).unwrap();

        let mut f = File::open(&path).unwrap();
        let (streamed_len, streamed_hex) = hash_file_streaming(&mut f).unwrap();
        assert_eq!(streamed_len, size as u64);
        assert_eq!(streamed_hex, sha256_hex(&payload));
    }
}

#[cfg(unix)]
#[test]
fn backup_vacuum_into_rejects_symlinks_traversal_and_readonly_db() {
    use std::os::unix::fs::symlink;

    let dir = SandboxDir::new("vacuum-reject");
    let outside = SandboxDir::new("vacuum-outside");
    let db_path = dir.0.join("index.sqlite");
    let db = VaultDb::open(&db_path).unwrap();

    let dangling_sym = dir.0.join("dangling.sqlite");
    symlink(outside.0.join("escaped.sqlite"), &dangling_sym).unwrap();
    assert!(matches!(
        db.backup_vacuum_into(&dangling_sym),
        Err(T3Error::SymlinkEscape { .. })
    ));
    assert!(!outside.0.join("escaped.sqlite").exists());

    let sym_parent = dir.0.join("sym-dir");
    symlink(&outside.0, &sym_parent).unwrap();
    assert!(matches!(
        db.backup_vacuum_into(&sym_parent.join("nested").join("bak.sqlite")),
        Err(T3Error::SymlinkEscape { .. })
    ));

    assert!(matches!(
        db.backup_vacuum_into(&dir.0.join("sub").join("..").join("bak.sqlite")),
        Err(T3Error::InvalidProjectScope(_))
    ));
    assert!(matches!(
        db.backup_vacuum_into(Path::new("relative-bak.sqlite")),
        Err(T3Error::InvalidProjectScope(_))
    ));

    let ro = VaultDb::open_readonly(&db_path).unwrap();
    assert!(matches!(
        ro.backup_vacuum_into(&dir.0.join("ro-bak.sqlite")),
        Err(T3Error::InvalidProjectScope(_))
    ));
}
