//! Sqarvo 驱动 SPI（Service Provider Interface）。
//!
//! 该 crate 是「通用业务层」与「具体数据库实现」之间的唯一契约：
//!
//! - 不含任何具体数据库协议、SQL 方言或连接池实现；
//! - 不把第三方驱动的类型泄露到公共接口；
//! - 用显式的能力描述符表达「不支持」，绝不静默模拟成功；
//! - 结果集以「语句摘要 + 分批行」表达，游标由驱动持有（ADR 0005）。
//!
//! 具体驱动 crate（例如将来的 `sqarvo-driver-postgres`）实现
//! [`Driver`] 与 [`DriverSession`]，由 `sqarvo-drivers` 中的注册表统一装载。

#![warn(missing_docs)]

pub mod capabilities;
pub mod credential;
pub mod ddl;
pub mod driver;
pub mod metadata;
pub mod schema;
pub mod table_action;
pub mod table_data;
pub mod value;
pub mod view_preview;

/// 多语句脚本全部结果集的缓冲行数合计预算（ADR 0006 修订，#187）。
///
/// 多语句路径急执行并把每个结果集整体缓冲在内存里；合计行数超过该预算时，
/// 驱动必须以 `resource_exhausted`（`query.script_too_large`）失败，
/// 提示用户拆分脚本或给查询加 `LIMIT`。单语句流式路径不受此预算约束。
pub const MULTI_STATEMENT_ROW_BUDGET: u64 = 100_000;

pub use capabilities::Capabilities;
pub use credential::Secret;
pub use driver::{
    CatalogKind, ConnectionParams, ConnectionTestReport, DatabaseFlavor, Driver, DriverDescriptor,
    DriverId, DriverSession, ExecuteRequest, ExecutionStart, InsertTarget, IsolationLevel,
    MAX_SQL_PREVIEW_CHARS, ParameterizedExecuteRequest, ResultBatch, SessionContext,
    StatementSummary, TlsMode, TransactionOptions, Warning, WriteDialect, sql_preview,
};
pub use metadata::{
    DEFAULT_PAGE_SIZE, Ddl, DdlSource, MAX_PAGE_SIZE, MetadataProvider, NameMatch, ObjectFilter,
    ObjectKind, ObjectListCapabilities, ObjectListMetadata, ObjectListPage, ObjectNode, ObjectRef,
    Page, PageRequest, QualifiedName, filter_invalid, metadata_permission_denied,
    object_kind_unsupported, object_not_found, unsupported_metadata_filtering,
};
pub use table_data::{
    BrowseOptions, ChangeOutcome, ColumnChange, DEFAULT_COUNT_TIMEOUT,
    DEFAULT_RISK_CONFIRMATION_ROWS, Filter, FilterCondition, FilterOperator, InsertOutcome,
    InsertReport, InsertRow, InsertRowResult, InsertRowsRequest, MAX_COUNT_TIMEOUT,
    MAX_ROW_CHANGES_PER_BATCH, MAX_ROWS_PER_INSERT_BATCH, PrimaryKey, PrimaryKeyColumn,
    QueryEditTarget, QueryWriteGuard, ReadOnlyReason, RowChange, RowChangeCancel, RowChangeReport,
    RowChangeRequest, RowChangeResult, RowKey, RowOrder, SortDirection, SortKey, TableDataProvider,
    TablePage, TotalKind, classify_rows_affected, column_not_insertable, insert_permission_denied,
    invalid_change, no_primary_key, not_null_violation, not_null_without_default,
    read_only_connection, read_only_object, read_only_transaction, unique_violation,
    unsupported_row_change_cancellation, unsupported_row_insertion,
};
pub use value::{
    Cell, ColumnDefault, ColumnMeta, ColumnType, DEFAULT_MAX_CELL_BYTES, Decimal, Row, Value,
    truncate_text,
};
