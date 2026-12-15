//! Strict zero-write SQLite VFS wrapper (`t3_strict_ro`) over the platform `unix` VFS.
//!
//! Blocks every write/create/delete/truncate/sync/WAL-recovery path at the VFS boundary while
//! allowing zero-write reads of live uncheckpointed WAL frames from a healthy WAL+SHM database.

use crate::{T3Error, T3Result};
use rusqlite::ffi::{
    self, sqlite3_file, sqlite3_filename, sqlite3_int64, sqlite3_io_methods, sqlite3_vfs,
};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::{align_of, size_of};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

/// Registered SQLite VFS name for strictly read-only WAL+SHM reads.
pub const STRICT_RO_VFS_NAME: &str = "t3_strict_ro";
static VFS_INIT: OnceLock<Result<(), String>> = OnceLock::new();

#[repr(C)]
struct RoFile {
    base: sqlite3_file,
    inner_methods: *const sqlite3_io_methods,
    owned_filename: sqlite3_filename,
}

const INNER_FILE_OFFSET: usize =
    size_of::<RoFile>().div_ceil(align_of::<usize>()) * align_of::<usize>();

static RO_IO_METHODS: sqlite3_io_methods = sqlite3_io_methods {
    iVersion: 2,
    xClose: Some(ro_x_close),
    xRead: Some(ro_x_read),
    xWrite: Some(ro_x_write),
    xTruncate: Some(ro_x_truncate),
    xSync: Some(ro_x_sync),
    xFileSize: Some(ro_x_file_size),
    xLock: Some(ro_x_lock),
    xUnlock: Some(ro_x_unlock),
    xCheckReservedLock: Some(ro_x_check_reserved_lock),
    xFileControl: Some(ro_x_file_control),
    xSectorSize: Some(ro_x_sector_size),
    xDeviceCharacteristics: Some(ro_x_device_characteristics),
    xShmMap: Some(ro_x_shm_map),
    xShmLock: Some(ro_x_shm_lock),
    xShmBarrier: Some(ro_x_shm_barrier),
    xShmUnmap: Some(ro_x_shm_unmap),
    xFetch: None,
    xUnfetch: None,
};

/// Registers the strict zero-write SQLite VFS once per process (non-default).
pub fn ensure_strict_ro_vfs_registered() -> T3Result<()> {
    VFS_INIT
        .get_or_init(register_strict_ro_vfs)
        .as_ref()
        .copied()
        .map_err(|msg| T3Error::Sqlite(msg.clone()))
}

fn register_strict_ro_vfs() -> Result<(), String> {
    // SAFETY: `sqlite3_initialize` and `sqlite3_vfs_find` are thread-safe SQLite APIs;
    // any non-null VFS pointer returned remains valid for the lifetime of SQLite.
    let (init_rc, base_vfs) = unsafe {
        let rc = ffi::sqlite3_initialize();
        #[cfg(unix)]
        let primary = ffi::sqlite3_vfs_find(c"unix".as_ptr());
        #[cfg(not(unix))]
        let primary = ptr::null_mut();
        let vfs = if primary.is_null() {
            ffi::sqlite3_vfs_find(ptr::null())
        } else {
            primary
        };
        (rc, vfs)
    };
    if init_rc != ffi::SQLITE_OK {
        return Err(format!("sqlite3_initialize failed with rc={init_rc}"));
    }
    // SAFETY: Non-null `base_vfs` from `sqlite3_vfs_find` stays valid for process lifetime.
    let base = unsafe { base_vfs.as_ref() }
        .ok_or_else(|| "unable to locate base SQLite unix/default VFS".to_owned())?;
    let total_sz = (base.xOpen.is_some() && base.szOsFile > 0)
        .then(|| usize::try_from(base.szOsFile).ok())
        .flatten()
        .and_then(|sz| INNER_FILE_OFFSET.checked_add(sz))
        .and_then(|n| c_int::try_from(n).ok())
        .ok_or_else(|| "base SQLite VFS invalid xOpen/szOsFile".to_owned())?;
    let raw_vfs = Box::into_raw(Box::new(sqlite3_vfs {
        iVersion: base.iVersion.min(2),
        szOsFile: total_sz,
        pNext: ptr::null_mut(),
        zName: c"t3_strict_ro".as_ptr(),
        pAppData: base_vfs.cast::<c_void>(),
        xOpen: Some(ro_x_open),
        xDelete: Some(ro_x_delete),
        xAccess: base.xAccess.map(|_| ro_x_access as _),
        xFullPathname: base.xFullPathname.map(|_| ro_x_full_pathname as _),
        xDlOpen: None,
        xDlError: None,
        xDlSym: None,
        xDlClose: None,
        xRandomness: base.xRandomness.map(|_| ro_x_randomness as _),
        xSleep: base.xSleep.map(|_| ro_x_sleep as _),
        xCurrentTime: base.xCurrentTime.map(|_| ro_x_current_time as _),
        xGetLastError: base.xGetLastError.map(|_| ro_x_get_last_error as _),
        xCurrentTimeInt64: base.xCurrentTimeInt64.map(|_| ro_x_current_time_int64 as _),
        xSetSystemCall: None,
        xGetSystemCall: None,
        xNextSystemCall: None,
        ..*base
    }));
    // SAFETY: `raw_vfs` has static callbacks and `makeDflt = 0`; reclaim it on error.
    let rc = unsafe { ffi::sqlite3_vfs_register(raw_vfs, 0) };
    if rc != ffi::SQLITE_OK {
        // SAFETY: Registration failed so SQLite does not retain `raw_vfs`.
        let _ = unsafe { Box::from_raw(raw_vfs) };
        return Err(format!("sqlite3_vfs_register failed with rc={rc}"));
    }
    Ok(())
}

/// Clones a `MAIN_DB` filename with `readonly_shm=1` so `unix` VFS opens `-shm` strictly
/// `O_RDONLY|O_NOFOLLOW` and never calls `O_RDWR|O_CREAT` or `ftruncate` on `-shm`.
///
/// # Safety
/// `z_name` must be a non-null `sqlite3_filename` passed by SQLite core to `xOpen` for `MAIN_DB`.
unsafe fn build_readonly_shm_filename(z_name: sqlite3_filename) -> sqlite3_filename {
    let or_empty = |p: *const c_char| if p.is_null() { c"".as_ptr() } else { p };
    // SAFETY: `z_name` is a valid SQLite core `MAIN_DB` filename; returned pointers stay valid
    // inside `z_name` and are copied into SQLite-owned memory by `sqlite3_create_filename`.
    unsafe {
        let z_db = ffi::sqlite3_filename_database(z_name);
        if z_db.is_null() {
            return ptr::null();
        }
        let mut params = Vec::with_capacity(8);
        for idx in 0.. {
            let key = ffi::sqlite3_uri_key(z_name, idx);
            if key.is_null() {
                break;
            }
            if CStr::from_ptr(key) != c"readonly_shm" {
                params.extend([key, or_empty(ffi::sqlite3_uri_parameter(z_name, key))]);
            }
        }
        params.extend([c"readonly_shm".as_ptr(), c"1".as_ptr()]);
        let Ok(n) = c_int::try_from(params.len() / 2) else {
            return ptr::null();
        };
        let j = or_empty(ffi::sqlite3_filename_journal(z_name));
        let w = or_empty(ffi::sqlite3_filename_wal(z_name));
        ffi::sqlite3_create_filename(z_db, j, w, n, params.as_mut_ptr())
    }
}

macro_rules! delegate_vfs {
    ($v:expr, $f:ident, $fb:expr $(, $a:expr)*) => {{
        // SAFETY: `$v` is null or our registered VFS wrapping a valid base `sqlite3_vfs`.
        unsafe {
            let b = $v.as_ref().map_or(ptr::null_mut(), |x| x.pAppData.cast::<sqlite3_vfs>());
            match b.as_ref().and_then(|t| t.$f) {
                Some(f) => f(b $(, $a)*),
                None => $fb,
            }
        }
    }};
}

macro_rules! delegate_io {
    ($p:expr, $f:ident, $fb:expr $(, $a:expr)*) => {{
        // SAFETY: `$p` is null or a live `RoFile` with `inner` at `INNER_FILE_OFFSET`.
        unsafe {
            let m = $p.cast::<RoFile>().as_ref().map_or(ptr::null(), |r| r.inner_methods);
            match m.as_ref().and_then(|t| t.$f) {
                Some(f) => f($p.cast::<u8>().add(INNER_FILE_OFFSET).cast() $(, $a)*),
                None => $fb,
            }
        }
    }};
}

unsafe extern "C" fn ro_x_open(
    v: *mut sqlite3_vfs,
    z_name: sqlite3_filename,
    p_file: *mut sqlite3_file,
    flags: c_int,
    p_out: *mut c_int,
) -> c_int {
    // SAFETY: SQLite provides `szOsFile >= size_of::<RoFile>()` writable bytes for `p_file`.
    let Some(ro) = (unsafe { p_file.cast::<RoFile>().as_mut() }) else {
        return ffi::SQLITE_CANTOPEN;
    };
    (ro.base.pMethods, ro.inner_methods, ro.owned_filename) =
        (ptr::null(), ptr::null(), ptr::null());
    let rw_create = ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_READWRITE;
    if z_name.is_null() || ((flags & ffi::SQLITE_OPEN_WAL) == 0 && (flags & rw_create) != 0) {
        return ffi::SQLITE_READONLY;
    }
    let strip = rw_create | ffi::SQLITE_OPEN_DELETEONCLOSE | ffi::SQLITE_OPEN_EXCLUSIVE;
    let mut ro_fl = (flags & !strip) | ffi::SQLITE_OPEN_READONLY | ffi::SQLITE_OPEN_NOFOLLOW;
    let owned = if (flags & ffi::SQLITE_OPEN_MAIN_DB) != 0 {
        // SAFETY: `z_name` is a non-null SQLite core `MAIN_DB` filename.
        let built = unsafe { build_readonly_shm_filename(z_name) };
        if built.is_null() {
            return ffi::SQLITE_NOMEM;
        }
        ro_fl |= ffi::SQLITE_OPEN_URI;
        built
    } else {
        ptr::null()
    };
    let name = if owned.is_null() { z_name } else { owned };
    // SAFETY: `p_file` has `INNER_FILE_OFFSET + base.szOsFile` bytes allocated by SQLite.
    let inner: *mut sqlite3_file = unsafe { p_file.cast::<u8>().add(INNER_FILE_OFFSET).cast() };
    let mut out_fl: c_int = 0;
    let rc = delegate_vfs!(
        v,
        xOpen,
        ffi::SQLITE_CANTOPEN,
        name,
        inner,
        ro_fl,
        &raw mut out_fl
    );
    // SAFETY: `inner` is initialized when `rc == SQLITE_OK`; free `owned` on failure and
    // sanitize `p_out` (when non-null) to strictly read-only.
    unsafe {
        let methods = (rc == ffi::SQLITE_OK).then(|| (*inner).pMethods);
        let Some(methods) = methods.filter(|m| !m.is_null()) else {
            if !owned.is_null() {
                ffi::sqlite3_free_filename(owned);
            }
            return match rc {
                ffi::SQLITE_OK => ffi::SQLITE_CANTOPEN,
                err => err,
            };
        };
        ro.inner_methods = methods;
        ro.owned_filename = owned;
        ro.base.pMethods = &raw const RO_IO_METHODS;
        if let Some(out) = p_out.as_mut() {
            *out = (out_fl & !rw_create) | ffi::SQLITE_OPEN_READONLY;
        }
    }
    ffi::SQLITE_OK
}

macro_rules! forward_fns {
    ([vfs $($vn:ident => $vf:ident ($vfb:expr) ($($va:ident : $vt:ty),*);)+]
     [io  $($in_:ident => $if_:ident ($ifb:expr) ($($ia:ident : $it:ty),*);)+]
     [deny $($dn:ident ($($dt:ty),*);)+]) => {
        $(unsafe extern "C" fn $vn(v: *mut sqlite3_vfs, $($va: $vt),*) -> c_int {
            delegate_vfs!(v, $vf, $vfb $(, $va)*)
        })+
        $(unsafe extern "C" fn $in_(p: *mut sqlite3_file, $($ia: $it),*) -> c_int {
            delegate_io!(p, $if_, $ifb $(, $ia)*)
        })+
        $(unsafe extern "C" fn $dn($(_: $dt),*) -> c_int { ffi::SQLITE_READONLY })+
    };
}

forward_fns! {
    [vfs
        ro_x_full_pathname => xFullPathname (ffi::SQLITE_CANTOPEN_FULLPATH) (z: *const c_char, n: c_int, o: *mut c_char);
        ro_x_randomness => xRandomness (0) (n: c_int, o: *mut c_char);
        ro_x_sleep => xSleep (0) (us: c_int);
        ro_x_current_time => xCurrentTime (ffi::SQLITE_ERROR) (o: *mut f64);
        ro_x_get_last_error => xGetLastError (0) (n: c_int, b: *mut c_char);
        ro_x_current_time_int64 => xCurrentTimeInt64 (ffi::SQLITE_ERROR) (o: *mut sqlite3_int64);
    ]
    [io
        ro_x_read => xRead (ffi::SQLITE_IOERR_READ) (b: *mut c_void, a: c_int, o: sqlite3_int64);
        ro_x_file_size => xFileSize (ffi::SQLITE_IOERR_FSTAT) (s: *mut sqlite3_int64);
        ro_x_unlock => xUnlock (ffi::SQLITE_OK) (l: c_int);
        ro_x_check_reserved_lock => xCheckReservedLock (ffi::SQLITE_IOERR_CHECKRESERVEDLOCK) (o: *mut c_int);
        ro_x_sector_size => xSectorSize (4096) ();
        ro_x_device_characteristics => xDeviceCharacteristics (0) ();
    ]
    [deny
        ro_x_delete (*mut sqlite3_vfs, *const c_char, c_int);
        ro_x_write (*mut sqlite3_file, *const c_void, c_int, sqlite3_int64);
        ro_x_truncate (*mut sqlite3_file, sqlite3_int64);
        ro_x_sync (*mut sqlite3_file, c_int);
    ]
}

unsafe extern "C" fn ro_x_access(
    v: *mut sqlite3_vfs,
    z: *const c_char,
    fl: c_int,
    out: *mut c_int,
) -> c_int {
    if fl == ffi::SQLITE_ACCESS_READWRITE {
        // SAFETY: `out` is null or a writable output pointer provided by SQLite.
        if let Some(slot) = unsafe { out.as_mut() } {
            *slot = 0;
        }
        return ffi::SQLITE_OK;
    }
    delegate_vfs!(v, xAccess, ffi::SQLITE_IOERR_ACCESS, z, fl, out)
}

unsafe extern "C" fn ro_x_close(p: *mut sqlite3_file) -> c_int {
    let rc = delegate_io!(p, xClose, ffi::SQLITE_OK);
    // SAFETY: `inner` is closed; free `owned_filename` (if allocated) and clear wrapper pointers.
    unsafe {
        if let Some(ro) = p.cast::<RoFile>().as_mut() {
            if !ro.owned_filename.is_null() {
                ffi::sqlite3_free_filename(ro.owned_filename);
            }
            (ro.base.pMethods, ro.inner_methods, ro.owned_filename) =
                (ptr::null(), ptr::null(), ptr::null());
        }
    }
    rc
}

unsafe extern "C" fn ro_x_lock(p: *mut sqlite3_file, e_lock: c_int) -> c_int {
    if e_lock > ffi::SQLITE_LOCK_SHARED {
        return ffi::SQLITE_READONLY;
    }
    delegate_io!(p, xLock, ffi::SQLITE_OK, e_lock)
}

unsafe extern "C" fn ro_x_file_control(p: *mut sqlite3_file, op: c_int, arg: *mut c_void) -> c_int {
    if op == ffi::SQLITE_FCNTL_FILE_POINTER {
        // SAFETY: `SQLITE_FCNTL_FILE_POINTER` expects `*mut *mut sqlite3_file` in `arg`.
        if let Some(slot) = unsafe { arg.cast::<*mut sqlite3_file>().as_mut() } {
            *slot = p;
        }
        return ffi::SQLITE_OK;
    }
    const ALLOW: &[c_int] = &[
        ffi::SQLITE_FCNTL_LOCKSTATE,
        ffi::SQLITE_FCNTL_LAST_ERRNO,
        ffi::SQLITE_FCNTL_HAS_MOVED,
        ffi::SQLITE_FCNTL_VFSNAME,
        ffi::SQLITE_FCNTL_BUSYHANDLER,
        ffi::SQLITE_FCNTL_WAL_BLOCK,
        ffi::SQLITE_FCNTL_LOCK_TIMEOUT,
        ffi::SQLITE_FCNTL_DATA_VERSION,
        ffi::SQLITE_FCNTL_EXTERNAL_READER,
    ];
    if !ALLOW.contains(&op) {
        return ffi::SQLITE_NOTFOUND;
    }
    delegate_io!(p, xFileControl, ffi::SQLITE_NOTFOUND, op, arg)
}

unsafe extern "C" fn ro_x_shm_map(
    p: *mut sqlite3_file,
    pg: c_int,
    sz: c_int,
    wr: c_int,
    pp: *mut *mut c_void,
) -> c_int {
    if wr != 0 {
        // SAFETY: `pp` is null or a writable output slot provided by SQLite.
        if let Some(slot) = unsafe { pp.as_mut() } {
            *slot = ptr::null_mut();
        }
        return ffi::SQLITE_READONLY_RECOVERY;
    }
    let rc = delegate_io!(p, xShmMap, ffi::SQLITE_READONLY_RECOVERY, pg, sz, 0, pp);
    // SAFETY: Always return `SQLITE_READONLY` (never `SQLITE_OK`) for a valid mapping so SQLite
    // sets `WAL_SHM_RDONLY` and skips `aReadMark` writes; reject `CANTINIT`/unmapped with `RECOVERY`.
    unsafe {
        if matches!(rc, ffi::SQLITE_OK | ffi::SQLITE_READONLY)
            && pp.as_ref().is_some_and(|m| !m.is_null())
        {
            return ffi::SQLITE_READONLY;
        }
        if matches!(
            rc,
            ffi::SQLITE_OK | ffi::SQLITE_READONLY | ffi::SQLITE_READONLY_CANTINIT
        ) {
            if let Some(slot) = pp.as_mut() {
                *slot = ptr::null_mut();
            }
            return ffi::SQLITE_READONLY_RECOVERY;
        }
    }
    rc
}

unsafe extern "C" fn ro_x_shm_lock(p: *mut sqlite3_file, off: c_int, n: c_int, fl: c_int) -> c_int {
    if (fl & ffi::SQLITE_SHM_LOCK) != 0 && (fl & ffi::SQLITE_SHM_EXCLUSIVE) != 0 {
        return ffi::SQLITE_READONLY_RECOVERY;
    }
    delegate_io!(p, xShmLock, ffi::SQLITE_IOERR_SHMLOCK, off, n, fl)
}

unsafe extern "C" fn ro_x_shm_barrier(p: *mut sqlite3_file) {
    delegate_io!(p, xShmBarrier, ());
}
unsafe extern "C" fn ro_x_shm_unmap(p: *mut sqlite3_file, _: c_int) -> c_int {
    delegate_io!(p, xShmUnmap, ffi::SQLITE_OK, 0)
}

/// Encodes an absolute filesystem path into a SQLite `file:` URI with `query`.
pub fn encode_sqlite_uri_with_query(path: &Path, query: &str) -> String {
    #[cfg(unix)]
    let raw_bytes = path.as_os_str().as_bytes();
    #[cfg(not(unix))]
    let owned_utf8 = path.to_string_lossy().replace('\\', "/");
    #[cfg(not(unix))]
    let raw_bytes = owned_utf8.as_bytes();

    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut uri = String::with_capacity(raw_bytes.len() + query.len() + 16);
    uri.push_str("file:");
    for &b in raw_bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            uri.push(char::from(b));
        } else {
            uri.push('%');
            uri.push(char::from(HEX[usize::from(b >> 4)]));
            uri.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
    if !query.is_empty() {
        uri.push('?');
        uri.push_str(query);
    }
    uri
}
