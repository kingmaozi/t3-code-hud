//! Read matched phrase frequencies directly from the FTS5 posting lists.
//! Registration is connection-local and does not change SQLite schema or files.
use super::sqlite_err;
use rusqlite::{Connection, ffi, types::ToSqlOutput};
use std::ffi::c_int;
use std::ptr;
use t3_core::{T3Error, T3Result};

pub(crate) const MAX_TERMS: usize = 128;

pub(super) fn register(conn: &Connection) -> T3Result<()> {
    let mut api: *mut ffi::fts5_api = ptr::null_mut();
    let slot = ToSqlOutput::Pointer(((&raw mut api).cast(), c"fts5_api_ptr", None));
    conn.query_row("SELECT fts5(?)", [slot], |_| Ok(()))
        .map_err(sqlite_err)?;
    // SAFETY: SQLite filled the local slot synchronously. Its FTS5 API and the
    // registration live on this connection. No Rust state is retained by SQLite.
    let rc = unsafe {
        let register = api
            .as_ref()
            .and_then(|a| a.xCreateFunction)
            .ok_or_else(|| T3Error::Sqlite("FTS5 extension API unavailable".into()))?;
        register(
            api,
            c"t3_term_counts".as_ptr(),
            ptr::null_mut(),
            Some(term_counts),
            None,
        )
    };
    if rc != ffi::SQLITE_OK {
        return Err(T3Error::Sqlite(format!("FTS5 registration failed: {rc}")));
    }
    Ok(())
}

unsafe extern "C" fn term_counts(
    api: *const ffi::Fts5ExtensionApi,
    fts: *mut ffi::Fts5Context,
    result: *mut ffi::sqlite3_context,
    _argc: c_int,
    _argv: *mut *mut ffi::sqlite3_value,
) {
    // SAFETY: SQLite supplies live contexts and the extension vtable for this
    // callback only. All outputs point to local integers. SQLITE_TRANSIENT copies
    // the bounded native-endian buffer before it leaves the callback's stack.
    unsafe {
        let api = &*api;
        let (Some(count), Some(instance), Some(phrases)) =
            (api.xInstCount, api.xInst, api.xPhraseCount)
        else {
            ffi::sqlite3_result_error_code(result, ffi::SQLITE_ERROR);
            return;
        };
        // Phrase zero is the mandatory project tag, never a scoring term.
        let n = phrases(fts);
        if !(2..=MAX_TERMS as c_int + 1).contains(&n) {
            ffi::sqlite3_result_error_code(result, ffi::SQLITE_RANGE);
            return;
        }
        let mut tf = [0u32; MAX_TERMS];
        let mut hits = 0;
        let rc = count(fts, &raw mut hits);
        if rc != ffi::SQLITE_OK {
            ffi::sqlite3_result_error_code(result, rc);
            return;
        }
        for i in 0..hits {
            let (mut phrase, mut column, mut offset) = (0, 0, 0);
            let rc = instance(fts, i, &raw mut phrase, &raw mut column, &raw mut offset);
            if rc != ffi::SQLITE_OK {
                ffi::sqlite3_result_error_code(result, rc);
                return;
            }
            if (1..n).contains(&phrase) {
                tf[(phrase - 1) as usize] += 1;
            }
        }
        ffi::sqlite3_result_blob(
            result,
            tf.as_ptr().cast(),
            (n - 1) * 4,
            ffi::SQLITE_TRANSIENT(),
        );
    }
}
