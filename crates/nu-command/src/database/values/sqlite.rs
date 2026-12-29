use super::definitions::{
    db_column::DbColumn, db_constraint::DbConstraint, db_foreignkey::DbForeignKey,
    db_index::DbIndex, db_table::DbTable,
};
use crate::formats::dedupe_headers;
use itertools::Itertools;
use nu_protocol::{
    CustomValue, IntoPipelineData, PipelineData, Record, ShellError, Signals, Span, Spanned, Type,
    Value, ast, casing::Casing, engine::EngineState, shell_error::generic::GenericError,
    shell_error::io::IoError,
};
use rusqlite::{
    Connection, Error as SqliteError, OpenFlags, Row, Statement, ToSql, backup::NO_PROGRESS,
    types::ValueRef,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    cmp::Ordering,
    collections::BTreeMap,
    fmt::Write,
    fs::File,
    hash::{Hash, Hasher},
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock},
};

const SQLITE_MAGIC_BYTES: &[u8] = "SQLite format 3\0".as_bytes();
pub const MEMORY_DB: &str = "file:memdb1?mode=memory&cache=shared";
const DATABASE_NAME: &str = "main";

// A single mutex-guarded connection to the shared in-memory SQLite database.
//
// Every `stor` command, `query db`, `schema`, cell-path access, etc. must go
// through this connection (via `open_sqlite_db` / `OpenedConnection`). Opening
// additional connections to the same shared-cache URI under concurrency
// (`par-each`, `job spawn`) produces SQLITE_BUSY and can drop statements.
// The static connection also acts as the process lifetime anchor for
// `mode=memory&cache=shared` (the DB lives as long as at least one connection
// remains open).
static SHARED_MEM_CONN: OnceLock<Mutex<Connection>> = OnceLock::new();

/// True when `path` is the process-wide in-memory shared-cache database URI.
pub fn is_memory_db(path: &Path) -> bool {
    path.to_string_lossy() == MEMORY_DB
}

fn map_lock_error(err: impl std::fmt::Display) -> ShellError {
    ShellError::Generic(GenericError::new_internal(
        "Failed to acquire shared memory DB lock",
        err.to_string(),
    ))
}

/// Returns the process-wide mutex around the shared in-memory connection,
/// initializing it on first use.
fn shared_mem_mutex() -> Result<&'static Mutex<Connection>, ShellError> {
    if let Some(mutex) = SHARED_MEM_CONN.get() {
        return Ok(mutex);
    }

    // First open (or race: losers drop their connection; one Mutex remains).
    let conn = open_connection_in_memory_custom()?;
    let _ = SHARED_MEM_CONN.set(Mutex::new(conn));
    SHARED_MEM_CONN.get().ok_or_else(|| {
        ShellError::Generic(GenericError::new_internal(
            "Failed to initialize shared memory DB connection",
            "shared memory connection was not set",
        ))
    })
}

/// Ensures the shared in-memory connection exists without holding the mutex.
///
/// Call this early in process startup so the static connection is the lifetime
/// anchor for the shared-cache memory DB.
pub fn init_shared_memory_db() -> Result<(), ShellError> {
    shared_mem_mutex().map(|_| ())
}

thread_local! {
    static STOR_IMPORT: Cell<Option<Span>> = const { Cell::new(None) };
}

/// An import into the stor URI holds the shared connection for its transaction.
/// A lazy row or a custom value can try to acquire it again on the same thread.
/// Other threads should still wait for the transaction to finish.
pub(in crate::database) fn guard_stor_import(span: Span) -> impl Drop {
    STOR_IMPORT.set(Some(span));
    scopeguard::guard((), |()| STOR_IMPORT.set(None))
}

/// Returns a lock guard for the single shared in-memory SQLite connection.
///
/// Prefer [`open_sqlite_db`] for path-based access so file and memory DBs share
/// one call site. Available crate-wide for `stor` commands that always target memdb.
pub(crate) fn get_shared_mem_conn() -> Result<MutexGuard<'static, Connection>, ShellError> {
    if let Some(span) = STOR_IMPORT.get() {
        return Err(ShellError::Generic(GenericError::new(
            "Cannot read from stor during an in-memory SQLite import",
            "the input tried to use the same connection as this import",
            span,
        )));
    }
    shared_mem_mutex()?.lock().map_err(map_lock_error)
}

/// Either the process-wide shared in-memory connection (mutex held for the
/// lifetime of this value), or an owned file connection.
///
/// All SQLite access should go through this type so the memory DB cannot be
/// opened a second time outside the process-wide mutex.
pub enum OpenedConnection {
    Shared(MutexGuard<'static, Connection>),
    Owned(Connection),
}

impl Deref for OpenedConnection {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Shared(guard) => guard,
            Self::Owned(conn) => conn,
        }
    }
}

impl DerefMut for OpenedConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Shared(guard) => guard,
            Self::Owned(conn) => conn,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SQLiteDatabase {
    // I considered storing a SQLite connection here, but decided against it because
    // 1) YAGNI, 2) it's not obvious how cloning a connection could work, 3) state
    // management gets tricky quick. Revisit this approach if we find a compelling use case.
    pub path: PathBuf,
    #[serde(skip, default = "Signals::empty")]
    // this understandably can't be serialized. think that's OK, I'm not aware of a
    // reason why a CustomValue would be serialized outside of a plugin
    signals: Signals,
}

/// Returns `true` when `file` refers to a regular disk file rather than a pipe/FIFO,
/// socket, device, or directory.
fn is_regular_file(file: &File) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType};

        // On Windows, `File::metadata()?.is_file()` returns `true` for named pipes,
        // so check the Win32 handle type first.
        // SAFETY: `file` owns a valid handle for the duration of this call.
        let file_type = unsafe { GetFileType(HANDLE(file.as_raw_handle())) };
        file_type == FILE_TYPE_DISK && file.metadata().is_ok_and(|meta| meta.is_file())
    }

    #[cfg(not(windows))]
    {
        file.metadata().is_ok_and(|meta| meta.is_file())
    }
}

/// Checks whether a regular `file` begins with the 16-byte SQLite header without
/// advancing its read position when returning `Ok(false)`.
///
/// Header read failures (such as `UnexpectedEof` on short files or `ESPIPE` on
/// non-seekable `S_IFREG` virtual files) return `Ok(false)`, while non-Unix rewind
/// failures are propagated as `Err`.
fn probe_sqlite_header(file: &File) -> std::io::Result<bool> {
    let mut buf = [0u8; SQLITE_MAGIC_BYTES.len()];

    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;

        // `pread` inspects offset 0 without changing the descriptor's offset (preserving
        // shared offsets on macOS `/dev/fd/N` and failing with ESPIPE before consuming
        // bytes on non-seekable `S_IFREG` virtual files).
        Ok(file.read_exact_at(&mut buf, 0).is_ok() && buf == SQLITE_MAGIC_BYTES)
    }

    #[cfg(not(unix))]
    {
        use std::io::{Read, Seek, SeekFrom};

        let mut file = file;
        let is_sqlite = file.read_exact(&mut buf).is_ok() && buf == SQLITE_MAGIC_BYTES;
        if !is_sqlite {
            file.seek(SeekFrom::Start(0))?;
        }
        Ok(is_sqlite)
    }
}

impl SQLiteDatabase {
    pub fn new(path: &Path, signals: Signals) -> Self {
        Self {
            path: PathBuf::from(path),
            signals,
        }
    }

    /// Checks an already-opened `file` for a SQLite header without consuming non-regular
    /// streams (such as pipes/FIFOs) or advancing the read offset of non-SQLite files.
    pub(crate) fn try_from_file(
        file: &File,
        path: &Path,
        span: Span,
        signals: Signals,
    ) -> Result<Option<Self>, ShellError> {
        if !is_regular_file(file) {
            return Ok(None);
        }

        if probe_sqlite_header(file)
            .map_err(|e| ShellError::Io(IoError::new(e, span, PathBuf::from(path))))?
        {
            Ok(Some(SQLiteDatabase::new(path, signals)))
        } else {
            Ok(None)
        }
    }

    pub fn try_from_value(value: Value) -> Result<Self, ShellError> {
        let span = value.span();
        match value {
            Value::Custom { val, .. } => match val.as_any().downcast_ref::<Self>() {
                Some(db) => Ok(Self {
                    path: db.path.clone(),
                    signals: db.signals.clone(),
                }),
                None => Err(ShellError::CantConvert {
                    to_type: "database".into(),
                    from_type: "non-database".into(),
                    span,
                    help: None,
                }),
            },
            x => Err(ShellError::CantConvert {
                to_type: "database".into(),
                from_type: x.get_type().to_string(),
                span: x.span(),
                help: None,
            }),
        }
    }

    /// Reads the database value from the pipeline. It gets the `signals` of the running command,
    /// since the value may have been opened somewhere else, for example outside of a job.
    pub fn try_from_pipeline(
        input: PipelineData,
        span: Span,
        signals: Signals,
    ) -> Result<Self, ShellError> {
        let value = input.into_value(span)?;
        let db = Self::try_from_value(value)?;
        Ok(Self { signals, ..db })
    }

    pub fn into_value(self, span: Span) -> Value {
        let db = Box::new(self);
        Value::custom(db, span)
    }

    pub fn query(
        &self,
        sql: &Spanned<String>,
        params: NuSqlParams,
        call_span: Span,
    ) -> Result<Value, ShellError> {
        let conn = open_sqlite_db(&self.path, call_span, &self.signals)?;
        let stream = run_sql_query(&conn, sql, params, &self.signals, None)
            .map_err(|e| e.into_shell_error(sql.span, "Failed to query SQLite database"))?;
        Ok(stream)
    }

    /// Opens this database for use. Memory DB access holds the process-wide mutex.
    pub fn open_connection(&self, call_span: Span) -> Result<OpenedConnection, ShellError> {
        open_sqlite_db(&self.path, call_span, &self.signals)
    }

    fn sleeper(attempts: i32) -> bool {
        log::warn!("SQLITE_BUSY, retrying after 250ms (attempt {attempts})");
        std::thread::sleep(std::time::Duration::from_millis(250));
        true
    }

    pub fn get_tables(&self, conn: &Connection) -> Result<Vec<DbTable>, SqliteError> {
        let mut table_names =
            conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        let rows = table_names.query_map([], |row| row.get(0))?;
        let mut tables = Vec::new();

        for row in rows {
            let table_name: String = row?;
            tables.push(DbTable {
                name: table_name,
                engine: None,
                schema: None,
            })
        }

        Ok(tables.into_iter().collect())
    }

    pub fn drop_all_tables(&self, conn: &Connection) -> Result<(), SqliteError> {
        let tables = self.get_tables(conn)?;

        for table in tables {
            conn.execute(
                &format!("DROP TABLE {}", quote_sqlite_identifier(&table.name)),
                [],
            )?;
        }

        Ok(())
    }

    pub fn export_in_memory_database_to_file(
        &self,
        conn: &Connection,
        filename: String,
    ) -> Result<(), SqliteError> {
        //vacuum main into 'c:\\temp\\foo.db'
        conn.execute("VACUUM main INTO ?1", [&filename])?;

        Ok(())
    }

    pub fn backup_database_to_file(
        &self,
        conn: &Connection,
        filename: String,
    ) -> Result<(), SqliteError> {
        conn.backup(DATABASE_NAME, Path::new(&filename), NO_PROGRESS)?;
        Ok(())
    }

    pub fn restore_database_from_file(
        &self,
        conn: &mut Connection,
        filename: String,
    ) -> Result<(), SqliteError> {
        conn.restore(
            DATABASE_NAME,
            Path::new(&filename),
            Some(|p: rusqlite::backup::Progress| {
                let percent = if p.pagecount == 0 {
                    100
                } else {
                    (p.pagecount - p.remaining) * 100 / p.pagecount
                };
                if percent % 10 == 0 {
                    log::trace!("Restoring: {percent} %");
                }
            }),
        )?;
        Ok(())
    }

    fn get_column_info(&self, row: &Row) -> Result<DbColumn, SqliteError> {
        let dbc = DbColumn {
            cid: row.get("cid")?,
            name: row.get("name")?,
            r#type: row.get("type")?,
            notnull: row.get("notnull")?,
            default: row.get("dflt_value")?,
            pk: row.get("pk")?,
        };
        Ok(dbc)
    }

    pub fn get_columns(
        &self,
        conn: &Connection,
        table: &DbTable,
    ) -> Result<Vec<DbColumn>, SqliteError> {
        let mut column_names = conn.prepare("SELECT * FROM pragma_table_info(?1);")?;

        let mut columns: Vec<DbColumn> = Vec::new();
        let rows = column_names.query_and_then([&table.name], |row| self.get_column_info(row))?;

        for row in rows {
            columns.push(row?);
        }

        Ok(columns)
    }

    fn get_constraint_info(&self, row: &Row) -> Result<DbConstraint, SqliteError> {
        let dbc = DbConstraint {
            name: row.get("index_name")?,
            column_name: row.get("column_name")?,
            origin: row.get("origin")?,
        };
        Ok(dbc)
    }

    pub fn get_constraints(
        &self,
        conn: &Connection,
        table: &DbTable,
    ) -> Result<Vec<DbConstraint>, SqliteError> {
        let mut column_names = conn.prepare(
            "
            SELECT
                p.origin,
                s.name AS index_name,
                i.name AS column_name
            FROM
                sqlite_master s
                JOIN pragma_index_list(s.tbl_name) p ON s.name = p.name,
                pragma_index_info(s.name) i
            WHERE
                s.type = 'index'
                AND tbl_name = ?1
                AND NOT p.origin = 'c'
            ",
        )?;

        let mut constraints: Vec<DbConstraint> = Vec::new();
        let rows =
            column_names.query_and_then([&table.name], |row| self.get_constraint_info(row))?;

        for row in rows {
            constraints.push(row?);
        }

        Ok(constraints)
    }

    fn get_foreign_keys_info(&self, row: &Row) -> Result<DbForeignKey, SqliteError> {
        let dbc = DbForeignKey {
            column_name: row.get("from")?,
            ref_table: row.get("table")?,
            ref_column: row.get("to")?,
        };
        Ok(dbc)
    }

    pub fn get_foreign_keys(
        &self,
        conn: &Connection,
        table: &DbTable,
    ) -> Result<Vec<DbForeignKey>, SqliteError> {
        let mut column_names = conn.prepare(
            "SELECT p.\"from\", p.\"to\", p.\"table\" FROM pragma_foreign_key_list(?1) p",
        )?;

        let mut foreign_keys: Vec<DbForeignKey> = Vec::new();
        let rows =
            column_names.query_and_then([&table.name], |row| self.get_foreign_keys_info(row))?;

        for row in rows {
            foreign_keys.push(row?);
        }

        Ok(foreign_keys)
    }

    fn get_index_info(&self, row: &Row) -> Result<DbIndex, SqliteError> {
        let dbc = DbIndex {
            name: row.get("index_name")?,
            column_name: row.get("name")?,
            seqno: row.get("seqno")?,
        };
        Ok(dbc)
    }

    pub fn get_indexes(
        &self,
        conn: &Connection,
        table: &DbTable,
    ) -> Result<Vec<DbIndex>, SqliteError> {
        let mut column_names = conn.prepare(
            "
            SELECT
                m.name AS index_name,
                p.*
            FROM
                sqlite_master m,
                pragma_index_info(m.name) p
            WHERE
                m.type = 'index'
                AND m.tbl_name = ?1
            ",
        )?;

        let mut indexes: Vec<DbIndex> = Vec::new();
        let rows = column_names.query_and_then([&table.name], |row| self.get_index_info(row))?;

        for row in rows {
            indexes.push(row?);
        }

        Ok(indexes)
    }
}

impl CustomValue for SQLiteDatabase {
    fn clone_value(&self, span: Span) -> Value {
        Value::custom(Box::new(self.clone()), span)
    }

    fn type_name(&self) -> String {
        self.typetag_name().to_string()
    }

    fn to_base_value(&self, span: Span) -> Result<Value, ShellError> {
        let db = open_sqlite_db(&self.path, span, &self.signals)?;
        read_entire_sqlite_db(&db, span, &self.signals)
            .map_err(|e| e.into_shell_error(span, "Failed to read from SQLite database."))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_mut_any(&mut self) -> &mut dyn std::any::Any {
        self
    }

    /// Databases have no order; two values are equal when they open the same path.
    fn partial_cmp(&self, other: &Value) -> Option<Ordering> {
        let other = other
            .as_custom_value()
            .ok()?
            .as_any()
            .downcast_ref::<Self>()?;
        (self.path == other.path).then_some(Ordering::Equal)
    }

    fn hash_value(&self, mut state: &mut dyn Hasher) {
        self.path.hash(&mut state);
    }

    fn follow_path_int(
        &self,
        _self_span: Span,
        _index: usize,
        path_span: Span,
        _optional: bool,
    ) -> Result<Value, ShellError> {
        // In theory we could support this, but tables don't have an especially well-defined order
        Err(ShellError::IncompatiblePathAccess { type_name: "SQLite databases do not support integer-indexed access. Try specifying a table name instead".into(), span: path_span })
    }

    fn follow_path_string(
        &self,
        _self_span: Span,
        column_name: String,
        path_span: Span,
        _optional: bool,
        _casing: Casing,
    ) -> Result<Value, ShellError> {
        // Return a lazy SQLiteQueryBuilder instead of executing the query immediately
        let table = SQLiteQueryBuilder::new(self.path.clone(), column_name, self.signals.clone());
        Ok(Value::custom(Box::new(table), path_span))
    }

    fn typetag_name(&self) -> &'static str {
        "SQLiteDatabase"
    }

    fn typetag_deserialize(&self) {
        unimplemented!("typetag_deserialize")
    }
}

/// Opens a SQLite database for the given path.
///
/// - [`MEMORY_DB`]: returns the process-wide shared connection under a mutex.
/// - File paths: opens an owned connection with a busy handler. While another connection has the
///   database locked, it keeps waiting until `signals` is interrupted.
pub fn open_sqlite_db(
    path: &Path,
    call_span: Span,
    signals: &Signals,
) -> Result<OpenedConnection, ShellError> {
    if is_memory_db(path) {
        return Ok(OpenedConnection::Shared(get_shared_mem_conn()?));
    }

    let path = path.to_string_lossy().to_string();
    let mut conn = Connection::open(path).map_err(|err| {
        ShellError::Generic(GenericError::new(
            "Failed to open SQLite database",
            err.to_string(),
            call_span,
        ))
    })?;
    let signals = signals.clone();
    let wait_for_lock = move |attempts| SQLiteDatabase::sleeper(attempts) && !signals.interrupted();
    conn.busy_handler(Some(wait_for_lock)).map_err(|err| {
        ShellError::Generic(GenericError::new(
            "Failed to set busy handler for SQLite database",
            err.to_string(),
            call_span,
        ))
    })?;
    Ok(OpenedConnection::Owned(conn))
}

fn run_sql_query(
    conn: &Connection,
    sql: &Spanned<String>,
    params: NuSqlParams,
    signals: &Signals,
    column_adapters: Option<&BTreeMap<String, SQLiteColumnAdapter>>,
) -> Result<Value, SqliteOrShellError> {
    let stmt = conn.prepare(&sql.item)?;
    prepared_statement_to_nu_list(stmt, params, sql.span, signals, column_adapters)
}

/// Serialize columns containing custom values before taking the stor lock.
/// Their JSON conversion can query stor, even through another custom value.
/// Keep the first row for schema inference if its types would change.
pub(crate) fn prepare_stor_rows(
    engine_state: &EngineState,
    rows: &mut [Record],
    span: Span,
) -> Option<Record> {
    let mut original = None;
    for (index, row) in rows.iter_mut().enumerate() {
        if index == 0 && row.values().any(contains_custom_value) {
            original = Some(row.clone());
        }
        for (_, value) in row.iter_mut() {
            if contains_custom_value(value) {
                let value_span = value.span();
                let input = std::mem::replace(value, Value::nothing(value_span));
                *value = match value_to_sql_json(engine_state, input, span) {
                    Ok(json) => Value::string(json, value_span),
                    // Report errors at insertion time, after any earlier rows.
                    Err(err) => Value::error(err, value_span),
                };
            }
        }
    }
    original
}

fn contains_custom_value(value: &Value) -> bool {
    match value {
        Value::Custom { .. } => true,
        Value::List { vals, .. } => vals.iter().any(contains_custom_value),
        Value::Record { val, .. } => val.values().any(contains_custom_value),
        _ => false,
    }
}

/// Infer the schema from the first record only when SQLite cannot resolve the table.
pub(crate) fn create_table_if_missing(
    engine_state: &EngineState,
    conn: &Connection,
    table_name: &str,
    record: &Record,
    span: Span,
) -> Result<(), ShellError> {
    // An unqualified INSERT can also resolve to a temporary table or writable view.
    let exists = conn
        .prepare(&format!(
            "PRAGMA table_list({})",
            quote_sqlite_identifier(table_name)
        ))
        .and_then(|mut statement| statement.exists([]))
        .map_err(|err| {
            ShellError::Generic(GenericError::new(
                "Failed to check for table",
                err.to_string(),
                span,
            ))
        })?;
    if exists {
        return Ok(());
    }

    if record.is_empty() {
        return Err(ShellError::Generic(GenericError::new(
            "Failed to create table",
            "Cannot create table without columns",
            span,
        )));
    }

    let columns = get_columns_with_sqlite_types(record, span)?;
    if record.values().any(Value::is_nothing) {
        let _ = nu_protocol::write_all_and_flush(
            "Warning: The first row contains a null value, which has an \
unknown SQL type. Null values will be assumed to be TEXT columns. \
If this is undesirable, you can create the table first with your desired schema.\n",
            &mut engine_state.job_output_writer(std::io::stderr()),
            "stderr",
            Some(span),
            engine_state.signals(),
        );
    }

    let create_statement = format!(
        "CREATE TABLE {} ({})",
        quote_sqlite_identifier(table_name),
        columns
            .into_iter()
            .map(|(col_name, sql_type)| format!("{col_name} {sql_type}"))
            .join(", ")
    );
    conn.execute(&create_statement, []).map_err(|err| {
        ShellError::Generic(GenericError::new(
            "Failed to create table",
            err.to_string(),
            span,
        ))
    })?;
    Ok(())
}

// Each value stored in an SQLite database (or manipulated by the database engine) has one of the following storage classes:
// NULL. The value is a NULL value.
// INTEGER. The value is a signed integer, stored in 0, 1, 2, 3, 4, 6, or 8 bytes depending on the magnitude of the value.
// REAL. The value is a floating point value, stored as an 8-byte IEEE floating point number.
// TEXT. The value is a text string, stored using the database encoding (UTF-8, UTF-16BE or UTF-16LE).
// BLOB. The value is a blob of data, stored exactly as it was input.
fn nu_value_to_sqlite_type(val: &Value, dst_span: Span) -> Result<&'static str, ShellError> {
    match val.get_type() {
        Type::String => Ok("TEXT"),
        Type::Int => Ok("INTEGER"),
        Type::Float => Ok("REAL"),
        Type::Number => Ok("REAL"),
        Type::Binary => Ok("BLOB"),
        Type::Bool => Ok("BOOLEAN"),
        Type::Date => Ok("DATETIME"),
        Type::Duration => Ok("BIGINT"),
        Type::Filesize => Ok("INTEGER"),
        Type::List(_) | Type::Record(_) | Type::Table(_) => Ok("JSONB"),

        // [NOTE] On null values, we just assume TEXT. This could end up
        // creating a table where the column type is wrong in the table schema.
        // This means the table could end up with the wrong schema.
        Type::Nothing => Ok("TEXT"),

        // intentionally enumerated so that any future types get handled
        Type::Any
        | Type::Block
        | Type::CellPath
        | Type::Closure
        | Type::OneOf(_)
        | Type::Custom(_)
        | Type::Error
        | Type::Range
        | Type::Glob => Err(ShellError::OnlySupportsThisInputType {
            exp_input_type: "sql".into(),
            wrong_type: val.get_type().to_string(),
            dst_span,
            src_span: val.span(),
        }),
    }
}

fn get_columns_with_sqlite_types(
    record: &Record,
    dst_span: Span,
) -> Result<Vec<(String, &'static str)>, ShellError> {
    let mut columns = Vec::with_capacity(record.len());

    for (c, v) in record {
        let sql_type = nu_value_to_sqlite_type(v, dst_span)?;
        columns.push((quote_sqlite_identifier(c), sql_type));
    }

    Ok(columns)
}

// This is taken from to text local_into_string but tweaks it a bit so that certain formatting does not happen
pub fn value_to_sql(
    engine_state: &EngineState,
    value: Value,
    call_span: Span,
) -> Result<Box<dyn rusqlite::ToSql>, ShellError> {
    match value {
        Value::Bool { val, .. } => Ok(Box::new(val)),
        Value::Int { val, .. } => Ok(Box::new(val)),
        Value::Float { val, .. } => Ok(Box::new(val)),
        Value::Filesize { val, .. } => Ok(Box::new(val.get())),
        Value::Duration { val, .. } => Ok(Box::new(val)),
        // The text rusqlite's chrono support wrote, so dates compare and sort as before:
        // `2001-02-03 04:05:06.500+05:30`.
        Value::Date { val, .. } => val
            .format("%F %T%.f%:z")
            .map(|text| Box::new(text) as Box<dyn rusqlite::ToSql>)
            .map_err(|_| ShellError::CantConvert {
                to_type: "SQLite text".into(),
                from_type: "date".into(),
                span: call_span,
                help: None,
            }),
        Value::String { val, .. } => Ok(Box::new(val)),
        Value::Binary { val, .. } => Ok(Box::new(val.into_owned())),
        Value::Nothing { .. } => Ok(Box::new(rusqlite::types::Null)),
        val => Ok(Box::new(value_to_sql_json(engine_state, val, call_span)?)),
    }
}

fn value_to_sql_json(
    engine_state: &EngineState,
    value: Value,
    call_span: Span,
) -> Result<String, ShellError> {
    let span = value.span();
    let ty = value.get_type();
    let json_value = crate::value_to_json_value(engine_state, value, call_span, false)?;
    nu_json::to_string_raw(&json_value).map_err(|err| ShellError::CantConvert {
        to_type: "JSON".into(),
        from_type: ty.to_string(),
        span,
        help: Some(err.to_string()),
    })
}

pub fn values_to_sql(
    engine_state: &EngineState,
    values: impl IntoIterator<Item = Value>,
    call_span: Span,
) -> Result<Vec<Box<dyn rusqlite::ToSql>>, ShellError> {
    values
        .into_iter()
        .map(|v| value_to_sql(engine_state, v, call_span))
        .collect::<Result<Vec<_>, _>>()
}

pub enum NuSqlParams {
    List(Vec<Box<dyn ToSql>>),
    Named(Vec<(String, Box<dyn ToSql>)>),
}

impl Default for NuSqlParams {
    fn default() -> Self {
        NuSqlParams::List(Vec::new())
    }
}

pub fn nu_value_to_params(
    engine_state: &EngineState,
    value: Value,
    call_span: Span,
) -> Result<NuSqlParams, ShellError> {
    match value {
        Value::Record { val, .. } => {
            let mut params = Vec::with_capacity(val.len());

            for (mut column, value) in val.into_owned().into_iter() {
                let sql_type_erased = value_to_sql(engine_state, value, call_span)?;

                if !column.starts_with([':', '@', '$']) {
                    column.insert(0, ':');
                }

                params.push((column, sql_type_erased));
            }

            Ok(NuSqlParams::Named(params))
        }
        Value::List { vals, .. } => {
            let mut params = Vec::with_capacity(vals.len());

            for value in vals.into_iter() {
                let sql_type_erased = value_to_sql(engine_state, value, call_span)?;

                params.push(sql_type_erased);
            }

            Ok(NuSqlParams::List(params))
        }

        // We accept no parameters
        Value::Nothing { .. } => Ok(NuSqlParams::default()),

        _ => Err(ShellError::TypeMismatch {
            err_message: "Invalid parameters value: expected record or list".to_string(),
            span: value.span(),
        }),
    }
}

#[derive(Debug)]
enum SqliteOrShellError {
    SqliteError(SqliteError),
    ShellError(ShellError),
}

impl From<SqliteError> for SqliteOrShellError {
    fn from(error: SqliteError) -> Self {
        Self::SqliteError(error)
    }
}

impl From<ShellError> for SqliteOrShellError {
    fn from(error: ShellError) -> Self {
        Self::ShellError(error)
    }
}

impl SqliteOrShellError {
    fn into_shell_error(self, span: Span, msg: &str) -> ShellError {
        match self {
            Self::SqliteError(err) => {
                ShellError::Generic(GenericError::new(msg.to_string(), err.to_string(), span))
            }
            Self::ShellError(err) => err,
        }
    }
}

/// The SQLite type behind a query column returned as some raw type (e.g. 'text')
#[derive(Clone, Copy)]
pub enum DeclType {
    Json,
    Jsonb,
}

impl DeclType {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_uppercase().as_str() {
            "JSON" => Some(DeclType::Json),
            "JSONB" => Some(DeclType::Jsonb),
            _ => None, // We are only special-casing JSON(B) columns for now
        }
    }
}

/// A column out of an SQLite query, together with its type
pub struct TypedColumn {
    pub name: String,
    pub decl_type: Option<DeclType>,
}

impl TypedColumn {
    pub fn from_rusqlite_column(c: rusqlite::Column) -> Self {
        Self {
            name: c.name().to_owned(),
            decl_type: c.decl_type().and_then(DeclType::from_str),
        }
    }
}

fn prepared_statement_to_nu_list(
    mut stmt: Statement,
    params: NuSqlParams,
    call_span: Span,
    signals: &Signals,
    column_adapters: Option<&BTreeMap<String, SQLiteColumnAdapter>>,
) -> Result<Value, SqliteOrShellError> {
    // A query can return several columns under one name, for example `SELECT *` over a join.
    // Rename the repeats, or the record would only give access to the last one.
    let names = dedupe_headers(stmt.column_names().map(String::from).collect());
    let columns: Vec<TypedColumn> = stmt
        .columns()
        .zip(names)
        .map(|(column, name)| TypedColumn {
            name,
            ..TypedColumn::from_rusqlite_column(column)
        })
        .collect();

    fn collect_row_values(
        row_results: impl IntoIterator<Item = Result<Value, SqliteError>>,
        signals: &Signals,
        call_span: Span,
    ) -> Result<Vec<Value>, SqliteOrShellError> {
        let mut row_values = vec![];

        for row_result in row_results {
            signals.check(&call_span)?;
            row_values.push(row_result?);
        }

        Ok(row_values)
    }

    // Both parameter styles need separate query_map calls because rusqlite uses
    // different parameter reference types for positional and named bindings.
    // Keep the row processing shared through `collect_row_values`.
    let row_values = match params {
        NuSqlParams::List(params) => {
            let refs: Vec<&dyn ToSql> = params.iter().map(|value| &**value).collect();

            let row_results = stmt.query_map(refs.as_slice(), |row| {
                Ok(convert_sqlite_row_to_nu_value(
                    row,
                    call_span,
                    &columns,
                    column_adapters,
                ))
            })?;

            collect_row_values(row_results, signals, call_span)?
        }
        NuSqlParams::Named(pairs) => {
            let refs: Vec<_> = pairs
                .iter()
                .map(|(column, value)| (column.as_str(), &**value))
                .collect();

            let row_results = stmt.query_map(refs.as_slice(), |row| {
                Ok(convert_sqlite_row_to_nu_value(
                    row,
                    call_span,
                    &columns,
                    column_adapters,
                ))
            })?;

            collect_row_values(row_results, signals, call_span)?
        }
    };

    Ok(Value::list(row_values, call_span))
}

fn read_entire_sqlite_db(
    conn: &Connection,
    call_span: Span,
    signals: &Signals,
) -> Result<Value, SqliteOrShellError> {
    let mut tables = Record::new();

    let mut get_table_names =
        conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
    let rows = get_table_names.query_map([], |row| row.get(0))?;

    for row in rows {
        let table_name: String = row?;
        // TODO: Should use params here?
        let sql = Spanned {
            item: format!("select * from {}", quote_sqlite_identifier(&table_name)),
            span: call_span,
        };
        let rows =
            run_sql_query(conn, &sql, NuSqlParams::default(), signals, None).map_err(|err| {
                err.into_shell_error(call_span, &format!("Failed to read table `{table_name}`"))
            })?;
        tables.push(table_name, rows);
    }

    Ok(Value::record(tables, call_span))
}

pub fn convert_sqlite_row_to_nu_value(
    row: &Row,
    span: Span,
    columns: &[TypedColumn],
    column_adapters: Option<&BTreeMap<String, SQLiteColumnAdapter>>,
) -> Value {
    let record = columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let adapter = column_adapters
                .and_then(|adapters| adapters.get(&col.name))
                .copied();
            (
                col.name.clone(),
                convert_sqlite_value_to_nu_value_with_adapter(
                    row.get_ref_unwrap(i),
                    col.decl_type,
                    adapter,
                    span,
                ),
            )
        })
        .collect();

    Value::record(record, span)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SQLiteColumnAdapter {
    /// Convert integer values interpreted as Unix epoch milliseconds into Nu datetimes.
    UnixMillisToDate,
    /// Convert integer values interpreted as milliseconds into Nu durations.
    MillisToDuration,
}

fn convert_sqlite_value_to_nu_value_with_adapter(
    value: ValueRef,
    decl_type: Option<DeclType>,
    adapter: Option<SQLiteColumnAdapter>,
    span: Span,
) -> Value {
    match adapter {
        Some(SQLiteColumnAdapter::UnixMillisToDate) => match value {
            ValueRef::Integer(i) => {
                nu_protocol::DateTime::from_unix_millis(i, jiff::tz::Offset::UTC)
                    .map(|datetime| Value::date(datetime, span))
                    .unwrap_or_else(|| Value::int(i, span))
            }
            _ => convert_sqlite_value_to_nu_value(value, decl_type, span),
        },
        Some(SQLiteColumnAdapter::MillisToDuration) => match value {
            ValueRef::Integer(i) => i
                .checked_mul(1_000_000)
                .map(|nanos| Value::duration(nanos, span))
                .unwrap_or_else(|| Value::int(i, span)),
            _ => convert_sqlite_value_to_nu_value(value, decl_type, span),
        },
        None => convert_sqlite_value_to_nu_value(value, decl_type, span),
    }
}

pub fn convert_sqlite_value_to_nu_value(
    value: ValueRef,
    decl_type: Option<DeclType>,
    span: Span,
) -> Value {
    match value {
        ValueRef::Null => Value::nothing(span),
        ValueRef::Integer(i) => Value::int(i, span),
        ValueRef::Real(f) => Value::float(f, span),
        ValueRef::Text(buf) => match (std::str::from_utf8(buf), decl_type) {
            (Ok(txt), Some(DeclType::Json | DeclType::Jsonb)) => {
                match crate::try_json_str_to_value(txt, span, false, &Signals::empty()) {
                    Ok(val) => val,
                    Err(err) => Value::error(err, span),
                }
            }
            (Ok(txt), _) => Value::string(txt.to_string(), span),
            (Err(_), _) => Value::error(ShellError::NonUtf8 { span }, span),
        },
        ValueRef::Blob(u) => Value::binary(u.to_vec(), span),
    }
}

pub fn open_connection_in_memory_custom() -> Result<Connection, ShellError> {
    let flags = OpenFlags::default();
    let mut conn = Connection::open_with_flags(MEMORY_DB, flags).map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Failed to open SQLite custom connection in memory",
            e.to_string(),
            Span::test_data(),
        ))
    })?;
    conn.busy_handler(Some(SQLiteDatabase::sleeper))
        .map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Failed to set busy handler for SQLite custom connection in memory",
                e.to_string(),
                Span::test_data(),
            ))
        })?;
    Ok(conn)
}

pub fn open_connection_in_memory() -> Result<Connection, ShellError> {
    Connection::open_in_memory().map_err(|e| {
        ShellError::Generic(GenericError::new(
            "Failed to open SQLite standard connection in memory",
            e.to_string(),
            Span::test_data(),
        ))
    })
}

/// A lazy query builder for SQLite tables, allowing SQL pushdown optimizations
/// for commands like `length`, `select`, `first`, `last`, `skip`, and `uniq`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SQLiteQueryBuilder {
    pub db_path: PathBuf,
    pub table_name: String,
    pub sql_select: Option<String>, // e.g., "column1, column2" or "*" for all
    pub sql_where: Option<String>,  // e.g., "column = ?"
    pub sql_params: Vec<String>,    // parameters for the where clause
    pub sql_order_by: Option<String>, // e.g., "id DESC"
    pub sql_limit: Option<i64>,
    pub sql_offset: Option<i64>,
    pub sql_distinct: bool,
    #[serde(default)]
    pub column_adapters: BTreeMap<String, SQLiteColumnAdapter>,
    #[serde(skip, default = "Signals::empty")]
    signals: Signals,
}

impl SQLiteQueryBuilder {
    pub fn new(db_path: PathBuf, table_name: String, signals: Signals) -> Self {
        Self {
            db_path,
            table_name,
            sql_select: None,
            sql_where: None,
            sql_params: Vec::new(),
            sql_order_by: None,
            sql_limit: None,
            sql_offset: None,
            sql_distinct: false,
            column_adapters: BTreeMap::new(),
            signals,
        }
    }

    pub fn with_select(mut self, select: String) -> Self {
        self.sql_select = Some(select);
        self
    }

    pub fn with_where(mut self, where_clause: String, params: Vec<String>) -> Self {
        self.sql_where = Some(where_clause);
        self.sql_params = params;
        self
    }

    pub fn with_order_by(mut self, order_by: String) -> Self {
        self.sql_order_by = Some(order_by);
        self
    }

    pub fn with_limit(mut self, limit: i64) -> Self {
        self.sql_limit = Some(limit);
        self
    }

    pub fn with_offset(mut self, offset: i64) -> Self {
        self.sql_offset = Some(offset);
        self
    }

    pub fn with_distinct(mut self) -> Self {
        self.sql_distinct = true;
        self
    }

    pub fn with_column_adapter(
        mut self,
        column_name: String,
        adapter: SQLiteColumnAdapter,
    ) -> Self {
        self.column_adapters.insert(column_name, adapter);
        self
    }

    /// Register a datetime adapter for a column containing Unix epoch milliseconds.
    pub fn with_unix_millis_datetime_column(self, column_name: String) -> Self {
        self.with_column_adapter(column_name, SQLiteColumnAdapter::UnixMillisToDate)
    }

    /// Register a duration adapter for a column containing milliseconds.
    pub fn with_millis_duration_column(self, column_name: String) -> Self {
        self.with_column_adapter(column_name, SQLiteColumnAdapter::MillisToDuration)
    }

    /// Projects a subset of *output* columns from the current SELECT list.
    ///
    /// This is used by filter pushdowns (for example, `history | select command`) where
    /// Nushell refers to post-alias output names, but the underlying SQLite table may have
    /// different source column names.
    ///
    /// Example:
    /// - current projection: `command_line as command, duration_ms as duration`
    /// - requested output: `command`
    /// - rewritten projection: `command_line as command`
    ///
    /// Returns `None` if a requested name cannot be mapped unambiguously to an output
    /// column, so callers can apply Nushell's cell-path rules to the query's rows.
    pub fn project_output_columns(&self, columns: &[String]) -> Option<Self> {
        if columns.is_empty() {
            return Some(self.clone());
        }

        // Preparing the query provides its exact output names without reading rows.
        let conn = open_sqlite_db(&self.db_path, Span::unknown(), &self.signals).ok()?;
        let stmt = conn.prepare(&self.build_sql()).ok()?;
        let output_names: Vec<_> = stmt.column_names().collect();
        let expressions = self.sql_select.as_deref().map(split_select_expressions);
        if expressions
            .as_ref()
            .is_some_and(|expressions| expressions.len() != output_names.len())
        {
            return None;
        }

        let table = quote_sqlite_identifier(&self.table_name);
        let mut projected = Vec::with_capacity(columns.len());
        for requested in columns {
            let Some(index) = output_names
                .iter()
                .position(|&name| name == requested.as_str())
            else {
                // `SELECT *` leaves out hidden columns such as `rowid`. Push one down
                // if SQLite resolves it under the requested name, or names it after an
                // `INTEGER PRIMARY KEY` column (a rowid alias).
                if expressions.is_some() {
                    return None;
                }
                let column = format!("{table}.{}", quote_sqlite_identifier(requested));
                let hidden = conn
                    .prepare(&format!("SELECT {column} FROM {table}"))
                    .ok()?;
                let resolved = hidden.column_name(0).ok()?;
                if resolved == requested.as_str() {
                    projected.push(column);
                } else if output_names.contains(&resolved)
                    && !resolved.eq_ignore_ascii_case(requested)
                {
                    projected.push(format!(
                        "{column} AS {}",
                        quote_sqlite_identifier(requested)
                    ));
                } else {
                    return None;
                }
                continue;
            };
            if output_names[index + 1..].contains(&requested.as_str()) {
                return None;
            }

            projected.push(match &expressions {
                Some(expressions) => expressions[index].clone(),
                // Qualification prevents SQLite from treating a missing quoted name
                // as a string literal if the schema changes before execution.
                None => format!("{table}.{}", quote_sqlite_identifier(requested)),
            });
        }

        Some(self.clone().with_select(projected.join(", ")))
    }

    pub fn build_sql(&self) -> String {
        let distinct = if self.sql_distinct { "DISTINCT " } else { "" };
        let select = self.sql_select.as_deref().unwrap_or("*");
        let table = quote_sqlite_identifier(&self.table_name);
        let mut sql = format!("SELECT {distinct}{select} FROM {table}");

        if let Some(where_clause) = &self.sql_where {
            write!(sql, " WHERE {}", where_clause).expect("writing to a String is infallible");
        }

        if let Some(order_by) = &self.sql_order_by {
            write!(sql, " ORDER BY {}", order_by).expect("writing to a String is infallible");
        }

        match (self.sql_limit, self.sql_offset) {
            (Some(limit), Some(offset)) => {
                write!(sql, " LIMIT {limit} OFFSET {offset}")
                    .expect("writing to a String is infallible");
            }
            (Some(limit), None) => {
                write!(sql, " LIMIT {limit}").expect("writing to a String is infallible");
            }
            (None, Some(offset)) => {
                write!(sql, " LIMIT -1 OFFSET {offset}")
                    .expect("writing to a String is infallible");
            }
            (None, None) => {}
        }

        sql
    }

    fn bound_params(&self) -> Vec<Box<dyn ToSql>> {
        self.sql_params
            .iter()
            .map(|s| Box::new(s.clone()) as Box<dyn ToSql>)
            .collect()
    }

    pub fn execute(&self, call_span: Span) -> Result<PipelineData, ShellError> {
        let conn = open_sqlite_db(&self.db_path, call_span, &self.signals)?;
        let sql = self.build_sql();
        let query = Spanned {
            item: sql,
            span: call_span,
        };
        run_sql_query(
            &conn,
            &query,
            NuSqlParams::List(self.bound_params()),
            &self.signals,
            (!self.column_adapters.is_empty()).then_some(&self.column_adapters),
        )
        .map(IntoPipelineData::into_pipeline_data)
        .map_err(|e| e.into_shell_error(call_span, "Failed to execute query"))
    }

    pub fn count(&self, call_span: Span) -> Result<i64, ShellError> {
        let conn = open_sqlite_db(&self.db_path, call_span, &self.signals)?;
        let table = quote_sqlite_identifier(&self.table_name);
        let mut sql = format!("SELECT COUNT(*) FROM {table}");
        if let Some(where_clause) = &self.sql_where {
            write!(sql, " WHERE {}", where_clause).expect("writing to a String is infallible");
        }
        let mut stmt = conn.prepare(&sql).map_err(|e| {
            ShellError::Generic(GenericError::new(
                "Failed to prepare count query",
                e.to_string(),
                call_span,
            ))
        })?;
        let count: i64 = stmt
            .query_row(rusqlite::params_from_iter(self.bound_params()), |row| {
                row.get(0)
            })
            .map_err(|e| {
                ShellError::Generic(GenericError::new(
                    "Failed to execute count query",
                    e.to_string(),
                    call_span,
                ))
            })?;
        Ok(count)
    }
}

/// Quotes one SQLite identifier, escaping each embedded double quote.
pub(crate) fn quote_sqlite_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// Splits a SELECT projection list on top-level commas.
///
/// We only split commas that are outside:
/// - quoted strings or identifiers delimited by single or double quotes
/// - parenthesized expressions
///
/// This is intentionally a lightweight splitter rather than a full SQL parser.
fn split_select_expressions(select: &str) -> Vec<String> {
    let mut expressions = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut quote = None;

    for ch in select.chars() {
        match ch {
            '\'' | '"' => {
                // Enter/exit quote mode so commas inside strings are preserved.
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(ch);
                }
                current.push(ch);
            }
            '(' if quote.is_none() => {
                // Track nesting depth so commas inside function calls do not split.
                depth = depth.saturating_add(1);
                current.push(ch);
            }
            ')' if quote.is_none() => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if quote.is_none() && depth == 0 => {
                // Top-level separator between projection expressions.
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    expressions.push(trimmed.to_string());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        expressions.push(trimmed.to_string());
    }

    expressions
}

impl CustomValue for SQLiteQueryBuilder {
    fn clone_value(&self, span: Span) -> Value {
        Value::custom(Box::new(self.clone()), span)
    }

    fn type_name(&self) -> String {
        "SQLiteQueryBuilder".to_string()
    }

    fn to_base_value(&self, span: Span) -> Result<Value, ShellError> {
        self.execute(span).and_then(|pd| pd.into_value(span))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_mut_any(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn follow_path_int(
        &self,
        _self_span: Span,
        index: usize,
        path_span: Span,
        optional: bool,
    ) -> Result<Value, ShellError> {
        // Execute and then index - this could be optimized with LIMIT/OFFSET later
        let data = self.to_base_value(path_span)?;
        data.follow_cell_path(&[ast::PathMember::Int {
            val: index,
            span: path_span,
            optional,
        }])
        .map(|v| v.into_owned())
    }

    fn follow_path_string(
        &self,
        _self_span: Span,
        column_name: String,
        path_span: Span,
        optional: bool,
        casing: Casing,
    ) -> Result<Value, ShellError> {
        // For now, just execute and get the column - this could be optimized later
        let data = self.to_base_value(path_span)?;
        data.follow_cell_path(&[ast::PathMember::String {
            val: column_name,
            span: path_span,
            optional,
            casing,
        }])
        .map(|v| v.into_owned())
    }

    fn typetag_name(&self) -> &'static str {
        "SQLiteQueryBuilder"
    }

    fn typetag_deserialize(&self) {
        unimplemented!("typetag_deserialize")
    }

    fn is_iterable(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_protocol::record;

    #[test]
    fn can_read_empty_db() {
        let db = open_connection_in_memory().unwrap();
        let converted_db =
            read_entire_sqlite_db(&db, Span::test_data(), &Signals::empty()).unwrap();

        let expected = Value::test_record(Record::new());

        assert_eq!(converted_db, expected);
    }

    #[test]
    fn can_read_empty_table() {
        let db = open_connection_in_memory().unwrap();

        db.execute(
            "CREATE TABLE person (
                    id     INTEGER PRIMARY KEY,
                    name   TEXT NOT NULL,
                    data   BLOB
                    )",
            [],
        )
        .unwrap();
        let converted_db =
            read_entire_sqlite_db(&db, Span::test_data(), &Signals::empty()).unwrap();

        let expected = Value::test_record(record! {
            "person" => Value::test_list(vec![]),
        });

        assert_eq!(converted_db, expected);
    }

    #[test]
    fn can_read_null_and_non_null_data() {
        let span = Span::test_data();
        let db = open_connection_in_memory().unwrap();

        db.execute(
            "CREATE TABLE item (
                    id     INTEGER PRIMARY KEY,
                    name   TEXT
                    )",
            [],
        )
        .unwrap();

        db.execute("INSERT INTO item (id, name) VALUES (123, NULL)", [])
            .unwrap();

        db.execute("INSERT INTO item (id, name) VALUES (456, 'foo bar')", [])
            .unwrap();

        let converted_db = read_entire_sqlite_db(&db, span, &Signals::empty()).unwrap();

        let expected = Value::test_record(record! {
            "item" => Value::test_list(
                vec![
                    Value::test_record(record! {
                        "id" =>   Value::test_int(123),
                        "name" => Value::nothing(span),
                    }),
                    Value::test_record(record! {
                        "id" =>   Value::test_int(456),
                        "name" => Value::test_string("foo bar"),
                    }),
                ]
            ),
        });

        assert_eq!(converted_db, expected);
    }

    #[test]
    fn sqlite_table_build_sql_combined() {
        let table = SQLiteQueryBuilder::new(
            PathBuf::from(":memory:"),
            "test".to_string(),
            Signals::empty(),
        )
        .with_select("col1".to_string())
        .with_where("col2 = ?".to_string(), vec!["val".to_string()])
        .with_order_by("col1".to_string())
        .with_limit(5);
        assert_eq!(
            table.build_sql(),
            r#"SELECT col1 FROM "test" WHERE col2 = ? ORDER BY col1 LIMIT 5"#
        );
    }

    #[test]
    fn sqlite_table_count_integration() {
        use tempfile::NamedTempFile;

        let temp_file = NamedTempFile::new().unwrap();
        let db_path = temp_file.path().to_path_buf();
        let signals = Signals::empty();

        // Create a test DB with data
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute("CREATE TABLE test (id INTEGER, name TEXT)", [])
                .unwrap();
            for i in 0..10 {
                conn.execute(
                    "INSERT INTO test (id, name) VALUES (?, ?)",
                    rusqlite::params![i, format!("name{}", i)],
                )
                .unwrap();
            }
        }

        let table = SQLiteQueryBuilder::new(db_path, "test".to_string(), signals);
        let count = table.count(Span::test_data()).unwrap();
        assert_eq!(count, 10);
    }

    #[test]
    fn sqlite_table_execute_integration() {
        use tempfile::NamedTempFile;

        let temp_file = NamedTempFile::new().unwrap();
        let db_path = temp_file.path().to_path_buf();
        let signals = Signals::empty();

        // Create a test DB with data
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute("CREATE TABLE test (id INTEGER, name TEXT)", [])
                .unwrap();
            conn.execute("INSERT INTO test (id, name) VALUES (1, 'first')", [])
                .unwrap();
            conn.execute("INSERT INTO test (id, name) VALUES (2, 'second')", [])
                .unwrap();
        }

        let table = SQLiteQueryBuilder::new(db_path, "test".to_string(), signals);
        let result = table.execute(Span::test_data()).unwrap();
        let value = result.into_value(Span::test_data()).unwrap();

        if let Value::List { vals, .. } = value {
            assert_eq!(vals.len(), 2);
        } else {
            panic!("Expected list");
        }

        let table = table.with_where(
            "id = ? AND name = ?".to_string(),
            vec!["2".to_string(), "second".to_string()],
        );
        assert_eq!(table.count(Span::test_data()).unwrap(), 1);

        let result = table.execute(Span::test_data()).unwrap();
        let value = result.into_value(Span::test_data()).unwrap();
        if let Value::List { vals, .. } = value {
            assert_eq!(vals.len(), 1);
            let record = vals[0].as_record().unwrap();
            assert_eq!(record.get("id"), Some(&Value::int(2, Span::test_data())));
        } else {
            panic!("Expected list");
        }
    }

    #[test]
    fn sqlite_table_first_integration() {
        use tempfile::NamedTempFile;

        let temp_file = NamedTempFile::new().unwrap();
        let db_path = temp_file.path().to_path_buf();
        let signals = Signals::empty();

        // Create a test DB with data
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute("CREATE TABLE test (id INTEGER, name TEXT)", [])
                .unwrap();
            for i in 0..5 {
                conn.execute(
                    "INSERT INTO test (id, name) VALUES (?, ?)",
                    rusqlite::params![i, format!("name{}", i)],
                )
                .unwrap();
            }
        }

        let table = SQLiteQueryBuilder::new(db_path, "test".to_string(), signals).with_limit(2);
        let result = table.execute(Span::test_data()).unwrap();
        let value = result.into_value(Span::test_data()).unwrap();

        if let Value::List { vals, .. } = value {
            assert_eq!(vals.len(), 2);
            // Check first two ids
            if let Value::Record { val: record, .. } = &vals[0] {
                assert_eq!(record.get("id"), Some(&Value::int(0, Span::test_data())));
            }
        } else {
            panic!("Expected list");
        }
    }

    #[test]
    fn sqlite_table_last_integration() {
        use tempfile::NamedTempFile;

        let temp_file = NamedTempFile::new().unwrap();
        let db_path = temp_file.path().to_path_buf();
        let signals = Signals::empty();

        // Create a test DB with data
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute("CREATE TABLE test (id INTEGER, name TEXT)", [])
                .unwrap();
            for i in 0..5 {
                conn.execute(
                    "INSERT INTO test (id, name) VALUES (?, ?)",
                    rusqlite::params![i, format!("name{}", i)],
                )
                .unwrap();
            }
        }

        let table = SQLiteQueryBuilder::new(db_path, "test".to_string(), signals)
            .with_order_by("rowid DESC".to_string())
            .with_limit(2);
        let result = table.execute(Span::test_data()).unwrap();
        let value = result.into_value(Span::test_data()).unwrap();

        if let Value::List { vals, .. } = value {
            assert_eq!(vals.len(), 2);
            // Check last two ids (since DESC, first in result is highest)
            if let Value::Record { val: record, .. } = &vals[0] {
                assert_eq!(record.get("id"), Some(&Value::int(4, Span::test_data())));
            }
        } else {
            panic!("Expected list");
        }
    }

    #[test]
    fn sqlite_table_build_sql_with_select() {
        let table = SQLiteQueryBuilder::new(
            PathBuf::from(":memory:"),
            "test".to_string(),
            Signals::empty(),
        )
        .with_select("col1, col2".to_string());
        assert_eq!(table.build_sql(), r#"SELECT col1, col2 FROM "test""#);
    }

    #[test]
    fn sqlite_table_build_sql_with_where() {
        let table = SQLiteQueryBuilder::new(
            PathBuf::from(":memory:"),
            "test".to_string(),
            Signals::empty(),
        )
        .with_where("col = ?".to_string(), vec!["val".to_string()]);
        assert_eq!(table.build_sql(), r#"SELECT * FROM "test" WHERE col = ?"#);
    }

    #[test]
    fn sqlite_table_build_sql_with_order_by() {
        let table = SQLiteQueryBuilder::new(
            PathBuf::from(":memory:"),
            "test".to_string(),
            Signals::empty(),
        )
        .with_order_by("id DESC".to_string());
        assert_eq!(
            table.build_sql(),
            r#"SELECT * FROM "test" ORDER BY id DESC"#
        );
    }

    #[test]
    fn sqlite_table_build_sql_with_limit() {
        let table = SQLiteQueryBuilder::new(
            PathBuf::from(":memory:"),
            "test".to_string(),
            Signals::empty(),
        )
        .with_limit(10);
        assert_eq!(table.build_sql(), r#"SELECT * FROM "test" LIMIT 10"#);
    }

    #[test]
    fn sqlite_table_execute_with_column_adapters() {
        use tempfile::NamedTempFile;

        let temp_file = NamedTempFile::new().unwrap();
        let db_path = temp_file.path().to_path_buf();
        let signals = Signals::empty();

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "CREATE TABLE history (start_timestamp INTEGER, duration INTEGER)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO history (start_timestamp, duration) VALUES (1736041045123, 30002)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO history (start_timestamp, duration) VALUES (NULL, NULL)",
                [],
            )
            .unwrap();
        }

        let table = SQLiteQueryBuilder::new(db_path, "history".to_string(), signals)
            .with_select("start_timestamp, duration".to_string())
            .with_unix_millis_datetime_column("start_timestamp".to_string())
            .with_millis_duration_column("duration".to_string());

        let result = table.execute(Span::test_data()).unwrap();
        let value = result.into_value(Span::test_data()).unwrap();

        if let Value::List { vals, .. } = value {
            assert_eq!(vals.len(), 2);

            if let Value::Record { val: first, .. } = &vals[0] {
                assert!(matches!(
                    first.get("start_timestamp"),
                    Some(Value::Date { .. })
                ));
                assert!(matches!(
                    first.get("duration"),
                    Some(Value::Duration { .. })
                ));
            } else {
                panic!("Expected first row to be a record");
            }

            if let Value::Record { val: second, .. } = &vals[1] {
                assert!(matches!(
                    second.get("start_timestamp"),
                    Some(Value::Nothing { .. })
                ));
                assert!(matches!(
                    second.get("duration"),
                    Some(Value::Nothing { .. })
                ));
            } else {
                panic!("Expected second row to be a record");
            }
        } else {
            panic!("Expected list");
        }
    }

    #[test]
    fn sqlite_table_project_output_columns_preserves_aliases() {
        let db = tempfile::NamedTempFile::new().unwrap();
        Connection::open(db.path())
            .unwrap()
            .execute(
                "CREATE TABLE history (start_timestamp, command_line, cwd, duration_ms, exit_status)",
                [],
            )
            .unwrap();

        let table = SQLiteQueryBuilder::new(
            db.path().to_path_buf(),
            "history".to_string(),
            Signals::empty(),
        )
        .with_select(
            "start_timestamp, command_line as command, cwd, duration_ms as duration, exit_status"
                .to_string(),
        );

        let projected = table
            .project_output_columns(&["command".to_string(), "duration".to_string()])
            .expect("projection should succeed");

        assert_eq!(
            projected.build_sql(),
            r#"SELECT command_line as command, duration_ms as duration FROM "history""#
        );
        assert!(
            table
                .project_output_columns(&["missing".to_string()])
                .is_none()
        );
    }

    #[test]
    fn sqlite_table_project_output_columns_supports_hidden_rowid() {
        let db = tempfile::NamedTempFile::new().unwrap();
        Connection::open(db.path())
            .unwrap()
            .execute("CREATE TABLE t (a INTEGER, Id INTEGER)", [])
            .unwrap();

        let table =
            SQLiteQueryBuilder::new(db.path().to_path_buf(), "t".to_string(), Signals::empty());

        let projected = table
            .project_output_columns(&["rowid".to_string(), "a".to_string()])
            .expect("hidden rowid projection should succeed");
        assert_eq!(
            projected.build_sql(),
            r#"SELECT "t"."rowid", "t"."a" FROM "t""#
        );

        let reprojected = projected
            .project_output_columns(&["a".to_string(), "rowid".to_string()])
            .expect("chained projection of rowid should remain lazy");
        assert_eq!(
            reprojected.build_sql(),
            r#"SELECT "t"."a", "t"."rowid" FROM "t""#
        );

        let only_a = table
            .project_output_columns(&["a".to_string()])
            .expect("projection should succeed");
        assert!(
            only_a
                .project_output_columns(&["rowid".to_string()])
                .is_none()
        );

        // Case-insensitive matches and rowid aliases whose SQLite output name differs
        // from the requested name must not be pushed down.
        assert!(table.project_output_columns(&["id".to_string()]).is_none());
        assert!(
            table
                .project_output_columns(&["ROWID".to_string()])
                .is_none()
        );
        assert!(table.project_output_columns(&["oid".to_string()]).is_none());
    }

    /// Regression for concurrent memdb access (#17041 / shared-connection design).
    /// Writers and readers all go through the process-wide mutex; no SQLITE_BUSY.
    #[test]
    fn shared_mem_conn_is_safe_under_concurrency() {
        const TABLE: &str = "shared_mem_conn_concurrency";
        const WRITERS: usize = 8;
        const INSERTS_PER_WRITER: usize = 50;

        {
            let conn = get_shared_mem_conn().expect("shared conn");
            conn.execute(&format!("DROP TABLE IF EXISTS {TABLE}"), [])
                .expect("drop");
            conn.execute(
                &format!("CREATE TABLE {TABLE} (id INTEGER PRIMARY KEY, val INTEGER)"),
                [],
            )
            .expect("create");
        }

        let mut handles = Vec::with_capacity(WRITERS + 2);
        for writer in 0..WRITERS {
            handles.push(std::thread::spawn(move || {
                for i in 0..INSERTS_PER_WRITER {
                    let conn = get_shared_mem_conn().expect("shared conn");
                    let val = (writer * INSERTS_PER_WRITER + i) as i64;
                    conn.execute(&format!("INSERT INTO {TABLE} (val) VALUES (?1)"), [val])
                        .expect("insert under concurrency");
                }
            }));
        }

        for _ in 0..2 {
            handles.push(std::thread::spawn(|| {
                for _ in 0..INSERTS_PER_WRITER {
                    let conn = get_shared_mem_conn().expect("shared conn");
                    let _: i64 = conn
                        .query_row(&format!("SELECT COUNT(*) FROM {TABLE}"), [], |row| {
                            row.get(0)
                        })
                        .expect("select under concurrency");
                }
            }));
        }

        for handle in handles {
            handle.join().expect("thread panicked");
        }

        let conn = get_shared_mem_conn().expect("shared conn");
        let count: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {TABLE}"), [], |row| {
                row.get(0)
            })
            .expect("final count");
        assert_eq!(count, (WRITERS * INSERTS_PER_WRITER) as i64);
    }

    #[test]
    fn open_sqlite_db_memory_uses_shared_connection() {
        let path = Path::new(MEMORY_DB);
        let a = open_sqlite_db(path, Span::test_data(), &Signals::empty()).expect("open a");
        drop(a);
        let b = open_sqlite_db(path, Span::test_data(), &Signals::empty()).expect("open b");
        // Second open after drop should re-lock the same process-wide connection.
        let one: i64 = b
            .query_row("SELECT 1", [], |row| row.get(0))
            .expect("query shared conn");
        assert_eq!(one, 1);
    }

    #[cfg(feature = "os")]
    #[test]
    fn try_from_file_skips_pipe_without_consuming_bytes() {
        use std::io::{Read, Write};

        for payload in [
            b"0123456789abcdefHELLO".as_slice(),
            b"SQLite format 3\0trailing".as_slice(),
        ] {
            let (reader, mut writer) = os_pipe::pipe().expect("create pipe");
            writer.write_all(payload).expect("write pipe payload");
            drop(writer);

            #[cfg(unix)]
            let mut file = File::from(std::os::fd::OwnedFd::from(reader));
            #[cfg(windows)]
            let mut file = File::from(std::os::windows::io::OwnedHandle::from(reader));

            let res = SQLiteDatabase::try_from_file(
                &file,
                Path::new("pipe"),
                Span::test_data(),
                Signals::empty(),
            )
            .expect("try_from_file should not error on pipe");
            assert!(res.is_none());

            let mut out = Vec::new();
            file.read_to_end(&mut out)
                .expect("read remaining pipe bytes");
            assert_eq!(out, payload);
        }
    }

    #[test]
    fn try_from_file_preserves_offset_for_non_sqlite_regular_files() {
        use std::io::{Read, Write};
        use tempfile::NamedTempFile;

        for payload in [
            b"".as_slice(),
            b"hello".as_slice(),
            b"0123456789abcdef01234567".as_slice(),
        ] {
            let mut temp_file = NamedTempFile::new().expect("create temp file");
            temp_file.write_all(payload).expect("write temp file");
            temp_file.flush().expect("flush temp file");

            let mut file = File::open(temp_file.path()).expect("open temp file");
            let res = SQLiteDatabase::try_from_file(
                &file,
                temp_file.path(),
                Span::test_data(),
                Signals::empty(),
            )
            .expect("try_from_file should succeed with None for non-SQLite regular file");
            assert!(res.is_none());

            let mut out = Vec::new();
            file.read_to_end(&mut out).expect("read temp file");
            assert_eq!(out, payload);
        }
    }

    #[test]
    fn sqlite_metadata_drop_and_export_handle_special_characters() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let export_path = temp_dir.path().join("o'brien.db");

        let conn = open_connection_in_memory().expect("open in-memory db");
        let table_name = "user's-\"data\"";
        let quoted_table = quote_sqlite_identifier(table_name);
        conn.execute(
            &format!("CREATE TABLE {quoted_table} (id INTEGER PRIMARY KEY, \"col-1\" TEXT UNIQUE)"),
            [],
        )
        .expect("create table with special chars");
        conn.execute(
            &format!("INSERT INTO {quoted_table} (id, \"col-1\") VALUES (1, 'ok')"),
            [],
        )
        .expect("insert row");

        let db = SQLiteDatabase::new(Path::new(MEMORY_DB), Signals::empty());
        let tables = db.get_tables(&conn).expect("get_tables");
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].name, table_name);

        let cols = db.get_columns(&conn, &tables[0]).expect("get_columns");
        assert_eq!(cols.len(), 2);
        let _constraints = db
            .get_constraints(&conn, &tables[0])
            .expect("get_constraints");
        let _fks = db
            .get_foreign_keys(&conn, &tables[0])
            .expect("get_foreign_keys");
        let _idxs = db.get_indexes(&conn, &tables[0]).expect("get_indexes");

        db.export_in_memory_database_to_file(&conn, export_path.to_string_lossy().into_owned())
            .expect("export to path with apostrophe");
        assert!(export_path.exists());

        db.drop_all_tables(&conn).expect("drop_all_tables");
        assert!(db.get_tables(&conn).expect("tables after drop").is_empty());
    }
}
