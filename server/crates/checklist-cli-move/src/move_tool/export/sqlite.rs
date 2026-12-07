mod vfs;

use super::{Result, refusal};
use libsqlite3_sys as ffi;
use std::{
    cmp::Ordering,
    ffi::{CStr, CString, c_int, c_void},
    fs::File,
    ptr, slice,
};
use vfs::{
    PinnedFile, current_time, full_path, no_delete, no_sidecar, open_capture, open_scratch,
    randomness, sleep,
};

/// The only file SQLite can open is the already verified descriptor. In
/// particular it cannot re-resolve a pathname, open a journal, or create a temp
/// file that contains unprojected source rows.
pub(super) struct Database<'a> {
    handle: *mut ffi::sqlite3,
    vfs: Box<ffi::sqlite3_vfs>,
    _name: CString,
    _source: &'a File,
}

impl<'a> Database<'a> {
    pub(super) fn open(source: &'a File) -> Result<Self> {
        let db = Self::open_file(
            source,
            open_capture,
            c"file:/capture.sqlite?mode=ro&immutable=1",
            ffi::SQLITE_OPEN_READONLY,
        )?;
        db.execute(c"PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-2048;")?;
        Ok(db)
    }

    pub(super) fn scratch(file: &'a File) -> Result<Self> {
        let db = Self::open_file(
            file,
            open_scratch,
            c"file:/manifest-scratch.sqlite?mode=rwc",
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE,
        )?;
        // Only the pending manifest descriptor can be opened by this VFS.
        // The scratch index is disposable and does not need its own journal.
        db.execute(c"PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-2048;")?;
        Ok(db)
    }

    fn open_file(
        source: &'a File,
        open: unsafe extern "C" fn(
            *mut ffi::sqlite3_vfs,
            ffi::sqlite3_filename,
            *mut ffi::sqlite3_file,
            c_int,
            *mut c_int,
        ) -> c_int,
        uri: &CStr,
        flags: c_int,
    ) -> Result<Self> {
        let name = CString::new(uuid::Uuid::new_v4().to_string())?;
        // Zero supplies the optional callbacks for version 1 of the VFS.
        let mut vfs: Box<ffi::sqlite3_vfs> = Box::new(unsafe { std::mem::zeroed() });
        vfs.iVersion = 1;
        vfs.szOsFile = size_of::<PinnedFile>() as c_int;
        vfs.mxPathname = 64;
        vfs.zName = name.as_ptr();
        vfs.pAppData = ptr::from_ref(source).cast_mut().cast();
        vfs.xOpen = Some(open);
        vfs.xAccess = Some(no_sidecar);
        vfs.xFullPathname = Some(full_path);
        vfs.xDelete = Some(no_delete);
        vfs.xRandomness = Some(randomness);
        vfs.xSleep = Some(sleep);
        vfs.xCurrentTime = Some(current_time);
        check(unsafe { ffi::sqlite3_vfs_register(&mut *vfs, 0) })?;
        let mut db = Self {
            handle: ptr::null_mut(),
            vfs,
            _name: name,
            _source: source,
        };
        check(unsafe {
            ffi::sqlite3_open_v2(
                uri.as_ptr(),
                &mut db.handle,
                flags | ffi::SQLITE_OPEN_URI | ffi::SQLITE_OPEN_PRIVATECACHE,
                db._name.as_ptr(),
            )
        })?;
        check(unsafe {
            ffi::sqlite3_create_collation_v2(
                db.handle,
                c"checklist_storage_v2".as_ptr(),
                ffi::SQLITE_UTF8,
                ptr::null_mut(),
                Some(compare),
                None,
            )
        })?;
        Ok(db)
    }

    pub(super) fn execute(&self, sql: &CStr) -> Result<()> {
        // SQLite diagnostics can include captured bytes. Return only the code.
        check(unsafe {
            ffi::sqlite3_exec(
                self.handle,
                sql.as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })
    }

    pub(super) fn query(&self, sql: &str) -> Result<Rows<'_>> {
        let sql = CString::new(sql)?;
        let mut stmt = ptr::null_mut();
        check(unsafe {
            ffi::sqlite3_prepare_v2(self.handle, sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        })?;
        if stmt.is_null() {
            return Err(refusal("empty SQLite query"));
        }
        Ok(Rows {
            stmt,
            _database: self,
        })
    }
}

impl Drop for Database<'_> {
    fn drop(&mut self) {
        unsafe {
            ffi::sqlite3_close(self.handle);
            ffi::sqlite3_vfs_unregister(&mut *self.vfs);
        }
    }
}

pub(super) struct Rows<'a> {
    stmt: *mut ffi::sqlite3_stmt,
    _database: &'a Database<'a>,
}

impl Rows<'_> {
    pub(super) fn bind_integer(&mut self, index: c_int, value: i64) -> Result<()> {
        check(unsafe { ffi::sqlite3_bind_int64(self.stmt, index, value) })
    }

    pub(super) fn run(&mut self) -> Result<()> {
        if self.next()?.is_some() {
            return Err(refusal("unexpected SQLite output from scratch write"));
        }
        check(unsafe { ffi::sqlite3_reset(self.stmt) })?;
        check(unsafe { ffi::sqlite3_clear_bindings(self.stmt) })
    }

    pub(super) fn bind(&mut self, index: c_int, text: &str) -> Result<()> {
        check(unsafe {
            ffi::sqlite3_bind_text(
                self.stmt,
                index,
                text.as_ptr().cast(),
                c_int::try_from(text.len())?,
                ffi::SQLITE_TRANSIENT(),
            )
        })
    }

    pub(super) fn bind_optional(&mut self, index: c_int, value: Option<&str>) -> Result<()> {
        match value {
            Some(text) => self.bind(index, text),
            None => check(unsafe { ffi::sqlite3_bind_null(self.stmt, index) }),
        }
    }

    pub(super) fn next(&mut self) -> Result<Option<Row<'_>>> {
        match unsafe { ffi::sqlite3_step(self.stmt) } {
            ffi::SQLITE_ROW => Ok(Some(Row(self))),
            ffi::SQLITE_DONE => Ok(None),
            code => Err(sqlite_error(code)),
        }
    }
}

impl Drop for Rows<'_> {
    fn drop(&mut self) {
        unsafe { ffi::sqlite3_finalize(self.stmt) };
    }
}

pub(super) struct Row<'a>(&'a Rows<'a>);

impl Row<'_> {
    fn kind(&self, index: c_int) -> c_int {
        unsafe { ffi::sqlite3_column_type(self.0.stmt, index) }
    }

    pub(super) fn integer(&self, index: c_int) -> Result<i64> {
        if self.kind(index) != ffi::SQLITE_INTEGER {
            return Err(refusal("expected SQLite INTEGER"));
        }
        Ok(unsafe { ffi::sqlite3_column_int64(self.0.stmt, index) })
    }

    pub(super) fn maybe_text(&self, index: c_int) -> Result<Option<&str>> {
        if self.kind(index) == ffi::SQLITE_NULL {
            return Ok(None);
        }
        self.text(index).map(Some)
    }

    pub(super) fn text(&self, index: c_int) -> Result<&str> {
        if self.kind(index) != ffi::SQLITE_TEXT {
            return Err(refusal("expected SQLite TEXT"));
        }
        let bytes = unsafe {
            let text = ffi::sqlite3_column_text(self.0.stmt, index);
            let n = ffi::sqlite3_column_bytes(self.0.stmt, index) as usize;
            if text.is_null() {
                return Err(refusal("SQLite text was unavailable"));
            }
            slice::from_raw_parts(text, n)
        };
        let text = std::str::from_utf8(bytes).map_err(|_| refusal("invalid SQLite UTF-8"))?;
        if text.contains('\0') {
            return Err(refusal("U+0000 in SQLite text"));
        }
        Ok(text)
    }
}

fn sqlite_error(code: c_int) -> super::Error {
    refusal(format!("SQLite failed with code {code}"))
}

fn check(code: c_int) -> Result<()> {
    if code == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(sqlite_error(code))
    }
}

unsafe extern "C" fn compare(
    _: *mut c_void,
    na: c_int,
    a: *const c_void,
    nb: c_int,
    b: *const c_void,
) -> c_int {
    fn bytes<'a>(ptr: *const c_void, len: c_int) -> &'a [u8] {
        if len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(ptr.cast(), len as usize) }
        }
    }
    match bytes(a, na).cmp(bytes(b, nb)) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}
