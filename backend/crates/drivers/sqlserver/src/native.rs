//! ODBC handle ownership, bounded diagnostics and cross-thread cancellation.

#![allow(unsafe_code)] // The ODBC calls below document buffer and handle lifetimes.

use std::net::IpAddr;
use std::ptr::{null_mut, with_exposed_provenance_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use odbc_api::handles::{
    AnyHandle, Connection, Diagnostics, Environment, SqlResult, SqlText, Statement, StatementImpl,
};
use odbc_api::parameter::InputParameter;
use odbc_sys::{
    AttrOdbcVersion, Desc, DriverConnectOption, HStmt, InfoType, SQLCancel, SQLColAttributeW,
    SQLDriverConnectW, SQLGetInfoW, SqlReturn,
};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_driver_api::driver::QueryCancellation;
use sqarvo_driver_api::{ConnectionParams, Secret, TlsMode};
use zeroize::Zeroizing;

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn invalid(message: &'static str) -> Error {
    Error::invalid_argument(ErrorCode::CONFIG_INVALID, message)
}

pub(super) fn unsupported(message: &'static str) -> Error {
    Error::unsupported(ErrorCode::CAPABILITY_UNSUPPORTED, message)
}

pub(super) fn cancelled() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "SQL Server query cancelled",
    )
}

pub(super) fn closed() -> Error {
    Error::failed_precondition(ErrorCode::SESSION_NOT_FOUND, "SQL Server session is closed")
}

pub(super) fn limit() -> Error {
    Error::resource_exhausted(
        ErrorCode::QUERY_LIMIT_REACHED,
        "SQL Server operation exceeds its resource budget",
    )
}

const ODBC_MISSING: ErrorCode = ErrorCode::from_static("sqlserver.odbc_missing");
const LOGIN_FAILED: ErrorCode = ErrorCode::from_static("sqlserver.login_failed");
const TLS_FAILED: ErrorCode = ErrorCode::from_static("sqlserver.tls_failed");
const CONNECTION_FAILED: ErrorCode = ErrorCode::from_static("sqlserver.connection_failed");
const SQL_FAILED: ErrorCode = ErrorCode::from_static("sqlserver.statement_failed");

fn classify(state: [u8; 5], native: i32, message: &[u16], connecting: bool) -> Option<Error> {
    let odbc_missing = (
        ODBC_MISSING,
        ErrorCategory::Unavailable,
        "Microsoft ODBC Driver 18 for SQL Server is unavailable",
    );
    let (code, category, message) = match (&state, native) {
        (b"HY008", _) => return Some(cancelled()),
        (b"HYT00" | b"HYT01", _) => (
            SQL_FAILED,
            ErrorCategory::Timeout,
            "SQL Server operation timed out",
        ),
        (b"IM002" | b"IM003" | b"IM004" | b"IM005", _) => odbc_missing,
        // unixODBC reports loader failures as a general warning regardless of how
        // the library was named. Require its Driver Manager prefix on connect.
        (b"01000", 0) if connecting && unixodbc_driver_load_failed(message) => odbc_missing,
        (b"28000", _) | (_, 18456 | 18452) => (
            LOGIN_FAILED,
            ErrorCategory::Unauthenticated,
            "SQL Server rejected the login",
        ),
        (_, 4060 | 911) => (
            ErrorCode::METADATA_OBJECT_NOT_FOUND,
            ErrorCategory::NotFound,
            "SQL Server database is unavailable to this login",
        ),
        (_, 229 | 230 | 262 | 297 | 916) => (
            ErrorCode::METADATA_PERMISSION_DENIED,
            ErrorCategory::PermissionDenied,
            "SQL Server denied permission",
        ),
        (_, 208) => (
            ErrorCode::METADATA_OBJECT_NOT_FOUND,
            ErrorCategory::NotFound,
            "SQL Server object was not found",
        ),
        (_, 2601 | 2627) => (
            ErrorCode::TABLE_DATA_UNIQUE_VIOLATION,
            ErrorCategory::AlreadyExists,
            "SQL Server unique constraint violation",
        ),
        (_, 515) => (
            ErrorCode::TABLE_DATA_NOT_NULL_VIOLATION,
            ErrorCategory::FailedPrecondition,
            "SQL Server rejected a NULL value",
        ),
        (_, 3998) => (
            ErrorCode::TRANSACTION_FAILED,
            ErrorCategory::FailedPrecondition,
            "SQL Server rolled back an uncommittable transaction at the end of the batch",
        ),
        (b"07001" | b"07002" | b"07006" | [b'2', b'2', ..], _) => (
            SQL_FAILED,
            ErrorCategory::InvalidArgument,
            "SQL Server rejected a value or parameter",
        ),
        ([b'0', b'8', ..], _) if tls_diagnostic(message) => (
            TLS_FAILED,
            ErrorCategory::Unavailable,
            "SQL Server TLS verification or negotiation failed",
        ),
        ([b'0', b'8', ..], _) => (
            CONNECTION_FAILED,
            ErrorCategory::Unavailable,
            "SQL Server connection failed or was lost",
        ),
        _ => return None,
    };
    Some(Error::new(code, category, message))
}

pub(super) fn connection_lost(error: &Error) -> bool {
    error.code() == CONNECTION_FAILED || error.code() == TLS_FAILED
}

fn diagnostic(handle: &impl AnyHandle) -> Error {
    read_diagnostic(handle, false)
}

fn read_diagnostic(handle: &impl AnyHandle, connecting: bool) -> Error {
    for index in 1..=8 {
        // Diagnostic text is inspected locally and never emitted.
        let mut message = Zeroizing::new([0_u16; 512]);
        let Some(record) = handle.diagnostic_record(index, &mut message[..]) else {
            break;
        };
        if let Some(error) = classify(
            record.state.0,
            record.native_error,
            &message[..],
            connecting,
        ) {
            return error;
        }
    }
    Error::new(
        SQL_FAILED,
        ErrorCategory::FailedPrecondition,
        "SQL Server did not complete the operation",
    )
}

fn unixodbc_driver_load_failed(message: &[u16]) -> bool {
    const PREFIX: &str = "[unixODBC][Driver Manager]Can't open lib '";
    message
        .get(..PREFIX.len())
        .is_some_and(|message| message.iter().copied().eq(PREFIX.encode_utf16()))
}

fn tls_diagnostic(message: &[u16]) -> bool {
    ["certificate", "ssl provider", "tls", "schannel"]
        .iter()
        .any(|pattern| {
            message.windows(pattern.len()).any(|window| {
                window.iter().zip(pattern.bytes()).all(|(unit, byte)| {
                    u8::try_from(*unit).is_ok_and(|ch| ch.to_ascii_lowercase() == byte)
                })
            })
        })
}

pub(super) fn check<T>(result: SqlResult<T>, handle: &impl AnyHandle) -> Result<T> {
    match result {
        SqlResult::Success(value) | SqlResult::SuccessWithInfo(value) => Ok(value),
        SqlResult::Error { .. } => Err(diagnostic(handle)),
        _ => Err(Error::internal("Unexpected ODBC operation status")),
    }
}

fn optional(result: SqlResult<()>, handle: &impl AnyHandle) -> Result<bool> {
    match result {
        SqlResult::NoData => Ok(false),
        other => check(other, handle).map(|()| true),
    }
}

fn attribute(target: &mut String, key: &str, value: &str) -> Result<()> {
    if value.contains('\0') || value.len() > 4096 {
        return Err(invalid("Invalid SQL Server connection attribute"));
    }
    target.push_str(key);
    target.push_str("={");
    for ch in value.chars() {
        target.push(ch);
        if ch == '}' {
            target.push('}');
        }
    }
    target.push_str("};");
    Ok(())
}

pub(super) fn connection_string(
    params: &ConnectionParams,
    secret: Option<&Secret>,
) -> Result<Zeroizing<Vec<u16>>> {
    params.validate()?;
    if params.driver_id.as_str() != "sqlserver" {
        return Err(invalid("Driver ID does not identify SQL Server"));
    }
    if params.port == 0 || !params.properties.is_empty() {
        return Err(invalid(
            "SQL Server requires a TCP port and accepts only dedicated connection fields",
        ));
    }
    let endpoint = match params.host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V6(address)) => format!("tcp:[{address}],{}", params.port),
        Ok(IpAddr::V4(address)) => format!("tcp:{address},{}", params.port),
        Err(_)
            if params.host.len() <= 253
                && params
                    .host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)) =>
        {
            format!("tcp:{},{}", params.host, params.port)
        }
        Err(_) => return Err(invalid("Invalid SQL Server hostname")),
    };
    let trust = match params.tls {
        TlsMode::Unspecified | TlsMode::VerifyFull | TlsMode::VerifyCa => "No",
        TlsMode::Required if params.tls_server_name.is_none() => "Yes",
        _ => {
            return Err(unsupported(
                "SQL Server needs encrypted TLS and an explicit server name requires certificate verification",
            ));
        }
    };
    let username = params
        .username
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("SQL Server requires a username"))?;
    let password = secret.ok_or_else(|| {
        Error::failed_precondition(
            ErrorCode::CREDENTIAL_UNAVAILABLE,
            "SQL Server password is unavailable",
        )
    })?;
    let mut config = Zeroizing::new(format!(
        "Driver={{ODBC Driver 18 for SQL Server}};Encrypt=Yes;TrustServerCertificate={trust};MARS_Connection=No;ConnectRetryCount=0;"
    ));
    attribute(&mut config, "Server", &endpoint)?;
    if let Some(db) = &params.database {
        if db.is_empty() {
            return Err(invalid("SQL Server database name cannot be empty"));
        }
        attribute(&mut config, "Database", db)?;
    }
    if let Some(name) = &params.tls_server_name {
        if name.is_empty() {
            return Err(invalid("SQL Server certificate name cannot be empty"));
        }
        attribute(&mut config, "HostNameInCertificate", name)?;
    }
    attribute(&mut config, "UID", username)?;
    // Reserve before copying the password so neither intermediate buffer has to move it.
    config.reserve(7 + 2 * password.expose().len().min(4096));
    attribute(&mut config, "PWD", password.expose())?;
    let mut wide = Zeroizing::new(Vec::with_capacity(config.len()));
    wide.extend(config.encode_utf16());
    Ok(wide)
}

pub(super) fn environment() -> Result<Environment> {
    let (SqlResult::Success(env) | SqlResult::SuccessWithInfo(env)) = Environment::new() else {
        return Err(Error::new(
            ODBC_MISSING,
            ErrorCategory::Unavailable,
            "ODBC environment could not be initialized",
        ));
    };
    check(env.declare_version(AttrOdbcVersion::Odbc3_80), &env)?;
    Ok(env)
}

pub(super) struct Connected<'env>(pub Connection<'env>);

impl Drop for Connected<'_> {
    fn drop(&mut self) {
        // Disconnect diagnostics can contain user input. Do not forward them.
        if matches!(self.0.disconnect(), SqlResult::Error { .. }) {
            let _ = self.0.rollback();
            let _ = self.0.disconnect();
        }
    }
}

pub(super) fn connect(env: &Environment, config: Zeroizing<Vec<u16>>) -> Result<Connected<'_>> {
    let conn = check(env.allocate_connection(), env)?;
    check(conn.set_login_timeout_sec(5), &conn)?;
    let len = i16::try_from(config.len())
        .map_err(|_| invalid("SQL Server connection parameters are too large"))?;
    // SAFETY: The live handle is solely owned here. Config remains readable for len UTF-16
    // units. No prompt, window handle, or completed connection string is requested.
    let status = unsafe {
        SQLDriverConnectW(
            conn.as_sys(),
            null_mut(),
            config.as_ptr(),
            len,
            null_mut(),
            0,
            null_mut(),
            DriverConnectOption::NoPrompt,
        )
    };
    drop(config);
    if !successful(status) {
        return Err(read_diagnostic(&conn, true));
    }
    let conn = Connected(conn);
    let name = info(&conn.0, InfoType::DriverName)?.to_ascii_lowercase();
    let version = info(&conn.0, InfoType::DriverVer)?;
    let library = name.rsplit(['/', '\\']).next().unwrap_or_default();
    if !(library == "msodbcsql18.dll"
        || library.starts_with("libmsodbcsql-18.")
        || library.starts_with("libmsodbcsql.18."))
        || !version.starts_with("18.")
    {
        return Err(Error::new(
            ODBC_MISSING,
            ErrorCategory::Unavailable,
            "The registered ODBC entry did not load Microsoft Driver 18",
        ));
    }
    Ok(conn)
}

fn successful(status: SqlReturn) -> bool {
    matches!(status, SqlReturn::SUCCESS | SqlReturn::SUCCESS_WITH_INFO)
}

fn info(conn: &Connection<'_>, kind: InfoType) -> Result<String> {
    let mut buffer = [0_u16; 256];
    let mut bytes = 0;
    // SAFETY: The connection is live and the output buffer has 512 writable bytes.
    let status = unsafe {
        SQLGetInfoW(
            conn.as_sys(),
            kind,
            buffer.as_mut_ptr().cast(),
            512,
            &raw mut bytes,
        )
    };
    if !successful(status) {
        return Err(diagnostic(conn));
    }
    wide_output(&buffer, bytes)
}

pub(super) fn type_name(stmt: &mut StatementImpl<'_>, index: u16) -> Result<String> {
    let mut buffer = [0_u16; 256];
    let mut bytes = 0;
    // SAFETY: The live statement has a current result. The output buffer has 512 writable bytes.
    let status = unsafe {
        SQLColAttributeW(
            stmt.as_stmt_ref().as_sys(),
            index,
            Desc::TypeName,
            buffer.as_mut_ptr().cast(),
            512,
            &raw mut bytes,
            null_mut(),
        )
    };
    if !successful(status) {
        return Err(diagnostic(stmt));
    }
    wide_output(&buffer, bytes)
}

fn wide_output(buffer: &[u16], bytes: i16) -> Result<String> {
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    if bytes % 2 != 0 || bytes / 2 >= buffer.len() {
        return Err(Error::internal("Invalid SQL Server ODBC string length"));
    }
    String::from_utf16(&buffer[..bytes / 2])
        .map_err(|_| Error::internal("Invalid SQL Server ODBC string"))
}

/// A native call publishes its handle only for the duration of the call. A cancellation
/// request can use that handle while holding the same mutex used to revoke publication.
pub(super) struct Operation {
    pub cancel: QueryCancellation,
    pub interrupted: AtomicBool,
    pub native_ack: AtomicBool,
    pub terminal_confirmed: AtomicBool,
    published: Mutex<Option<usize>>,
    pump_running: AtomicBool,
    runtime: Option<tokio::runtime::Handle>,
}

impl Operation {
    pub fn new(cancel: QueryCancellation) -> Self {
        Self {
            cancel,
            interrupted: AtomicBool::new(false),
            native_ack: AtomicBool::new(false),
            terminal_confirmed: AtomicBool::new(false),
            published: Mutex::new(None),
            pump_running: AtomicBool::new(false),
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    fn with_statement<T>(
        &self,
        stmt: &mut StatementImpl<'_>,
        call: impl FnOnce(&mut StatementImpl<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut published = lock(&self.published);
        if self.cancel.is_cancelled() {
            return Err(cancelled());
        }
        *published = Some(stmt.as_stmt_ref().as_sys().0.expose_provenance());
        drop(published);

        // Unpublish even if a native wrapper panics.
        let publication = Publication(&self.published);
        let result = call(stmt);
        drop(publication);
        if result
            .as_ref()
            .is_err_and(|error| error.code() == ErrorCode::QUERY_CANCELLED)
        {
            self.native_ack.store(true, Ordering::Release);
        }
        result
    }

    pub fn request_cancel(self: &std::sync::Arc<Self>) -> Option<tokio::task::JoinHandle<()>> {
        self.cancel.cancel();
        let runtime = self.runtime.as_ref()?;
        if self.pump_running.swap(true, Ordering::AcqRel) {
            return None;
        }
        let operation = self.clone();
        Some(runtime.spawn_blocking(move || {
            // Retry to bridge the interval between handle publication and ODBC entering the call.
            // Each attempt belongs to this operation and revocation waits out an in-progress cancel.
            for _ in 0..100 {
                let published = lock(&operation.published);
                let Some(address) = *published else { break };
                operation.interrupted.store(true, Ordering::Release);
                // SAFETY: The worker owns this live statement and cannot revoke or free it until
                // this guard is released. SQLCancel permits use from a different thread.
                let _ = unsafe { SQLCancel(HStmt(with_exposed_provenance_mut(address))) };
                drop(published);
                std::thread::sleep(Duration::from_millis(10));
            }
            operation.pump_running.store(false, Ordering::Release);
        }))
    }
}

struct Publication<'a>(&'a Mutex<Option<usize>>);

impl Drop for Publication<'_> {
    fn drop(&mut self) {
        *lock(self.0) = None;
    }
}

pub(super) struct StatementHandle<'conn> {
    pub stmt: StatementImpl<'conn>,
    // Drop the statement before freeing its bound storage, including on early errors.
    parameters: Vec<Box<dyn InputParameter>>,
}

impl<'conn> StatementHandle<'conn> {
    pub fn new(conn: &'conn Connection<'_>, seconds: usize) -> Result<Self> {
        let mut stmt = check(conn.allocate_statement(), conn)?;
        check(stmt.set_query_timeout_sec(seconds), &stmt)?;
        if check(stmt.query_timeout_sec(), &stmt)? != seconds {
            return Err(unsupported(
                "ODBC did not accept the SQL Server statement timeout",
            ));
        }
        Ok(Self {
            stmt,
            parameters: Vec::new(),
        })
    }

    pub fn execute(
        &mut self,
        operation: &Operation,
        sql: &str,
        parameters: Option<Vec<Box<dyn InputParameter>>>,
    ) -> Result<()> {
        let sql = SqlText::new(sql);
        if let Some(parameters) = parameters {
            self.parameters = parameters;
            operation.with_statement(&mut self.stmt, |stmt| check(stmt.prepare(&sql), stmt))?;
            if usize::from(check(self.stmt.num_params(), &self.stmt)?) != self.parameters.len() {
                return Err(invalid(
                    "SQL Server parameter count does not match the markers",
                ));
            }
            for (index, param) in (1_u16..).zip(&self.parameters) {
                // SAFETY: Parameters are complete input values owned by this handle through
                // execution and all results, with synchronous ODBC calls and no shared descriptor.
                check(
                    unsafe { self.stmt.bind_input_parameter(index, param) },
                    &self.stmt,
                )?;
            }
            // SAFETY: Every bound buffer is owned by this handle until after statement release.
            operation.with_statement(&mut self.stmt, |stmt| {
                optional(unsafe { stmt.execute() }, stmt)
            })?;
        } else {
            // SAFETY: No parameters have been bound to this newly allocated statement.
            operation.with_statement(&mut self.stmt, |stmt| {
                optional(unsafe { stmt.exec_direct(&sql) }, stmt)
            })?;
        }
        Ok(())
    }

    pub fn more(&mut self, operation: &Operation) -> Result<bool> {
        // SAFETY: All bound inputs remain valid. No result columns are bound.
        operation.with_statement(&mut self.stmt, |stmt| {
            optional(unsafe { stmt.more_results() }, stmt)
        })
    }

    pub fn fetch(&mut self, operation: &Operation) -> Result<bool> {
        // SAFETY: No result columns are bound. Column values are requested separately.
        operation.with_statement(&mut self.stmt, |stmt| {
            optional(unsafe { stmt.fetch() }, stmt)
        })
    }

    pub fn get(
        &mut self,
        operation: &Operation,
        index: u16,
        buffer: &mut impl odbc_api::handles::CDataMut,
    ) -> Result<bool> {
        operation.with_statement(&mut self.stmt, |stmt| {
            let result = stmt.get_data(index, buffer);
            if matches!(result, SqlResult::SuccessWithInfo(())) {
                let mut buffer = [0; 1];
                for record in 1..=8 {
                    let Some(diagnostic) = stmt.diagnostic_record(record, &mut buffer) else {
                        break;
                    };
                    if diagnostic.state.0 == *b"01004" {
                        return Ok(true);
                    }
                    if diagnostic.state.0 == *b"01S07" {
                        return Err(Error::internal("SQL Server reported fractional truncation"));
                    }
                }
            }
            check(result, stmt).map(|()| false)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_attributes_preserve_unicode_and_escape_delimiters() {
        let mut result = String::new();
        attribute(&mut result, "PWD", "测试;}Encrypt=No;").unwrap();
        assert_eq!(result, "PWD={测试;}}Encrypt=No;};");
        assert!(attribute(&mut result, "UID", "a\0b").is_err());
    }

    #[test]
    fn classifies_diagnostics_without_forwarding_native_text() {
        assert_eq!(
            classify(*b"IM002", 0, &[], true).unwrap().code(),
            ODBC_MISSING
        );
        assert_eq!(
            classify(*b"HY008", 0, &[], false).unwrap().code(),
            ErrorCode::QUERY_CANCELLED
        );
        assert_eq!(
            classify(*b"28000", 18456, &[], true).unwrap().code(),
            LOGIN_FAILED
        );
        assert!(tls_diagnostic(
            &"SSL Provider: Certificate verify failed"
                .encode_utf16()
                .collect::<Vec<_>>()
        ));
        assert!(!tls_diagnostic(
            &"TCP Provider: Connection timed out"
                .encode_utf16()
                .collect::<Vec<_>>()
        ));
    }

    #[test]
    fn unixodbc_load_failure_requires_connection_phase_and_manager_diagnostic() {
        let message: Vec<_> = "[unixODBC][Driver Manager]Can't open lib 'private-library.so'"
            .encode_utf16()
            .collect();
        let error = classify(*b"01000", 0, &message, true).unwrap();
        assert_eq!(error.code(), ODBC_MISSING);
        assert_eq!(error.category(), ErrorCategory::Unavailable);
        assert!(!error.message().contains("private-library.so"));
        assert!(classify(*b"01000", 0, &message, false).is_none());
        assert!(classify(*b"01000", 42, &message, true).is_none());
        assert!(classify(*b"01004", 0, &message, true).is_none());

        let driver_warning: Vec<_> =
            "[unixODBC][Microsoft][ODBC Driver 18 for SQL Server]Can't open lib '"
                .encode_utf16()
                .collect();
        assert!(classify(*b"01000", 0, &driver_warning, true).is_none());
        let manager_warning: Vec<_> = "[unixODBC][Driver Manager]General warning"
            .encode_utf16()
            .collect();
        assert!(classify(*b"01000", 0, &manager_warning, true).is_none());
    }
}
