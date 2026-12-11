//! SQLite 错误分类。

use rusqlite::ErrorCode as SqliteCode;
use sqarvo_common::{Error, ErrorCategory, ErrorCode};

/// 数据库以只读方式打开，写操作被拒绝。
pub const SQLITE_READ_ONLY: ErrorCode = ErrorCode::from_static("sqlite.read_only");
/// 数据库忙或被锁定。
pub const SQLITE_BUSY: ErrorCode = ErrorCode::from_static("sqlite.busy");
/// 打开数据库失败（路径错误、不是数据库文件等）。
pub const SQLITE_OPEN_FAILED: ErrorCode = ErrorCode::from_static("sqlite.open_failed");
/// The selected file no longer refers to the same database.
pub const SQLITE_FILE_CHANGED: ErrorCode = ErrorCode::from_static("sqlite.file_changed");
/// The VFS could not prove which file it opened.
pub const SQLITE_IDENTITY_UNAVAILABLE: ErrorCode =
    ErrorCode::from_static("sqlite.identity_unavailable");
/// The database header or schema is malformed.
pub const SQLITE_INVALID_FILE: ErrorCode = ErrorCode::from_static("sqlite.invalid_file");
/// 会话已关闭。
pub const SESSION_CLOSED: ErrorCode = ErrorCode::from_static("sqlite.session_closed");
/// 游标与当前查询状态不匹配。
pub const SQLITE_CURSOR_INVALID: ErrorCode = ErrorCode::from_static("sqlite.cursor_invalid");
/// 多语句脚本的语句序号越界（#187）。
pub const SQLITE_STATEMENT_INDEX_INVALID: ErrorCode =
    ErrorCode::from_static("sqlite.statement_index_invalid");
/// 当前会话已有在途查询。
pub const SQLITE_QUERY_ACTIVE: ErrorCode = ErrorCode::from_static("sqlite.query_active");
/// 元数据请求的目标表/视图不存在。
pub const OBJECT_NOT_FOUND: ErrorCode = ErrorCode::from_static("sqlite.object_not_found");

/// 把 SQLite 错误映射为可分类错误。
///
/// 用户可见文案不拼接底层 message：其中可能包含本地路径或 SQL 片段。
/// 原始错误通过 `source` 保留，仅供日志诊断。
pub(crate) fn map_sqlite_error(error: rusqlite::Error, context: &'static str) -> Error {
    let (code, category, message) = match &error {
        rusqlite::Error::SqliteFailure(failure, _) => classify(failure.code, context),
        _ => (ErrorCode::IO, ErrorCategory::Internal, context),
    };
    Error::new(code, category, message).with_source(error)
}

fn classify(code: SqliteCode, context: &'static str) -> (ErrorCode, ErrorCategory, &'static str) {
    match code {
        SqliteCode::CannotOpen | SqliteCode::NotADatabase => (
            SQLITE_OPEN_FAILED,
            ErrorCategory::InvalidArgument,
            "Failed to open the SQLite database. The path may be invalid or the file may not be a database",
        ),
        SqliteCode::PermissionDenied => (
            ErrorCode::IO,
            ErrorCategory::PermissionDenied,
            "Permission denied for the database file",
        ),
        SqliteCode::ReadOnly => (
            SQLITE_READ_ONLY,
            ErrorCategory::FailedPrecondition,
            "Database opened on read-only, unable to execute writing",
        ),
        SqliteCode::DatabaseBusy | SqliteCode::DatabaseLocked => (
            SQLITE_BUSY,
            ErrorCategory::Unavailable,
            "Database busy or locked by other connections",
        ),
        SqliteCode::OperationInterrupted => (
            ErrorCode::QUERY_CANCELLED,
            ErrorCategory::Cancelled,
            "Query canceled",
        ),
        SqliteCode::SystemIoFailure => (
            ErrorCode::IO,
            ErrorCategory::Unavailable,
            "Failed to read or write database files",
        ),
        SqliteCode::DiskFull => (
            ErrorCode::IO,
            ErrorCategory::ResourceExhausted,
            "Disk space is insufficient",
        ),
        _ => (ErrorCode::IO, ErrorCategory::Internal, context),
    }
}

/// 打开数据库失败的专用映射。
pub(crate) fn map_open_error(error: rusqlite::Error) -> Error {
    map_sqlite_error(error, "Failed to open SQLite database")
}
