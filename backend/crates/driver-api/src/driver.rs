//! 驱动与驱动会话契约。

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use sqarvo_common::{Error, ErrorCategory, ErrorCode, QueryId, Result, SessionId, TransactionId};

use crate::capabilities::Capabilities;
use crate::credential::Secret;
use crate::metadata::{MetadataProvider, ObjectRef};
use crate::table_data::{BrowseOptions, TableDataProvider};
use crate::value::{ColumnMeta, Row, Value};

/// 驱动标识。仅允许小写 ASCII 字母、数字、`.`、`_`、`-`。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DriverId(String);

impl DriverId {
    /// 校验并构造驱动标识。
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let raw = raw.into();
        let valid = !raw.is_empty()
            && raw.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
            });
        if valid {
            Ok(Self(raw))
        } else {
            Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Driver identifiers may contain only lowercase letters, digits, periods, underscores, and hyphens",
            ))
        }
    }

    /// 文本形式。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for DriverId {
    type Error = Error;

    fn try_from(id: String) -> Result<Self> {
        Self::new(id)
    }
}

impl From<DriverId> for String {
    fn from(id: DriverId) -> Self {
        id.0
    }
}

impl fmt::Display for DriverId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for DriverId {
    type Err = Error;

    fn from_str(raw: &str) -> Result<Self> {
        Self::new(raw)
    }
}

/// TLS 模式。`Preferred` 允许回退到明文，必须由前端明确展示风险。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TlsMode {
    /// 未指定，由驱动选择安全默认值。
    #[default]
    Unspecified,
    /// 显式禁用 TLS（仅限本地开发）。
    Disabled,
    /// 优先 TLS，失败时回退。
    Preferred,
    /// 必须 TLS，不校验证书主体。
    Required,
    /// 校验证书链。
    VerifyCa,
    /// 校验证书链与主机名。
    VerifyFull,
}

/// 事务隔离级别。具体数据库支持范围由驱动能力声明决定。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IsolationLevel {
    /// 未指定，由数据库默认值决定。
    #[default]
    Unspecified,
    /// 读未提交。
    ReadUncommitted,
    /// 读已提交。
    ReadCommitted,
    /// 可重复读。
    RepeatableRead,
    /// 可串行化。
    Serializable,
    /// 快照隔离（PostgreSQL / SQL Server 语义不同，由驱动解释）。
    Snapshot,
}

/// 事务选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionOptions {
    /// 隔离级别。
    pub isolation: IsolationLevel,
    /// 是否只读。
    pub read_only: bool,
}

/// 数据库版本支持范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseFlavor {
    /// 数据库名称，例如 `postgresql`。
    pub name: String,
    /// 最低支持版本。
    pub min_version: Option<String>,
    /// 最高已验证版本。
    pub max_version: Option<String>,
}

/// 驱动描述符，随 `SystemService.ListDrivers` 暴露给前端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverDescriptor {
    /// 驱动标识。
    pub id: DriverId,
    /// 用户可见名称。
    pub display_name: String,
    /// 驱动版本。
    pub version: String,
    /// 支持的数据库及版本范围。
    pub supported_databases: Vec<DatabaseFlavor>,
    /// 能力集合。
    pub capabilities: Capabilities,
}

/// 连接参数。
///
/// 安全约束：不包含密码字段。密码只能通过 `credential_ref` 引用，
/// 由本地凭据存储解析，禁止出现在配置、日志或错误信息中。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionParams {
    /// 目标驱动。
    pub driver_id: DriverId,
    /// 主机名或本地 socket 路径（由驱动解释）。
    pub host: String,
    /// 端口。使用本地 socket 时可为 0。
    pub port: u16,
    /// 数据库名。
    pub database: Option<String>,
    /// 用户名。
    pub username: Option<String>,
    /// 凭据引用，不是凭据本身。
    pub credential_ref: Option<String>,
    /// TLS 模式。
    pub tls: TlsMode,
    /// TLS 校验使用的主机名。
    pub tls_server_name: Option<String>,
    /// 驱动特有的非敏感参数。
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

impl fmt::Debug for ConnectionParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionParams")
            .field("driver_id", &self.driver_id)
            .field("tls", &self.tls)
            .finish_non_exhaustive()
    }
}

impl ConnectionParams {
    /// 基本参数校验。驱动仍需做数据库层面的校验。
    pub fn validate(&self) -> Result<()> {
        if self.host.trim().is_empty() {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Host cannot be empty",
            ));
        }
        if self
            .credential_ref
            .as_deref()
            .is_some_and(|reference| reference.trim().is_empty())
        {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "The credential reference must not be empty",
            ));
        }
        Ok(())
    }
}

/// 非致命告警。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// 稳定告警码。
    pub code: String,
    /// 可展示文案。
    pub message: String,
}

/// 连接测试结果。
#[derive(Debug, Clone)]
pub struct ConnectionTestReport {
    /// 是否可达。
    pub reachable: bool,
    /// 建立连接耗时。
    pub latency: Duration,
    /// 服务端版本；无法获取时为 `None`，不得伪造。
    pub server_version: Option<String>,
    /// 告警。
    pub warnings: Vec<Warning>,
}

/// 「库」这一层在驱动里叫什么（ADR 0030）。
///
/// 客户端据此决定文案（「数据库」还是「Schema」），不按驱动名硬编码：
/// MariaDB / SQLite 是 [`CatalogKind::Database`]，将来的 PostgreSQL 是
/// [`CatalogKind::Schema`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogKind {
    /// 「库」这一层是 database（MySQL 协议族、SQLite 的 `main` / `temp` / `ATTACH`）。
    Database,
    /// 「库」这一层是 schema（PostgreSQL 等）。
    Schema,
}

/// 会话的库上下文（ADR 0030）。
///
/// 只描述**事实**：服务端实际生效的库，以及这一层叫什么。它不是连接配置的回显——
/// 配置里的 `database` 与「服务端生效值」可能不同（账号自带默认库、服务端 `init_connect`、
/// SQLite 的 `main`），客户端必须显示这里的值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContext {
    /// 服务端实际生效的库；`None` 表示这条会话没有默认库（不编造）。
    pub default_catalog: Option<String>,
    /// 「库」这一层叫什么。
    pub catalog_kind: CatalogKind,
    /// Native SQL mode for source analysis, when observed on this physical session.
    /// An empty string represents a confirmed empty mode.
    pub sql_mode: Option<String>,
    /// Whether the physical session has an open transaction, when observed.
    pub transaction_open: Option<bool>,
}

/// 单次执行请求。
#[derive(Clone)]
pub struct ExecuteRequest {
    /// 查询 ID，由上层分配，便于取消与审计。
    pub query_id: QueryId,
    /// SQL 文本。
    pub sql: String,
    /// 首批最大行数；`None` 表示驱动默认值。
    pub max_rows: Option<u32>,
    /// 执行超时；`None` 表示由上层默认策略决定。
    pub timeout: Option<Duration>,
}

impl fmt::Debug for ExecuteRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecuteRequest")
            .field("query_id", &self.query_id)
            .field("max_rows", &self.max_rows)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// 参数化执行请求（ADR 0017）。
///
/// 与 [`ExecuteRequest`] 的区别只有一个，但足够关键：语句里的值位置用驱动的占位符
/// 表示，值放在 `params` 里由驱动绑定。通用业务层（表数据行编辑就是第一个调用方）
/// 因此永远不需要把用户数据拼进 SQL 文本，也就没有转义与注入面。
///
/// 约束：
///
/// - `params` 与 `sql` 中占位符按顺序一一对应，个数不符由驱动返回
///   `invalid_argument`，不得猜测补齐；
/// - `Value::Unsupported` 不得出现在 `params` 中：驱动无法绑定它，服务端必须在
///   调用驱动前拒绝，而不是发送后才失败。
#[derive(Clone)]
pub struct ParameterizedExecuteRequest {
    /// 查询 ID，由上层分配，便于取消与审计。
    pub query_id: QueryId,
    /// 含占位符的 SQL。占位符语法由驱动方言决定。
    pub sql: String,
    /// 绑定参数，顺序与占位符一致。
    pub params: Vec<Value>,
    /// 首批最大行数；`None` 表示驱动默认值。
    pub max_rows: Option<u32>,
    /// 执行超时；`None` 表示由上层默认策略决定。
    pub timeout: Option<Duration>,
}

impl fmt::Debug for ParameterizedExecuteRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParameterizedExecuteRequest")
            .field("query_id", &self.query_id)
            .field("parameter_count", &self.params.len())
            .field("max_rows", &self.max_rows)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// Identity and cancellation state shared with a queued driver command.
#[derive(Debug, Clone)]
pub struct QueryCancellation {
    id: QueryId,
    cancelled: Arc<AtomicBool>,
}

impl QueryCancellation {
    /// Track work under an already registered query ID.
    #[must_use]
    pub fn new(id: QueryId) -> Self {
        Self {
            id,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Query identity used by the driver cancellation channel.
    #[must_use]
    pub const fn id(&self) -> QueryId {
        self.id
    }

    /// Prevent a queued driver command from starting.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Whether this operation has been cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// The reply to a command already accepted by the physical session's worker.
/// Dropping the reply does not cancel the command.
pub type CommandReply<T> = Pin<Box<dyn Future<Output = Result<T>> + Send>>;

/// SQL 预览的最大字符数。
pub const MAX_SQL_PREVIEW_CHARS: usize = 200;

/// 生成用于展示的 SQL 预览。超出上限时截断并追加省略号。
#[must_use]
pub fn sql_preview(sql: &str) -> String {
    let trimmed = sql.trim();
    let mut chars = trimmed.chars();
    let preview: String = chars.by_ref().take(MAX_SQL_PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

/// 单条语句的执行摘要。
#[derive(Debug, Clone)]
pub struct StatementSummary {
    /// 语句序号，从 0 开始。
    pub index: u32,
    /// SQL 预览（可能被截断，仅用于展示）。
    pub sql_preview: String,
    /// 列元数据；无结果集时为空。
    pub columns: Vec<ColumnMeta>,
    /// 影响行数；未知时为 `None`。
    pub rows_affected: Option<u64>,
    /// 是否有结果集。
    pub has_result_set: bool,
    /// 该语句**在数据库连接上执行**所耗时间；`None` = 驱动未测量。
    ///
    /// 与 `sqarvo.services.v1.StatementSummary.elapsed_millis` 一一对应：
    /// 服务端映射为毫秒，`None → 0`（协议里 0 表示「未测量」，不是 0 秒真值）。
    ///
    /// 计量边界（两个内置驱动一致）：
    ///
    /// - 起点：语句真正下发到连接之前（MariaDB 为等待该语句结果头之前；
    ///   SQLite 为 `sqlite3_step` 之前）。语句切分、准备与参数绑定都不计入；
    /// - 终点：该语句终态——有结果集时为**首批可读**，写语句为 update count 已知；
    ///   后续取批属于结果集消费，不计入；
    /// - **不含**：同一脚本里其它语句的执行与等待（读完/排空前一条后才起本条时钟）、
    ///   IPC、序列化、前端渲染；
    /// - **含**：数据库端的排队与锁等待——用户确实在等这条语句，隐藏它会低估耗时。
    pub elapsed: Option<Duration>,
}

/// 一次执行的起始结果：所有语句摘要 + 首个结果集的首批数据。
#[derive(Debug, Clone)]
pub struct ExecutionStart {
    /// 语句摘要，按执行顺序。
    pub statements: Vec<StatementSummary>,
    /// 首个结果集的首批数据；全部语句都没有结果集时为 `None`。
    pub first_batch: Option<ResultBatch>,
    /// Optional driver proof for editing a direct projection on this physical session.
    pub edit_target: Option<crate::QueryEditTarget>,
}

impl ExecutionStart {
    /// Acknowledges a completed SQL file whose result rows were discarded.
    #[must_use]
    pub fn script_complete() -> Self {
        Self {
            statements: Vec::new(),
            first_batch: None,
            edit_target: None,
        }
    }

    /// 构造单语句结果。
    #[must_use]
    pub fn single(statement: StatementSummary, first_batch: Option<ResultBatch>) -> Self {
        Self {
            statements: vec![statement],
            first_batch,
            edit_target: None,
        }
    }

    /// 按序号查找语句摘要。
    #[must_use]
    pub fn statement(&self, index: u32) -> Option<&StatementSummary> {
        self.statements
            .iter()
            .find(|statement| statement.index == index)
    }
}

/// 一批结果数据。
#[derive(Debug, Clone)]
pub struct ResultBatch {
    /// 该批数据所属的语句序号。
    pub statement_index: u32,
    /// 行数据。
    pub rows: Vec<Row>,
    /// 下一批游标；`has_more == false` 时应为 `None`。
    pub next_cursor: Option<String>,
    /// 是否还有更多数据。
    pub has_more: bool,
}

/// Database-native read-only query plan format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplainFormat {
    /// MariaDB's regular EXPLAIN.
    Standard,
    /// SQLite's EXPLAIN QUERY PLAN.
    SqliteQueryPlan,
}

/// 一个数据库会话。
///
/// 约定：
///
/// - 同一会话上的 `execute` / `fetch` 由上层串行化，驱动可以假设非并发调用；
/// - `cancel` 必须幂等，且**不**经过执行锁，可在执行进行中从其它任务调用；
/// - 会话被丢弃前必须调用 [`DriverSession::close`]，以释放服务端资源；
/// - 不支持的能力使用默认实现返回 `capability.unsupported`，驱动必须按能力描述符如实声明。
#[async_trait]
pub trait DriverSession: Send + Sync {
    /// Describe supported local field drafts for the physical driver's dialect.
    fn schema_field_capabilities(&self) -> Option<crate::schema::FieldCapabilities> {
        None
    }

    /// Dispatch a bounded, driver-verified read on this physical connection.
    async fn preview_view_data(
        &self,
        _request: crate::view_preview::Request,
    ) -> Result<crate::view_preview::Output> {
        Err(crate::schema::unsupported())
    }

    /// Read one bounded structure on the current physical session.
    async fn schema_snapshot(
        &self,
        _target: crate::schema::SchemaTarget,
    ) -> Result<crate::schema::Snapshot> {
        Err(crate::schema::unsupported())
    }

    /// Inspect the typed change and declare the guarantees of this physical session.
    /// Inspection must not execute DDL or affect caller transactions.
    async fn schema_inspect(
        &self,
        _change: crate::ddl::Change,
    ) -> Result<crate::schema::ChangeInspection> {
        Err(crate::schema::unsupported())
    }

    /// Compile exact SQL from the bounded structure and change evidence. Drivers
    /// can override the shared managed-DDL compiler for their native grammar.
    fn schema_compile(
        &self,
        change: &crate::ddl::Change,
        observed: &crate::schema::Snapshot,
        inspection: &crate::schema::ChangeInspection,
    ) -> Result<crate::ddl::compiler::Compiled> {
        use crate::ddl::{Action, compiler, view};

        if !change.matches_target(&observed.target) {
            return Err(crate::schema::stale());
        }
        let syntax = self.ddl_syntax().ok_or_else(crate::schema::unsupported)?;
        if compiler::check_inspection(change, &inspection.metadata, &syntax)?
            != compiler::Effect::Apply
        {
            return Err(crate::schema::stale());
        }
        if matches!(change.action(), Action::AlterView { .. }) {
            view::compile_snapshot_alter(change, &syntax, observed)
        } else {
            compiler::compile(change, &syntax)
        }
    }

    /// Execute immutable steps under their declared transaction and concurrency policy.
    /// Revalidate the policy, session, permissions, identity and SQL before dispatch.
    /// Optimistic protection allows external mutations after the last successful check.
    ///
    /// A returned error proves that no step was dispatched. After dispatch an
    /// uncertain effect must be returned as an unconfirmed receipt.
    async fn schema_apply(
        &self,
        _steps: Vec<crate::schema::Step>,
        _marker: crate::schema::RecoveryMarker,
    ) -> Result<crate::schema::Execution> {
        Err(crate::schema::unsupported())
    }

    /// Enqueue the same guarded operation while the caller still holds its policy lock.
    fn dispatch_schema_apply(
        &self,
        _steps: Vec<crate::schema::Step>,
        _marker: crate::schema::RecoveryMarker,
    ) -> Result<crate::schema::Dispatch> {
        Err(crate::schema::unsupported())
    }

    /// Capture opaque database and physical worker evidence before dispatch.
    async fn schema_recovery_marker(&self) -> Result<crate::schema::RecoveryMarker> {
        Err(crate::schema::unsupported())
    }

    /// Check that the original physical worker is stopped on the same database.
    async fn schema_recovery_stopped(
        &self,
        _marker: crate::schema::RecoveryMarker,
    ) -> Result<bool> {
        Err(crate::schema::unsupported())
    }

    /// Hand a checked single DDL statement to an isolated session's worker.
    fn dispatch_ddl(&self, _request: ExecuteRequest) -> Result<crate::ddl::Dispatch> {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Dispatching schema changes is not supported",
        ))
    }

    /// Hand a transactional DDL commit to an isolated session's worker.
    fn dispatch_ddl_commit(&self, _transaction_id: TransactionId) -> Result<crate::ddl::Dispatch> {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Committing a transactional schema change is not supported",
        ))
    }

    /// Inspect the target and dependencies on the dedicated DDL connection.
    async fn inspect_ddl(&self, _change: crate::ddl::Change) -> Result<crate::ddl::Inspection> {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "The driver does not support schema change preflight checks",
        ))
    }

    /// Structured DDL grammar, when implemented by this driver.
    fn ddl_syntax(&self) -> Option<crate::ddl::Syntax> {
        None
    }

    /// 会话 ID。
    fn session_id(&self) -> SessionId;

    /// Native database identity for whole-table write exclusion. The identity
    /// is internal and must match between connections to the same native store.
    fn table_action_domain(&self) -> Option<String> {
        None
    }

    /// Resolve the actual domain of a table operation. Drivers with native
    /// aliases must resolve them on the same physical session as the operation.
    async fn table_target_domain(&self, _object: &crate::ObjectRef) -> Result<Option<String>> {
        Ok(self.table_action_domain())
    }

    /// Compact driver-private identity from a proven editable query result.
    /// It supports table-action isolation comparisons after session release.
    fn table_action_query_identity(&self, _target: &crate::QueryEditTarget) -> Option<u64> {
        None
    }

    /// 执行 SQL 并返回语句摘要与首批结果。
    async fn execute(&self, request: ExecuteRequest) -> Result<ExecutionStart>;

    /// Execute a statement while retaining ownership of the driver reply.
    ///
    /// Actor-backed drivers check cancellation after registering the query ID
    /// and before doing native work. In-flight interruption still uses `cancel`.
    /// Report `SESSION_NOT_FOUND` if an actor exits without acknowledging the command.
    async fn execute_cancellable(
        &self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<ExecutionStart> {
        if cancel.is_cancelled() {
            return Err(Error::new(
                ErrorCode::QUERY_CANCELLED,
                ErrorCategory::Cancelled,
                "Query canceled",
            ));
        }
        self.execute(request).await
    }

    /// Enqueue a SQL file without waiting for the native worker. A successful
    /// return transfers ownership to the worker. Await the receipt separately
    /// to settle the script using native session semantics, without retaining rows.
    fn dispatch_script(
        &self,
        _request: ExecuteRequest,
        _cancel: QueryCancellation,
    ) -> Result<CommandReply<ExecutionStart>> {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "This driver does not support SQL file execution",
        ))
    }

    /// Execute the server-generated plan statement using the driver's plan safeguards.
    async fn execute_explain(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        self.execute(request).await
    }

    /// 拉取指定语句的下一批结果。
    async fn fetch(
        &self,
        query_id: &QueryId,
        statement_index: u32,
        cursor: Option<&str>,
        max_rows: u32,
    ) -> Result<ResultBatch>;

    /// 取消查询。幂等。
    async fn cancel(&self, query_id: &QueryId) -> Result<()>;

    /// 关闭会话并释放资源。
    async fn close(&self) -> Result<()>;

    /// Abort an isolated session without waiting for a command response.
    /// Returns false when the driver cannot abort its worker.
    async fn abort_isolated(&self) -> bool {
        false
    }

    /// 释放指定查询的游标与资源。无状态驱动可直接返回 `Ok(())`。
    async fn close_query(&self, _query_id: &QueryId) -> Result<()> {
        Ok(())
    }

    /// Native read-only plan format, when supported.
    fn explain_format(&self) -> Option<ExplainFormat> {
        None
    }

    /// 元数据能力；不支持的驱动返回 `None`。
    fn metadata(&self) -> Option<&dyn MetadataProvider> {
        None
    }

    /// 会话的库上下文（ADR 0030）。默认实现表示该驱动不提供。
    ///
    /// 必须与 [`Capabilities::session_context`] 一致：能力位为 `true` 的驱动要实现它，
    /// 不得「先声明再试」。
    async fn session_context(&self) -> Result<SessionContext> {
        Err(unsupported_session_context())
    }

    /// 把这条会话切到指定库（ADR 0030）。默认实现表示该驱动不支持切库。
    ///
    /// 语义要求（三个内置驱动都必须遵守）：
    ///
    /// - **切成功就是切成功**：返回 `Ok` 之后，同一会话上后续语句必须落在该库；
    /// - **失败不回落**：库不存在 / 无权限时返回分类错误，调用方不得继续发送语句；
    /// - **事务打开时拒绝**：不静默忽略，也不隐式提交用户事务；
    /// - 幂等：目标库与会话当前库相同时直接成功（可以跳过实际切换）。
    /// - 会话 worker 退出且切库应答丢失时返回 `SESSION_NOT_FOUND`。
    ///
    /// 必须与 [`Capabilities::session_catalog_switch`] 一致。
    async fn use_catalog(&self, _catalog: &str) -> Result<()> {
        Err(unsupported_catalog_switch())
    }

    /// 表数据浏览与行编辑能力；不支持的驱动返回 `None`（ADR 0017）。
    ///
    /// 返回 `Some` 但 [`TableDataProvider::supports_row_edits`] 为 `false` 时，
    /// 浏览可用、编辑被拒绝，UI 必须展示只读。
    fn table_data(&self) -> Option<&dyn TableDataProvider> {
        None
    }

    /// 是否支持参数化执行（占位符 + 绑定参数）。
    ///
    /// 默认 `false`。声明为 `true` 却返回 `capability.unsupported` 属于契约违背：
    /// 能力声明是给通用层做决策用的，不允许「先声明再试」。
    ///
    /// 必须与 [`Capabilities::parameterized_statements`] 一致：`SystemService.ListDrivers`
    /// 展示的是能力位，通用层据此判断，不会逐个会话试探。
    fn supports_parameterized_statements(&self) -> bool {
        false
    }

    /// 是否支持一次执行多条 SQL 语句（能力位 `multiple_statements`，ADR 0006 修订，#187）。
    ///
    /// 默认 `false`：驱动必须把多语句 SQL 以 `Unsupported` 拒绝。
    /// 返回 `true` 的驱动须实现「顺序执行、遇错即停、不隐式回滚」语义，
    /// 失败时经 [`sqarvo_common::StatementFailure`] 携带失败序号。
    fn supports_multiple_statements(&self) -> bool {
        false
    }

    /// SQL grammar for structured writes, if supported.
    fn write_dialect(&self) -> Option<WriteDialect> {
        None
    }

    /// Check a native standalone insert target. Return false to use existing
    /// driver-specific bounded-write checks. Execution runs within a write transaction.
    async fn check_native_insert(&self, _target: InsertTarget) -> Result<bool> {
        Ok(false)
    }

    /// Quote a single identifier segment for driver-owned parameterized statements.
    /// Unsupported drivers return `None`.
    fn quote_identifier(&self, _name: &str) -> Option<String> {
        None
    }

    /// 以参数化方式执行 SQL 并返回语句摘要与首批结果。默认实现表示不支持。
    async fn execute_parameterized(
        &self,
        _request: ParameterizedExecuteRequest,
    ) -> Result<ExecutionStart> {
        Err(unsupported_parameterized_statements())
    }

    /// Enqueue one parameterized statement immediately on an isolated session.
    /// Success means the command has been handed to the worker. An error means
    /// nothing was enqueued, including when the queue has no space.
    fn dispatch_parameterized(
        &self,
        _request: ParameterizedExecuteRequest,
    ) -> Result<CommandReply<ExecutionStart>> {
        Err(unsupported_parameterized_statements())
    }

    /// 开始显式事务。默认实现表示不支持。
    async fn begin_transaction(&self, _options: TransactionOptions) -> Result<TransactionId> {
        Err(unsupported_transactions())
    }

    /// Start an exclusive read-only snapshot and pin one ordinary table.
    /// Success also proves that ordering by its primary key is total.
    /// The caller must hold the session execution lease until rollback.
    async fn begin_table_snapshot(
        &self,
        _object: &ObjectRef,
        _options: &BrowseOptions,
    ) -> Result<TransactionId> {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "This driver cannot prove a complete table snapshot",
        ))
    }

    /// Synchronously refuse further commands and signal native teardown. Called
    /// with the execution lease held when snapshot cleanup cannot be confirmed.
    /// Drivers implementing snapshot reads must implement this operation too.
    fn retire_table_snapshot(&self) {
        self.retire_unsettled_operation();
    }

    /// Refuse further commands and signal physical teardown before releasing
    /// the session execution lease when an ordinary query cannot be settled.
    fn retire_unsettled_operation(&self) {}

    /// Whether the driver has permanently stopped admitting work on this session.
    /// Drivers publish this before acknowledging the operation that caused retirement.
    fn is_retiring(&self) -> bool {
        false
    }

    /// Wait for the native owner of a retired query session to exit.
    /// Returns false if the driver provides no completion notification.
    async fn wait_unsettled_operation_retired(&self) -> bool {
        false
    }

    /// Wait for a retired snapshot's native owner to drop its connection.
    /// The caller retains the snapshot permit and execution lease until this returns.
    async fn wait_table_snapshot_retired(&self) {}

    /// 提交事务。默认实现表示不支持。
    async fn commit_transaction(&self, _transaction_id: &TransactionId) -> Result<()> {
        Err(unsupported_transactions())
    }

    /// Enqueue an isolated transaction's commit immediately. The worker acknowledges
    /// it separately, and an enqueue error means no commit was issued.
    fn dispatch_commit(&self, _transaction_id: TransactionId) -> Result<CommandReply<()>> {
        Err(unsupported_transactions())
    }

    /// 回滚事务。默认实现表示不支持。
    async fn rollback_transaction(&self, _transaction_id: &TransactionId) -> Result<()> {
        Err(unsupported_transactions())
    }

    /// Roll back an isolated transaction with conservative acknowledgment semantics.
    async fn rollback_isolated_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.rollback_transaction(transaction_id).await
    }
}

fn unsupported_transactions() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "The driver does not implement explicit transactions",
    )
}

fn unsupported_parameterized_statements() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "The driver does not implement parameterized execution",
    )
}

fn unsupported_session_context() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "The driver does not provide a database context",
    )
}

fn unsupported_catalog_switch() -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        "The driver does not support switching databases",
    )
}

/// SQL grammar used by structured row mutations.
#[derive(Clone, Copy)]
pub enum WriteDialect {
    /// SQLite grammar.
    Sqlite,
    /// MariaDB grammar.
    MariaDb,
    /// MySQL grammar.
    MySql,
}

/// Target of a standalone, parameterized insert.
pub struct InsertTarget {
    /// Query registration used for cancellation during preflight.
    pub query_id: QueryId,
    /// Database named by the caller.
    pub database: String,
    /// Table named by the caller.
    pub table: String,
    /// Columns included in the insert.
    pub columns: Vec<String>,
    /// A preview only reads metadata. Execution also reserves the target.
    pub preview: bool,
}

/// 数据库驱动。
///
/// 驱动实现必须是 `Send + Sync`，可以被多个会话共享；连接池等状态放在
/// 实现内部。阻塞型驱动必须使用阻塞任务池，不得阻塞 Tokio 工作线程。
///
/// 凭据传递：密码以 [`Secret`] 的**引用**单独传入，不放在 [`ConnectionParams`] 中。
/// 上层负责把 `credential_ref` 解析为 `Secret`（ADR 0012），驱动只消费不保存；
/// 实现不得把 `secret` 写入日志、错误信息或任何持久化结构。
#[async_trait]
pub trait Driver: Send + Sync {
    /// 驱动描述符。
    fn descriptor(&self) -> &DriverDescriptor;

    /// Whether a saved profile can open a separate physical session for a
    /// named catalog by changing only its `database` parameter. The physical
    /// session must report the observed catalog through `session_context`.
    fn catalog_requires_connection(&self) -> bool {
        false
    }

    /// 测试连接可达性，不建立长期会话。
    async fn test_connection(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
    ) -> Result<ConnectionTestReport>;

    /// 建立会话。
    async fn connect(
        &self,
        params: &ConnectionParams,
        secret: Option<&Secret>,
    ) -> Result<Box<dyn DriverSession>>;

    /// Open a dedicated schema-management session with no database-creation side effect.
    async fn connect_ddl(
        &self,
        _params: &ConnectionParams,
        _secret: Option<&Secret>,
        _preview: bool,
    ) -> Result<Box<dyn DriverSession>> {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Driver does not support independent DDL sessions",
        ))
    }
}

impl fmt::Debug for dyn Driver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Driver")
            .field("descriptor", self.descriptor())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_and_execute_debug_omit_sensitive_input() {
        const MARKER: &str = "q2-private-driver-input";
        let params = ConnectionParams {
            driver_id: DriverId::new("sqlite").unwrap(),
            host: format!("/tmp/{MARKER}"),
            port: 0,
            database: Some(MARKER.to_owned()),
            username: Some(MARKER.to_owned()),
            credential_ref: Some(MARKER.to_owned()),
            tls: TlsMode::Disabled,
            tls_server_name: Some(MARKER.to_owned()),
            properties: BTreeMap::from([(MARKER.to_owned(), MARKER.to_owned())]),
        };
        let query_id = QueryId::new();
        let execute = ExecuteRequest {
            query_id,
            sql: format!("SELECT '{MARKER}'"),
            max_rows: None,
            timeout: None,
        };
        let parameterized = ParameterizedExecuteRequest {
            query_id,
            sql: "SELECT ?".to_owned(),
            params: vec![Value::Text(MARKER.to_owned())],
            max_rows: None,
            timeout: None,
        };
        let output = format!("{params:?} {execute:?} {parameterized:?}");
        assert!(!output.contains(MARKER));
        assert!(output.contains("sqlite"));
        assert!(output.contains("parameter_count: 1"));
    }

    #[test]
    fn driver_id_validates_charset() {
        assert!(DriverId::new("postgres").is_ok());
        assert!(DriverId::new("mysql-8").is_ok());
        assert!(DriverId::new("MySQL").is_err());
        assert!(DriverId::new("").is_err());
        assert!(DriverId::new("bad id").is_err());
    }

    #[test]
    fn params_reject_empty_host_and_credential_ref() {
        let mut params = ConnectionParams {
            driver_id: DriverId::new("postgres").unwrap(),
            host: "localhost".to_owned(),
            port: 5432,
            database: Some("app".to_owned()),
            username: Some("app".to_owned()),
            credential_ref: None,
            tls: TlsMode::Required,
            tls_server_name: None,
            properties: BTreeMap::new(),
        };
        assert!(params.validate().is_ok());

        params.host = "  ".to_owned();
        assert!(params.validate().is_err());

        params.host = "localhost".to_owned();
        params.credential_ref = Some(String::new());
        assert!(params.validate().is_err());
    }
}
