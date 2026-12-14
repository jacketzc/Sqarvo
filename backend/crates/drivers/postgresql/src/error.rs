use sqarvo_common::{Error, ErrorCategory, ErrorCode};

pub(crate) fn unsupported(message: &'static str) -> Error {
    Error::unsupported(ErrorCode::CAPABILITY_UNSUPPORTED, message)
}

pub(crate) fn disconnected() -> Error {
    Error::not_found(ErrorCode::SESSION_NOT_FOUND, "PostgreSQL session is closed")
}

pub(crate) fn cancelled() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "PostgreSQL query was canceled",
    )
}

pub(crate) fn deadline() -> Error {
    Error::new(
        ErrorCode::from_static("postgresql.timeout"),
        ErrorCategory::Timeout,
        "PostgreSQL operation timed out",
    )
}

/// A driver-owned parameter encoder rejected a value before Bind was sent.
#[derive(Debug)]
pub(crate) struct BindEncoding;

impl std::fmt::Display for BindEncoding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PostgreSQL parameter cannot be encoded losslessly")
    }
}

impl std::error::Error for BindEncoding {}

/// SQLSTATE is server-controlled but restricted to known values. Never attach
/// the native error: db messages, details and socket errors can contain secrets.
pub(crate) fn postgres(error: &tokio_postgres::Error) -> Error {
    use std::error::Error as _;
    if error
        .source()
        .is_some_and(<dyn std::error::Error>::is::<BindEncoding>)
    {
        return invalid_value();
    }
    let (code, category, message) = match error.code().map(tokio_postgres::error::SqlState::code) {
        Some("57014") => return cancelled(),
        Some("28P01" | "28000") => (
            "postgresql.authentication",
            ErrorCategory::Unauthenticated,
            "PostgreSQL rejected authentication",
        ),
        Some("42501") => (
            "postgresql.permission_denied",
            ErrorCategory::PermissionDenied,
            "PostgreSQL denied permission",
        ),
        Some("3D000") => (
            "postgresql.database_not_found",
            ErrorCategory::NotFound,
            "PostgreSQL database does not exist",
        ),
        Some("25P02") => (
            "postgresql.transaction_aborted",
            ErrorCategory::FailedPrecondition,
            "PostgreSQL transaction is aborted and must be rolled back",
        ),
        Some("25006") => (
            "postgresql.read_only",
            ErrorCategory::FailedPrecondition,
            "PostgreSQL rejected a write in a read-only transaction",
        ),
        Some("23505") => (
            "table_data.unique_violation",
            ErrorCategory::AlreadyExists,
            "PostgreSQL unique constraint violation",
        ),
        Some("23502") => (
            "table_data.not_null_violation",
            ErrorCategory::FailedPrecondition,
            "PostgreSQL not-null constraint violation",
        ),
        Some("23503" | "23514") => (
            "postgresql.constraint",
            ErrorCategory::FailedPrecondition,
            "PostgreSQL constraint violation",
        ),
        Some("55P03") => (
            "postgresql.lock_unavailable",
            ErrorCategory::FailedPrecondition,
            "PostgreSQL could not acquire the requested lock",
        ),
        Some("40001" | "40P01") => (
            "postgresql.transaction_conflict",
            ErrorCategory::FailedPrecondition,
            "PostgreSQL rolled back a conflicting operation",
        ),
        Some("42601") => (
            "postgresql.syntax",
            ErrorCategory::InvalidArgument,
            "PostgreSQL rejected the SQL syntax",
        ),
        Some("42P01" | "42703" | "3F000") => (
            "postgresql.object_not_found",
            ErrorCategory::NotFound,
            "PostgreSQL object does not exist",
        ),
        Some("0A000") => return unsupported("PostgreSQL does not support this operation"),
        Some(state) if state.starts_with("22") => (
            "postgresql.invalid_value",
            ErrorCategory::InvalidArgument,
            "PostgreSQL rejected a value",
        ),
        Some(state) if state.starts_with("08") || matches!(state, "57P01" | "57P02" | "57P03") => (
            "postgresql.connection",
            ErrorCategory::Unavailable,
            "PostgreSQL connection is unavailable",
        ),
        Some(_) => (
            "postgresql.statement_failed",
            ErrorCategory::FailedPrecondition,
            "PostgreSQL rejected the statement",
        ),
        None if error.is_closed() => return disconnected(),
        None => (
            "postgresql.protocol",
            ErrorCategory::Unavailable,
            "PostgreSQL connection or protocol operation failed",
        ),
    };
    Error::new(ErrorCode::from_static(code), category, message)
}

pub(crate) fn invalid_value() -> Error {
    Error::invalid_argument(
        ErrorCode::from_static("postgresql.invalid_value"),
        "Value cannot be represented losslessly by the PostgreSQL driver",
    )
}

pub(crate) const RESULT_UNREADABLE: ErrorCode =
    ErrorCode::from_static("postgresql.result_unreadable");

pub(crate) fn result_unreadable(affected: Option<u64>) -> Error {
    let message = affected.map_or_else(
        || "PostgreSQL completed the statement, but the result could not be delivered".to_owned(),
        |affected| format!("PostgreSQL completed the statement with {affected} affected or returned rows, but the result could not be delivered"),
    );
    Error::failed_precondition(RESULT_UNREADABLE, message)
}

pub(crate) fn outcome_unknown(frame_limit: bool) -> Error {
    Error::failed_precondition(
        ErrorCode::from_static("postgresql.outcome_unknown"),
        if frame_limit {
            "PostgreSQL response exceeds the native frame limit. The statement outcome is unknown"
        } else {
            "PostgreSQL statement outcome could not be confirmed"
        },
    )
}

pub(crate) fn commit_error(error: Error) -> Error {
    if matches!(
        error.category(),
        ErrorCategory::Unavailable | ErrorCategory::Timeout
    ) || error.code() == ErrorCode::SESSION_NOT_FOUND
    {
        outcome_unknown(false)
    } else {
        error
    }
}
