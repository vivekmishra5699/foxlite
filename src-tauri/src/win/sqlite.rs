//! Reading other browsers' databases with the SQLite that comes with Windows
//! (`winsqlite3.dll`); on a Mac that is `/usr/bin/sqlite3`.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;

use serde_json::{Map, Value};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

use super::Wide;

const OK: c_int = 0;
const ROW: c_int = 100;
const DONE: c_int = 101;
const OPEN_READWRITE: c_int = 2;
const INTEGER: c_int = 1;
const FLOAT: c_int = 2;
const TEXT: c_int = 3;

type Db = *mut c_void;
type Statement = *mut c_void;

/// What is used of it. Never unloaded.
struct Api {
    open: unsafe extern "system" fn(*const c_char, *mut Db, c_int, *const c_char) -> c_int,
    close: unsafe extern "system" fn(Db) -> c_int,
    error: unsafe extern "system" fn(Db) -> *const c_char,
    prepare: unsafe extern "system" fn(
        Db,
        *const c_char,
        c_int,
        *mut Statement,
        *mut *const c_char,
    ) -> c_int,
    step: unsafe extern "system" fn(Statement) -> c_int,
    finalize: unsafe extern "system" fn(Statement) -> c_int,
    count: unsafe extern "system" fn(Statement) -> c_int,
    name: unsafe extern "system" fn(Statement, c_int) -> *const c_char,
    kind: unsafe extern "system" fn(Statement, c_int) -> c_int,
    integer: unsafe extern "system" fn(Statement, c_int) -> i64,
    float: unsafe extern "system" fn(Statement, c_int) -> f64,
    text: unsafe extern "system" fn(Statement, c_int) -> *const c_char,
}

impl Api {
    fn load() -> Option<Api> {
        /// Safety: `T` is the type of the function `name`.
        unsafe fn get<T: Copy>(module: HMODULE, name: &CStr) -> Option<T> {
            let f = GetProcAddress(module, PCSTR(name.as_ptr().cast()))?;
            Some(std::mem::transmute_copy(&f))
        }
        let name = Wide::new("winsqlite3.dll");
        unsafe {
            let m = LoadLibraryExW(PCWSTR(name.p().0), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            Some(Api {
                open: get(m, c"sqlite3_open_v2")?,
                close: get(m, c"sqlite3_close")?,
                error: get(m, c"sqlite3_errmsg")?,
                prepare: get(m, c"sqlite3_prepare_v2")?,
                step: get(m, c"sqlite3_step")?,
                finalize: get(m, c"sqlite3_finalize")?,
                count: get(m, c"sqlite3_column_count")?,
                name: get(m, c"sqlite3_column_name")?,
                kind: get(m, c"sqlite3_column_type")?,
                integer: get(m, c"sqlite3_column_int64")?,
                float: get(m, c"sqlite3_column_double")?,
                text: get(m, c"sqlite3_column_text")?,
            })
        }
    }
}

/// Safety: null, or a string that is there for now.
unsafe fn string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    CStr::from_ptr(p).to_string_lossy().into_owned()
}

/// The rows that `sql` finds in the database `file` (a copy: one with a log
/// beside it is written to when it is opened).
pub fn rows(file: &Path, sql: &str) -> Result<Vec<Value>, String> {
    let api = Api::load().ok_or("Windows’ own SQLite is missing.")?;
    let path = file.to_str().and_then(|p| CString::new(p).ok());
    let (Some(path), Ok(sql)) = (path, CString::new(sql)) else {
        return Err(format!("Couldn’t open {}.", file.display()));
    };
    unsafe {
        let mut db = std::ptr::null_mut();
        let opened = (api.open)(path.as_ptr(), &mut db, OPEN_READWRITE, std::ptr::null());
        let found = if opened == OK {
            find(&api, db, &sql)
        } else {
            Err(string((api.error)(db)))
        };
        (api.close)(db);
        found
    }
}

/// Safety: `db` is open.
unsafe fn find(api: &Api, db: Db, sql: &CStr) -> Result<Vec<Value>, String> {
    let mut st = std::ptr::null_mut();
    if (api.prepare)(db, sql.as_ptr(), -1, &mut st, std::ptr::null_mut()) != OK {
        return Err(string((api.error)(db)));
    }
    let mut out = Vec::new();
    let end = loop {
        match (api.step)(st) {
            ROW => {
                let mut row = Map::new();
                for i in 0..(api.count)(st) {
                    let v = match (api.kind)(st, i) {
                        INTEGER => Value::from((api.integer)(st, i)),
                        FLOAT => Value::from((api.float)(st, i)),
                        TEXT => Value::from(string((api.text)(st, i))),
                        _ => Value::Null,
                    };
                    row.insert(string((api.name)(st, i)), v);
                }
                out.push(Value::Object(row));
            }
            end => break end,
        }
    };
    let error = (end != DONE).then(|| string((api.error)(db)));
    (api.finalize)(st);
    match error {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rows_and_says_what_is_wrong() {
        let dir = std::env::temp_dir().join(format!("foxlite-sqlite-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ü test.sqlite");
        std::fs::write(&file, b"").unwrap();
        let none = rows(&file, "CREATE TABLE t (a INTEGER, b TEXT, c REAL)").unwrap();
        assert!(none.is_empty());
        rows(
            &file,
            "INSERT INTO t VALUES (9007199254740993, 'grüße', 1.5)",
        )
        .unwrap();
        rows(&file, "INSERT INTO t VALUES (2, NULL, 2.0)").unwrap();
        assert_eq!(
            rows(&file, "SELECT a, b AS name, c FROM t ORDER BY a DESC").unwrap(),
            [
                serde_json::json!({ "a": 9007199254740993i64, "name": "grüße", "c": 1.5 }),
                serde_json::json!({ "a": 2, "name": null, "c": 2.0 }),
            ]
        );
        assert!(rows(&file, "SELECT x FROM t").unwrap_err().contains("x"));
        assert!(rows(&dir.join("none.sqlite"), "SELECT 1").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
