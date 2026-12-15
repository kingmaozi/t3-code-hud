use super::{Path, T3Error, ro_vfs::*};
use crate::schema::{VaultDb, get_meta, put_meta};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use t3_core::sha256_hex;

type FileDigest = Option<(u64, String)>;
type TripletDigest = (FileDigest, FileDigest, FileDigest);

struct VfsTestDir(PathBuf);

impl VfsTestDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("t3-mem-ro-vfs-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for VfsTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sidecar(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn snapshot_file(path: &Path) -> FileDigest {
    let bytes = fs::read(path).ok()?;
    Some((bytes.len() as u64, sha256_hex(&bytes)))
}

fn snapshot_triplet(db_path: &Path) -> TripletDigest {
    (
        snapshot_file(db_path),
        snapshot_file(&sidecar(db_path, "-wal")),
        snapshot_file(&sidecar(db_path, "-shm")),
    )
}

#[test]
fn strict_ro_vfs_rejects_create_and_readwrite_opens_with_zero_files_created() {
    ensure_strict_ro_vfs_registered().unwrap();
    let dir = VfsTestDir::new("reject-rw");
    let missing = dir.0.join("must-not-exist.sqlite");

    let res = Connection::open_with_flags_and_vfs(
        &missing,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        STRICT_RO_VFS_NAME,
    );
    assert!(res.is_err());
    assert!(!missing.exists());
}

#[test]
fn open_readonly_immutable_mode_leaves_clean_db_and_sidecars_untouched() {
    let dir = VfsTestDir::new("immutable");
    let special_dir = dir.0.join("dir with #?% spaces");
    fs::create_dir_all(&special_dir).unwrap();
    let db_path = special_dir.join("index.sqlite");

    {
        let rw = VaultDb::open(&db_path).unwrap();
        put_meta(rw.conn(), "immutable_key", "immutable_val").unwrap();
    }
    assert!(!sidecar(&db_path, "-shm").exists());

    let before = snapshot_triplet(&db_path);
    {
        let ro = VaultDb::open_readonly(&db_path).unwrap();
        assert_eq!(
            get_meta(ro.conn(), "immutable_key").unwrap().as_deref(),
            Some("immutable_val")
        );
        assert!(put_meta(ro.conn(), "immutable_key", "mutated").is_err());
    }
    assert_eq!(before, snapshot_triplet(&db_path));
    assert!(!sidecar(&db_path, "-shm").exists());
}

#[test]
fn open_readonly_active_wal_reads_uncheckpointed_frames_with_zero_sidecar_changes() {
    let dir = VfsTestDir::new("active-wal");
    let db_path = dir.0.join("index.sqlite");
    let rw = VaultDb::open(&db_path).unwrap();
    rw.conn()
        .execute_batch("PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    put_meta(rw.conn(), "wal_live", "uncheckpointed-frame-value").unwrap();

    assert!(fs::metadata(sidecar(&db_path, "-wal")).unwrap().len() > 0);
    assert!(fs::metadata(sidecar(&db_path, "-shm")).unwrap().len() > 0);

    let before = snapshot_triplet(&db_path);
    {
        let ro = VaultDb::open_readonly(&db_path).unwrap();
        assert_eq!(
            get_meta(ro.conn(), "wal_live").unwrap().as_deref(),
            Some("uncheckpointed-frame-value")
        );
        assert!(put_meta(ro.conn(), "wal_live", "illegal").is_err());
    }
    assert_eq!(
        before,
        snapshot_triplet(&db_path),
        "active WAL+SHM read-only open must leave index.sqlite, -wal, -shm byte-identical"
    );
}

#[test]
fn open_readonly_rejects_nonempty_wal_with_missing_shm_without_touching_dir() {
    let dir = VfsTestDir::new("missing-shm");
    let db_path = dir.0.join("index.sqlite");
    let (db_bytes, wal_bytes);
    {
        let rw = VaultDb::open(&db_path).unwrap();
        rw.conn()
            .execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        put_meta(rw.conn(), "orphan_wal", "unflushed").unwrap();
        db_bytes = fs::read(&db_path).unwrap();
        wal_bytes = fs::read(sidecar(&db_path, "-wal")).unwrap();
        assert!(!wal_bytes.is_empty());
    }

    let crash_dir = dir.0.join("crashed");
    fs::create_dir_all(&crash_dir).unwrap();
    let crash_db = crash_dir.join("index.sqlite");
    fs::write(&crash_db, &db_bytes).unwrap();
    fs::write(sidecar(&crash_db, "-wal"), &wal_bytes).unwrap();

    let before = snapshot_triplet(&crash_db);
    assert!(matches!(
        VaultDb::open_readonly(&crash_db),
        Err(T3Error::Sqlite(_))
    ));
    assert_eq!(before, snapshot_triplet(&crash_db));
    assert!(!sidecar(&crash_db, "-shm").exists());
}

#[test]
fn open_readonly_rejects_crash_leftover_and_corrupted_shm_with_zero_byte_mutation() {
    let dir = VfsTestDir::new("crash-corrupt-shm");
    let src_db = dir.0.join("src.sqlite");
    let (db_bytes, wal_bytes, mut shm_bytes);
    {
        let rw = VaultDb::open(&src_db).unwrap();
        rw.conn()
            .execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        put_meta(rw.conn(), "crash_key", "crash_val").unwrap();
        db_bytes = fs::read(&src_db).unwrap();
        wal_bytes = fs::read(sidecar(&src_db, "-wal")).unwrap();
        shm_bytes = fs::read(sidecar(&src_db, "-shm")).unwrap();
        assert!(!wal_bytes.is_empty() && !shm_bytes.is_empty());
    }

    // Case 1: Crash-leftover unrecovered `-wal` + `-shm` (no live DMS lock).
    let unrecovered_dir = dir.0.join("unrecovered");
    fs::create_dir_all(&unrecovered_dir).unwrap();
    let unrecovered_db = unrecovered_dir.join("index.sqlite");
    fs::write(&unrecovered_db, &db_bytes).unwrap();
    fs::write(sidecar(&unrecovered_db, "-wal"), &wal_bytes).unwrap();
    fs::write(sidecar(&unrecovered_db, "-shm"), &shm_bytes).unwrap();

    let before_unrecovered = snapshot_triplet(&unrecovered_db);
    assert!(matches!(
        VaultDb::open_readonly(&unrecovered_db),
        Err(T3Error::Sqlite(_))
    ));
    assert_eq!(before_unrecovered, snapshot_triplet(&unrecovered_db));

    // Case 2: Corrupted `-shm` header bytes.
    let corrupt_dir = dir.0.join("corrupt");
    fs::create_dir_all(&corrupt_dir).unwrap();
    let corrupt_db = corrupt_dir.join("index.sqlite");
    for b in shm_bytes.iter_mut().take(128) {
        *b ^= 0xA5;
    }
    fs::write(&corrupt_db, &db_bytes).unwrap();
    fs::write(sidecar(&corrupt_db, "-wal"), &wal_bytes).unwrap();
    fs::write(sidecar(&corrupt_db, "-shm"), &shm_bytes).unwrap();

    let before_corrupt = snapshot_triplet(&corrupt_db);
    assert!(matches!(
        VaultDb::open_readonly(&corrupt_db),
        Err(T3Error::Sqlite(_))
    ));
    assert_eq!(before_corrupt, snapshot_triplet(&corrupt_db));

    // Case 3: Zero-byte truncated `-shm` alongside non-empty `-wal`.
    let zero_dir = dir.0.join("zero-shm");
    fs::create_dir_all(&zero_dir).unwrap();
    let zero_db = zero_dir.join("index.sqlite");
    fs::write(&zero_db, &db_bytes).unwrap();
    fs::write(sidecar(&zero_db, "-wal"), &wal_bytes).unwrap();
    fs::write(sidecar(&zero_db, "-shm"), b"").unwrap();

    let before_zero = snapshot_triplet(&zero_db);
    assert!(matches!(
        VaultDb::open_readonly(&zero_db),
        Err(T3Error::Sqlite(_))
    ));
    assert_eq!(before_zero, snapshot_triplet(&zero_db));
}
