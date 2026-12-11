//! Strict zero-write SQLite VFS wrapper (`t3_memory_strict_ro`) and URI encoding
//! helpers for read-only database access.
//!
//! Guarantees that opening an active WAL database in read-only mode can never
//! create, truncate, write, or unlink `-wal`, `-shm`, or database files, even
//! when facing crash-leftover or corrupted `-shm` sidecars.

use core::ffi::{CStr, c_char, c_int, c_void};
use rusqlite::ffi;
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;
use t3_core::{T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

/// Registered SQLite VFS name for the strict read-only wrapper.
pub(super) const STRICT_RO_VFS_NAME: &str = "t3_memory_strict_ro";

const STRICT_RO_VFS_CNAME: &CStr = c"t3_memory_strict_ro";
const INNER_FILE_ALIGN: usize = 16;
const INNER_FILE_OFFSET: usize = align_up(size_of::<StrictRoFile>(), INNER_FILE_ALIGN);

const fn align_up(value: usize, align: usize) -> usize {
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

/// Wrapper `sqlite3_file` header placed at offset 0 of SQLite's file buffer.
///
/// Followed at byte offset [`INNER_FILE_OFFSET`] by `base_vfs.szOsFile` bytes
/// belonging to the wrapped `unix` (or default) VFS `sqlite3_file`.
#[repr(C)]
struct StrictRoFile {
    base: ffi::sqlite3_file,
    inner_methods: *const ffi::sqlite3_io_methods,
    inner_opened: bool,
}

static STRICT_RO_IO_METHODS_V1: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    iVersion: 1,
    xClose: Some(strict_ro_close),
    xRead: Some(strict_ro_read),
    xWrite: Some(strict_ro_write),
    xTruncate: Some(strict_ro_truncate),
    xSync: Some(strict_ro_sync),
    xFileSize: Some(strict_ro_file_size),
    xLock: Some(strict_ro_lock),
    xUnlock: Some(strict_ro_unlock),
    xCheckReservedLock: Some(strict_ro_check_reserved_lock),
    xFileControl: Some(strict_ro_file_control),
    xSectorSize: Some(strict_ro_sector_size),
    xDeviceCharacteristics: Some(strict_ro_device_characteristics),
    xShmMap: None,
    xShmLock: None,
    xShmBarrier: None,
    xShmUnmap: None,
    xFetch: None,
    xUnfetch: None,
};

static STRICT_RO_IO_METHODS_V2: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    iVersion: 2,
    xClose: Some(strict_ro_close),
    xRead: Some(strict_ro_read),
    xWrite: Some(strict_ro_write),
    xTruncate: Some(strict_ro_truncate),
    xSync: Some(strict_ro_sync),
    xFileSize: Some(strict_ro_file_size),
    xLock: Some(strict_ro_lock),
    xUnlock: Some(strict_ro_unlock),
    xCheckReservedLock: Some(strict_ro_check_reserved_lock),
    xFileControl: Some(strict_ro_file_control),
    xSectorSize: Some(strict_ro_sector_size),
    xDeviceCharacteristics: Some(strict_ro_device_characteristics),
    xShmMap: Some(strict_ro_shm_map),
    xShmLock: Some(strict_ro_shm_lock),
    xShmBarrier: Some(strict_ro_shm_barrier),
    xShmUnmap: Some(strict_ro_shm_unmap),
    xFetch: None,
    xUnfetch: None,
};

static REGISTER_ONCE: OnceLock<Result<(), String>> = OnceLock::new();

/// Ensures the process-global `t3_memory_strict_ro` SQLite VFS wrapper is
/// registered exactly once.
pub(super) fn ensure_strict_ro_vfs_registered() -> T3Result<()> {
    match REGISTER_ONCE.get_or_init(register_strict_ro_vfs) {
        Ok(()) => Ok(()),
        Err(msg) => Err(T3Error::Sqlite(msg.clone())),
    }
}

/// Encodes an absolute filesystem path into a SQLite `file:` URI with `query`.
pub(super) fn encode_sqlite_uri_with_query(path: &Path, query: &str) -> String {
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

fn register_strict_ro_vfs() -> Result<(), String> {
    // SAFETY: `sqlite3_initialize` is idempotent and thread-safe per SQLite docs.
    let init_rc = unsafe { ffi::sqlite3_initialize() };
    if init_rc != ffi::SQLITE_OK {
        return Err(format!("sqlite3_initialize failed with code {init_rc}"));
    }

    #[cfg(unix)]
    let base_vfs = {
        // SAFETY: `c"unix"` is a static NUL-terminated string; SQLite returns a static VFS pointer.
        unsafe { ffi::sqlite3_vfs_find(c"unix".as_ptr()) }
    };
    #[cfg(not(unix))]
    let base_vfs = {
        // SAFETY: Passing NULL queries SQLite's default process VFS.
        unsafe { ffi::sqlite3_vfs_find(ptr::null()) }
    };
    if base_vfs.is_null() {
        return Err("failed to locate underlying default SQLite VFS".to_owned());
    }

    // SAFETY: `base_vfs` was verified non-null and points to a process-lifetime `sqlite3_vfs`.
    let (base_version, base_sz_os_file, base_mx_pathname) = unsafe {
        (
            (*base_vfs).iVersion,
            (*base_vfs).szOsFile,
            (*base_vfs).mxPathname,
        )
    };
    let base_sz = usize::try_from(base_sz_os_file)
        .map_err(|_| format!("invalid underlying VFS szOsFile: {base_sz_os_file}"))?;
    let total_sz = INNER_FILE_OFFSET
        .checked_add(base_sz)
        .and_then(|n| c_int::try_from(n).ok())
        .ok_or_else(|| "strict RO VFS szOsFile overflow".to_owned())?;

    let raw_vfs = Box::into_raw(Box::new(ffi::sqlite3_vfs {
        iVersion: base_version.min(2),
        szOsFile: total_sz,
        mxPathname: base_mx_pathname,
        pNext: ptr::null_mut(),
        zName: STRICT_RO_VFS_CNAME.as_ptr(),
        pAppData: base_vfs.cast::<c_void>(),
        xOpen: Some(strict_ro_open),
        xDelete: Some(strict_ro_delete),
        xAccess: Some(strict_ro_access),
        xFullPathname: Some(strict_ro_full_pathname),
        xDlOpen: None,
        xDlError: None,
        xDlSym: None,
        xDlClose: None,
        xRandomness: Some(strict_ro_randomness),
        xSleep: Some(strict_ro_sleep),
        xCurrentTime: Some(strict_ro_current_time),
        xGetLastError: Some(strict_ro_get_last_error),
        xCurrentTimeInt64: (base_version >= 2).then_some(strict_ro_current_time_int64),
        xSetSystemCall: None,
        xGetSystemCall: None,
        xNextSystemCall: None,
    }));

    // SAFETY: `raw_vfs` is heap-pinned for the process lifetime with static `zName` and
    // valid `pAppData`; `makeDflt = 0` preserves SQLite's default VFS.
    let reg_rc = unsafe { ffi::sqlite3_vfs_register(raw_vfs, 0) };
    if reg_rc != ffi::SQLITE_OK {
        // SAFETY: Registration failed so SQLite does not retain `raw_vfs`.
        let _ = unsafe { Box::from_raw(raw_vfs) };
        return Err(format!(
            "sqlite3_vfs_register({STRICT_RO_VFS_NAME}) failed with code {reg_rc}"
        ));
    }
    Ok(())
}

/// Returns `(base_vfs, inner_file, inner_methods)` helpers.
///
/// # Safety
/// `p_vfs` must be the registered `t3_memory_strict_ro` VFS pointer.
unsafe fn base_vfs_of(p_vfs: *mut ffi::sqlite3_vfs) -> *mut ffi::sqlite3_vfs {
    if p_vfs.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees `p_vfs` is our registered `t3_memory_strict_ro` VFS.
    unsafe { (*p_vfs).pAppData.cast::<ffi::sqlite3_vfs>() }
}

/// Splits a SQLite-allocated `StrictRoFile` buffer into `(wrapper, inner)`.
///
/// # Safety
/// `p_file` must point to a SQLite allocation of size `INNER_FILE_OFFSET + base_vfs.szOsFile`.
unsafe fn split_file_ptrs(
    p_file: *mut ffi::sqlite3_file,
) -> (*mut StrictRoFile, *mut ffi::sqlite3_file) {
    let wrapper = p_file.cast::<StrictRoFile>();
    // SAFETY: Caller guarantees `p_file` covers `INNER_FILE_OFFSET + base_vfs.szOsFile`.
    let inner = unsafe {
        p_file
            .cast::<u8>()
            .add(INNER_FILE_OFFSET)
            .cast::<ffi::sqlite3_file>()
    };
    (wrapper, inner)
}

unsafe extern "C" fn strict_ro_open(
    p_vfs: *mut ffi::sqlite3_vfs,
    z_name: ffi::sqlite3_filename,
    p_file: *mut ffi::sqlite3_file,
    flags: c_int,
    p_out_flags: *mut c_int,
) -> c_int {
    if p_vfs.is_null() || p_file.is_null() {
        return ffi::SQLITE_MISUSE;
    }

    // SAFETY: `p_file` is non-null and sized for `StrictRoFile`; zeroing `pMethods`
    // before any early return prevents SQLite from calling `xClose` on failure.
    let (wrapper, inner) = unsafe {
        let (w, i) = split_file_ptrs(p_file);
        (*w).base.pMethods = ptr::null();
        (*w).inner_methods = ptr::null();
        (*w).inner_opened = false;
        (w, i)
    };

    let open_flags = if (flags & ffi::SQLITE_OPEN_WAL) != 0 {
        // `sqlite3WalOpen` unconditionally passes `READWRITE | CREATE | WAL` even on
        // read-only connections and checks `*pOutFlags & SQLITE_OPEN_READONLY` to enter
        // `WAL_RDONLY` mode. Downgrade strictly to `READONLY | NOFOLLOW`.
        (flags & !(ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_READWRITE))
            | ffi::SQLITE_OPEN_READONLY
            | ffi::SQLITE_OPEN_NOFOLLOW
    } else {
        if (flags & (ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_READWRITE)) != 0 {
            return ffi::SQLITE_READONLY;
        }
        flags | ffi::SQLITE_OPEN_READONLY | ffi::SQLITE_OPEN_NOFOLLOW
    };

    let mut local_out_flags: c_int = 0;
    let out_flags_ptr = if p_out_flags.is_null() {
        &mut local_out_flags
    } else {
        p_out_flags
    };

    // SAFETY: `p_vfs` is our registered VFS with valid `base_vfs`; forwarding `z_name`
    // preserves URI parameters (`readonly_shm=1`) and `inner` has `base_vfs.szOsFile` bytes.
    let rc = unsafe {
        let base_vfs = base_vfs_of(p_vfs);
        let Some(base_x_open) = (!base_vfs.is_null()).then(|| (*base_vfs).xOpen).flatten() else {
            return ffi::SQLITE_ERROR;
        };
        let rc = base_x_open(base_vfs, z_name, inner, open_flags, out_flags_ptr);
        if rc != ffi::SQLITE_OK {
            let im = (*inner).pMethods;
            if !im.is_null()
                && let Some(x_close) = (*im).xClose
            {
                let _ = x_close(inner);
            }
            (*inner).pMethods = ptr::null();
        }
        rc
    };
    if rc != ffi::SQLITE_OK {
        return rc;
    }

    // SAFETY: `base_x_open` succeeded, so `(*inner).pMethods` is populated and `out_flags_ptr`
    // is writable; install V1 or V2 strict RO methods matching `inner.iVersion`.
    unsafe {
        let inner_methods = (*inner).pMethods;
        if inner_methods.is_null() {
            return ffi::SQLITE_ERROR;
        }
        *out_flags_ptr = (*out_flags_ptr & !(ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_READWRITE))
            | ffi::SQLITE_OPEN_READONLY;
        (*wrapper).inner_methods = inner_methods;
        (*wrapper).inner_opened = true;
        (*wrapper).base.pMethods = if (*inner_methods).iVersion >= 2 {
            &raw const STRICT_RO_IO_METHODS_V2
        } else {
            &raw const STRICT_RO_IO_METHODS_V1
        };
    }
    ffi::SQLITE_OK
}

unsafe extern "C" fn strict_ro_delete(
    _p_vfs: *mut ffi::sqlite3_vfs,
    _z_name: *const c_char,
    _sync_dir: c_int,
) -> c_int {
    ffi::SQLITE_READONLY
}

unsafe extern "C" fn strict_ro_access(
    p_vfs: *mut ffi::sqlite3_vfs,
    z_name: *const c_char,
    flags: c_int,
    p_res_out: *mut c_int,
) -> c_int {
    if p_res_out.is_null() {
        return ffi::SQLITE_MISUSE;
    }
    if flags == ffi::SQLITE_ACCESS_READWRITE {
        // SAFETY: `p_res_out` is verified non-null; report not writable.
        unsafe { *p_res_out = 0 };
        return ffi::SQLITE_OK;
    }
    // SAFETY: `p_vfs` is our registered VFS; delegate read/existence probe to `base_vfs`.
    unsafe {
        let base_vfs = base_vfs_of(p_vfs);
        match (!base_vfs.is_null()).then(|| (*base_vfs).xAccess).flatten() {
            Some(f) => f(base_vfs, z_name, flags, p_res_out),
            None => ffi::SQLITE_ERROR,
        }
    }
}

unsafe extern "C" fn strict_ro_full_pathname(
    p_vfs: *mut ffi::sqlite3_vfs,
    z_name: *const c_char,
    n_out: c_int,
    z_out: *mut c_char,
) -> c_int {
    // SAFETY: `p_vfs` is our registered VFS; delegate pathname resolution to `base_vfs`.
    unsafe {
        let base_vfs = base_vfs_of(p_vfs);
        match (!base_vfs.is_null())
            .then(|| (*base_vfs).xFullPathname)
            .flatten()
        {
            Some(f) => f(base_vfs, z_name, n_out, z_out),
            None => ffi::SQLITE_ERROR,
        }
    }
}

unsafe extern "C" fn strict_ro_randomness(
    p_vfs: *mut ffi::sqlite3_vfs,
    n_byte: c_int,
    z_out: *mut c_char,
) -> c_int {
    // SAFETY: `p_vfs` is our registered VFS; delegate randomness generation to `base_vfs`.
    unsafe {
        let base_vfs = base_vfs_of(p_vfs);
        match (!base_vfs.is_null())
            .then(|| (*base_vfs).xRandomness)
            .flatten()
        {
            Some(f) => f(base_vfs, n_byte, z_out),
            None => 0,
        }
    }
}

unsafe extern "C" fn strict_ro_sleep(p_vfs: *mut ffi::sqlite3_vfs, microseconds: c_int) -> c_int {
    // SAFETY: `p_vfs` is our registered VFS; delegate sleep to `base_vfs`.
    unsafe {
        let base_vfs = base_vfs_of(p_vfs);
        match (!base_vfs.is_null()).then(|| (*base_vfs).xSleep).flatten() {
            Some(f) => f(base_vfs, microseconds),
            None => 0,
        }
    }
}

unsafe extern "C" fn strict_ro_current_time(
    p_vfs: *mut ffi::sqlite3_vfs,
    p_time: *mut f64,
) -> c_int {
    // SAFETY: `p_vfs` is our registered VFS; delegate time query to `base_vfs`.
    unsafe {
        let base_vfs = base_vfs_of(p_vfs);
        match (!base_vfs.is_null())
            .then(|| (*base_vfs).xCurrentTime)
            .flatten()
        {
            Some(f) => f(base_vfs, p_time),
            None => ffi::SQLITE_ERROR,
        }
    }
}

unsafe extern "C" fn strict_ro_get_last_error(
    p_vfs: *mut ffi::sqlite3_vfs,
    n_buf: c_int,
    z_buf: *mut c_char,
) -> c_int {
    // SAFETY: `p_vfs` is our registered VFS; delegate last-error query to `base_vfs`.
    unsafe {
        let base_vfs = base_vfs_of(p_vfs);
        match (!base_vfs.is_null())
            .then(|| (*base_vfs).xGetLastError)
            .flatten()
        {
            Some(f) => f(base_vfs, n_buf, z_buf),
            None => 0,
        }
    }
}

unsafe extern "C" fn strict_ro_current_time_int64(
    p_vfs: *mut ffi::sqlite3_vfs,
    p_time: *mut ffi::sqlite3_int64,
) -> c_int {
    // SAFETY: `p_vfs` is our registered VFS with `base_version >= 2`; delegate time query.
    unsafe {
        let base_vfs = base_vfs_of(p_vfs);
        match (!base_vfs.is_null())
            .then(|| (*base_vfs).xCurrentTimeInt64)
            .flatten()
        {
            Some(f) => f(base_vfs, p_time),
            None => ffi::SQLITE_ERROR,
        }
    }
}

unsafe extern "C" fn strict_ro_close(p_file: *mut ffi::sqlite3_file) -> c_int {
    if p_file.is_null() {
        return ffi::SQLITE_OK;
    }
    // SAFETY: `p_file` is an open `StrictRoFile`; clear wrapper state and close `inner` once.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let opened = (*wrapper).inner_opened;
        let methods = (*wrapper).inner_methods;
        (*wrapper).inner_opened = false;
        (*wrapper).inner_methods = ptr::null();
        (*wrapper).base.pMethods = ptr::null();
        if !opened || methods.is_null() {
            return ffi::SQLITE_OK;
        }
        match (*methods).xClose {
            Some(f) => f(inner),
            None => ffi::SQLITE_OK,
        }
    }
}

unsafe extern "C" fn strict_ro_read(
    p_file: *mut ffi::sqlite3_file,
    buf: *mut c_void,
    i_amt: c_int,
    i_ofst: ffi::sqlite3_int64,
) -> c_int {
    // SAFETY: `p_file` is an open `StrictRoFile`; delegate read-only I/O to `inner`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null()).then(|| (*methods).xRead).flatten() {
            Some(f) => f(inner, buf, i_amt, i_ofst),
            None => ffi::SQLITE_ERROR,
        }
    }
}

unsafe extern "C" fn strict_ro_write(
    _p_file: *mut ffi::sqlite3_file,
    _buf: *const c_void,
    _i_amt: c_int,
    _i_ofst: ffi::sqlite3_int64,
) -> c_int {
    ffi::SQLITE_READONLY
}

unsafe extern "C" fn strict_ro_truncate(
    _p_file: *mut ffi::sqlite3_file,
    _size: ffi::sqlite3_int64,
) -> c_int {
    ffi::SQLITE_READONLY
}

unsafe extern "C" fn strict_ro_sync(_p_file: *mut ffi::sqlite3_file, _flags: c_int) -> c_int {
    ffi::SQLITE_READONLY
}

unsafe extern "C" fn strict_ro_file_size(
    p_file: *mut ffi::sqlite3_file,
    p_size: *mut ffi::sqlite3_int64,
) -> c_int {
    // SAFETY: `p_file` is an open `StrictRoFile`; delegate file-size query to `inner`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null()).then(|| (*methods).xFileSize).flatten() {
            Some(f) => f(inner, p_size),
            None => ffi::SQLITE_ERROR,
        }
    }
}

unsafe extern "C" fn strict_ro_lock(p_file: *mut ffi::sqlite3_file, level: c_int) -> c_int {
    if level > ffi::SQLITE_LOCK_SHARED {
        return ffi::SQLITE_READONLY;
    }
    // SAFETY: `p_file` is an open `StrictRoFile`; delegate shared/none locking to `inner`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null()).then(|| (*methods).xLock).flatten() {
            Some(f) => f(inner, level),
            None => ffi::SQLITE_OK,
        }
    }
}

unsafe extern "C" fn strict_ro_unlock(p_file: *mut ffi::sqlite3_file, level: c_int) -> c_int {
    // SAFETY: `p_file` is an open `StrictRoFile`; delegate lock release to `inner`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null()).then(|| (*methods).xUnlock).flatten() {
            Some(f) => f(inner, level),
            None => ffi::SQLITE_OK,
        }
    }
}

unsafe extern "C" fn strict_ro_check_reserved_lock(
    p_file: *mut ffi::sqlite3_file,
    p_res_out: *mut c_int,
) -> c_int {
    // SAFETY: `p_file` is an open `StrictRoFile`; delegate reserved-lock probe to `inner`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null())
            .then(|| (*methods).xCheckReservedLock)
            .flatten()
        {
            Some(f) => f(inner, p_res_out),
            None => ffi::SQLITE_ERROR,
        }
    }
}

unsafe extern "C" fn strict_ro_file_control(
    p_file: *mut ffi::sqlite3_file,
    op: c_int,
    p_arg: *mut c_void,
) -> c_int {
    match op {
        ffi::SQLITE_FCNTL_BEGIN_ATOMIC_WRITE
        | ffi::SQLITE_FCNTL_COMMIT_ATOMIC_WRITE
        | ffi::SQLITE_FCNTL_ROLLBACK_ATOMIC_WRITE => return ffi::SQLITE_READONLY,
        ffi::SQLITE_FCNTL_SIZE_HINT
        | ffi::SQLITE_FCNTL_CHUNK_SIZE
        | ffi::SQLITE_FCNTL_PERSIST_WAL
        | ffi::SQLITE_FCNTL_POWERSAFE_OVERWRITE
        | ffi::SQLITE_FCNTL_COMMIT_PHASETWO
        | ffi::SQLITE_FCNTL_MMAP_SIZE => return ffi::SQLITE_NOTFOUND,
        _ => {}
    }
    // SAFETY: `p_file` is an open `StrictRoFile`; delegate non-mutating file-control ops.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null())
            .then(|| (*methods).xFileControl)
            .flatten()
        {
            Some(f) => f(inner, op, p_arg),
            None => ffi::SQLITE_NOTFOUND,
        }
    }
}

unsafe extern "C" fn strict_ro_sector_size(p_file: *mut ffi::sqlite3_file) -> c_int {
    // SAFETY: `p_file` is an open `StrictRoFile`; delegate sector-size query to `inner`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null())
            .then(|| (*methods).xSectorSize)
            .flatten()
        {
            Some(f) => f(inner),
            None => 4096,
        }
    }
}

unsafe extern "C" fn strict_ro_device_characteristics(p_file: *mut ffi::sqlite3_file) -> c_int {
    // SAFETY: `p_file` is an open `StrictRoFile`; delegate device characteristics to `inner`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null())
            .then(|| (*methods).xDeviceCharacteristics)
            .flatten()
        {
            Some(f) => f(inner),
            None => 0,
        }
    }
}

unsafe extern "C" fn strict_ro_shm_map(
    p_file: *mut ffi::sqlite3_file,
    i_pg: c_int,
    pgsz: c_int,
    is_write: c_int,
    pp: *mut *mut c_void,
) -> c_int {
    if is_write != 0 {
        if !pp.is_null() {
            // SAFETY: `pp` is SQLite's non-null out-pointer for the mapped region.
            unsafe { *pp = ptr::null_mut() };
        }
        return ffi::SQLITE_READONLY_RECOVERY;
    }

    // SAFETY: `p_file` is an open V2 `StrictRoFile`; delegate strictly with `is_write = 0`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        let Some(inner_shm_map) = (!methods.is_null()).then(|| (*methods).xShmMap).flatten() else {
            return ffi::SQLITE_READONLY_RECOVERY;
        };
        let rc = inner_shm_map(inner, i_pg, pgsz, 0, pp);
        if rc == ffi::SQLITE_READONLY_CANTINIT {
            if !pp.is_null() {
                *pp = ptr::null_mut();
            }
            return ffi::SQLITE_READONLY_RECOVERY;
        }
        if rc == ffi::SQLITE_OK {
            if i_pg > 0 && (pp.is_null() || (*pp).is_null()) {
                return ffi::SQLITE_READONLY_RECOVERY;
            }
            // Force `WAL_SHM_RDONLY` in SQLite's WAL layer even if a sibling in-process
            // read-write connection shares the underlying `unixShmNode`.
            return ffi::SQLITE_READONLY;
        }
        rc
    }
}

unsafe extern "C" fn strict_ro_shm_lock(
    p_file: *mut ffi::sqlite3_file,
    offset: c_int,
    n: c_int,
    flags: c_int,
) -> c_int {
    if (flags & (ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_EXCLUSIVE))
        == (ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_EXCLUSIVE)
    {
        return ffi::SQLITE_READONLY_RECOVERY;
    }
    // SAFETY: `p_file` is an open V2 `StrictRoFile`; delegate shared locks and unlocks.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null()).then(|| (*methods).xShmLock).flatten() {
            Some(f) => f(inner, offset, n, flags),
            None => ffi::SQLITE_ERROR,
        }
    }
}

unsafe extern "C" fn strict_ro_shm_barrier(p_file: *mut ffi::sqlite3_file) {
    // SAFETY: `p_file` is an open V2 `StrictRoFile`; delegate SHM memory barrier.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        if !methods.is_null()
            && let Some(f) = (*methods).xShmBarrier
        {
            f(inner);
        }
    }
}

unsafe extern "C" fn strict_ro_shm_unmap(
    p_file: *mut ffi::sqlite3_file,
    _delete_flag: c_int,
) -> c_int {
    // SAFETY: `p_file` is an open V2 `StrictRoFile`; force `deleteFlag = 0` so closing
    // a read-only connection never unlinks `-shm`.
    unsafe {
        let (wrapper, inner) = split_file_ptrs(p_file);
        let methods = (*wrapper).inner_methods;
        match (!methods.is_null()).then(|| (*methods).xShmUnmap).flatten() {
            Some(f) => f(inner, 0),
            None => ffi::SQLITE_OK,
        }
    }
}

#[cfg(test)]
#[path = "ro_vfs_tests.rs"]
mod tests;
