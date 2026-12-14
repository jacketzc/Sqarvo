//! MariaDB 连接与会话：一个会话由一个异步任务独占连接与游标。
//!
//! 结构参考 SQLite 驱动（ADR 0009）：`mysql_async` 的 `ResultSetStream` 借用
//! `QueryResult`、`QueryResult` 借用 `Conn`，无法把它放进结构体跨调用持有。
//! 因此由会话任务在 `serve_query` 的循环里持有「连接 → 结果集 → 行流」三者，
//! 外部只通过 channel 发送 `Execute` / `Fetch` / `Cancel` / `Close`。
//!
//! 取消不经过该任务：它由 `ControlPlane` 用**另一条连接**执行 `KILL QUERY`，
//! 这样即使查询正在阻塞，取消也能立即生效（ADR 0011）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::{Stream, StreamExt};
use mysql_async::prelude::*;
use mysql_async::{Conn, Opts, Row as MyRow, Value as MyValue};
use sqarvo_common::{
    Error, ErrorCategory, ErrorCode, QueryId, Result, SessionId, StatementFailure, TransactionId,
};
use sqarvo_driver_api::driver::{CommandReply, QueryCancellation};
use sqarvo_driver_api::{
    BrowseOptions, CatalogKind, DriverSession, ExecuteRequest, ExecutionStart, IsolationLevel,
    MULTI_STATEMENT_ROW_BUDGET, ObjectRef, ParameterizedExecuteRequest, ResultBatch,
    SessionContext, StatementSummary, TransactionOptions, Value, sql_preview,
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::config::MariaDbConfig;
use crate::engine::{Engine, reserved_catalog};

#[cfg(test)]
#[path = "session_kill_fault_tests.rs"]
mod kill_fault_tests;
#[cfg(test)]
#[path = "session_retirement_tests.rs"]
mod retirement_tests;
#[path = "table_snapshot.rs"]
mod table_snapshot;
use crate::error::{
    CURSOR_INVALID, DEADLOCK, IMPLICIT_COMMIT_REJECTED, QUERY_ACTIVE, SESSION_CLOSED,
    STATEMENT_INDEX_INVALID, TRANSACTION_LOST, catalog_switch_in_transaction, connect_timeout,
    is_query_interrupted, map_error, server_code,
};
use crate::native_close::NativeCloser;
use crate::schema::{self, Reply as SchemaReply, Request as SchemaRequest};
use crate::sql::{
    SplitMode, implicit_commit_statement, script_too_large, split_statements, starts_with_use,
};
use crate::value::{ColumnPlan, map_columns, map_row};

async fn receive_schema_execution(
    wait: oneshot::Receiver<Result<SchemaReply>>,
    count: usize,
) -> Result<sqarvo_driver_api::schema::Execution> {
    use sqarvo_driver_api::schema::{Execution, Outcome, StepResult, StepState};

    match wait.await {
        Ok(Ok(SchemaReply::Execution(execution))) => Ok(execution),
        Ok(Err(error)) => Err(error),
        _ => Ok(Execution {
            outcome: Outcome::Unknown,
            steps: vec![
                StepResult {
                    state: StepState::Unconfirmed,
                    error: Some(SESSION_CLOSED.as_str().into()),
                };
                count
            ],
        }),
    }
}

/// 默认每批行数。
const DEFAULT_BATCH_ROWS: u32 = 200;
/// 单批硬上限（查询引擎上限一致，驱动侧再兜底一次）。
const MAX_BATCH_ROWS: u32 = 5_000;
/// 脚本急执行时每次从行流读取的块大小（#188）：块间查取消标志，
/// 避免大结果集一次读到底、取消无法及时生效。
const SCRIPT_READ_CHUNK: usize = 4_096;

/// 会话任务命令。
enum Command {
    Execute {
        request: ExecuteRequest,
        script: bool,
        cancel: Option<QueryCancellation>,
        reply: oneshot::Sender<Result<ExecutionStart>>,
    },
    /// 参数化执行（#59）：与 `Execute` 走同一条语句/游标路径，只是值由驱动绑定。
    ExecuteParameterized {
        request: ParameterizedExecuteRequest,
        reply: oneshot::Sender<Result<ExecutionStart>>,
    },
    Fetch {
        query_id: QueryId,
        statement_index: u32,
        cursor: Option<String>,
        max_rows: u32,
        reply: oneshot::Sender<Result<ResultBatch>>,
    },
    SettleCancelledCursor(Arc<QueryId>),
    CloseQuery {
        query_id: QueryId,
        reply: oneshot::Sender<Result<()>>,
    },
    Begin {
        id: TransactionId,
        options: TransactionOptions,
        snapshot: Option<(ObjectRef, BrowseOptions)>,
        reply: oneshot::Sender<Result<()>>,
    },
    Commit {
        id: TransactionId,
        reply: oneshot::Sender<Result<()>>,
    },
    Rollback {
        id: TransactionId,
        require_ack: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    /// 元数据读取（#45）：在会话连接上执行，避免另开连接看不到事务内未提交的 DDL。
    Metadata {
        request: crate::metadata::MetadataRequest,
        read: Option<sqarvo_driver_api::metadata::MetadataRead>,
        reply: oneshot::Sender<Result<crate::metadata::MetadataReply>>,
    },
    /// 表数据浏览（#46）：与元数据一样在会话连接上执行，读的是同一个事务视图。
    TableData {
        request: crate::table_data::TableDataRequest,
        reply: oneshot::Sender<Result<crate::table_data::TableDataReply>>,
    },
    /// 读取会话的库上下文（ADR 0030）：`SELECT DATABASE()` 的服务端真值。
    SessionContext {
        reply: oneshot::Sender<Result<SessionContext>>,
    },
    /// 把会话切到指定库（ADR 0030）。
    UseCatalog {
        catalog: String,
        reply: oneshot::Sender<Result<()>>,
    },
    CheckInsert {
        target: sqarvo_driver_api::InsertTarget,
        reply: oneshot::Sender<Result<bool>>,
    },
    InspectDdl {
        change: sqarvo_driver_api::ddl::Change,
        reply: oneshot::Sender<Result<sqarvo_driver_api::ddl::Inspection>>,
    },
    ExecuteDdl {
        request: ExecuteRequest,
        reply: oneshot::Sender<sqarvo_driver_api::ddl::Acknowledgment>,
    },
    Schema {
        request: SchemaRequest,
        reply: oneshot::Sender<Result<SchemaReply>>,
    },
    Close {
        reply: oneshot::Sender<()>,
    },
}

/// 事务状态。
///
/// 只由会话任务修改：连接归会话任务独占，状态机与真实连接状态必须一一对应，
/// 否则会出现「客户端以为在事务里、服务端其实已经提交」的情况。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum TransactionState {
    /// 没有打开的事务。
    #[default]
    None,
    /// 事务打开且可继续执行语句。
    Active {
        /// 事务 ID。
        id: TransactionId,
        /// 只读事务：行编辑必须在发送 DML 前拒绝，不能等服务端报 1792。
        read_only: bool,
    },
    /// 事务已被服务端结束（死锁），只能回滚。
    Failed { id: TransactionId },
    /// 事务随连接丢失而丢失，提交结果未知。
    Lost { id: TransactionId },
}

/// 会话当前库的缓存（ADR 0030）。
///
/// 只用于「跳过重复 `USE`」这一件事：任何不确定都退回 [`CatalogCache::Unknown`]，
/// 下次需要比较时先重读服务端的 `DATABASE()`。宁可多一次往返，也不能落错库。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum CatalogCache {
    /// 不知道服务端现在在哪个库（连接时读取失败，或用户自己执行过 `USE`）。
    #[default]
    Unknown,
    /// 已知：`None` 表示这条会话没有默认库。
    Known(Option<String>),
}

#[derive(Clone, Copy)]
struct FinishedTransaction {
    id: TransactionId,
    rollback_incomplete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Retirement {
    Snapshot,
    Query,
}

/// 会话与取消路径共享的查询状态。
#[derive(Default)]
struct SharedState {
    session_id: Option<SessionId>,
    active: std::sync::Mutex<Option<Arc<QueryId>>>,
    cancelled: AtomicBool,
    cancelled_cursor: std::sync::Mutex<Option<QueryId>>,
    /// 是否有一个已开始交付、但尚未读完的结果游标（在两次 `fetch` 之间）。
    cursor_open: AtomicBool,
    buffered_results: AtomicBool,
    fetch_active: AtomicBool,
    /// 会话当前库的缓存；只由会话任务读写（ADR 0030）。
    catalog: std::sync::Mutex<CatalogCache>,
    /// 事务状态，只由会话任务写入。
    transaction: std::sync::Mutex<TransactionState>,
    /// 最近一个已结束的事务 ID。
    ///
    /// 重试确认过的结算是幂等的。原生事务已结束但回滚不完整时，重试仍须报告失败。
    finished: std::sync::Mutex<Option<FinishedTransaction>>,
    retirement: watch::Sender<Option<Retirement>>,
}

impl SharedState {
    fn retire(&self, retirement: Retirement) {
        self.retirement.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(retirement);
            true
        });
    }

    fn set_active(&self, query_id: QueryId) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.cancelled.store(false, Ordering::SeqCst);
        self.cursor_open.store(false, Ordering::SeqCst);
        self.buffered_results.store(false, Ordering::SeqCst);
        *self
            .cancelled_cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *active = Some(Arc::new(query_id));
    }

    fn set_cursor_open(&self) {
        self.cursor_open.store(true, Ordering::SeqCst);
    }

    fn clear_active(&self) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active = None;
        self.cancelled.store(false, Ordering::SeqCst);
        self.cursor_open.store(false, Ordering::SeqCst);
        self.buffered_results.store(false, Ordering::SeqCst);
        self.fetch_active.store(false, Ordering::SeqCst);
    }

    fn active(&self) -> Option<Arc<QueryId>> {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn request_cancellation(&self, query_id: &QueryId) -> Result<Option<Arc<QueryId>>> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(current) = active.as_ref() else {
            return Ok(None);
        };
        if current.as_ref() != query_id {
            return Err(query_not_found("This query is not running"));
        }
        self.cancelled.store(true, Ordering::SeqCst);
        Ok((!self.buffered_results.load(Ordering::SeqCst)).then(|| Arc::clone(current)))
    }

    fn remember_cancelled_cursor(&self, query_id: QueryId) {
        *self
            .cancelled_cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(query_id);
    }

    fn take_cancelled_cursor(&self, query_id: QueryId) -> bool {
        let mut cancelled = self
            .cancelled_cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *cancelled != Some(query_id) {
            return false;
        }
        cancelled.take();
        true
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn cursor_open(&self) -> bool {
        self.cursor_open.load(Ordering::SeqCst)
    }

    fn transaction(&self) -> TransactionState {
        *self
            .transaction
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_transaction(&self, state: TransactionState) {
        *self
            .transaction
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
    }

    fn finished(&self) -> Option<FinishedTransaction> {
        *self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 记下已结束的事务并清空当前状态。
    fn finish_transaction(&self, id: TransactionId, rollback_incomplete: bool) {
        *self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(FinishedTransaction {
            id,
            rollback_incomplete,
        });
        self.set_transaction(TransactionState::None);
    }

    fn already_finished(&self, id: TransactionId) -> bool {
        self.finished().is_some_and(|finished| finished.id == id)
    }

    fn rollback_was_incomplete(&self, id: TransactionId) -> bool {
        self.finished()
            .is_some_and(|finished| finished.id == id && finished.rollback_incomplete)
    }

    /// 会话当前库的缓存快照。
    fn catalog_cache(&self) -> CatalogCache {
        self.catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_catalog_cache(&self, value: CatalogCache) {
        *self
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = value;
    }

    /// 用户自己执行了 `USE` 语句：缓存立即失效（ADR 0030 第 4 条）。
    fn invalidate_catalog_after_statement(&self, sql: &str) {
        if starts_with_use(sql) || sql.contains("/*!") {
            self.set_catalog_cache(CatalogCache::Unknown);
        }
    }
}

/// 取消用的控制连接。
pub(crate) struct ControlPlane {
    state: Arc<SharedState>,
    opts: Opts,
    connection_id: u32,
    connect_timeout: Duration,
    mysql_server_uuid: Option<String>,
    conn: AsyncMutex<Option<Conn>>,
    // Only hold this gate once a control connection is ready. The actor can
    // advance during setup but cannot dispatch another request during a KILL.
    kill_dispatch: AsyncMutex<()>,
}

/// If the caller drops an in-flight KILL or loses its response, retire the
/// target connection before releasing the dispatch gate.
struct PendingKill<'a> {
    state: &'a SharedState,
    acknowledged: bool,
}

const KILL_SETTLEMENT_LIMIT: Duration = Duration::from_secs(3);

impl Drop for PendingKill<'_> {
    fn drop(&mut self) {
        if !self.acknowledged {
            self.state.retire(Retirement::Query);
        }
    }
}

impl ControlPlane {
    fn new(
        state: &Arc<SharedState>,
        opts: Opts,
        connection_id: u32,
        connect_timeout: Duration,
        mysql_server_uuid: Option<String>,
    ) -> Self {
        Self {
            state: Arc::clone(state),
            opts,
            connection_id,
            connect_timeout,
            mysql_server_uuid,
            conn: AsyncMutex::new(None),
            kill_dispatch: AsyncMutex::new(()),
        }
    }

    async fn control_connection<'a>(&self, slot: &'a mut Option<Conn>) -> Result<&'a mut Conn> {
        if slot.as_ref().is_some_and(Conn::is_disconnected) {
            *slot = None;
        }
        if slot.is_none() {
            let mut conn = tokio::time::timeout(self.connect_timeout, Conn::new(self.opts.clone()))
                .await
                .map_err(|_| connect_timeout())?
                .map_err(|error| {
                    map_error(error, "Could not create the cancellation connection")
                })?;
            if let Some(expected) = &self.mysql_server_uuid {
                let identity: Option<String> = tokio::time::timeout(
                    self.connect_timeout,
                    conn.query_first("SELECT @@GLOBAL.server_uuid"),
                )
                .await
                .map_err(|_| connect_timeout())?
                .map_err(|error| {
                    map_error(error, "Could not identify the MySQL control connection")
                })?;
                if identity.as_ref() != Some(expected) || conn.id() == self.connection_id {
                    return Err(Error::failed_precondition(
                        ErrorCode::from_static("driver.server_mismatch"),
                        "The cancellation connection did not reach the query's MySQL server",
                    ));
                }
            }
            *slot = Some(conn);
        }
        slot.as_mut()
            .ok_or_else(|| Error::internal("Control connection not available"))
    }

    fn map_kill_result(result: mysql_async::Result<()>) -> Result<()> {
        match result {
            Ok(()) => Ok(()),
            Err(error) if matches!(server_code(&error), Some(1094 | 1317)) => Ok(()),
            Err(error) => Err(map_error(error, "Failed to cancel query")),
        }
    }

    // The actor uses this path while it owns the target statement, so no later
    // command can enter the target connection while it awaits the reply.
    pub(crate) async fn kill_query(&self) -> Result<()> {
        let mut slot = self.conn.lock().await;
        let result = match self.control_connection(&mut slot).await {
            Ok(conn) => self.send_kill(conn).await,
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.state.retire(Retirement::Query);
        }
        result
    }

    async fn kill_active(self: &Arc<Self>, ticket: &Arc<QueryId>) -> Result<()> {
        let state = &self.state;
        let mut retirement = state.retirement.subscribe();
        let mut slot = self.conn.lock().await;
        if !state
            .active()
            .is_some_and(|active| Arc::ptr_eq(&active, ticket))
        {
            return Ok(());
        }
        let conn = tokio::select! {
            biased;
            _ = retirement.wait_for(Option::is_some) => return Ok(()),
            result = self.control_connection(&mut slot) => result,
        };
        let _dispatch = self.kill_dispatch.lock().await;
        if retirement.borrow().is_some()
            || state.buffered_results.load(Ordering::SeqCst)
            || !state
                .active()
                .is_some_and(|active| Arc::ptr_eq(&active, ticket))
        {
            return Ok(());
        }

        let conn = match conn {
            Ok(conn) => conn,
            Err(error) => {
                // Cancellation could not even be sent. The same query is
                // still active, so closing cannot wait for its response.
                state.retire(Retirement::Query);
                return Err(error);
            }
        };

        self.send_kill(conn).await?;
        let control = Arc::downgrade(self);
        let ticket = Arc::clone(ticket);
        tokio::spawn(async move {
            tokio::time::sleep(KILL_SETTLEMENT_LIMIT).await;
            if let Some(control) = control.upgrade() {
                let _dispatch = control.kill_dispatch.lock().await;
                let state = &control.state;
                if !state.buffered_results.load(Ordering::SeqCst)
                    && state
                        .active()
                        .is_some_and(|current| Arc::ptr_eq(&current, &ticket))
                {
                    control.state.retire(Retirement::Query);
                }
            }
        });
        Ok(())
    }

    async fn send_kill(&self, conn: &mut Conn) -> Result<()> {
        let mut retirement = self.state.retirement.subscribe();
        let mut pending = PendingKill {
            state: &self.state,
            acknowledged: false,
        };
        let response = tokio::select! {
            biased;
            _ = retirement.wait_for(Option::is_some) => return Err(cancelled_error()),
            result = tokio::time::timeout(
                self.connect_timeout,
                conn.query_drop(format!("KILL QUERY {}", self.connection_id)),
            ) => result.map_err(|_| connect_timeout())?,
        };
        let result = Self::map_kill_result(response);
        pending.acknowledged = result.is_ok();
        result
    }

    pub(crate) async fn settle_killed<T>(
        &self,
        pending: impl std::future::Future<Output = T>,
    ) -> Result<T> {
        tokio::time::timeout(KILL_SETTLEMENT_LIMIT, pending)
            .await
            .map_err(|_| {
                self.state.retire(Retirement::Query);
                Error::new(
                    ErrorCode::from_static("mariadb.query_cancel_unconfirmed"),
                    ErrorCategory::Timeout,
                    "Database query cancellation did not settle",
                )
            })
    }
}

enum ActorExit {
    Running(JoinHandle<Result<()>>),
    Stopped { confirmed: bool },
}

/// MariaDB 会话。
pub(crate) struct MariaDbSession {
    engine: Engine,
    table_action_domain: Option<String>,
    session_id: SessionId,
    sender: mpsc::Sender<Command>,
    closed: AtomicBool,
    actor_exit: AsyncMutex<ActorExit>,
    close_requested: OnceCell<()>,
    state: Arc<SharedState>,
    control: Arc<ControlPlane>,
    descending_indexes: bool,
    view_preview: bool,
}

impl MariaDbSession {
    pub(crate) async fn connect(config: MariaDbConfig) -> Result<Self> {
        Self::connect_with_mode(config, None).await
    }

    pub(crate) async fn connect_ddl(config: MariaDbConfig, preview: bool) -> Result<Self> {
        Self::connect_with_mode(config, Some(preview)).await
    }

    async fn connect_with_mode(config: MariaDbConfig, ddl_preview: Option<bool>) -> Result<Self> {
        let closer = NativeCloser::shared()?;
        let (mut conn, _, warnings) = crate::driver::connect_conn(&config).await?;
        let engine = config.engine;
        for warning in warnings {
            tracing::warn!(code = %warning.code, message = %warning.message, "MariaDB connection downgraded");
        }
        if ddl_preview.is_some() {
            crate::ddl::configure(&mut conn).await?;
        }
        let server_identity = tokio::time::timeout(
            Duration::from_secs(3),
            conn.query_first::<String, _>(format!("SELECT {}", engine.server_id())),
        )
        .await
        .map_err(|_| connect_timeout())?;
        let server_identity = match (engine, server_identity) {
            (Engine::MySql, Err(error)) => {
                return Err(map_error(
                    error,
                    "Failed to identify the MySQL server instance",
                ));
            }
            (_, identity) => identity.ok().flatten().filter(|uid| !uid.is_empty()),
        };
        let table_action_domain = server_identity
            .as_ref()
            .map(|uid| format!("{}:{uid}", engine.id()));
        let mysql_server_uuid = if engine == Engine::MySql {
            Some(server_identity.ok_or_else(|| Error::internal("MySQL server UUID is missing"))?)
        } else {
            None
        };
        let connection_id = conn.id();
        let descending_indexes = match engine {
            Engine::MySql => true,
            Engine::MariaDb => conn.server_version() >= (10, 8, 1),
        };
        let view_preview = engine == Engine::MariaDb && conn.server_version() == (11, 8, 6);
        // 记住会话默认隔离级别：`IsolationLevel::Unspecified` 要恢复到这个值。
        // 隔离级别用 SESSION 作用域下发（见 `open_transaction`），不记住默认值就没法
        // 在「显式 READ COMMITTED 事务」之后恢复服务端原本的默认级别。
        let default_isolation = table_snapshot::session_isolation(&mut conn)
            .await
            .ok()
            .flatten();
        let (sender, receiver) = mpsc::channel(8);
        let session_id = SessionId::new();
        let state = Arc::new(SharedState {
            session_id: Some(session_id),
            ..Default::default()
        });
        let control = Arc::new(ControlPlane::new(
            &state,
            conn.opts().clone(),
            connection_id,
            config.connect_timeout,
            mysql_server_uuid,
        ));
        // 连接时读一次会话当前库，作为 `USE` 跳过判断的起点（ADR 0030 第 4 条）。
        // 读不到就保持 Unknown：下一次带 catalog 的执行会先重读，不靠猜。
        if let Ok(current) = conn
            .query_first::<Option<String>, _>("SELECT DATABASE()")
            .await
        {
            state.set_catalog_cache(CatalogCache::Known(normalize_catalog(current.flatten())));
        }
        let mut shutdown = state.retirement.subscribe();
        let actor_state = Arc::clone(&state);
        let actor_control = Arc::clone(&control);
        let join = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = shutdown.wait_for(Option::is_some) => {},
                () = run_session(
                    &mut conn,
                    receiver,
                    Arc::clone(&actor_state),
                    default_isolation,
                    Arc::clone(&actor_control),
                    ddl_preview,
                ) => {},
            }
            // Wake any concurrent cancellation setup before closing its transport.
            actor_state.retire(Retirement::Query);
            close_transports(closer, conn, &actor_control).await
        });

        Ok(Self {
            engine,
            table_action_domain,
            session_id,
            descending_indexes,
            view_preview,
            sender,
            closed: AtomicBool::new(false),
            close_requested: OnceCell::new(),
            actor_exit: AsyncMutex::new(ActorExit::Running(join)),
            state,
            control,
        })
    }

    fn ensure_open(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::failed_precondition(SESSION_CLOSED, "Session closed"));
        }
        Ok(())
    }

    fn dispatch_command<T: Send + 'static>(
        sender: &mpsc::Sender<Command>,
        build: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<CommandReply<T>> {
        let (reply, wait) = oneshot::channel();
        sender.try_send(build(reply)).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => Error::resource_exhausted(
                ErrorCode::QUERY_LIMIT_REACHED,
                "The isolated session's command queue is full",
            ),
            mpsc::error::TrySendError::Closed(_) => Self::closed_error(),
        })?;
        Ok(Box::pin(async move {
            wait.await.map_err(|_| Self::closed_error())?
        }))
    }

    /// 把元数据请求交给会话任务执行。只由 [`crate::metadata`] 调用。
    pub(crate) async fn metadata_call(
        &self,
        request: crate::metadata::MetadataRequest,
    ) -> Result<crate::metadata::MetadataReply> {
        self.metadata_call_tracked(request, None).await
    }

    pub(crate) async fn metadata_call_tracked(
        &self,
        request: crate::metadata::MetadataRequest,
        read: Option<sqarvo_driver_api::metadata::MetadataRead>,
    ) -> Result<crate::metadata::MetadataReply> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Metadata {
                request,
                read,
                reply,
            })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    /// 把表数据请求交给会话任务执行。只由 [`crate::table_data`] 调用。
    pub(crate) async fn table_data_call(
        &self,
        request: crate::table_data::TableDataRequest,
    ) -> Result<crate::table_data::TableDataReply> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::TableData { request, reply })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    async fn schema_call(&self, request: SchemaRequest) -> Result<SchemaReply> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Schema { request, reply })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn closed_error() -> Error {
        Error::failed_precondition(SESSION_CLOSED, "Session closed")
    }
}

async fn check_insert(
    conn: &mut Conn,
    target: sqarvo_driver_api::InsertTarget,
    state: &SharedState,
) -> Result<bool> {
    use crate::table_data::quote_identifier;
    if reserved_catalog(target.database.trim()) {
        return Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "The insert target schema is reserved",
        ));
    }
    let qualified = format!(
        "{}.{}",
        quote_identifier(&target.database),
        quote_identifier(&target.table),
    );
    if !target.preview {
        if !matches!(
            state.transaction(),
            TransactionState::Active {
                read_only: false,
                ..
            }
        ) || target.columns.is_empty()
        {
            return Err(Error::internal(
                "Insert preflight requires an active transaction and explicit columns",
            ));
        }
        // A zero-row INSERT acquires the target metadata lock using INSERT grants.
        // It fires no row triggers. The lock protects the engine check until the real insert finishes.
        let names = target
            .columns
            .iter()
            .map(|column| quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        let values = vec!["NULL"; target.columns.len()].join(", ");
        let sql = format!("INSERT INTO {qualified} ({names}) SELECT {values} WHERE FALSE");
        conn.query_drop(sql)
            .await
            .map_err(|error| map_error(error, "MariaDB rejected the insert target"))?;
    }
    let engine: Option<Option<String>> = conn
        .exec_first(
            "SELECT ENGINE FROM information_schema.TABLES
         WHERE (BINARY TABLE_SCHEMA = ? AND BINARY TABLE_NAME = ?
            OR @@lower_case_table_names <> 0
            AND BINARY LOWER(TABLE_SCHEMA) = BINARY LOWER(?)
            AND BINARY LOWER(TABLE_NAME) = BINARY LOWER(?))
         AND TABLE_TYPE = 'BASE TABLE'",
            (
                &target.database,
                &target.table,
                &target.database,
                &target.table,
            ),
        )
        .await
        .map_err(|error| map_error(error, "Failed to inspect the MariaDB insert target"))?;
    if engine.flatten().as_deref() != Some("InnoDB")
        || (Engine::on(conn) == Engine::MySql
            && !crate::table_data::no_temporary_shadow(conn, &qualified).await?)
    {
        return Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Standalone inserts require an InnoDB base table",
        ));
    }
    Ok(true)
}

// 命令分发循环：每个 Command 一个分支，拆分反而割裂「会话状态机」的整体阅读。
#[allow(clippy::too_many_lines)]
async fn run_session(
    conn: &mut Conn,
    mut receiver: mpsc::Receiver<Command>,
    state: Arc<SharedState>,
    default_isolation: Option<String>,
    control: Arc<ControlPlane>,
    ddl_preview: Option<bool>,
) {
    let default_isolation = default_isolation
        .as_deref()
        .and_then(isolation_sql_from_server);
    let mut observed_sql_mode = None;
    let mut snapshot_settings = None;
    let mut table_lock_state_known = true;
    while let Some(command) = receiver.recv().await {
        drop(control.kill_dispatch.lock().await);
        if state.retirement.borrow().is_some() {
            break;
        }
        match command {
            Command::Execute {
                request,
                script,
                cancel,
                reply,
            } => {
                table_lock_state_known &=
                    crate::table_action::preserves_lock_knowledge(&request.sql);
                // Any user SQL can invalidate the previous observation. Metadata reads
                // and a catalog-only USE leave the lexical mode of this connection intact.
                if script {
                    observed_sql_mode = None;
                    let _ = reply.send(execute_file(conn, request, cancel.as_ref(), &state).await);
                    continue;
                }
                state.set_active(request.query_id);
                let observed = observed_sql_mode.take();
                let mode = match text_query_mode(conn, &request.sql, observed).await {
                    Ok(mode) => mode,
                    Err(error) => {
                        let error = if state.is_cancelled() {
                            cancelled_error().with_source(error)
                        } else {
                            error
                        };
                        state.clear_active();
                        let _ = reply.send(Err(error));
                        continue;
                    }
                };
                let close = serve_query(
                    conn,
                    QueryInput {
                        request,
                        params: None,
                        mode,
                        cancel,
                    },
                    reply,
                    &mut receiver,
                    &state,
                    &control,
                )
                .await;
                state.clear_active();
                if close {
                    break;
                }
            }
            Command::ExecuteParameterized { request, reply } => {
                table_lock_state_known = false;
                // 绑定值先转换：`Value::Unsupported` / 数组等类型无法绑定，
                // 必须在发送语句前失败，而不是让服务端收到半个语句。
                let params = match bind_parameters(&request.params) {
                    Ok(params) => params,
                    Err(error) => {
                        let _ = reply.send(Err(error));
                        continue;
                    }
                };
                let prepared = ExecuteRequest {
                    query_id: request.query_id,
                    sql: request.sql,
                    max_rows: request.max_rows,
                    timeout: request.timeout,
                };
                // Register the operation before reading the native SQL mode.
                // A cancellation received during the probe must stop the DML.
                state.set_active(prepared.query_id);
                let mode = match query_mode(conn, observed_sql_mode.take()).await {
                    Ok(mode) => mode,
                    Err(error) => {
                        let error = if state.is_cancelled() {
                            cancelled_error().with_source(error)
                        } else {
                            error
                        };
                        state.clear_active();
                        let _ = reply.send(Err(error));
                        continue;
                    }
                };
                let close = serve_query(
                    conn,
                    QueryInput {
                        request: prepared,
                        params: Some(params),
                        mode,
                        cancel: None,
                    },
                    reply,
                    &mut receiver,
                    &state,
                    &control,
                )
                .await;
                state.clear_active();
                if close {
                    break;
                }
            }
            Command::SettleCancelledCursor(_) => {}
            Command::Fetch {
                query_id, reply, ..
            } => {
                let error = if state.take_cancelled_cursor(query_id) {
                    cancelled_error()
                } else {
                    query_not_found("The current session has no in-flight query")
                };
                let _ = reply.send(Err(error));
            }
            Command::CloseQuery { reply, .. } => {
                let _ = reply.send(confirm_drained(conn).await);
            }
            Command::Begin {
                id,
                options,
                snapshot,
                reply,
            } => {
                let result = if let Some((object, browse)) = snapshot {
                    table_snapshot::begin(
                        conn,
                        id,
                        &state,
                        &object,
                        &browse,
                        &mut snapshot_settings,
                    )
                    .await
                } else {
                    open_transaction(conn, id, options, &state, default_isolation).await
                };
                if result.is_err()
                    && let Some(settings) = snapshot_settings.take()
                    && let Err(error) = table_snapshot::finish(conn, id, &state, settings).await
                {
                    let _ = reply.send(Err(Error::failed_precondition(
                        ErrorCode::TRANSACTION_FAILED,
                        "Could not confirm cleanup of the mariadb table snapshot",
                    )
                    .with_source(error)));
                    state.retire(Retirement::Snapshot);
                    break;
                }
                let _ = reply.send(result);
            }
            Command::Commit { id, reply } => {
                let result = commit_transaction(conn, id, &state).await;
                let _ = reply.send(result);
            }
            Command::Rollback {
                id,
                require_ack,
                reply,
            } => {
                if let Some(settings) = snapshot_settings.take() {
                    let result = table_snapshot::finish(conn, id, &state, settings).await;
                    let retire = result.is_err();
                    let _ = reply.send(result);
                    if retire {
                        state.retire(Retirement::Snapshot);
                        break;
                    }
                } else {
                    let _ = reply.send(rollback_transaction(conn, id, &state, require_ack).await);
                }
            }
            Command::CheckInsert { target, reply } => {
                state.set_active(target.query_id);
                let result = check_insert(conn, target, &state).await;
                state.clear_active();
                let _ = reply.send(result);
            }
            Command::InspectDdl { change, reply } => {
                let result = match ddl_preview {
                    Some(preview) => crate::ddl::inspect(conn, &change, preview).await,
                    None => Err(crate::ddl::unsupported()),
                };
                let _ = reply.send(result);
            }
            Command::ExecuteDdl { request, reply } => {
                table_lock_state_known = false;
                let result = if ddl_preview == Some(false)
                    && state.transaction() == TransactionState::None
                {
                    state.set_active(request.query_id);
                    let result = crate::ddl::execute(conn, &request.sql, false).await;
                    state.clear_active();
                    result
                } else {
                    sqarvo_driver_api::ddl::Acknowledgment::Rejected(crate::ddl::unsupported())
                };
                let _ = reply.send(result);
            }
            Command::Schema { request, reply } => {
                if reply.is_closed() && !matches!(request, SchemaRequest::Apply(..)) {
                    continue;
                }
                let (result, retire) = if state.transaction() == TransactionState::None {
                    schema::handle(conn, request).await
                } else {
                    (Err(schema::transaction_active()), false)
                };
                let _ = reply.send(result);
                if retire {
                    break;
                }
            }
            Command::Metadata {
                request,
                read,
                reply,
            } => {
                if reply.is_closed() {
                    continue;
                }
                // Snapshot metadata is cancelled through the exact actor, even if
                // a concurrent Disconnect would normally use the query control path.
                let track_query = snapshot_settings.is_none() && read.is_some();
                if let Some(read) = read.as_ref().filter(|_| track_query) {
                    state.set_active(read.id());
                }
                let result = if read
                    .as_ref()
                    .is_some_and(sqarvo_driver_api::metadata::MetadataRead::is_cancelled)
                {
                    Err(cancelled_error())
                } else {
                    crate::metadata::handle(conn, request).await
                };
                if track_query {
                    state.clear_active();
                }
                let _ = reply.send(result);
            }
            Command::TableData { request, reply } => {
                // 浏览只读；行编辑需要事务快照来决定「自己开事务」还是
                // 「在调用方事务里用 SAVEPOINT 包一层」。
                let context = match state.transaction() {
                    TransactionState::None => crate::table_data::EditTransaction::None,
                    TransactionState::Active { read_only, .. } => {
                        crate::table_data::EditTransaction::Active { read_only }
                    }
                    TransactionState::Failed { .. } => crate::table_data::EditTransaction::Failed,
                    TransactionState::Lost { .. } => crate::table_data::EditTransaction::Lost,
                };
                let whole_table =
                    matches!(request, crate::table_data::TableDataRequest::Action { .. });
                if whole_table && reply.is_closed() {
                    continue;
                }
                if whole_table && !table_lock_state_known {
                    let _ = reply.send(Err(crate::table_action::unverified_lock_state()));
                    continue;
                }
                let operation = crate::table_data::handle(conn, &control, context, request);
                let result = if whole_table {
                    tokio::time::timeout(Duration::from_secs(40), operation)
                        .await
                        .unwrap_or_else(|_| Err(crate::table_action::unknown()))
                } else {
                    operation.await
                };
                if whole_table
                    && result
                        .as_ref()
                        .is_err_and(|error| error.code() == crate::table_action::OUTCOME_UNKNOWN)
                {
                    // This request only uses single-result statements. Do not
                    // run another actor command on a socket with an unread reply.
                    state.retire(Retirement::Snapshot);
                }
                if let Err(error) = &result {
                    // 死锁会由服务端回滚整个事务；连接不可用则事务丢失。
                    // 与 Execute 路径一致地更新状态，绝不让后续 COMMIT 变成空提交。
                    note_transaction_failure(&state, error);
                }
                let _ = reply.send(result);
            }
            Command::SessionContext { reply } => {
                let result = read_session_context(conn, &state).await;
                observed_sql_mode = result
                    .as_ref()
                    .ok()
                    .and_then(|context| context.sql_mode.as_deref())
                    .map(SplitMode::from_sql_mode);
                let _ = reply.send(result);
            }
            Command::UseCatalog { catalog, reply } => {
                let result = switch_catalog(conn, &state, &catalog)
                    .await
                    .map_err(|error| {
                        if conn.is_disconnected() {
                            MariaDbSession::worker_exited().with_source(error)
                        } else {
                            error
                        }
                    });
                let _ = reply.send(result);
            }
            Command::Close { reply } => {
                if snapshot_settings.is_some() {
                    // Disconnect can reach the actor before the export cancellation signal.
                    // Close the snapshot transport before acknowledging actor exit.
                    state.retire(Retirement::Snapshot);
                }
                let _ = reply.send(());
                break;
            }
        }
    }
}

async fn close_transports(closer: &NativeCloser, data: Conn, control: &ControlPlane) -> Result<()> {
    // Retiring confirms transport closure only. An in-flight write or commit
    // with an unknown response remains unconfirmed.
    let data_closed = closer.close(data).await;
    let control_conn = control.conn.lock().await.take();
    let control_closed = match control_conn {
        Some(conn) => closer.close(conn).await,
        None => Ok(()),
    };
    data_closed.and(control_closed)
}

fn query_not_found(message: &'static str) -> Error {
    Error::not_found(ErrorCode::QUERY_NOT_FOUND, message)
}

/// 隔离级别 → MariaDB 语句片段。`Unspecified`（跟随服务端默认）与 `Snapshot`
/// （MariaDB 没有该级别）没有对应片段。
fn isolation_sql(level: IsolationLevel) -> Option<&'static str> {
    match level {
        IsolationLevel::Unspecified | IsolationLevel::Snapshot => None,
        IsolationLevel::ReadUncommitted => Some("READ UNCOMMITTED"),
        IsolationLevel::ReadCommitted => Some("READ COMMITTED"),
        IsolationLevel::RepeatableRead => Some("REPEATABLE READ"),
        IsolationLevel::Serializable => Some("SERIALIZABLE"),
    }
}

/// 服务端 `@@transaction_isolation` 的文本 → 下发用 SQL。
///
/// 只接受四个已知取值，其它文本（未知或未来的级别名）返回 `None`，
/// 避免把服务端返回的任意字符串拼进 SQL。
fn isolation_sql_from_server(text: &str) -> Option<&'static str> {
    match text.trim().to_ascii_uppercase().as_str() {
        "READ-UNCOMMITTED" => Some("READ UNCOMMITTED"),
        "READ-COMMITTED" => Some("READ COMMITTED"),
        "REPEATABLE-READ" => Some("REPEATABLE READ"),
        "SERIALIZABLE" => Some("SERIALIZABLE"),
        _ => None,
    }
}

fn transaction_already_active() -> Error {
    Error::new(
        ErrorCode::TRANSACTION_ALREADY_ACTIVE,
        ErrorCategory::AlreadyExists,
        "This session already has an open transaction. Commit or roll it back first",
    )
}

fn transaction_failed_error() -> Error {
    Error::failed_precondition(
        ErrorCode::TRANSACTION_FAILED,
        "The transaction failed and can only be rolled back",
    )
}

fn transaction_not_found(id: TransactionId) -> Error {
    Error::not_found(
        ErrorCode::TRANSACTION_NOT_FOUND,
        format!("Transaction {id} does not exist or has ended"),
    )
}

fn transaction_lost_error() -> Error {
    Error::new(
        TRANSACTION_LOST,
        ErrorCategory::Unavailable,
        "The transaction was lost when the connection closed. The commit outcome is unknown. Reconnect to continue",
    )
}

fn implicit_commit_error(statement: &'static str) -> Error {
    Error::failed_precondition(
        IMPLICIT_COMMIT_REJECTED,
        format!(
            "Statement {statement} cannot run in a transaction because it implicitly commits on the server, preventing rollback of prior writes. Commit or roll back the transaction first"
        ),
    )
}

/// 开启事务：设置隔离级别 + `START TRANSACTION [READ ONLY]`。
///
/// 隔离级别用 **SESSION** 作用域下发而不是 `SET TRANSACTION`：实测在本服务端
/// （MariaDB 11.4，autocommit=1）不带作用域的 `SET TRANSACTION ISOLATION LEVEL`
/// 对下一个事务不生效，`@@transaction_isolation` 与真实可见性都仍是默认的
/// REPEATABLE READ。代价是会话级设置会保留，因此每次开启事务都显式下发目标级别；
/// `Unspecified` 时恢复连接建立时读到的默认级别。
async fn open_transaction(
    conn: &mut Conn,
    id: TransactionId,
    options: TransactionOptions,
    state: &SharedState,
    default_isolation: Option<&'static str>,
) -> Result<()> {
    match state.transaction() {
        TransactionState::None => {}
        TransactionState::Active { .. } => return Err(transaction_already_active()),
        TransactionState::Failed { .. } => return Err(transaction_failed_error()),
        TransactionState::Lost { .. } => return Err(transaction_lost_error()),
    }

    if options.isolation == IsolationLevel::Snapshot {
        // 不静默降级成 REPEATABLE READ：用户要的是快照隔离，给一个「差不多」的级别
        // 会让并发行为与预期不同（AGENTS.md §6.2）。
        return Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "InnoDB does not support SNAPSHOT isolation",
        ));
    }
    let engine = Engine::on(conn);
    let (scope, isolation) = match engine {
        Engine::MySql => {
            if engine.transaction_open(conn).await? {
                return Err(transaction_already_active());
            }
            ("", isolation_sql(options.isolation))
        }
        Engine::MariaDb => (
            "SESSION ",
            match options.isolation {
                IsolationLevel::Unspecified => default_isolation,
                level => isolation_sql(level),
            },
        ),
    };
    if let Some(level) = isolation {
        conn.query_drop(format!("SET {scope}TRANSACTION ISOLATION LEVEL {level}"))
            .await
            .map_err(|error| map_error(error, "Failed to set the transaction isolation level"))?;
    }

    let statement = if options.read_only {
        "START TRANSACTION READ ONLY"
    } else {
        "START TRANSACTION"
    };
    conn.query_drop(statement)
        .await
        .map_err(|error| map_error(error, "Failed to start the transaction"))?;
    state.set_transaction(TransactionState::Active {
        id,
        read_only: options.read_only,
    });
    Ok(())
}

/// 提交事务。重复提交已结束的事务是幂等成功（ADR 0017 §3）。
async fn commit_transaction(conn: &mut Conn, id: TransactionId, state: &SharedState) -> Result<()> {
    if state.rollback_was_incomplete(id) {
        return Err(crate::table_data::unconfirmed_rollback());
    }
    match state.transaction() {
        TransactionState::None => Ok(()),
        TransactionState::Active { id: current, .. } if current == id => {
            match conn.query_drop("COMMIT AND NO CHAIN NO RELEASE").await {
                Ok(()) => {
                    state.finish_transaction(id, false);
                    Ok(())
                }
                Err(error) => {
                    let mapped = map_error(error, "Failed to commit the transaction");
                    // 提交结果未知时绝不假装成功，也绝不允许继续往这个事务里写：
                    // 连接断了记为 Lost（无法确认是否已提交），其它错误记为 Failed
                    // （只能回滚）。对外统一报「事务已丢失」，原始连接错误留在 source。
                    if mapped.category() == ErrorCategory::Unavailable {
                        state.set_transaction(TransactionState::Lost { id });
                        Err(transaction_lost_error().with_source(mapped))
                    } else {
                        state.set_transaction(TransactionState::Failed { id });
                        Err(mapped)
                    }
                }
            }
        }
        TransactionState::Failed { id: current } if current == id => {
            Err(transaction_failed_error())
        }
        TransactionState::Lost { id: current } if current == id => Err(transaction_lost_error()),
        // 已结束的事务（包括结束后又开了新事务的情况）：重复提交幂等成功。
        _ if state.already_finished(id) => Ok(()),
        _ => Err(transaction_not_found(id)),
    }
}

/// 回滚事务。
///
/// 已结束或已不存在的事务通常可幂等收尾。原生回滚不完整时保留结论，
/// 避免重试收到虚假的成功回执。
async fn rollback_transaction(
    conn: &mut Conn,
    id: TransactionId,
    state: &SharedState,
    require_ack: bool,
) -> Result<()> {
    if state.rollback_was_incomplete(id) {
        return Err(crate::table_data::unconfirmed_rollback());
    }
    match state.transaction() {
        TransactionState::None => Ok(()),
        TransactionState::Active { id: current, .. } if current == id => {
            match conn.query_drop("ROLLBACK AND NO CHAIN NO RELEASE").await {
                Ok(()) => finish_native_rollback(conn, state, id),
                Err(error) => {
                    let mapped = map_error(error, "Failed to roll back the transaction");
                    if mapped.category() == ErrorCategory::Unavailable {
                        // 连接断了，服务端会随连接关闭回滚，本地不必再报错。
                        state.finish_transaction(id, false);
                        if require_ack { Err(mapped) } else { Ok(()) }
                    } else {
                        state.set_transaction(TransactionState::Failed { id });
                        Err(mapped)
                    }
                }
            }
        }
        TransactionState::Failed { id: current } if current == id => {
            // 死锁会结束原生事务，回滚未获确认则仍需尝试结束原生事务。
            match conn.query_drop("ROLLBACK AND NO CHAIN NO RELEASE").await {
                Ok(()) => finish_native_rollback(conn, state, id),
                Err(error) => {
                    state.finish_transaction(id, false);
                    if require_ack {
                        Err(map_error(error, "Failed to roll back the transaction"))
                    } else {
                        Ok(())
                    }
                }
            }
        }
        TransactionState::Lost { id: current } if current == id => {
            state.finish_transaction(id, false);
            if require_ack {
                Err(transaction_lost_error())
            } else {
                Ok(())
            }
        }
        _ if state.already_finished(id) => Ok(()),
        _ => Err(transaction_not_found(id)),
    }
}

fn finish_native_rollback(conn: &Conn, state: &SharedState, id: TransactionId) -> Result<()> {
    let outcome = crate::table_data::check_rollback_ack(conn);
    state.finish_transaction(id, outcome.is_err());
    outcome
}

/// 事务内语句失败后更新状态。
///
/// 死锁（1213）会结束原生事务，批次回滚未获确认时也禁止继续写入或提交。
/// 连接不可用时事务随连接丢失。其它错误（语法错误、唯一键冲突、锁等待超时）
/// 只让当前语句失败，事务仍然可用——把这类错误当成失败态会白白丢掉可提交的工作。
fn note_transaction_failure(state: &SharedState, error: &Error) {
    let TransactionState::Active { id, .. } = state.transaction() else {
        return;
    };
    if matches!(error.code(), DEADLOCK | ErrorCode::TRANSACTION_FAILED) {
        state.set_transaction(TransactionState::Failed { id });
    } else if error.category() == ErrorCategory::Unavailable {
        state.set_transaction(TransactionState::Lost { id });
    }
}

/// 取消语义统一的错误：`query.cancelled` / `Cancelled`。
fn cancelled_error() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "Query canceled",
    )
}

/// 参数化执行的绑定值：`Value` → 协议值。
///
/// 与行编辑的 `table_data::bind_value` 的差异只有一条，但是刻意的：**允许 NULL**
/// （参数化语句可以绑定 NULL，行编辑的主键定位不能）。
///
/// 无法绑定的类型（`Unsupported`、数组）必须在发送语句前拒绝，错误信息只带类型名。
fn bind_parameters(values: &[Value]) -> Result<Vec<MyValue>> {
    values.iter().map(bind_parameter).collect()
}

fn bind_parameter(value: &Value) -> Result<MyValue> {
    let bound = match value {
        Value::Null => MyValue::NULL,
        Value::Bool(value) => MyValue::Int(i64::from(u8::from(*value))),
        Value::Int(value) => MyValue::Int(*value),
        Value::UInt(value) => MyValue::UInt(*value),
        Value::Float(value) => MyValue::Double(*value),
        // Decimal 与文本按字节绑定：由服务端按列类型解释，驱动不做精度转换。
        Value::Decimal(value) => MyValue::Bytes(value.to_string().into_bytes()),
        Value::Text(value) | Value::Json(value) => MyValue::Bytes(value.clone().into_bytes()),
        // UUID 按标准 36 字符文本绑定；`binary(16)` 形式的 UUID 列不在支持范围。
        Value::Uuid(value) => MyValue::Bytes(value.to_string().into_bytes()),
        Value::Bytes(value) => MyValue::Bytes(value.clone()),
        Value::Date(value) => MyValue::Date(
            u16::try_from(value.year()).map_err(|_| unsupported_parameter("date"))?,
            u8::from(value.month()),
            value.day(),
            0,
            0,
            0,
            0,
        ),
        Value::Time(value) => MyValue::Time(
            false,
            0,
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        Value::DateTime(value) => MyValue::Date(
            u16::try_from(value.year()).map_err(|_| unsupported_parameter("datetime"))?,
            u8::from(value.month()),
            value.day(),
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        // 与驱动其余路径一致：时钟按墙上时间绑定（`TIMESTAMP` 列本身不带偏移）。
        Value::Timestamp(value) => MyValue::Date(
            u16::try_from(value.year()).map_err(|_| unsupported_parameter("timestamp"))?,
            u8::from(value.month()),
            value.day(),
            value.hour(),
            value.minute(),
            value.second(),
            value.nanosecond() / 1_000,
        ),
        Value::Array(_) => return Err(unsupported_parameter("array")),
        Value::Unsupported { type_name, .. } => return Err(unsupported_parameter(type_name)),
    };
    Ok(bound)
}

/// 绑定参数里出现 MariaDB 驱动无法表示的类型。
fn unsupported_parameter(kind: &str) -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        format!("The MariaDB driver cannot bind values of type {kind} as parameters"),
    )
}

/// Let MariaDB delineate native statements and acknowledge the entire response.
/// A stored procedure can produce several protocol results for one statement. Consume
/// every result through the terminal response without buffering or attributing rows.
async fn execute_file(
    conn: &mut Conn,
    request: ExecuteRequest,
    cancel: Option<&QueryCancellation>,
    state: &SharedState,
) -> Result<ExecutionStart> {
    state.set_active(request.query_id);
    let stopped = || state.is_cancelled() || cancel.is_some_and(QueryCancellation::is_cancelled);
    let outcome = async {
        if stopped() {
            return Err(cancelled_error());
        }
        let in_transaction = Engine::on(conn).transaction_open(conn).await?;
        if in_transaction || !matches!(state.transaction(), TransactionState::None) {
            return Err(Error::failed_precondition(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "SQL file execution requires a session without an open transaction",
            ));
        }
        if stopped() {
            return Err(cancelled_error());
        }
        state.set_catalog_cache(CatalogCache::Unknown);
        let result = conn
            .query_iter(&request.sql)
            .await
            .map_err(|error| map_error(error, "Failed to execute MariaDB SQL file"))?;
        result
            .drop_result()
            .await
            .map_err(|error| map_error(error, "Failed to finish MariaDB SQL file"))?;
        Ok(ExecutionStart::script_complete())
    }
    .await;
    if let Err(error) = &outcome {
        note_transaction_failure(state, error);
    }
    state.clear_active();
    outcome
}

async fn text_query_mode(
    conn: &mut Conn,
    sql: &str,
    observed: Option<SplitMode>,
) -> Result<SplitMode> {
    // These unquoted diagnostics read the preceding statement's warnings or
    // errors. Probing the session would replace them before the read.
    if Engine::on(conn) == Engine::MySql && crate::sql::show_diagnostics(sql) {
        return Ok(SplitMode::default());
    }
    query_mode(conn, observed).await
}

async fn query_mode(conn: &mut Conn, observed: Option<SplitMode>) -> Result<SplitMode> {
    if Engine::on(conn) == Engine::MariaDb {
        return Ok(observed.unwrap_or_default());
    }
    let (mode, charset): (String, String) = conn
        .query_first("SELECT @@SESSION.sql_mode, @@SESSION.character_set_client")
        .await
        .map_err(|error| map_error(error, "Failed to read MySQL SQL mode"))?
        .ok_or_else(|| Error::internal("MySQL did not report its SQL mode"))?;
    Ok(SplitMode::from_sql_mode(&mode).with_client_charset(&charset))
}

struct QueryInput {
    cancel: Option<QueryCancellation>,
    request: ExecuteRequest,
    params: Option<Vec<mysql_async::Value>>,
    mode: SplitMode,
}

/// 执行查询并服务后续 `Fetch`。返回 `true` 表示会话应关闭。
#[allow(clippy::too_many_lines)]
async fn serve_query(
    conn: &mut Conn,
    input: QueryInput,
    reply: oneshot::Sender<Result<ExecutionStart>>,
    receiver: &mut mpsc::Receiver<Command>,
    state: &SharedState,
    control: &ControlPlane,
) -> bool {
    let QueryInput {
        request,
        params,
        mode,
        cancel,
    } = input;

    if request.timeout.is_some() {
        // 单次执行超时尚未实现：显式拒绝，而不是静默忽略（AGENTS.md §6.2）。
        let _ = reply.send(Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "The MariaDB driver does not implement a per-execution timeout",
        )));
        return false;
    }
    // 多语句脚本（#188）：整段直发、服务端切分，走 `serve_script` 急执行 + 缓冲。
    // 扫描器只用来判定「是否脚本」与产出语句段（摘要 / 逐条守卫），不改写 SQL。
    let segments = split_statements(&request.sql, mode);
    let is_script = segments.len() > 1;
    if is_script && params.is_some() {
        // 二进制协议 COM_STMT_EXECUTE 一次只执行一条语句：参数化脚本显式拒绝，
        // 保留 #188 之前对这一组合的拒绝语义。
        let _ = reply.send(Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "Parameterized execution does not support scripts containing multiple statements",
        )));
        return false;
    }

    // 事务守卫：会隐式提交的语句在发送前拒绝（绝不让服务端把事务静默提交），
    // 已经不可用的事务也不接受新语句。
    match state.transaction() {
        TransactionState::Active { .. } => {
            if Engine::on(conn) == Engine::MySql
                && let Some(reason) =
                    crate::sql::mysql_transaction_refusal(&request.sql, &segments, mode)
            {
                let _ = reply.send(Err(implicit_commit_error(reason)));
                return false;
            }
            if is_script {
                // 逐条套用：整段直发后无法在 DDL 执行前再拦截，必须在发送前
                // 检查每一段，任何一条会隐式提交就整段拒绝（#188）。
                for segment in &segments {
                    if let Some(statement) = implicit_commit_statement(segment) {
                        let _ = reply.send(Err(implicit_commit_error(statement)));
                        return false;
                    }
                }
            } else if let Some(statement) = implicit_commit_statement(&request.sql) {
                let _ = reply.send(Err(implicit_commit_error(statement)));
                return false;
            }
        }
        TransactionState::Failed { .. } => {
            let _ = reply.send(Err(transaction_failed_error()));
            return false;
        }
        TransactionState::Lost { .. } => {
            let _ = reply.send(Err(transaction_lost_error()));
            return false;
        }
        TransactionState::None => {}
    }

    if cancel.as_ref().is_some_and(QueryCancellation::is_cancelled) || state.is_cancelled() {
        state.clear_active();
        let _ = reply.send(Err(cancelled_error()));
        return false;
    }

    if is_script {
        // 段借用着 request.sql：先拷贝出来，脚本路径整体接管 request。
        let segments: Vec<String> = segments
            .iter()
            .map(|segment| (*segment).to_owned())
            .collect();
        return serve_script(conn, request, segments, reply, receiver, state, control).await;
    }

    let limit = batch_limit(request.max_rows);

    // 两种协议返回不同的 `QueryResult` 类型（文本 / 二进制），因此分别取结果，
    // 取得之后统一交给 `serve_result`：游标、分批、取消路径只有一份实现。
    match params {
        None => {
            let candidate = if let Some(session_id) = state.session_id {
                crate::query_edit::prepare(conn, session_id, &request.sql).await
            } else {
                None
            };
            let (candidate, owns_read) = prepare_query_edit(conn, state, candidate).await;
            let mut release = None;
            let close = if state.is_cancelled() {
                let _ = reply.send(Err(cancelled_error()));
                state.clear_active();
                false
            } else {
                let started = Instant::now();
                match conn.query_iter(&request.sql).await {
                    Ok(result) => {
                        state.invalidate_catalog_after_statement(&request.sql);
                        serve_result(
                            result,
                            &request,
                            ResultRead {
                                limit,
                                candidate,
                                release: &mut release,
                            },
                            started,
                            reply,
                            receiver,
                            state,
                        )
                        .await
                    }
                    Err(error) => {
                        fail_query(error, reply, state);
                        false
                    }
                }
            };
            finish_result(conn, state, control, owns_read, release).await || close
        }
        Some(params) => {
            let mut release = None;
            let started = Instant::now();
            let close = match conn.exec_iter(&request.sql, params).await {
                Ok(result) => {
                    state.invalidate_catalog_after_statement(&request.sql);
                    serve_result(
                        result,
                        &request,
                        ResultRead {
                            limit,
                            candidate: None,
                            release: &mut release,
                        },
                        started,
                        reply,
                        receiver,
                        state,
                    )
                    .await
                }
                Err(error) => {
                    fail_query(error, reply, state);
                    false
                }
            };
            finish_result(conn, state, control, false, release).await || close
        }
    }
}

type EditCandidate = (
    sqarvo_sql_analysis::DirectProjection,
    sqarvo_driver_api::QueryEditTarget,
);
enum CursorRelease {
    Close(oneshot::Sender<Result<()>>),
    Cancelled { kill_acknowledged: bool },
}

struct ResultRead<'a> {
    limit: usize,
    candidate: Option<EditCandidate>,
    release: &'a mut Option<CursorRelease>,
}

async fn prepare_query_edit(
    conn: &mut Conn,
    state: &SharedState,
    candidate: Option<EditCandidate>,
) -> (Option<EditCandidate>, bool) {
    let Some(candidate) = candidate else {
        return (None, false);
    };
    if !crate::query_edit::can_prove(conn, &candidate.1).await {
        return (None, false);
    }
    let owns_read = match state.transaction() {
        TransactionState::Active {
            read_only: false, ..
        } => false,
        TransactionState::None => {
            if crate::query_edit::verify_autocommit(conn).await.is_err()
                || conn
                    .query_drop("START TRANSACTION READ ONLY")
                    .await
                    .is_err()
            {
                return (None, false);
            }
            true
        }
        _ => return (None, false),
    };
    (
        crate::query_edit::lock_source(conn, candidate).await,
        owns_read,
    )
}

async fn finish_result(
    conn: &mut Conn,
    state: &SharedState,
    control: &ControlPlane,
    owns_read: bool,
    release: Option<CursorRelease>,
) -> bool {
    // End the cancellation generation before issuing private cleanup SQL.
    state.clear_active();
    drop(control.kill_dispatch.lock().await);
    let result = async {
        if state.retirement.borrow().is_some() {
            return Err(cancelled_error());
        }
        if release.is_some() {
            // Stop the server-side producer before releasing its pending packets.
            // The read is on this actor's connection, so a new statement cannot be killed.
            if !matches!(
                release,
                Some(CursorRelease::Cancelled {
                    kill_acknowledged: true
                })
            ) {
                control.kill_query().await?;
            }
            control.settle_killed(confirm_drained(conn)).await??;
        }
        if owns_read {
            // End only our private read transaction, never the user's explicit transaction.
            if let Err(error) = conn.query_drop("COMMIT AND NO CHAIN NO RELEASE").await {
                if !crate::error::is_query_interrupted(&error) {
                    return Err(map_error(
                        error,
                        "Failed to release the proof read transaction",
                    ));
                }
                conn.query_drop("COMMIT AND NO CHAIN NO RELEASE")
                    .await
                    .map_err(|error| {
                        map_error(
                            error,
                            "Failed to finish the interrupted proof read transaction",
                        )
                    })?;
            }
        }
        Ok(())
    }
    .await;
    if let Err(error) = &result {
        note_transaction_failure(state, error);
    }
    let failed = result.is_err();
    if let Some(CursorRelease::Close(reply)) = release {
        let _ = reply.send(result);
    }
    failed
}

async fn confirm_drained(conn: &mut Conn) -> Result<()> {
    if let Err(error) = conn.ping().await {
        if !crate::error::is_query_interrupted(&error) {
            return Err(map_error(
                error,
                "Failed to confirm cursor release on the MariaDB connection",
            ));
        }
        conn.ping().await.map_err(|error| {
            map_error(error, "Failed to confirm the interrupted cursor release")
        })?;
    }
    Ok(())
}

/// 语句发送失败：记录事务失败信号、回错误、清活跃查询。
fn fail_query(
    error: mysql_async::Error,
    reply: oneshot::Sender<Result<ExecutionStart>>,
    state: &SharedState,
) {
    let error = map_error(error, "Failed to execute MariaDB statement");
    note_transaction_failure(state, &error);
    let _ = reply.send(Err(error));
    state.clear_active();
}

/// 多语句脚本（#188，ADR 0006 修订）：整段直发 + 顺序急执行 + 全量内存缓冲。
///
/// 切分由服务端完成（`CLIENT_MULTI_STATEMENTS` 固定开启）：驱动把整段 SQL
/// 原样 `query_iter`，再用 `QueryResult::stream()` 按序消费每个结果集
/// （每次调用推进到下一结果集；写语句是空列流）。`segments` 只用于摘要与
/// 逐条守卫，不参与执行。
///
/// 语义对齐 SQLite（#187）：
/// - 每语句结果集全部行缓冲，合计超 `MULTI_STATEMENT_ROW_BUDGET` →
///   `resource_exhausted` + `query.script_too_large`；
/// - 遇错即停：保留驱动分类 + `StatementFailure`，不回滚、丢弃已缓冲结果集，
///   剩余语句不执行（服务端出错即中止脚本）；
/// - `first_batch` = 第一个结果集的首批；`fetch(statement_index, page_token)`
///   从缓冲续拉，序号越界 `invalid_argument`；
/// - 取消：语句间隙 / 读块间隙查取消标志，当前语句走既有 KILL QUERY 通道。
///
/// 返回 `true` 表示会话应关闭。
#[allow(clippy::too_many_lines)]
async fn serve_script(
    conn: &mut Conn,
    request: ExecuteRequest,
    segments: Vec<String>,
    reply: oneshot::Sender<Result<ExecutionStart>>,
    receiver: &mut mpsc::Receiver<Command>,
    state: &SharedState,
    control: &ControlPlane,
) -> bool {
    let query_id = request.query_id;
    let limit = batch_limit(request.max_rows);

    // 整段直发：服务端切分并按序执行。首条语句的头部错误（语法错误等）
    // 在这里直接浮出，此时还没有任何语句执行成功。
    let mut result = match conn.query_iter(&request.sql).await {
        Ok(result) => result,
        Err(error) => {
            let error = map_error(error, "Failed to execute MariaDB statement");
            note_transaction_failure(state, &error);
            let _ = reply.send(Err(script_error(error, 0)));
            state.clear_active();
            return false;
        }
    };

    let mut summaries: Vec<StatementSummary> = Vec::with_capacity(segments.len());
    let mut buffers: Vec<Vec<sqarvo_driver_api::Row>> = Vec::with_capacity(segments.len());
    let mut total_rows: u64 = 0;
    let mut first_result_index: Option<u32> = None;

    for (position, segment) in segments.iter().enumerate() {
        let index = u32::try_from(position).unwrap_or(u32::MAX);
        // 语句间隙查取消标志：当前语句走既有 KILL QUERY 通道，
        // 未读的剩余结果集排空后再回取消错误。
        if state.is_cancelled() {
            abandon_script(result, control).await;
            let _ = reply.send(Err(cancelled_error()));
            state.clear_active();
            return false;
        }
        // 用户自己写的 `USE` 会改会话当前库：逐段失效缓存（ADR 0030 第 4 条）。
        state.invalidate_catalog_after_statement(segment);

        // 逐语句计时（#238）：每条语句在这里各起一次时钟，上一条的结果集已在上
        // 一轮排空/读完，所以本条不会把「等待上一条」算进自己的耗时。
        // 边界说明：整段是一次直发，服务端可能在上一条排空时就把本条的结果头推进
        // 了客户端缓冲，此时 `stream()` 立即返回、耗时偏小——偏差方向只有低估，
        // 不会把别的语句的时间记到本条。
        let started = Instant::now();

        let mut stream = match result.stream::<MyRow>().await {
            Ok(Some(stream)) => stream,
            Ok(None) => {
                // 服务端结果集数量与扫描段数不一致（口径应一致）：
                // 显式报错，不伪造摘要。
                let _ = reply.send(Err(Error::internal(
                    "The number of MariaDB script result sets does not match the number of statements",
                )));
                state.clear_active();
                return false;
            }
            Err(error) => {
                // 第 index 条的头部错误：mysql_async 把非首条的 ERR 存为
                // pending error，在下一次 stream() 浮出，归属即当前序号。
                let error = stream_error(error, state);
                note_transaction_failure(state, &error);
                let _ = reply.send(Err(script_error(error, index)));
                state.clear_active();
                return false;
            }
        };
        let columns = stream.columns();
        let has_result_set = !columns.is_empty();
        let mut summary = StatementSummary {
            index,
            sql_preview: sql_preview(segment),
            columns: Vec::new(),
            rows_affected: None,
            has_result_set,
            elapsed: None,
        };

        if has_result_set {
            let (metas, plans) = map_columns(&columns);
            summary.columns = metas;
            let mut buffer: Vec<sqarvo_driver_api::Row> = Vec::new();
            let mut pending = None;
            loop {
                // 读块间隙查取消：大结果集不一次读到底。
                if state.is_cancelled() {
                    drop(stream);
                    abandon_script(result, control).await;
                    let _ = reply.send(Err(cancelled_error()));
                    state.clear_active();
                    return false;
                }
                match read_rows(
                    &mut stream,
                    &plans,
                    SCRIPT_READ_CHUNK,
                    pending.take(),
                    state,
                )
                .await
                {
                    Ok((chunk, more, next_pending)) => {
                        // 首批已可读即该语句终态：固定耗时，后续读块是结果集消费。
                        if summary.elapsed.is_none() {
                            summary.elapsed = Some(started.elapsed());
                        }
                        total_rows = total_rows
                            .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
                        buffer.extend(chunk);
                        pending = next_pending;
                        if total_rows > MULTI_STATEMENT_ROW_BUDGET {
                            drop(stream);
                            abandon_script(result, control).await;
                            let _ = reply.send(Err(script_too_large(index)));
                            state.clear_active();
                            return false;
                        }
                        if !more {
                            break;
                        }
                    }
                    Err(error) => {
                        // 行读取错误（含 KILL 的 1317 / 超时的 3024）：
                        // 错误已从连接消费，无需排空；丢弃缓冲、剩余不执行。
                        note_transaction_failure(state, &error);
                        let _ = reply.send(Err(script_error(error, index)));
                        state.clear_active();
                        return false;
                    }
                }
            }
            if first_result_index.is_none() {
                first_result_index = Some(index);
            }
            buffers.push(buffer);
        } else {
            // 写语句（INSERT/DDL 等）：空列流，只取 affected_rows。
            // 消费空流以推进到下一结果集（末次 next 会读下一语句头部，
            // 其 ERR 存为 pending error，归属下一序号）。
            summary.rows_affected = Some(stream.affected_rows());
            // update count 已知即终态（#238）：排空空流之前固定耗时，
            // 免得把「读下一条语句头部」的等待算进本条。
            summary.elapsed = Some(started.elapsed());
            while let Some(item) = stream.next().await {
                if let Err(error) = item {
                    let error = stream_error(error, state);
                    note_transaction_failure(state, &error);
                    let _ = reply.send(Err(script_error(error, index)));
                    state.clear_active();
                    return false;
                }
            }
            buffers.push(Vec::new());
        }
        summaries.push(summary);
    }

    // Script summaries have one slot per SQL segment. A stored procedure may
    // produce extra sets, so confirm the native command has reached its end
    // before exposing these summaries or disabling out-of-band cancellation.
    if let Err(error) = confirm_result_end(&mut result, state).await {
        let _ = reply.send(Err(error));
        state.clear_active();
        return true;
    }

    // first_batch：第一个结果集的首批（批量大小沿用既有 max_rows 语义）；
    // 全是写语句时为 None，对齐既有单语句写行为。
    // A result with columns needs one delivery even if its buffer is empty.
    let mut pending_results: Vec<bool> = summaries.iter().map(|item| item.has_result_set).collect();
    let mut delivered = vec![0usize; buffers.len()];
    let first_batch = first_result_index.map(|statement_index| {
        let position = usize::try_from(statement_index).unwrap_or(usize::MAX);
        let buffer = &buffers[position];
        let end = buffer.len().min(limit);
        delivered[position] = end;
        let has_more = end < buffer.len();
        pending_results[position] = has_more;
        ResultBatch {
            statement_index,
            rows: buffer[..end].to_vec(),
            next_cursor: has_more.then(|| end.to_string()),
            has_more,
        }
    });
    // Both the statement and native connection I/O are complete before publishing
    // the buffered page. A late KILL must not retire the user's ongoing transaction.
    state.buffered_results.store(true, Ordering::SeqCst);
    if reply
        .send(Ok(ExecutionStart {
            statements: summaries,
            first_batch,
            edit_target: None,
        }))
        .is_err()
    {
        state.clear_active();
        return false;
    }
    if !pending_results.iter().any(|pending| *pending) {
        state.clear_active();
        return false;
    }
    loop {
        let Some(command) = receiver.recv().await else {
            state.clear_active();
            return true;
        };
        match command {
            Command::Close { reply } => {
                let _ = reply.send(());
                state.clear_active();
                return true;
            }
            Command::SettleCancelledCursor(_) => {}
            Command::CloseQuery {
                query_id: requested,
                reply,
            } => {
                if requested == query_id {
                    let _ = reply.send(Ok(()));
                    state.clear_active();
                    return false;
                }
                let _ = reply.send(Err(query_not_found("The query does not exist")));
            }
            Command::Execute { reply, .. } | Command::ExecuteParameterized { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "The current session already has an in-flight query. Finish reading or close it first",
                )));
            }
            Command::Begin { reply, .. }
            | Command::Commit { reply, .. }
            | Command::Rollback { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before performing a transaction operation",
                )));
            }
            Command::CheckInsert { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before checking an insert target",
                )));
            }
            Command::InspectDdl { reply, .. } => {
                let _ = reply.send(Err(crate::ddl::unsupported()));
            }
            Command::ExecuteDdl { reply, .. } => {
                let _ = reply.send(sqarvo_driver_api::ddl::Acknowledgment::Rejected(
                    crate::ddl::unsupported(),
                ));
            }
            Command::Schema { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before using the structure service",
                )));
            }
            Command::Metadata { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before reading metadata",
                )));
            }
            Command::TableData { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before browsing table data",
                )));
            }
            Command::SessionContext { reply } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before reading the database context",
                )));
            }
            Command::UseCatalog { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before switching databases",
                )));
            }
            Command::Fetch {
                query_id: requested,
                statement_index,
                cursor,
                max_rows,
                reply,
            } => {
                if state.is_cancelled() {
                    let _ = reply.send(Err(cancelled_error()));
                    state.clear_active();
                    return false;
                }
                if requested != query_id {
                    let _ = reply.send(Err(query_not_found("Query or statement does not exist")));
                    continue;
                }
                let position = usize::try_from(statement_index).unwrap_or(usize::MAX);
                let Some(buffer) = buffers.get(position) else {
                    let _ = reply.send(Err(Error::invalid_argument(
                        STATEMENT_INDEX_INVALID,
                        "Statement index is out of range",
                    )));
                    continue;
                };
                // 游标即「已交付行数」；首批未交付时允许无游标续拉（对齐 SQLite）。
                let expected = delivered[position];
                let start = match cursor.as_deref() {
                    None if expected == 0 => 0,
                    Some(text) if text.parse::<usize>().ok() == Some(expected) => expected,
                    _ => {
                        let _ = reply.send(Err(Error::invalid_argument(
                            CURSOR_INVALID,
                            "The pagination cursor does not match the current query",
                        )));
                        continue;
                    }
                };
                let fetch_limit = batch_limit(Some(max_rows));
                let end = buffer.len().min(start.saturating_add(fetch_limit));
                let has_more = end < buffer.len();
                delivered[position] = end;
                pending_results[position] = has_more;
                let _ = reply.send(Ok(ResultBatch {
                    statement_index,
                    rows: buffer[start..end].to_vec(),
                    next_cursor: has_more.then(|| end.to_string()),
                    has_more,
                }));
                if !pending_results.iter().any(|pending| *pending) {
                    state.clear_active();
                    return false;
                }
            }
        }
    }
}

/// Confirm the native response reached its terminal packet. The public query
/// API represents one result per SQL statement and cannot label extra sets.
async fn confirm_result_end<P>(
    result: &mut mysql_async::QueryResult<'_, '_, P>,
    state: &SharedState,
) -> Result<()>
where
    P: mysql_async::prelude::Protocol + Unpin,
{
    let error = match result.stream::<MyRow>().await {
        Ok(None) => return Ok(()),
        Ok(Some(_)) => Error::new(
            ErrorCode::from_static("query.result_set_mismatch"),
            ErrorCategory::Unavailable,
            "The database returned additional result sets and the command outcome cannot be verified",
        ),
        Err(error) => stream_error(error, state),
    };
    note_transaction_failure(state, &error);
    state.retire(Retirement::Query);
    Err(error)
}

/// 脚本执行错误附加失败位置（#188，口径对齐 SQLite #187）。
///
/// 取消保留既有 `QUERY_CANCELLED` 语义（不附位置）；其它错误保留驱动分类，
/// 只附 `StatementFailure`。遇错即停时 `completed_statements` 等于失败序号：
/// 前 k 条已成功、第 k 条（0 起）失败。
fn script_error(error: Error, index: u32) -> Error {
    if error.code() == ErrorCode::QUERY_CANCELLED {
        return error;
    }
    error.with_statement_failure(StatementFailure {
        failed_index: index,
        completed_statements: index,
    })
}

/// 脚本中途放弃（取消 / 超预算）：先走既有 KILL QUERY 通道停服务端，
/// 再排空连接上未读的剩余结果集，避免残留泄漏进下一条命令。
///
/// KILL 后服务端中止脚本：剩余只有当前语句的部分行与中断错误。
/// 排空错误一律吞掉——调用方已经收到取消 / 预算错误。KILL 与语句切换
/// 存在固有竞态（同单语句取消路径）：KILL 恰好落在两条语句之间时打空，
/// 排空可能多读几条已开始的语句，这是 KILL 取消的既有语义。
async fn abandon_script(
    result: mysql_async::QueryResult<'_, '_, mysql_async::TextProtocol>,
    control: &ControlPlane,
) {
    if control.kill_query().await.is_ok() {
        let _ = control.settle_killed(result.drop_result()).await;
    }
}

/// 空串表示没有默认库，其余值保留服务端返回的原始标识符。
fn normalize_catalog(raw: Option<String>) -> Option<String> {
    raw.filter(|name| !name.is_empty())
}

/// 读服务端的 `DATABASE()` 并刷新缓存（ADR 0030）。
async fn read_current_catalog(conn: &mut Conn, state: &SharedState) -> Result<Option<String>> {
    let row = conn
        .query_first::<Option<String>, _>("SELECT DATABASE()")
        .await
        .map_err(|error| map_error(error, "Failed to read the current MariaDB database"))?;
    let current = normalize_catalog(row.flatten());
    state.set_catalog_cache(CatalogCache::Known(current.clone()));
    Ok(current)
}

/// 读取会话的库上下文（`ConnectionService.GetSessionContext`）。
async fn read_session_context(conn: &mut Conn, state: &SharedState) -> Result<SessionContext> {
    // Read the lexer settings and live database in the same physical session. A
    // legacy or restricted server can still report its catalog independently.
    let observation = conn
        .query_first::<(Option<String>, Option<String>, Option<String>), _>(
            "SELECT DATABASE(), @@SESSION.sql_mode, @@SESSION.character_set_client",
        )
        .await;
    let (current, sql_mode, transaction_open) = match observation {
        Ok(Some((catalog, sql_mode, charset))) => {
            let current = normalize_catalog(catalog);
            state.set_catalog_cache(CatalogCache::Known(current.clone()));
            let utf8 = matches!(charset.as_deref(), Some("utf8mb4" | "utf8mb3" | "utf8"));
            let transaction_open = Engine::on(conn).transaction_open(conn).await.ok();
            (current, sql_mode.filter(|_| utf8), transaction_open)
        }
        _ => (read_current_catalog(conn, state).await?, None, None),
    };
    Ok(SessionContext {
        default_catalog: current,
        catalog_kind: CatalogKind::Database,
        sql_mode,
        transaction_open,
    })
}

/// 把这条会话切到 `target` 库（ADR 0030 第 3 / 4 / 5 / 6 条）。
///
/// 顺序有意：先看缓存能不能直接判定「已经是目标库」（幂等、也不受事务限制），
/// 再看事务，最后才决定要不要重读与发 `USE`。
/// 切换失败原样返回分类错误，**不回落**旧库——回落等于让语句落到用户没选的库上。
async fn switch_catalog(conn: &mut Conn, state: &SharedState, target: &str) -> Result<()> {
    if target.is_empty() {
        // 空串的语义是「不改变会话当前库」：调用方本不该发这条命令，按幂等处理。
        return Ok(());
    }
    if matches!(state.catalog_cache(), CatalogCache::Known(Some(current)) if current == target) {
        return Ok(());
    }
    // 事务打开时不切库：不静默忽略，也不隐式提交用户事务。
    if !matches!(state.transaction(), TransactionState::None) {
        return Err(catalog_switch_in_transaction());
    }
    let current = match state.catalog_cache() {
        CatalogCache::Known(current) => current,
        // 缓存不可信（连接时没读到，或用户执行过 `USE`）：先问服务端，不靠猜。
        CatalogCache::Unknown => read_current_catalog(conn, state).await?,
    };
    if current.as_deref() == Some(target) {
        return Ok(());
    }
    // The bookkeeping above also covers failed managed transactions. SQL issued
    // directly by the user can open a transaction outside that bookkeeping.
    if Engine::on(conn).transaction_open(conn).await? {
        return Err(catalog_switch_in_transaction());
    }
    conn.query_drop(format!("USE {}", crate::metadata::quote_identifier(target)))
        .await
        .map_err(|error| map_error(error, "Failed to switch MariaDB databases"))?;
    state.set_catalog_cache(CatalogCache::Known(Some(target.to_owned())));
    Ok(())
}

/// 服务 `QueryResult` 的首批与后续 `Fetch`。
///
/// 泛型只为让文本协议与参数化（二进制协议）共用同一条游标与取消路径。
/// `started` 是语句下发前起的单调时钟（#238）：有结果集时耗时算到首批可读，
/// 写语句算到 update count 已知。
#[allow(clippy::too_many_lines)]
async fn serve_result<'a, 't: 'a, P>(
    mut result: mysql_async::QueryResult<'a, 't, P>,
    request: &ExecuteRequest,
    read: ResultRead<'_>,
    started: Instant,
    reply: oneshot::Sender<Result<ExecutionStart>>,
    receiver: &mut mpsc::Receiver<Command>,
    state: &SharedState,
) -> bool
where
    // `stream()` 还要求协议标记 `Unpin`（`TextProtocol` / `BinaryProtocol` 都是零大小类型）。
    P: mysql_async::prelude::Protocol + Unpin,
{
    let ResultRead {
        limit,
        candidate,
        release,
    } = read;
    let query_id = request.query_id;

    // 空列表示该语句本来就不产生行（INSERT/DDL 等）。
    let columns = result.columns().filter(|columns| !columns.is_empty());
    let Some(columns) = columns else {
        let affected = result.affected_rows();
        if let Err(error) = result.next().await {
            let error = stream_error(error, state);
            note_transaction_failure(state, &error);
            let _ = reply.send(Err(error));
            state.clear_active();
            return false;
        }
        if let Err(error) = confirm_result_end(&mut result, state).await {
            let _ = reply.send(Err(error));
            state.clear_active();
            return true;
        }
        let summary = StatementSummary {
            index: 0,
            sql_preview: sql_preview(&request.sql),
            columns: Vec::new(),
            rows_affected: Some(affected),
            has_result_set: false,
            elapsed: Some(started.elapsed()),
        };
        let _ = reply.send(Ok(ExecutionStart::single(summary, None)));
        state.clear_active();
        return false;
    };

    let edit_target = crate::query_edit::prove(candidate, &columns);
    let (metas, plans) = map_columns(&columns);
    let mut summary = StatementSummary {
        index: 0,
        sql_preview: sql_preview(&request.sql),
        columns: metas.clone(),
        rows_affected: None,
        has_result_set: true,
        elapsed: None,
    };

    let mut stream = match result.stream::<MyRow>().await {
        Ok(Some(stream)) => stream,
        Ok(None) => {
            // 没有行流：终态同样已确立，耗时照实上报而不留空。
            summary.elapsed = Some(started.elapsed());
            let _ = reply.send(Ok(ExecutionStart::single(summary, None)));
            state.clear_active();
            return false;
        }
        Err(error) => {
            let error = map_error(error, "Failed to read the MariaDB result set");
            note_transaction_failure(state, &error);
            let _ = reply.send(Err(error));
            state.clear_active();
            return false;
        }
    };

    let (rows, has_more, mut pending) =
        match read_rows(&mut stream, &plans, limit, None, state).await {
            Ok(batch) => batch,
            Err(error) => {
                note_transaction_failure(state, &error);
                let _ = reply.send(Err(error));
                state.clear_active();
                return false;
            }
        };
    // 首批已可读 = 该语句终态已确立；后续取批属于结果集消费，不再累加。
    summary.elapsed = Some(started.elapsed());
    // 取消可能在首批发完前到达而 KILL 恰好落空（查询尚未在服务端注册）；
    // 此时以已记录的取消状态为准，不把结果当成成功交付。
    if has_more && state.is_cancelled() {
        *release = Some(CursorRelease::Cancelled {
            kill_acknowledged: false,
        });
        let _ = reply.send(Err(cancelled_error()));
        return false;
    }

    let mut rows_read = u64::try_from(rows.len()).unwrap_or(u64::MAX);
    let first_batch = ResultBatch {
        statement_index: 0,
        rows,
        next_cursor: has_more.then(|| rows_read.to_string()),
        has_more,
    };
    if !has_more {
        drop(stream);
        let terminal = confirm_result_end(&mut result, state).await;
        let failed = terminal.is_err();
        let response = if state.is_cancelled() {
            Err(cancelled_error())
        } else {
            terminal.map(|()| ExecutionStart {
                edit_target,
                ..ExecutionStart::single(summary, Some(first_batch))
            })
        };
        let _ = reply.send(response);
        state.clear_active();
        return failed;
    }
    state.set_cursor_open();
    if reply
        .send(Ok(ExecutionStart {
            edit_target,
            ..ExecutionStart::single(summary, Some(first_batch))
        }))
        .is_err()
    {
        // 调用方放弃该查询：释放游标。
        state.clear_active();
        return false;
    }
    loop {
        let Some(command) = receiver.recv().await else {
            state.clear_active();
            return true;
        };
        match command {
            Command::Close { reply } => {
                let _ = reply.send(());
                state.clear_active();
                return true;
            }
            Command::SettleCancelledCursor(ticket) => {
                if state
                    .active()
                    .is_some_and(|active| Arc::ptr_eq(&active, &ticket))
                {
                    state.remember_cancelled_cursor(query_id);
                    *release = Some(CursorRelease::Cancelled {
                        kill_acknowledged: true,
                    });
                    return false;
                }
            }
            Command::CloseQuery {
                query_id: requested,
                reply,
            } => {
                if requested == query_id {
                    *release = Some(CursorRelease::Close(reply));
                    return false;
                }
                let _ = reply.send(Err(query_not_found("The query does not exist")));
            }
            Command::Execute { reply, .. } | Command::ExecuteParameterized { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "The current session already has an in-flight query. Finish reading or close it first",
                )));
            }
            // 未读完的结果集仍在连接上，此时切换事务会与游标交错；
            // 显式拒绝，让调用方先读完或关闭游标。
            Command::Begin { reply, .. }
            | Command::Commit { reply, .. }
            | Command::Rollback { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before performing a transaction operation",
                )));
            }
            // 未读完的结果集仍在连接上，此时发元数据查询会与游标交错。
            Command::CheckInsert { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before checking an insert target",
                )));
            }
            Command::InspectDdl { reply, .. } => {
                let _ = reply.send(Err(crate::ddl::unsupported()));
            }
            Command::ExecuteDdl { reply, .. } => {
                let _ = reply.send(sqarvo_driver_api::ddl::Acknowledgment::Rejected(
                    crate::ddl::unsupported(),
                ));
            }
            Command::Schema { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before using the structure service",
                )));
            }
            Command::Metadata { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before reading metadata",
                )));
            }
            // 浏览要发自己的 SELECT，同样必须等游标读完。
            Command::TableData { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before browsing table data",
                )));
            }
            // 库上下文 / 切库都要在连接上发语句（`SELECT DATABASE()` / `USE`），
            // 游标未读完时同样会交错（ADR 0030）。
            Command::SessionContext { reply } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before reading the database context",
                )));
            }
            Command::UseCatalog { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    QUERY_ACTIVE,
                    "Finish reading or close the current result set before switching databases",
                )));
            }
            Command::Fetch {
                query_id: requested,
                statement_index,
                cursor,
                max_rows,
                reply,
            } => {
                if requested != query_id || statement_index != 0 {
                    let _ = reply.send(Err(query_not_found("Query or statement does not exist")));
                    continue;
                }
                if state.is_cancelled() {
                    *release = Some(CursorRelease::Cancelled {
                        kill_acknowledged: false,
                    });
                    let _ = reply.send(Err(cancelled_error()));
                    return false;
                }
                let expected = rows_read.to_string();
                if cursor.as_deref() != Some(expected.as_str()) {
                    let _ = reply.send(Err(Error::invalid_argument(
                        CURSOR_INVALID,
                        "The pagination cursor does not match the current query",
                    )));
                    continue;
                }

                let limit = batch_limit(Some(max_rows));
                state.fetch_active.store(true, Ordering::SeqCst);
                let outcome = if state.is_cancelled() {
                    Err(cancelled_error())
                } else {
                    read_rows(&mut stream, &plans, limit, pending.take(), state).await
                };
                state.fetch_active.store(false, Ordering::SeqCst);
                if state.is_cancelled() && !matches!(outcome, Ok((_, false, _))) {
                    *release = Some(CursorRelease::Cancelled {
                        kill_acknowledged: false,
                    });
                    let _ = reply.send(Err(cancelled_error()));
                    return false;
                }
                match outcome {
                    Ok((fetched, more, next_pending)) => {
                        rows_read = rows_read
                            .saturating_add(u64::try_from(fetched.len()).unwrap_or(u64::MAX));
                        pending = next_pending;
                        let next_cursor = more.then(|| rows_read.to_string());
                        let batch = ResultBatch {
                            statement_index: 0,
                            rows: fetched,
                            next_cursor,
                            has_more: more,
                        };
                        if !more {
                            drop(stream);
                            let terminal = confirm_result_end(&mut result, state).await;
                            let failed = terminal.is_err();
                            let response = if state.is_cancelled() {
                                Err(cancelled_error())
                            } else {
                                terminal.map(|()| batch)
                            };
                            let _ = reply.send(response);
                            state.clear_active();
                            return failed;
                        }
                        let _ = reply.send(Ok(batch));
                    }
                    Err(error) => {
                        note_transaction_failure(state, &error);
                        let _ = reply.send(Err(error));
                        state.clear_active();
                        return false;
                    }
                }
            }
        }
    }
}

/// 读取一批行；多读一行用于判断 `has_more`，多出的行留作下一批。
async fn read_rows<S>(
    stream: &mut S,
    plans: &[ColumnPlan],
    limit: usize,
    pending: Option<sqarvo_driver_api::Row>,
    state: &SharedState,
) -> Result<(
    Vec<sqarvo_driver_api::Row>,
    bool,
    Option<sqarvo_driver_api::Row>,
)>
where
    S: Stream<Item = std::result::Result<MyRow, mysql_async::Error>> + Unpin,
{
    let mut batch = Vec::with_capacity(limit.saturating_add(1));
    if let Some(row) = pending {
        batch.push(row);
    }
    while batch.len() <= limit {
        match stream.next().await {
            Some(Ok(row)) => batch.push(map_row(&row, plans)),
            Some(Err(error)) => return Err(stream_error(error, state)),
            None => return Ok((batch, false, None)),
        }
    }
    let extra = batch.pop().expect("Read limit+1 rows");
    Ok((batch, true, Some(extra)))
}

fn stream_error(error: mysql_async::Error, state: &SharedState) -> Error {
    if state.is_cancelled() || is_query_interrupted(&error) {
        return cancelled_error().with_source(error);
    }
    map_error(error, "Failed to read the MariaDB result row")
}

fn batch_limit(requested: Option<u32>) -> usize {
    let rows = requested
        .unwrap_or(DEFAULT_BATCH_ROWS)
        .clamp(1, MAX_BATCH_ROWS);
    usize::try_from(rows).unwrap_or(DEFAULT_BATCH_ROWS as usize)
}

#[async_trait::async_trait]
impl DriverSession for MariaDbSession {
    fn table_action_query_identity(
        &self,
        target: &sqarvo_driver_api::QueryEditTarget,
    ) -> Option<u64> {
        crate::query_edit::version_table_id(&target.version)
    }

    fn table_action_domain(&self) -> Option<String> {
        self.table_action_domain.clone()
    }

    fn session_id(&self) -> SessionId {
        self.session_id
    }

    fn explain_format(&self) -> Option<sqarvo_driver_api::driver::ExplainFormat> {
        Some(sqarvo_driver_api::driver::ExplainFormat::Standard)
    }

    fn metadata(&self) -> Option<&dyn sqarvo_driver_api::MetadataProvider> {
        Some(self)
    }

    fn table_data(&self) -> Option<&dyn sqarvo_driver_api::TableDataProvider> {
        Some(self)
    }

    /// 会话当前库由服务端回答（`SELECT DATABASE()`），不是连接配置的回显（ADR 0030）。
    async fn session_context(&self) -> Result<SessionContext> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::SessionContext { reply })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    /// 切库：`USE` 在会话任务里执行，与语句共用同一条连接（ADR 0030）。
    async fn use_catalog(&self, catalog: &str) -> Result<()> {
        self.ensure_open().map_err(Self::classify_worker_loss)?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::UseCatalog {
                catalog: catalog.to_owned(),
                reply,
            })
            .await
            .map_err(|_| Self::worker_exited())?;
        wait.await.map_err(|_| Self::worker_exited())?
    }

    async fn execute(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        self.send_execute(request, None).await
    }

    async fn execute_cancellable(
        &self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<ExecutionStart> {
        self.send_execute(request, Some(cancel))
            .await
            .map_err(Self::classify_worker_loss)
    }

    fn dispatch_script(
        &self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<CommandReply<ExecutionStart>> {
        self.ensure_open()?;
        let receipt = Self::dispatch_command(&self.sender, |reply| Command::Execute {
            request,
            script: true,
            cancel: Some(cancel),
            reply,
        })?;
        Ok(Box::pin(async move {
            receipt.await.map_err(Self::classify_worker_loss)
        }))
    }

    /// MariaDB 驱动已实现参数绑定（#59）：值走协议的绑定参数，不拼进 SQL 文本。
    fn supports_parameterized_statements(&self) -> bool {
        true
    }

    /// MariaDB 驱动已实现多语句脚本（#188）：整段直发 + 顺序缓冲 + 遇错即停。
    fn supports_multiple_statements(&self) -> bool {
        true
    }

    fn dispatch_ddl(&self, request: ExecuteRequest) -> Result<sqarvo_driver_api::ddl::Dispatch> {
        use sqarvo_driver_api::ddl::Acknowledgment;
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .try_send(Command::ExecuteDdl { request, reply })
            .map_err(|_| Self::closed_error())?;
        Ok(Box::pin(async move {
            wait.await
                .unwrap_or_else(|_| Acknowledgment::Unconfirmed(Self::closed_error()))
        }))
    }

    async fn inspect_ddl(
        &self,
        change: sqarvo_driver_api::ddl::Change,
    ) -> Result<sqarvo_driver_api::ddl::Inspection> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::InspectDdl { change, reply })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn schema_field_capabilities(&self) -> Option<sqarvo_driver_api::schema::FieldCapabilities> {
        Some(crate::ddl::field_capabilities(
            self.descending_indexes,
            self.view_preview,
        ))
    }

    async fn schema_snapshot(
        &self,
        target: sqarvo_driver_api::schema::SchemaTarget,
    ) -> Result<sqarvo_driver_api::schema::Snapshot> {
        match self.schema_call(SchemaRequest::Snapshot(target)).await? {
            SchemaReply::Snapshot(snapshot) => Ok(*snapshot),
            _ => Err(Error::internal(
                "MariaDB returned a mismatched structure response",
            )),
        }
    }

    async fn preview_view_data(
        &self,
        request: sqarvo_driver_api::view_preview::Request,
    ) -> Result<sqarvo_driver_api::view_preview::Output> {
        match self.schema_call(SchemaRequest::Preview(request)).await? {
            SchemaReply::Preview(output) => Ok(output),
            _ => Err(Error::internal(
                "MariaDB returned a mismatched preview response",
            )),
        }
    }

    async fn schema_inspect(
        &self,
        change: sqarvo_driver_api::ddl::Change,
    ) -> Result<sqarvo_driver_api::schema::ChangeInspection> {
        match self.schema_call(SchemaRequest::Inspect(change)).await? {
            SchemaReply::Inspection(inspection) => Ok(inspection),
            _ => Err(Error::internal(
                "MariaDB returned a mismatched structure response",
            )),
        }
    }

    async fn schema_apply(
        &self,
        steps: Vec<sqarvo_driver_api::schema::Step>,
        marker: sqarvo_driver_api::schema::RecoveryMarker,
    ) -> Result<sqarvo_driver_api::schema::Execution> {
        self.ensure_open()?;
        let count = steps.len();
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Schema {
                request: SchemaRequest::Apply(steps, marker),
                reply,
            })
            .await
            .map_err(|_| Self::closed_error())?;
        receive_schema_execution(wait, count).await
    }

    fn dispatch_schema_apply(
        &self,
        steps: Vec<sqarvo_driver_api::schema::Step>,
        marker: sqarvo_driver_api::schema::RecoveryMarker,
    ) -> Result<sqarvo_driver_api::schema::Dispatch> {
        self.ensure_open()?;
        let count = steps.len();
        let (reply, wait) = oneshot::channel();
        self.sender
            .try_send(Command::Schema {
                request: SchemaRequest::Apply(steps, marker),
                reply,
            })
            .map_err(|_| Self::closed_error())?;
        Ok(Box::pin(receive_schema_execution(wait, count)))
    }

    async fn schema_recovery_marker(&self) -> Result<sqarvo_driver_api::schema::RecoveryMarker> {
        match self.schema_call(SchemaRequest::RecoveryMarker).await? {
            SchemaReply::RecoveryMarker(marker) => Ok(marker),
            _ => Err(Error::internal(
                "MariaDB returned a mismatched structure response",
            )),
        }
    }

    async fn schema_recovery_stopped(
        &self,
        marker: sqarvo_driver_api::schema::RecoveryMarker,
    ) -> Result<bool> {
        match self
            .schema_call(SchemaRequest::RecoveryStopped(marker))
            .await?
        {
            SchemaReply::RecoveryStopped(stopped) => Ok(stopped),
            _ => Err(Error::internal(
                "MariaDB returned a mismatched structure response",
            )),
        }
    }

    fn ddl_syntax(&self) -> Option<sqarvo_driver_api::ddl::Syntax> {
        Some(crate::ddl::syntax())
    }

    async fn check_native_insert(&self, target: sqarvo_driver_api::InsertTarget) -> Result<bool> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::CheckInsert { target, reply })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn write_dialect(&self) -> Option<sqarvo_driver_api::WriteDialect> {
        Some(match self.engine {
            Engine::MariaDb => sqarvo_driver_api::WriteDialect::MariaDb,
            Engine::MySql => sqarvo_driver_api::WriteDialect::MySql,
        })
    }

    fn quote_identifier(&self, name: &str) -> Option<String> {
        Some(crate::table_data::quote_identifier(name))
    }

    async fn execute_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<ExecutionStart> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::ExecuteParameterized { request, reply })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn dispatch_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<CommandReply<ExecutionStart>> {
        self.ensure_open()?;
        Self::dispatch_command(&self.sender, |reply| Command::ExecuteParameterized {
            request,
            reply,
        })
    }

    async fn fetch(
        &self,
        query_id: &QueryId,
        statement_index: u32,
        cursor: Option<&str>,
        max_rows: u32,
    ) -> Result<ResultBatch> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Fetch {
                query_id: *query_id,
                statement_index,
                cursor: cursor.map(str::to_owned),
                max_rows,
                reply,
            })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    async fn cancel(&self, query_id: &QueryId) -> Result<()> {
        self.ensure_open()?;
        if let Some(ticket) = self.state.request_cancellation(query_id)? {
            self.control.kill_active(&ticket).await?;
            if self.state.cursor_open() {
                let _ = self
                    .sender
                    .send(Command::SettleCancelledCursor(ticket))
                    .await;
            }
        }
        Ok(())
    }

    async fn close_query(&self, query_id: &QueryId) -> Result<()> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::CloseQuery {
                query_id: *query_id,
                reply,
            })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    async fn begin_transaction(&self, options: TransactionOptions) -> Result<TransactionId> {
        self.begin_with_snapshot(options, None).await
    }

    async fn begin_table_snapshot(
        &self,
        object: &ObjectRef,
        options: &BrowseOptions,
    ) -> Result<TransactionId> {
        crate::metadata::validate_session(self.session_id(), object)?;
        self.begin_with_snapshot(
            TransactionOptions {
                isolation: IsolationLevel::RepeatableRead,
                read_only: true,
            },
            Some((object.clone(), options.clone())),
        )
        .await
    }

    fn retire_table_snapshot(&self) {
        self.retire(Retirement::Snapshot);
    }

    fn retire_unsettled_operation(&self) {
        self.retire(Retirement::Query);
    }

    async fn wait_unsettled_operation_retired(&self) -> bool {
        if self.state.retirement.borrow().is_none() {
            return false;
        }
        self.wait_for_actor_exit().await.is_ok()
    }

    async fn wait_table_snapshot_retired(&self) {
        let _ = self.wait_for_actor_exit().await;
    }

    async fn commit_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Commit {
                id: *transaction_id,
                reply,
            })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn dispatch_commit(&self, id: TransactionId) -> Result<CommandReply<()>> {
        self.ensure_open()?;
        Self::dispatch_command(&self.sender, |reply| Command::Commit { id, reply })
    }

    async fn rollback_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.send_rollback(transaction_id, false).await
    }

    async fn rollback_isolated_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.send_rollback(transaction_id, true).await
    }

    async fn abort_isolated(&self) -> bool {
        self.retire(Retirement::Query);
        self.wait_for_actor_exit().await.is_ok()
    }

    async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::SeqCst);
        let native_close = async {
            if self.state.retirement.borrow().is_none() {
                self.close_requested
                    .get_or_init(|| async {
                        // A cancelled close caller can be retried until Close is queued.
                        if !self.sender.is_closed()
                            && let Some(ticket) = self.state.active()
                        {
                            let _ = self.control.kill_active(&ticket).await;
                        }
                        let (reply, _) = oneshot::channel();
                        let _ = self.sender.send(Command::Close { reply }).await;
                    })
                    .await;
            }
            self.wait_for_actor_exit().await
        };
        // A timed-out waiter retains the join handle for a retry. The actor
        // exits only after the native transport closer acknowledges closure.
        if let Ok(result) = tokio::time::timeout(Duration::from_secs(5), native_close).await {
            result?;
        } else {
            self.retire(Retirement::Query);
            tokio::time::timeout(Duration::from_secs(5), self.wait_for_actor_exit())
                .await
                .map_err(|_| {
                    Error::new(
                        ErrorCode::from_static("mariadb.session_close_unconfirmed"),
                        ErrorCategory::Timeout,
                        "Database query transport still closing",
                    )
                })??;
        }

        Ok(())
    }
}

impl MariaDbSession {
    fn retire(&self, retirement: Retirement) {
        self.closed.store(true, Ordering::Release);
        self.state.retire(retirement);
    }

    fn worker_exited() -> Error {
        Error::not_found(ErrorCode::SESSION_NOT_FOUND, "MariaDB query worker exited")
    }

    fn classify_worker_loss(error: Error) -> Error {
        if error.code() == SESSION_CLOSED {
            Self::worker_exited().with_source(error)
        } else {
            error
        }
    }

    async fn send_execute(
        &self,
        request: ExecuteRequest,
        cancel: Option<QueryCancellation>,
    ) -> Result<ExecutionStart> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Execute {
                request,
                script: false,
                cancel,
                reply,
            })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    async fn wait_for_actor_exit(&self) -> Result<()> {
        let mut exit = self.actor_exit.lock().await;
        match &mut *exit {
            ActorExit::Running(actor) => {
                // Keep the handle registered if this waiter is cancelled.
                let result = actor
                    .await
                    .map_err(|error| {
                        Error::internal("The database session task did not shut down successfully")
                            .with_source(error)
                    })
                    .and_then(|result| result);
                *exit = ActorExit::Stopped {
                    confirmed: result.is_ok(),
                };
                result
            }
            ActorExit::Stopped { confirmed: true } => Ok(()),
            ActorExit::Stopped { confirmed: false } => Err(Error::internal(
                "The database transport closure was not confirmed",
            )),
        }
    }

    async fn begin_with_snapshot(
        &self,
        options: TransactionOptions,
        snapshot: Option<(ObjectRef, BrowseOptions)>,
    ) -> Result<TransactionId> {
        self.ensure_open()?;
        if snapshot.is_some() && self.state.active().is_some() {
            return Err(Error::failed_precondition(
                ErrorCode::TRANSACTION_ALREADY_ACTIVE,
                "Close the active query before exporting the table",
            ));
        }
        let id = TransactionId::new();
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Begin {
                id,
                options,
                snapshot,
                reply,
            })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())??;
        Ok(id)
    }

    async fn send_rollback(&self, transaction_id: &TransactionId, require_ack: bool) -> Result<()> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Rollback {
                id: *transaction_id,
                require_ack,
                reply,
            })
            .await
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }
}

impl Drop for MariaDbSession {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            // 无法在 Drop 中 await：尝试非阻塞发送关闭命令，任务会在收到后释放连接。
            let _ = self.sender.try_send(Command::Close {
                reply: oneshot::channel().0,
            });
        }
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;

    #[test]
    fn a_full_queue_refuses_dispatch_without_leaving_a_pending_command() {
        let (sender, mut receiver) = mpsc::channel(1);
        let id = TransactionId::new();
        let first =
            MariaDbSession::dispatch_command(&sender, |reply| Command::Commit { id, reply });
        assert!(first.is_ok());
        let second =
            MariaDbSession::dispatch_command(&sender, |reply| Command::Commit { id, reply });
        let Err(error) = second else {
            panic!("a full queue must refuse the second command");
        };
        assert_eq!(error.code(), ErrorCode::QUERY_LIMIT_REACHED);
        assert!(
            matches!(receiver.try_recv(), Ok(Command::Commit { id: queued, .. }) if queued == id)
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}
