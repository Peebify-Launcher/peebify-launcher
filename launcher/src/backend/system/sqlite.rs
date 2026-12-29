// ------------ SQLite ------------
// Windows' own SQLite, winsqlite3.dll, loaded at run time by its full path in the system folder, for the D3DSCache
// fold, the Wuthering Waves settings and Where Winds Meet's index. Without a usable copy only those fail, logged once.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

pub(crate) const BUSY: i32 = 5;
pub(crate) const LOCKED: i32 = 6;
pub(crate) const INTERRUPT: i32 = 9;
pub(crate) const CORRUPT: i32 = 11;
pub(crate) const NOTADB: i32 = 26;
const OK: c_int = 0;
const NOMEM: c_int = 7;
const CANTOPEN: c_int = 14;
const TOOBIG: c_int = 18;
const MISUSE: c_int = 21;
const ROW: c_int = 100;
const DONE: c_int = 101;
const INTEGER: c_int = 1;
const FLOAT: c_int = 2;
const TEXT: c_int = 3;
const BLOB: c_int = 4;
const NULL: c_int = 5;
const OPEN_READONLY: c_int = 0x1;
const OPEN_READWRITE: c_int = 0x2;
const OPEN_CREATE: c_int = 0x4;
const OPEN_URI: c_int = 0x40;
const OPEN_NOMUTEX: c_int = 0x8000;
const OPEN_EXRESCODE: c_int = 0x0200_0000;
const EXRESCODE_FROM: c_int = 3_037_000;
const TRANSIENT: isize = -1;
const DEFAULT_BUSY: Duration = Duration::from_secs(5);
const MIN_VERSION: c_int = 3_008_008;
const LIBRARY: &str = "winsqlite3.dll";
#[cfg(test)]
const DBCONFIG_NO_CKPT_ON_CLOSE: c_int = 1006;

// ------------ The Library ------------
// Every function is looked up by name once; a missing one, or a version older than the SQL here needs, makes the
// whole library unusable rather than failing halfway through a db.

type Progress = Box<dyn FnMut() -> bool + Send>;

type Procedure = unsafe extern "system" fn() -> isize;
type LibversionNumber = unsafe extern "system" fn() -> c_int;
type OpenV2 = unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type CloseV2 = unsafe extern "system" fn(*mut c_void) -> c_int;
type ExtendedResultCodes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type BusyTimeout = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type ProgressHandler =
    unsafe extern "system" fn(*mut c_void, c_int, Option<unsafe extern "system" fn(*mut c_void) -> c_int>, *mut c_void);
type PrepareV2 =
    unsafe extern "system" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int;
type Step = unsafe extern "system" fn(*mut c_void) -> c_int;
type Reset = unsafe extern "system" fn(*mut c_void) -> c_int;
type Finalize = unsafe extern "system" fn(*mut c_void) -> c_int;
type BindParameterCount = unsafe extern "system" fn(*mut c_void) -> c_int;
type BindNull = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type BindInt64 = unsafe extern "system" fn(*mut c_void, c_int, i64) -> c_int;
type BindText = unsafe extern "system" fn(*mut c_void, c_int, *const c_char, c_int, isize) -> c_int;
type BindBlob = unsafe extern "system" fn(*mut c_void, c_int, *const c_void, c_int, isize) -> c_int;
type BindZeroblob = unsafe extern "system" fn(*mut c_void, c_int, c_int) -> c_int;
type ColumnCount = unsafe extern "system" fn(*mut c_void) -> c_int;
type ColumnType = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type ColumnInt64 = unsafe extern "system" fn(*mut c_void, c_int) -> i64;
type ColumnText = unsafe extern "system" fn(*mut c_void, c_int) -> *const u8;
type ColumnBlob = unsafe extern "system" fn(*mut c_void, c_int) -> *const c_void;
type ColumnBytes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type ColumnName = unsafe extern "system" fn(*mut c_void, c_int) -> *const c_char;
type Errcode = unsafe extern "system" fn(*mut c_void) -> c_int;
type Errmsg = unsafe extern "system" fn(*mut c_void) -> *const c_char;
type Errstr = unsafe extern "system" fn(c_int) -> *const c_char;
#[cfg(test)]
type DbConfig = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;

struct Api {
    version: c_int,
    open_v2: OpenV2,
    close_v2: CloseV2,
    extended_result_codes: ExtendedResultCodes,
    busy_timeout: BusyTimeout,
    progress_handler: ProgressHandler,
    prepare_v2: PrepareV2,
    step: Step,
    reset: Reset,
    finalize: Finalize,
    bind_parameter_count: BindParameterCount,
    bind_null: BindNull,
    bind_int64: BindInt64,
    bind_text: BindText,
    bind_blob: BindBlob,
    bind_zeroblob: BindZeroblob,
    column_count: ColumnCount,
    column_type: ColumnType,
    column_int64: ColumnInt64,
    column_text: ColumnText,
    column_blob: ColumnBlob,
    column_bytes: ColumnBytes,
    column_name: ColumnName,
    errcode: Errcode,
    errmsg: Errmsg,
    errstr: Errstr,
    #[cfg(test)]
    db_config: DbConfig,
}

macro_rules! find {
    ($module:expr, $name:literal, $signature:ty) => {
        std::mem::transmute::<Procedure, $signature>(
            GetProcAddress($module, concat!($name, "\0").as_ptr())
                .ok_or_else(|| format!("{LIBRARY} has no {}", $name))?,
        )
    };
}

// Tells whether a SQLite version number is new enough for the SQL the launcher runs.
fn new_enough(version: c_int) -> bool {
    version >= MIN_VERSION
}

// Writes a SQLite version number the way SQLite does, as 3.53.4.
fn version_text(version: c_int) -> String {
    format!("{}.{}.{}", version / 1_000_000, version / 1_000 % 1_000, version % 1_000)
}

// Loads winsqlite3.dll by its full path in the system folder and resolves every function used, after its version.
unsafe fn load() -> std::result::Result<Api, String> {
    let mut folder = [0u16; 260];
    let len = GetSystemDirectoryW(folder.as_mut_ptr(), folder.len() as u32) as usize;
    if len == 0 || len >= folder.len() {
        return Err("the system folder could not be found".into());
    }
    let path: Vec<u16> =
        folder[..len].iter().copied().chain(format!("\\{LIBRARY}").encode_utf16()).chain([0]).collect();
    let module = LoadLibraryExW(path.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
    if module.is_null() {
        return Err(format!("{LIBRARY} could not be loaded ({})", std::io::Error::last_os_error()));
    }
    let libversion_number = find!(module, "sqlite3_libversion_number", LibversionNumber);
    let version = libversion_number();
    if !new_enough(version) {
        return Err(format!(
            "{LIBRARY} is SQLite {}, older than the {} needed",
            version_text(version),
            version_text(MIN_VERSION)
        ));
    }
    Ok(Api {
        version,
        open_v2: find!(module, "sqlite3_open_v2", OpenV2),
        close_v2: find!(module, "sqlite3_close_v2", CloseV2),
        extended_result_codes: find!(module, "sqlite3_extended_result_codes", ExtendedResultCodes),
        busy_timeout: find!(module, "sqlite3_busy_timeout", BusyTimeout),
        progress_handler: find!(module, "sqlite3_progress_handler", ProgressHandler),
        prepare_v2: find!(module, "sqlite3_prepare_v2", PrepareV2),
        step: find!(module, "sqlite3_step", Step),
        reset: find!(module, "sqlite3_reset", Reset),
        finalize: find!(module, "sqlite3_finalize", Finalize),
        bind_parameter_count: find!(module, "sqlite3_bind_parameter_count", BindParameterCount),
        bind_null: find!(module, "sqlite3_bind_null", BindNull),
        bind_int64: find!(module, "sqlite3_bind_int64", BindInt64),
        bind_text: find!(module, "sqlite3_bind_text", BindText),
        bind_blob: find!(module, "sqlite3_bind_blob", BindBlob),
        bind_zeroblob: find!(module, "sqlite3_bind_zeroblob", BindZeroblob),
        column_count: find!(module, "sqlite3_column_count", ColumnCount),
        column_type: find!(module, "sqlite3_column_type", ColumnType),
        column_int64: find!(module, "sqlite3_column_int64", ColumnInt64),
        column_text: find!(module, "sqlite3_column_text", ColumnText),
        column_blob: find!(module, "sqlite3_column_blob", ColumnBlob),
        column_bytes: find!(module, "sqlite3_column_bytes", ColumnBytes),
        column_name: find!(module, "sqlite3_column_name", ColumnName),
        errcode: find!(module, "sqlite3_errcode", Errcode),
        errmsg: find!(module, "sqlite3_errmsg", Errmsg),
        errstr: find!(module, "sqlite3_errstr", Errstr),
        #[cfg(test)]
        db_config: find!(module, "sqlite3_db_config", DbConfig),
    })
}

// Returns the loaded library, loading it on first use and logging once which copy is used or why none is.
fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    let loaded = API.get_or_init(|| {
        let loaded = unsafe { load() };
        match &loaded {
            Ok(api) => log::info!("sqlite: using Windows' {LIBRARY}, SQLite {}", version_text(api.version)),
            Err(why) => {
                log::warn!("sqlite: {why}, so the shader cache fold and the games that keep SQLite files are limited")
            }
        }
        loaded
    });
    loaded.as_ref().map_err(|why| Error::own(why.clone()))
}

// ------------ Errors ------------
// An error carries SQLite's result code and text, or only a text for what this module refuses itself.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Error {
    code: Option<c_int>,
    message: String,
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

impl Error {
    // Returns SQLite's primary result code, or nothing for an error this module raised itself.
    pub(crate) fn code(&self) -> Option<i32> {
        self.code.map(|code| code & 0xff)
    }

    // Builds an error of this module's own from its text.
    fn own(message: impl Into<String>) -> Error {
        Error { code: None, message: message.into() }
    }
}

impl std::fmt::Display for Error {
    // Writes the error's text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

// Returns the error for a result code, with the connection's message when it is about that code, else SQLite's own.
fn error_of(api: &Api, db: *mut c_void, code: c_int) -> Error {
    let text = unsafe {
        if !db.is_null() && (api.errcode)(db) == code {
            (api.errmsg)(db)
        } else {
            (api.errstr)(code)
        }
    };
    let message = match text.is_null() {
        true => format!("SQLite error {code}"),
        false => unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned(),
    };
    Error { code: Some(code), message }
}

// Returns a text as a NUL-terminated C string, refusing one with a NUL inside.
fn c_text(text: &str) -> Result<CString> {
    CString::new(text).map_err(|e| Error::own(e.to_string()))
}

// ------------ Values ------------
// What a statement's parameters bind and what its columns read. A column read takes only its own SQLite type, and an
// Option adds NULL, so a value of another type is an error rather than a conversion.

pub(crate) enum Value<'a> {
    Null,
    Integer(i64),
    Text(&'a str),
    Blob(&'a [u8]),
}

pub(crate) trait Param {
    // Returns the value this parameter binds.
    fn value(&self) -> Value<'_>;
}

impl Param for str {
    // Binds the text.
    fn value(&self) -> Value<'_> {
        Value::Text(self)
    }
}

impl Param for String {
    // Binds the text.
    fn value(&self) -> Value<'_> {
        Value::Text(self)
    }
}

impl Param for i64 {
    // Binds the integer.
    fn value(&self) -> Value<'_> {
        Value::Integer(*self)
    }
}

impl Param for [u8] {
    // Binds the bytes as a blob.
    fn value(&self) -> Value<'_> {
        Value::Blob(self)
    }
}

impl<T: Param> Param for Option<T> {
    // Binds the value, or NULL when there is none.
    fn value(&self) -> Value<'_> {
        self.as_ref().map_or(Value::Null, Param::value)
    }
}

impl<T: Param + ?Sized> Param for &T {
    // Binds what the reference points to.
    fn value(&self) -> Value<'_> {
        (**self).value()
    }
}

pub(crate) trait Column: Sized {
    // Reads the column at an index of the current row.
    fn read(row: &Row<'_>, index: usize) -> Result<Self>;
}

impl Column for i64 {
    // Reads an INTEGER column.
    fn read(row: &Row<'_>, index: usize) -> Result<i64> {
        let column = row.typed(index, INTEGER)?;
        Ok(unsafe { (row.api().column_int64)(row.stmt(), column) })
    }
}

impl Column for bool {
    // Reads an INTEGER column as true when it isn't zero.
    fn read(row: &Row<'_>, index: usize) -> Result<bool> {
        i64::read(row, index).map(|value| value != 0)
    }
}

impl Column for String {
    // Reads a TEXT column, which must be UTF-8.
    fn read(row: &Row<'_>, index: usize) -> Result<String> {
        let column = row.typed(index, TEXT)?;
        let bytes = row.bytes(column, unsafe { (row.api().column_text)(row.stmt(), column) }.cast())?;
        std::str::from_utf8(bytes)
            .map(str::to_string)
            .map_err(|e| Error::own(format!("Conversion error from type Text at index: {index}, {e}")))
    }
}

impl Column for Vec<u8> {
    // Reads a BLOB column.
    fn read(row: &Row<'_>, index: usize) -> Result<Vec<u8>> {
        let column = row.typed(index, BLOB)?;
        row.bytes(column, unsafe { (row.api().column_blob)(row.stmt(), column) }).map(<[u8]>::to_vec)
    }
}

impl<T: Column> Column for Option<T> {
    // Reads a NULL column as nothing, any other through its own type.
    fn read(row: &Row<'_>, index: usize) -> Result<Option<T>> {
        match row.kind(index)? {
            NULL => Ok(None),
            _ => T::read(row, index).map(Some),
        }
    }
}

// Names a SQLite column type the way the old error texts did.
fn type_name(kind: c_int) -> &'static str {
    match kind {
        INTEGER => "Integer",
        FLOAT => "Real",
        TEXT => "Text",
        BLOB => "Blob",
        _ => "Null",
    }
}

// ------------ Connections ------------
// Every open allows file: URIs, uses no mutex of its own, waits up to 5 s on a lock, reports extended result codes, and
// turns foreign keys on and recursive triggers off. A connection closes when dropped and finalizes every statement.

pub(crate) struct Connection {
    api: &'static Api,
    db: *mut c_void,
    progress: Option<Box<Progress>>,
}

impl Connection {
    // Opens a db for reading and writing, making it when it is missing.
    pub(crate) fn open(path: impl AsRef<Path>) -> Result<Connection> {
        Connection::open_path(path.as_ref(), OPEN_READWRITE | OPEN_CREATE)
    }

    // Opens an existing db for reading and writing.
    pub(crate) fn open_read_write(path: &Path) -> Result<Connection> {
        Connection::open_path(path, OPEN_READWRITE)
    }

    // Opens a db read-only by its name, which may be a file: URI.
    pub(crate) fn open_read_only(name: &str) -> Result<Connection> {
        Connection::open_with(name, OPEN_READONLY)
    }

    // Opens a db by its path, which must be valid Unicode.
    fn open_path(path: &Path, flags: c_int) -> Result<Connection> {
        let name = path.to_str().ok_or_else(|| Error::own(format!("Invalid path: {}", path.to_string_lossy())))?;
        Connection::open_with(name, flags)
    }

    // Opens a db with the given flags and sets what every connection here has.
    fn open_with(name: &str, flags: c_int) -> Result<Connection> {
        let api = api()?;
        let text = c_text(name)?;
        let extended = if api.version >= EXRESCODE_FROM { OPEN_EXRESCODE } else { 0 };
        let mut db = null_mut();
        let code = unsafe { (api.open_v2)(text.as_ptr(), &mut db, flags | OPEN_URI | OPEN_NOMUTEX | extended, null()) };
        let conn = Connection { api, db, progress: None };
        if code != OK {
            let mut e = conn.error(code);
            if e.code() == Some(CANTOPEN) {
                e.message = format!("{}: {name}", e.message);
            }
            return Err(e);
        }
        unsafe { (api.extended_result_codes)(db, 1) };
        conn.busy_timeout(DEFAULT_BUSY)?;
        // The old bundled SQLite had foreign keys on and recursive triggers off; winsqlite3 is built the reverse.
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = OFF")?;
        Ok(conn)
    }

    // Returns the error for a result code on this connection.
    fn error(&self, code: c_int) -> Error {
        error_of(self.api, self.db, code)
    }

    // Turns a result code into nothing on success or this connection's error.
    fn check(&self, code: c_int) -> Result<()> {
        match code {
            OK => Ok(()),
            _ => Err(self.error(code)),
        }
    }

    // Sets how long a statement waits on another connection's lock before giving up as busy.
    pub(crate) fn busy_timeout(&self, wait: Duration) -> Result<()> {
        let ms = c_int::try_from(wait.as_millis()).unwrap_or(c_int::MAX);
        self.check(unsafe { (self.api.busy_timeout)(self.db, ms) })
    }

    // Calls a check every so many SQLite steps and interrupts the running statement once it answers true.
    pub(crate) fn progress_handler<F>(&mut self, steps: i32, check: F) -> Result<()>
    where
        F: FnMut() -> bool + Send + 'static,
    {
        let mut boxed: Box<Progress> = Box::new(Box::new(check));
        let data = (&mut *boxed as *mut Progress).cast::<c_void>();
        unsafe { (self.api.progress_handler)(self.db, steps, Some(on_progress), data) };
        self.progress = Some(boxed);
        Ok(())
    }

    // Prepares the first statement of a text and returns it with how many bytes it used.
    fn prepare(&self, sql: &str) -> Result<(Statement<'_>, usize)> {
        let len = c_int::try_from(sql.len()).map_err(|_| self.error(TOOBIG))?;
        let (mut stmt, mut tail) = (null_mut(), null());
        let code = unsafe { (self.api.prepare_v2)(self.db, sql.as_ptr().cast(), len, &mut stmt, &mut tail) };
        let statement = Statement { conn: self, stmt };
        self.check(code)?;
        let used = match tail.is_null() {
            true => sql.len(),
            false => (tail as usize).saturating_sub(sql.as_ptr() as usize).min(sql.len()),
        };
        Ok((statement, used))
    }

    // Prepares one statement with its parameters bound, refusing text that holds more than one.
    fn prepare_one(&self, sql: &str, params: &[&dyn Param]) -> Result<Statement<'_>> {
        let (statement, used) = self.prepare(sql)?;
        if statement.stmt.is_null() {
            return Err(self.error(MISUSE));
        }
        if !sql.get(used..).unwrap_or("").trim_matches(|c: char| c.is_whitespace() || c == ';').is_empty() {
            return Err(Error::own("Multiple statements provided"));
        }
        statement.bind(params)?;
        Ok(statement)
    }

    // Runs each statement of a script in turn, stepping each once.
    pub(crate) fn execute_batch(&self, sql: &str) -> Result<()> {
        let mut rest = sql;
        while !rest.is_empty() {
            let (statement, used) = self.prepare(rest)?;
            if !statement.stmt.is_null() {
                statement.step()?;
            }
            match rest.get(used..) {
                Some(next) if used > 0 => rest = next,
                _ => break,
            }
        }
        Ok(())
    }

    // Runs one statement that returns no rows.
    pub(crate) fn execute(&self, sql: &str, params: &[&dyn Param]) -> Result<()> {
        match self.prepare_one(sql, params)?.step()? {
            true => Err(Error::own("Execute returned results - did you mean to call query?")),
            false => Ok(()),
        }
    }

    // Runs one statement that returns no rows once for each set of whole numbers, preparing it a single time.
    pub(crate) fn execute_each<const N: usize>(
        &self,
        sql: &str,
        sets: impl IntoIterator<Item = [i64; N]>,
    ) -> Result<()> {
        let mut prepared = None;
        for set in sets {
            let params = set.each_ref().map(|value| value as &dyn Param);
            let statement = match prepared.take() {
                Some(statement) => statement,
                None => self.prepare_one(sql, &params)?,
            };
            statement.bind(&params)?;
            statement.step()?;
            self.check(unsafe { (self.api.reset)(statement.stmt) })?;
            prepared = Some(statement);
        }
        Ok(())
    }

    // Runs one statement and reads its first row, an error when it returns none.
    pub(crate) fn query_row<T>(
        &self,
        sql: &str,
        params: &[&dyn Param],
        read: impl FnOnce(&Row<'_>) -> Result<T>,
    ) -> Result<T> {
        let statement = self.prepare_one(sql, params)?;
        match statement.step()? {
            true => read(&Row { statement: &statement }),
            false => Err(Error::own("Query returned no rows")),
        }
    }

    // Runs one statement and reads every row it returns, stopping at the first error.
    pub(crate) fn rows<T>(
        &self,
        sql: &str,
        params: &[&dyn Param],
        mut read: impl FnMut(&Row<'_>) -> Result<T>,
    ) -> Result<Vec<T>> {
        let statement = self.prepare_one(sql, params)?;
        let mut rows = Vec::new();
        while statement.step()? {
            rows.push(read(&Row { statement: &statement })?);
        }
        Ok(rows)
    }

    // Keeps a WAL db's log when the last connection closes, so a test can leave rows only in the log.
    #[cfg(test)]
    pub(crate) fn keep_log_on_close(&self) -> Result<()> {
        self.check(unsafe { (self.api.db_config)(self.db, DBCONFIG_NO_CKPT_ON_CLOSE, 1 as c_int, null_mut::<c_int>()) })
    }
}

impl Drop for Connection {
    // Closes the db before its progress check goes.
    fn drop(&mut self) {
        unsafe { (self.api.close_v2)(self.db) };
    }
}

// Asks a connection's progress check whether to interrupt, going on when the check panics.
unsafe extern "system" fn on_progress(data: *mut c_void) -> c_int {
    let check = &mut *data.cast::<Progress>();
    c_int::from(std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).unwrap_or(false))
}

// ------------ Statements And Rows ------------

struct Statement<'c> {
    conn: &'c Connection,
    stmt: *mut c_void,
}

impl Statement<'_> {
    // Binds each parameter in order, refusing a count that doesn't match the statement.
    fn bind(&self, params: &[&dyn Param]) -> Result<()> {
        let api = self.conn.api;
        let wanted = unsafe { (api.bind_parameter_count)(self.stmt) };
        if usize::try_from(wanted) != Ok(params.len()) {
            return Err(Error::own(format!(
                "Wrong number of parameters passed to query. Got {}, needed {wanted}",
                params.len()
            )));
        }
        for (at, param) in params.iter().enumerate() {
            let index = at as c_int + 1;
            let code = match param.value() {
                Value::Null => unsafe { (api.bind_null)(self.stmt, index) },
                Value::Integer(value) => unsafe { (api.bind_int64)(self.stmt, index, value) },
                Value::Text(text) => {
                    let len = c_int::try_from(text.len()).map_err(|_| self.conn.error(TOOBIG))?;
                    unsafe { (api.bind_text)(self.stmt, index, text.as_ptr().cast(), len, TRANSIENT) }
                }
                Value::Blob([]) => unsafe { (api.bind_zeroblob)(self.stmt, index, 0) },
                Value::Blob(bytes) => {
                    let len = c_int::try_from(bytes.len()).map_err(|_| self.conn.error(TOOBIG))?;
                    unsafe { (api.bind_blob)(self.stmt, index, bytes.as_ptr().cast(), len, TRANSIENT) }
                }
            };
            self.conn.check(code)?;
        }
        Ok(())
    }

    // Steps the statement, telling whether it gave a row.
    fn step(&self) -> Result<bool> {
        match unsafe { (self.conn.api.step)(self.stmt) } {
            ROW => Ok(true),
            DONE => Ok(false),
            code => Err(self.conn.error(code)),
        }
    }
}

impl Drop for Statement<'_> {
    // Finalizes the statement.
    fn drop(&mut self) {
        unsafe { (self.conn.api.finalize)(self.stmt) };
    }
}

pub(crate) struct Row<'s> {
    statement: &'s Statement<'s>,
}

impl Row<'_> {
    // Reads the column at an index as the asked type.
    pub(crate) fn get<T: Column>(&self, index: usize) -> Result<T> {
        T::read(self, index)
    }

    // Returns the library the row came from.
    fn api(&self) -> &'static Api {
        self.statement.conn.api
    }

    // Returns the statement handle the row belongs to.
    fn stmt(&self) -> *mut c_void {
        self.statement.stmt
    }

    // Returns a column's SQLite type, refusing an index past the last column.
    fn kind(&self, index: usize) -> Result<c_int> {
        let count = unsafe { (self.api().column_count)(self.stmt()) };
        match c_int::try_from(index) {
            Ok(column) if column < count => Ok(unsafe { (self.api().column_type)(self.stmt(), column) }),
            _ => Err(Error::own(format!("Invalid column index: {index}"))),
        }
    }

    // Returns a column's index when it holds the wanted type, else the error naming what it holds.
    fn typed(&self, index: usize, wanted: c_int) -> Result<c_int> {
        let kind = self.kind(index)?;
        let column = index as c_int;
        if kind == wanted {
            return Ok(column);
        }
        let name = unsafe { (self.api().column_name)(self.stmt(), column) };
        let name = match name.is_null() {
            true => String::new(),
            false => unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned(),
        };
        Err(Error::own(format!("Invalid column type {} at index: {index}, name: {name}", type_name(kind))))
    }

    // Returns a column's bytes from the pointer SQLite gave, empty for a zero length.
    fn bytes(&self, column: c_int, data: *const c_void) -> Result<&[u8]> {
        let len = usize::try_from(unsafe { (self.api().column_bytes)(self.stmt(), column) }).unwrap_or(0);
        match (len, data.is_null()) {
            (0, _) => Ok(&[]),
            (_, true) => Err(self.statement.conn.error(NOMEM)),
            (_, false) => Ok(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) }),
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ SQLite Tests ------------
    // The library and its version check, values in and out, error texts, the defaults every open sets, and an
    // interrupt from the progress check rolling a transaction back.

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-sqlite-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_version_check_refuses_anything_older_than_3_8_8() {
        assert!(!new_enough(0));
        assert!(!new_enough(2_999_999));
        assert!(!new_enough(3_008_007));
        assert!(new_enough(3_008_008));
        assert!(new_enough(3_043_002));
        assert!(new_enough(3_053_004));
        assert!(new_enough(4_000_000));
        assert_eq!(version_text(3_053_004), "3.53.4");
        assert_eq!(version_text(MIN_VERSION), "3.8.8");
    }

    #[test]
    fn windows_own_copy_loads_and_is_new_enough() {
        let api = api().unwrap();
        assert!(new_enough(api.version), "{}", version_text(api.version));
    }

    #[test]
    fn one_statement_runs_once_for_each_set_of_numbers() {
        let conn = Connection::open(":memory:").unwrap();
        conn.execute_batch("CREATE TABLE t(a INT PRIMARY KEY, b INT NOT NULL)").unwrap();
        conn.execute_each("INSERT INTO t VALUES (?1, ?2)", (0..500).map(|n| [n, -n])).unwrap();
        conn.execute_each("DELETE FROM t WHERE a = ?1", [[3], [4]]).unwrap();
        conn.execute_each::<1>("DELETE FROM t WHERE a = ?1", []).unwrap();
        let sums = conn.query_row("SELECT count(*), sum(b) FROM t", &[], |row| Ok((row.get(0)?, row.get(1)?)));
        assert_eq!(sums, Ok((498i64, -124_743i64)));
        let twice = conn.execute_each("INSERT INTO t VALUES (?1, ?2)", [[900, 1], [900, 2]]).unwrap_err();
        assert!(twice.to_string().contains("UNIQUE"), "{twice}");
    }

    #[test]
    fn integers_text_and_blobs_come_back_as_they_went_in() {
        let conn = Connection::open(":memory:").unwrap();
        conn.execute_batch("CREATE TABLE t(id INTEGER PRIMARY KEY, i INTEGER, s TEXT, b BLOB);").unwrap();
        let large: Vec<u8> = (0..3_000_000u32).map(|n| (n * 7 % 251) as u8).collect();
        let texts = ["", "plain", "héllo wörld ✓ 日本語 🎉", "a\u{0}b"];
        let ints = [i64::MIN, -1, 0, 1, i64::MAX];
        let blobs: [&[u8]; 4] = [b"", b"\x00\x01\x00", b"x", &large];
        for (n, i) in ints.iter().enumerate() {
            let text = texts[n % texts.len()];
            let blob = blobs[n % blobs.len()];
            conn.execute("INSERT INTO t(id, i, s, b) VALUES (?1, ?2, ?3, ?4)", &[&(n as i64), i, &text, &blob])
                .unwrap();
        }
        let rows = conn
            .rows("SELECT i, s, b, typeof(b) FROM t ORDER BY id", &[], |row| {
                Ok((row.get::<i64>(0)?, row.get::<String>(1)?, row.get::<Vec<u8>>(2)?, row.get::<String>(3)?))
            })
            .unwrap();
        assert_eq!(rows.len(), ints.len());
        for (n, (i, s, b, kind)) in rows.into_iter().enumerate() {
            assert_eq!(i, ints[n]);
            assert_eq!(s, texts[n % texts.len()]);
            assert_eq!(b, blobs[n % blobs.len()]);
            assert_eq!(kind, "blob", "an empty blob stays a blob, never NULL");
        }
        let none: Option<String> = None;
        conn.execute("INSERT INTO t(id, s) VALUES (99, ?1)", &[&none]).unwrap();
        let (s, b): (Option<String>, Option<Vec<u8>>) =
            conn.query_row("SELECT s, b FROM t WHERE id = 99", &[], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!((s, b), (None, None));
        let flags: (bool, bool) = conn.query_row("SELECT 0, 5", &[], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(flags, (false, true));
    }

    #[test]
    fn a_failing_statement_gives_sqlites_text_and_code() {
        let conn = Connection::open(":memory:").unwrap();
        let syntax = conn.execute("SELEC 1", &[]).unwrap_err();
        assert_eq!((syntax.code(), syntax.to_string().as_str()), (Some(1), "near \"SELEC\": syntax error"));
        let missing = conn.query_row("SELECT x FROM nope", &[], |row| row.get::<i64>(0)).unwrap_err();
        assert_eq!(missing.to_string(), "no such table: nope");
        conn.execute_batch("CREATE TABLE t(k TEXT PRIMARY KEY, n INTEGER);").unwrap();
        conn.execute("INSERT INTO t VALUES ('a', 1)", &[]).unwrap();
        let duplicate = conn.execute("INSERT INTO t VALUES ('a', 2)", &[]).unwrap_err();
        assert_eq!(duplicate.code(), Some(19));
        assert_eq!(duplicate.to_string(), "UNIQUE constraint failed: t.k");
        let none = conn.query_row("SELECT n FROM t WHERE k = 'b'", &[], |row| row.get::<i64>(0)).unwrap_err();
        assert_eq!((none.code(), none.to_string().as_str()), (None, "Query returned no rows"));
        let typed = conn.query_row("SELECT k FROM t", &[], |row| row.get::<i64>(0)).unwrap_err();
        assert_eq!(typed.to_string(), "Invalid column type Text at index: 0, name: k");
        let as_text = conn.query_row("SELECT n FROM t", &[], |row| row.get::<String>(0)).unwrap_err();
        assert_eq!(as_text.to_string(), "Invalid column type Integer at index: 0, name: n");
        let count = conn.execute("UPDATE t SET n = ?1 WHERE k = ?2", &[&3i64]).unwrap_err();
        assert_eq!(count.to_string(), "Wrong number of parameters passed to query. Got 1, needed 2");
        let rows = conn.execute("SELECT n FROM t", &[]).unwrap_err();
        assert_eq!(rows.to_string(), "Execute returned results - did you mean to call query?");
        let two = conn.execute("UPDATE t SET n = 1; UPDATE t SET n = 2", &[]).unwrap_err();
        assert_eq!(two.to_string(), "Multiple statements provided");
        let past = conn.query_row("SELECT n FROM t", &[], |row| row.get::<i64>(1)).unwrap_err();
        assert_eq!(past.to_string(), "Invalid column index: 1");
        let bad_utf8 = conn.query_row("SELECT CAST(x'ff' AS TEXT)", &[], |row| row.get::<String>(0)).unwrap_err();
        assert!(bad_utf8.to_string().starts_with("Conversion error from type Text at index: 0, "), "{bad_utf8}");
    }

    #[test]
    fn a_db_that_cant_be_opened_or_isnt_one_says_so() {
        let dir = temp("open");
        let missing = Connection::open_read_write(&dir.join("missing.db")).err().unwrap();
        assert_eq!(missing.code(), Some(CANTOPEN));
        assert!(missing.to_string().starts_with("unable to open database file: "), "{missing}");
        let garbage = dir.join("garbage.db");
        std::fs::write(&garbage, vec![0x5a; 8192]).unwrap();
        let conn = Connection::open_read_write(&garbage).unwrap();
        let e = conn.query_row("SELECT count(*) FROM sqlite_master", &[], |row| row.get::<i64>(0)).unwrap_err();
        assert_eq!((e.code(), e.to_string().as_str()), (Some(NOTADB), "file is not a database"));
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_open_turns_foreign_keys_on_and_recursive_triggers_off_and_waits_five_seconds() {
        let conn = Connection::open(":memory:").unwrap();
        let read = |pragma: &str| conn.query_row(&format!("PRAGMA {pragma}"), &[], |row| row.get::<i64>(0)).unwrap();
        assert_eq!(read("foreign_keys"), 1);
        assert_eq!(read("recursive_triggers"), 0);
        assert_eq!(read("busy_timeout"), 5_000);
        conn.execute_batch(
            "CREATE TABLE keys(keyid INTEGER PRIMARY KEY, key BLOB); \
             CREATE TABLE vals(keyid INTEGER REFERENCES keys(keyid) ON DELETE CASCADE, value BLOB);",
        )
        .unwrap();
        let orphan = conn.execute("INSERT INTO vals VALUES (7, x'00')", &[]).unwrap_err();
        assert_eq!((orphan.code(), orphan.to_string().as_str()), (Some(19), "FOREIGN KEY constraint failed"));
    }

    #[test]
    fn the_progress_check_interrupts_a_transaction_and_it_rolls_back_whole() {
        let dir = temp("interrupt");
        let path = dir.join("big.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE t(n INTEGER PRIMARY KEY, v BLOB); INSERT INTO t VALUES (1, x'01');")
                .unwrap();
        }
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&calls);
        let mut conn = Connection::open_read_write(&path).unwrap();
        conn.progress_handler(100, move || counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 20).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        let interrupted = conn
            .execute_batch(
                "WITH RECURSIVE c(n) AS (SELECT 2 UNION ALL SELECT n + 1 FROM c WHERE n < 200000) \
                 INSERT INTO t SELECT n, zeroblob(64) FROM c;",
            )
            .unwrap_err();
        assert_eq!((interrupted.code(), interrupted.to_string().as_str()), (Some(INTERRUPT), "interrupted"));
        let _ = conn.execute_batch("ROLLBACK");
        drop(conn);
        assert!(calls.load(std::sync::atomic::Ordering::SeqCst) > 20);
        let conn = Connection::open_read_write(&path).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM t", &[], |row| row.get::<i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("PRAGMA quick_check", &[], |row| row.get::<String>(0)).unwrap(), "ok");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
