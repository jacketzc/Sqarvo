//! SQLite 会话：专用阻塞线程 + 语句/游标生命周期。
//!
//! 查询执行期间，线程在 `serve_query` 的内层循环中持有 `Statement` 与 `Rows`，
//! 从而避免把二者放进同一个自引用结构；同一会话同时只允许一条在途查询
//! （上层的 `SessionHandle` 也会串行化）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[cfg(windows)]
use crate::table_action::windows_file::Attachments;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, InterruptHandle, OpenFlags, Rows, Statement};
use sqarvo_common::{
    Error, ErrorCategory, ErrorCode, QueryId, Result, SessionId, StatementFailure, TransactionId,
};
use sqarvo_driver_api::ddl::{Change as DdlChange, Inspection as DdlInspection};
use sqarvo_driver_api::driver::{CommandReply, QueryCancellation};
use sqarvo_driver_api::schema::{
    ChangeInspection, Execution, Outcome, RecoveryMarker, SchemaTarget, Snapshot, Step, StepResult,
    StepState,
};
use sqarvo_driver_api::{
    CatalogKind, Cell, ColumnDefault, ColumnMeta, ColumnType, DEFAULT_MAX_CELL_BYTES,
    DriverSession, ExecuteRequest, ExecutionStart, IsolationLevel, MULTI_STATEMENT_ROW_BUDGET,
    ParameterizedExecuteRequest, ResultBatch, SessionContext, StatementSummary, TransactionOptions,
    Value, sql_preview, truncate_text,
};
use tokio::sync::{mpsc, oneshot};

use crate::error::{
    SESSION_CLOSED, SQLITE_CURSOR_INVALID, SQLITE_QUERY_ACTIVE, SQLITE_STATEMENT_INDEX_INVALID,
    map_open_error, map_sqlite_error,
};
use crate::file_identity::FileIdentity;

/// 默认每批行数。
const DEFAULT_BATCH_ROWS: u32 = 200;
/// 单批硬上限（与查询引擎的上限一致，驱动侧再兜底一次）。
const MAX_BATCH_ROWS: u32 = 5_000;
/// 多语句脚本缓冲读取的分块大小：块与块之间检查取消标志与行数预算，
/// 避免一条大结果集把取消与预算检查饿死（#187）。
const SCRIPT_READ_CHUNK: usize = 4_096;

/// 会话线程命令。
enum Command {
    Execute {
        request: ExecuteRequest,
        explain: bool,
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
    CloseQuery {
        query_id: QueryId,
        reply: oneshot::Sender<Result<()>>,
    },
    SessionContext {
        reply: oneshot::Sender<SessionContext>,
    },
    Begin {
        options: TransactionOptions,
        snapshot: Option<sqarvo_driver_api::ObjectRef>,
        reply: oneshot::Sender<Result<TransactionId>>,
    },
    Commit {
        strict: bool,
        transaction_id: TransactionId,
        reply: oneshot::Sender<Result<()>>,
    },
    Rollback {
        transaction_id: TransactionId,
        reply: oneshot::Sender<Result<()>>,
    },
    /// 元数据读取（#45）：与会话查询共用线程，避免第二个连接看不到 `:memory:` 库。
    Metadata {
        request: crate::metadata::MetadataRequest,
        read: Option<sqarvo_driver_api::metadata::MetadataRead>,
        reply: oneshot::Sender<Result<crate::metadata::MetadataReply>>,
    },
    /// 表数据浏览（#46）：与元数据一样在会话连接上执行，读的是同一个快照。
    TableData {
        request: crate::table_data::TableDataRequest,
        reply: oneshot::Sender<Result<crate::table_data::TableDataReply>>,
    },
    InspectDdl {
        change: sqarvo_driver_api::ddl::Change,
        reply: oneshot::Sender<Result<sqarvo_driver_api::ddl::Inspection>>,
    },
    Schema(SchemaCommand),
    Close {
        reply: oneshot::Sender<()>,
    },
}

enum SchemaCommand {
    Preview(
        sqarvo_driver_api::view_preview::Request,
        oneshot::Sender<Result<sqarvo_driver_api::view_preview::Output>>,
    ),
    Read(SchemaTarget, oneshot::Sender<Result<Snapshot>>),
    Inspect(DdlChange, oneshot::Sender<Result<DdlInspection>>),
    Apply(
        Vec<Step>,
        RecoveryMarker,
        oneshot::Sender<Result<Execution>>,
    ),
    Marker(oneshot::Sender<Result<RecoveryMarker>>),
    Stopped(RecoveryMarker, oneshot::Sender<Result<bool>>),
}

impl SchemaCommand {
    fn reject(self, error: Error) {
        match self {
            Self::Preview(_, reply) => {
                let _ = reply.send(Err(error));
            }
            Self::Read(_, reply) => {
                let _ = reply.send(Err(error));
            }
            Self::Inspect(_, reply) => {
                let _ = reply.send(Err(error));
            }
            Self::Apply(_, _, reply) => {
                let _ = reply.send(Err(error));
            }
            Self::Marker(reply) => {
                let _ = reply.send(Err(error));
            }
            Self::Stopped(_, reply) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    fn run(
        self,
        connection: &mut Connection,
        session_id: SessionId,
        uses_file_uri: bool,
        creation: &mut Option<crate::schema::CreationWitness>,
    ) {
        match self {
            Self::Preview(request, reply) => {
                let result = crate::schema::preview::run(connection, &request);
                let _ = reply.send(result);
            }
            Self::Read(target, reply) => {
                if !reply.is_closed() {
                    let _ = reply.send(crate::schema::read(
                        connection,
                        target,
                        uses_file_uri,
                        creation,
                    ));
                }
            }
            Self::Inspect(change, reply) => {
                if !reply.is_closed() {
                    let _ = reply.send(crate::schema::inspect(connection, &change, uses_file_uri));
                }
            }
            Self::Apply(steps, expected, reply) => {
                // The command owns execution even if the reply receiver goes away.
                *creation = None;
                let result = crate::schema::recovery_marker(connection, session_id, uses_file_uri)
                    .and_then(|current| {
                        crate::schema::apply(
                            connection,
                            &steps,
                            &current,
                            &expected,
                            uses_file_uri,
                            creation,
                        )
                    });
                let _ = reply.send(result);
            }
            Self::Marker(reply) => {
                let _ = reply.send(crate::schema::recovery_marker(
                    connection,
                    session_id,
                    uses_file_uri,
                ));
            }
            Self::Stopped(original, reply) => {
                if !reply.is_closed() {
                    let result =
                        crate::schema::recovery_marker(connection, session_id, uses_file_uri)
                            .and_then(|current| {
                                crate::schema::recovery_stopped(
                                    connection,
                                    &current,
                                    &original,
                                    uses_file_uri,
                                )
                            });
                    let _ = reply.send(result);
                }
            }
        }
    }
}

/// 事务在连接上的真实阶段。
///
/// SQLite 会在部分语句错误（写语句被 `sqlite3_interrupt` 打断、磁盘满、IO 错误等）
/// 之后**自动回滚整个事务**，连接回到自动提交模式。簿记必须跟随这个事实，
/// 否则下一次 `COMMIT` 会退化成一次隐式提交空事务，用户以为改动已落库。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransactionPhase {
    /// `BEGIN` 已成功，事务可以继续执行语句。
    Active,
    /// SQLite 已回滚事务，只剩簿记等待 `ROLLBACK` 清除；此阶段只允许回滚。
    Aborted,
}

/// 会话内唯一打开的事务。
#[derive(Debug, Clone, Copy)]
struct OpenTransaction {
    id: TransactionId,
    phase: TransactionPhase,
    /// 只读事务：行编辑必须在进入驱动前被拒绝，不能等 SQLite 报 `SQLITE_READONLY`。
    read_only: bool,
}

impl OpenTransaction {
    fn is_active(self) -> bool {
        self.phase == TransactionPhase::Active
    }
}

/// 会话与执行线程共享的查询状态，用于取消。
struct QueryState {
    #[cfg(windows)]
    attachments: Attachments,
    session_id: SessionId,
    active: Mutex<Option<QueryId>>,
    cancelled: AtomicBool,
    snapshot_retired: AtomicBool,
}

/// SQLite 会话。
///
/// 连接、语句与游标都由专用线程持有；异步侧只通过 channel 发送命令。
pub struct SqliteSession {
    table_action_domain: Option<String>,
    read_only: bool,
    session_id: SessionId,
    sender: mpsc::UnboundedSender<Command>,
    closed: AtomicBool,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
    native_exit: tokio::sync::watch::Receiver<()>,
    interrupt: Arc<InterruptHandle>,
    state: Arc<QueryState>,
}

impl SqliteSession {
    pub(crate) async fn connect(path: String, read_only: bool) -> Result<Self> {
        Self::connect_with_mode(path, read_only, false, None).await
    }

    pub(crate) async fn connect_existing(path: String, read_only: bool) -> Result<Self> {
        Self::connect_with_mode(path, read_only, true, None).await
    }

    pub(crate) async fn connect_selected(
        path: String,
        read_only: bool,
        identity: FileIdentity,
    ) -> Result<Self> {
        Self::connect_with_mode(path, read_only, true, Some(identity)).await
    }

    async fn connect_with_mode(
        path: String,
        read_only: bool,
        existing: bool,
        identity: Option<FileIdentity>,
    ) -> Result<Self> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (ready_sender, ready_receiver) = oneshot::channel();
        let session_id = SessionId::new();
        let state = Arc::new(QueryState {
            #[cfg(windows)]
            attachments: Attachments::default(),
            session_id,
            active: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            snapshot_retired: AtomicBool::new(false),
        });
        let thread_state = Arc::clone(&state);
        let (native_owner, native_exit) = tokio::sync::watch::channel(());

        let join = std::thread::Builder::new()
            .name("sqarvo-sqlite".to_owned())
            .spawn(move || {
                let _native_owner = native_owner;
                let uses_file_uri = path.starts_with("file:");
                let connection = if existing {
                    open_existing_connection(&path, read_only, identity)
                } else {
                    open_connection(&path, read_only)
                };
                let connection = match connection {
                    Ok(connection) => connection,
                    Err(error) => {
                        let _ = ready_sender.send(Err(error));
                        return;
                    }
                };
                let interrupt = Arc::new(connection.get_interrupt_handle());
                let domain = connection.path().and_then(|path| {
                    if path.is_empty() {
                        // A URI can open a named shared-memory database.
                        return (!uses_file_uri).then(|| format!("sqlite-private:{session_id}"));
                    }
                    crate::table_action::file_domain(&connection, "main", path)
                });
                #[cfg(windows)]
                let _alias_guard = match crate::table_action::windows_file::track_session(
                    &connection,
                    domain.is_some(),
                ) {
                    Ok(guard) => guard,
                    Err(error) => {
                        let _ = ready_sender.send(Err(error));
                        return;
                    }
                };
                if ready_sender
                    .send(Ok((Arc::clone(&interrupt), domain)))
                    .is_err()
                {
                    return;
                }
                #[cfg(windows)]
                let owner = Arc::clone(&thread_state);
                #[cfg(windows)]
                let _attachments = owner.attachments.lifetime();
                run_connection(connection, receiver, thread_state, uses_file_uri);
            })
            .map_err(|error| {
                Error::internal("Could not start SQLite session thread").with_source(error)
            })?;

        let (interrupt, table_action_domain) = ready_receiver.await.map_err(|_| {
            Error::internal("SQLite session thread exits before connection completes")
        })??;

        Ok(Self {
            table_action_domain,
            read_only,
            session_id,
            sender,
            closed: AtomicBool::new(false),
            join: Mutex::new(Some(join)),
            native_exit,
            interrupt,
            state,
        })
    }

    fn ensure_open(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::failed_precondition(SESSION_CLOSED, "Session closed"));
        }
        Ok(())
    }

    fn queue_command<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<oneshot::Receiver<Result<T>>> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(build(reply))
            .map_err(|_| Self::closed_error())?;
        Ok(wait)
    }

    /// 把元数据请求交给会话线程执行。只由 [`crate::metadata`] 调用。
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
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    /// 把表数据请求交给会话线程执行。只由 [`crate::table_data`] 调用。
    pub(crate) async fn table_data_call(
        &self,
        request: crate::table_data::TableDataRequest,
    ) -> Result<crate::table_data::TableDataReply> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::TableData { request, reply })
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn send_schema<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<Result<T>>) -> SchemaCommand,
    ) -> Result<oneshot::Receiver<Result<T>>> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Schema(command(reply)))
            .map_err(|_| Self::closed_error())?;
        Ok(wait)
    }

    fn closed_error() -> Error {
        Error::failed_precondition(SESSION_CLOSED, "Session closed")
    }
}

// Keep the actor commands in one dispatch loop so session ownership stays visible.
#[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
fn run_connection(
    connection: Connection,
    mut receiver: mpsc::UnboundedReceiver<Command>,
    state: Arc<QueryState>,
    uses_file_uri: bool,
) {
    // Local drop order keeps an unsettled clear isolated until SQLite has
    // closed the native connection, including on unwind or a dropped reply.
    #[cfg(windows)]
    let mut reservation = None;
    let mut connection = connection;
    let mut transaction: Option<OpenTransaction> = None;
    let mut snapshot_settings = None;
    let mut creation = None;
    loop {
        let Some(command) = receiver.blocking_recv() else {
            return;
        };
        if state.snapshot_retired.load(Ordering::Acquire) {
            return;
        }
        match command {
            Command::SessionContext { reply } => {
                let _ = reply.send(session_context(&connection));
            }
            Command::Close { reply } => {
                // 会话关闭等同断连：显式回滚，不依赖 `Connection` 析构时的隐式回滚。
                let _ = rollback_if_open(&connection, &mut transaction);
                let _ = reply.send(());
                return;
            }
            Command::CloseQuery { reply, .. } => {
                // 空闲状态下没有游标可释放；保持幂等。
                let _ = reply.send(Ok(()));
            }
            Command::Fetch { reply, .. } => {
                let _ = reply.send(Err(Error::not_found(
                    ErrorCode::QUERY_NOT_FOUND,
                    "The current session has no in-flight query",
                )));
            }
            Command::Begin {
                options,
                snapshot,
                reply,
            } => {
                creation = None;
                let result = if let Some(object) = snapshot {
                    start_table_snapshot(
                        &mut connection,
                        &state,
                        &mut snapshot_settings,
                        &mut transaction,
                        options,
                        &object,
                    )
                } else {
                    begin_transaction(&connection, &mut transaction, options)
                };
                if result.is_err()
                    && let Some(settings) = snapshot_settings.take()
                {
                    let cleanup = rollback_if_open(&connection, &mut transaction)
                        .and_then(|()| settings.restore(&mut connection));
                    if let Err(error) = cleanup {
                        let _ = reply.send(Err(Error::failed_precondition(
                            ErrorCode::TRANSACTION_FAILED,
                            "Could not confirm cleanup of the sqlite table snapshot",
                        )
                        .with_source(error)));
                        return;
                    }
                }
                let _ = reply.send(result);
            }
            Command::Commit {
                strict,
                transaction_id,
                reply,
            } => {
                let result =
                    if strict && !write_commit_ready(&connection, transaction, transaction_id) {
                        Err(transaction_aborted())
                    } else {
                        commit_transaction(&connection, &mut transaction, &transaction_id)
                    };
                let _ = reply.send(result);
            }
            Command::Rollback {
                transaction_id,
                reply,
            } => {
                let result = rollback_transaction(&connection, &mut transaction, &transaction_id);
                if let Some(settings) = snapshot_settings.take() {
                    let result = result.and_then(|()| settings.restore(&mut connection));
                    let retire = result.is_err();
                    let _ = reply.send(result);
                    if retire {
                        return;
                    }
                } else {
                    let _ = reply.send(result);
                }
            }
            Command::InspectDdl { change, reply } => {
                let _ = reply.send(crate::ddl::inspect(&connection, &change));
            }
            Command::Schema(command) => {
                if transaction.is_some() || !connection.is_autocommit() {
                    command.reject(crate::schema::active_transaction());
                    continue;
                }
                command.run(
                    &mut connection,
                    state.session_id,
                    uses_file_uri,
                    &mut creation,
                );
                if !connection.is_autocommit() {
                    // An unconfirmed internal transaction must never become
                    // the transaction of a later command on this actor.
                    return;
                }
            }
            Command::Metadata {
                request,
                read,
                reply,
            } => {
                serve_metadata(&connection, &state, request, read.as_ref(), reply);
            }
            Command::TableData { request, reply } => {
                creation = None;
                // 浏览只读、不改事务簿记；行编辑需要知道当前事务的真实阶段与只读性质，
                // 因此把簿记快照交给表数据层，由它决定「在事务内执行」还是
                // 「自己包一层事务」。
                let context = match transaction {
                    None => crate::table_data::EditTransaction::None,
                    Some(open) if open.is_active() => crate::table_data::EditTransaction::Active {
                        read_only: open.read_only,
                    },
                    Some(_) => crate::table_data::EditTransaction::Aborted,
                };
                let result = crate::table_data::handle(
                    &connection,
                    context,
                    request,
                    #[cfg(windows)]
                    &mut reservation,
                );
                if result
                    .as_ref()
                    .is_err_and(|error| error.code() == crate::table_action::OUTCOME_UNKNOWN)
                {
                    let _ = reply.send(result);
                    return;
                }
                #[cfg(windows)]
                drop(reservation.take());
                let _ = reply.send(result);
            }
            Command::Execute {
                request,
                explain,
                script,
                cancel,
                reply,
            } => {
                creation = None;
                if explain && reply.is_closed() {
                    continue;
                }
                if script && snapshot_settings.is_some() {
                    let _ = reply.send(Err(script_requires_idle_session()));
                    continue;
                }
                if execute_statement(
                    &mut connection,
                    request,
                    (&[], explain, script, cancel.as_ref()),
                    reply,
                    &mut receiver,
                    &mut transaction,
                    &state,
                ) {
                    let _ = rollback_if_open(&connection, &mut transaction);
                    return;
                }
            }
            Command::ExecuteParameterized { request, reply } => {
                creation = None;
                // 事务守卫与 `Execute` 完全一致：参数化不是绕过事务状态的旁路。
                let prepared = ExecuteRequest {
                    query_id: request.query_id,
                    sql: request.sql,
                    max_rows: request.max_rows,
                    timeout: request.timeout,
                };
                if execute_statement(
                    &mut connection,
                    prepared,
                    (&request.params, false, false, None),
                    reply,
                    &mut receiver,
                    &mut transaction,
                    &state,
                ) {
                    let _ = rollback_if_open(&connection, &mut transaction);
                    return;
                }
            }
        }
    }
}

fn session_context(connection: &Connection) -> SessionContext {
    SessionContext {
        default_catalog: Some(crate::metadata::MAIN_DATABASE.to_owned()),
        catalog_kind: CatalogKind::Database,
        sql_mode: None,
        transaction_open: Some(!connection.is_autocommit()),
    }
}

fn serve_metadata(
    connection: &Connection,
    state: &QueryState,
    request: crate::metadata::MetadataRequest,
    read: Option<&sqarvo_driver_api::metadata::MetadataRead>,
    reply: oneshot::Sender<Result<crate::metadata::MetadataReply>>,
) {
    if reply.is_closed() {
        return;
    }
    if let Some(read) = read {
        state.cancelled.store(false, Ordering::SeqCst);
        *state
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(read.id());
    }
    let result = if read.is_some_and(sqarvo_driver_api::metadata::MetadataRead::is_cancelled) {
        Err(cancelled_error())
    } else {
        crate::metadata::handle(connection, request)
    };
    if read.is_some() {
        *state
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        state.cancelled.store(false, Ordering::SeqCst);
    }
    let _ = reply.send(result);
}

/// 事务因 SQLite 自动回滚而不可用。
fn transaction_aborted() -> Error {
    Error::failed_precondition(
        ErrorCode::TRANSACTION_FAILED,
        "The database rolled back the transaction. Only rollback is allowed",
    )
}

/// 把簿记对齐到连接的真实状态：事务期间连接若回到自动提交，说明 SQLite 已回滚。
///
/// 普通语句错误（约束冲突、语法错误等）**不会**让 SQLite 回滚事务，
/// 因此这里只在 `is_autocommit()` 为真时进入失败态，不按「语句失败即失败」升级。
///
/// 已知边界：用户在事务中直接用 SQL 执行 `COMMIT`/`ROLLBACK` 会绕过簿记，
/// 连接同样回到自动提交，于是这里看到失败态。契约要求事务必须经 SPI 方法结束，
/// 这种混用不在保证范围内，但绝不会静默继续把后续语句当成事务的一部分。
fn observe_transaction(connection: &Connection, transaction: &mut Option<OpenTransaction>) {
    if let Some(open) = transaction.as_mut()
        && open.is_active()
        && connection.is_autocommit()
    {
        open.phase = TransactionPhase::Aborted;
    }
}

/// `BEGIN`。
///
/// 隔离级别：SQLite 只提供可串行化语义（单连接、事务期间持有读/写视图），
/// 因此只接受 `Unspecified` 与 `Serializable`；其余级别显式拒绝，不静默近似。
///
/// 事务模式：
///
/// - 读写事务用 `BEGIN IMMEDIATE`：桌面前端的交互式事务总是短事务，先拿写锁可以
///   避免「先读后写」时锁升级失败（`SQLITE_BUSY` 在升级阶段不可重试，只能整事务回滚）；
/// - 只读事务用 `BEGIN DEFERRED`：不需要写锁，不阻塞其它连接的写入。
struct SnapshotSettings {
    query_only: bool,
    busy_timeout: u32,
}

impl SnapshotSettings {
    fn restore(self, connection: &mut Connection) -> Result<()> {
        let map = |error| map_sqlite_error(error, "Failed to restore SQLite snapshot settings");
        connection
            .progress_handler(0, None::<fn() -> bool>)
            .map_err(map)?;
        connection
            .busy_timeout(std::time::Duration::from_millis(u64::from(
                self.busy_timeout,
            )))
            .map_err(map)?;
        connection
            .pragma_update(None, "query_only", self.query_only)
            .map_err(map)
    }
}

fn start_table_snapshot(
    connection: &mut Connection,
    state: &Arc<QueryState>,
    saved: &mut Option<SnapshotSettings>,
    transaction: &mut Option<OpenTransaction>,
    options: TransactionOptions,
    object: &sqarvo_driver_api::ObjectRef,
) -> Result<TransactionId> {
    if transaction.is_some() || !connection.is_autocommit() {
        return begin_transaction(connection, transaction, options);
    }
    let map = |error| map_sqlite_error(error, "Failed to configure SQLite snapshot settings");
    let query_only = connection
        .pragma_query_value(None, "query_only", |row| row.get(0))
        .map_err(map)?;
    let busy_timeout: u32 = connection
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .map_err(map)?;
    *saved = Some(SnapshotSettings {
        query_only,
        busy_timeout,
    });
    connection
        .busy_timeout(std::time::Duration::from_millis(u64::from(
            busy_timeout.min(1000),
        )))
        .map_err(map)?;
    let state = Arc::clone(state);
    connection
        .progress_handler(
            1000,
            Some(move || state.snapshot_retired.load(Ordering::Acquire)),
        )
        .map_err(map)?;
    let id = begin_transaction(connection, transaction, options)?;
    pin_table_snapshot(connection, object)?;
    Ok(id)
}

fn pin_table_snapshot(
    connection: &Connection,
    object: &sqarvo_driver_api::ObjectRef,
) -> Result<()> {
    use crate::metadata::{
        master_table, primary_key, quote_identifier, table_data_target, table_identifier,
    };

    let map = |error| map_sqlite_error(error, "Failed to pin the SQLite table snapshot");
    let unsafe_snapshot = || {
        Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "A whole-table export requires an ordinary SQLite table and isolated reads",
        )
    };
    let dirty_reads: bool = connection
        .pragma_query_value(None, "read_uncommitted", |row| row.get(0))
        .map_err(map)?;
    if dirty_reads {
        return Err(unsafe_snapshot());
    }
    let (database, table) = table_data_target(object)?;
    if table != object.qualified_name.name
        || object.qualified_name.catalog.as_deref() != Some(database.as_str())
    {
        return Err(unsafe_snapshot());
    }
    // A real read of the schema B-tree establishes the snapshot before any
    // pragma-based checks or row reads can observe a different definition.
    let schema_read = format!(
        "SELECT 1 FROM {} WHERE name = ?1 COLLATE NOCASE AND type = 'table'",
        master_table(&database)
    );
    connection
        .query_row(&schema_read, [&table], |_| Ok(()))
        .map_err(map)?;
    let kind: String = connection
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema = ?1 AND name = ?2 COLLATE NOCASE",
            [&database, &table],
            |row| row.get(0),
        )
        .map_err(map)?;
    if kind != "table" || table.to_ascii_lowercase().starts_with("sqlite_") {
        return Err(unsafe_snapshot());
    }
    let key = primary_key(connection, object)?;
    let no_stable_key = || {
        Error::failed_precondition(
            ErrorCode::TABLE_DATA_NO_PRIMARY_KEY,
            "A whole-table export requires a primary key that gives every row a distinct sort position",
        )
    };
    if key.is_empty() {
        return Err(no_stable_key());
    }
    let indexed: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_index_list(?1, ?2) WHERE origin = 'pk')",
            [&table, &database],
            |row| row.get(0),
        )
        .map_err(map)?;
    if indexed {
        // An indexed SQLite PRIMARY KEY can allow NULLs or specify a different
        // collation from ORDER BY. Test the actual ordering equivalence classes.
        let names = key
            .column_names()
            .into_iter()
            .map(quote_identifier)
            .collect::<Vec<_>>()
            .join(", ");
        let ties = format!(
            "SELECT EXISTS(SELECT 1 FROM {} GROUP BY {names} HAVING count(*) > 1)",
            table_identifier(&database, &table)
        );
        if connection
            .query_row(&ties, [], |row| row.get(0))
            .map_err(map)?
        {
            return Err(no_stable_key());
        }
    }
    Ok(())
}

fn begin_transaction(
    connection: &Connection,
    transaction: &mut Option<OpenTransaction>,
    options: TransactionOptions,
) -> Result<TransactionId> {
    if transaction.is_some() || !connection.is_autocommit() {
        // 后者覆盖「用户用原始 SQL 打开了事务」的情况：SQLite 侧确实有事务在跑。
        return Err(Error::already_exists(
            ErrorCode::TRANSACTION_ALREADY_ACTIVE,
            "This session already has an open transaction. Specify transaction_id when applying row changes. Autocommit fallback is disabled",
        ));
    }
    match options.isolation {
        IsolationLevel::Unspecified | IsolationLevel::Serializable => {}
        other => {
            return Err(Error::unsupported(
                ErrorCode::CAPABILITY_UNSUPPORTED,
                format!(
                    "SQLite supports only serializable isolation and does not support {other:?}"
                ),
            ));
        }
    }

    // 只读事务：`query_only` 是连接级开关，由 SQLite 自己拒绝任何写操作，
    // 不依赖我们解析 SQL。事务结束时（提交、回滚、会话关闭）一律复位。
    if options.read_only {
        connection
            .execute_batch("PRAGMA query_only = ON")
            .map_err(|error| map_sqlite_error(error, "Failed to enable SQLite read-only mode"))?;
    }
    let begin_sql = if options.read_only {
        "BEGIN DEFERRED"
    } else {
        "BEGIN IMMEDIATE"
    };
    if let Err(error) = connection.execute_batch(begin_sql) {
        reset_query_only(connection);
        return Err(map_sqlite_error(
            error,
            "Failed to start the SQLite transaction",
        ));
    }

    let id = TransactionId::new();
    *transaction = Some(OpenTransaction {
        id,
        phase: TransactionPhase::Active,
        read_only: options.read_only,
    });
    Ok(id)
}

fn write_commit_ready(
    connection: &Connection,
    transaction: Option<OpenTransaction>,
    id: TransactionId,
) -> bool {
    !connection.is_autocommit()
        && transaction.is_some_and(|open| open.id == id && open.is_active() && !open.read_only)
}

/// `COMMIT`。对已结束、从未存在或不属于当前事务的 ID 保持幂等成功。
fn commit_transaction(
    connection: &Connection,
    transaction: &mut Option<OpenTransaction>,
    transaction_id: &TransactionId,
) -> Result<()> {
    let Some(open) = transaction.take() else {
        return Ok(());
    };
    if open.id != *transaction_id {
        // 当前打开的是另一个事务：不能替它提交，也不报错（对方可能只是重试）。
        *transaction = Some(open);
        return Ok(());
    }
    if !open.is_active() {
        *transaction = Some(open);
        return Err(transaction_aborted());
    }

    match connection.execute_batch("COMMIT") {
        Ok(()) => {
            reset_query_only(connection);
            Ok(())
        }
        Err(error) => {
            if connection.is_autocommit() {
                // SQLite 在 COMMIT 失败时也可能已经回滚；簿记跟随真实状态。
                reset_query_only(connection);
            } else {
                // 事务仍在：保留状态，允许调用方重试提交或改为回滚。
                *transaction = Some(open);
            }
            Err(map_sqlite_error(
                error,
                "Failed to commit the SQLite transaction",
            ))
        }
    }
}

/// `ROLLBACK`。对已结束或不属于当前事务的 ID 保持幂等成功。
fn rollback_transaction(
    connection: &Connection,
    transaction: &mut Option<OpenTransaction>,
    transaction_id: &TransactionId,
) -> Result<()> {
    let Some(open) = transaction.take() else {
        return Ok(());
    };
    if open.id != *transaction_id {
        *transaction = Some(open);
        return Ok(());
    }
    if !open.is_active() {
        // 已经处于失败态（SQLite 早已回滚），回滚只需清除簿记。
        reset_query_only(connection);
        return Ok(());
    }

    match connection.execute_batch("ROLLBACK") {
        Ok(()) => {
            reset_query_only(connection);
            Ok(())
        }
        Err(error) => {
            if connection.is_autocommit() {
                reset_query_only(connection);
            } else {
                *transaction = Some(open);
            }
            Err(map_sqlite_error(
                error,
                "Failed to roll back the SQLite transaction",
            ))
        }
    }
}

/// 会话关闭/线程退出时的兜底回滚。错误无处上报，只保证连接状态干净。
fn rollback_if_open(
    connection: &Connection,
    transaction: &mut Option<OpenTransaction>,
) -> Result<()> {
    if transaction.take().is_none() {
        return Ok(());
    }
    let result = if connection.is_autocommit() {
        Ok(())
    } else {
        connection.execute_batch("ROLLBACK").map_err(|error| {
            map_sqlite_error(
                error,
                "Failed to roll back the transaction while closing the session",
            )
        })
    };
    reset_query_only(connection);
    result
}

/// 复位只读开关；失败时只记录错误（连接即将关闭或已回到自动提交）。
fn reset_query_only(connection: &Connection) {
    let _ = connection.execute_batch("PRAGMA query_only = OFF");
}

/// 执行一条语句（可带绑定参数）并维护事务/取消簿记。
///
/// 普通执行与参数化执行共用这里：事务失败守卫、活跃查询标记与取消标志的
/// 复位路径只有一份，避免参数化成为绕过事务状态的旁路。返回 `true` 表示会话应关闭。
fn execute_statement(
    connection: &mut Connection,
    request: ExecuteRequest,
    (params, explain, script, cancel): (&[Value], bool, bool, Option<&QueryCancellation>),
    reply: oneshot::Sender<Result<ExecutionStart>>,
    receiver: &mut mpsc::UnboundedReceiver<Command>,
    transaction: &mut Option<OpenTransaction>,
    state: &Arc<QueryState>,
) -> bool {
    if transaction.is_some_and(|open| !open.is_active()) {
        // 事务已被 SQLite 回滚：此时执行语句会落进自动提交模式，
        // 用户以为在事务里、实际已经落库。必须显式拒绝。
        let _ = reply.send(Err(transaction_aborted()));
        return false;
    }
    #[cfg(windows)]
    if let Err(error) = state.attachments.watch(connection) {
        let _ = reply.send(Err(error));
        return false;
    }
    {
        let mut active = state
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cancel.is_some_and(QueryCancellation::is_cancelled) {
            let _ = reply.send(Err(cancelled_error()));
            return false;
        }
        state.cancelled.store(false, Ordering::SeqCst);
        *active = Some(request.query_id);
    }
    let close = if script {
        let result = execute_file(connection, &request.sql, state, cancel);
        // Cancellation can arrive between stepping a statement and observing
        // its result. Never resume this actor with an unregistered attachment.
        #[cfg(windows)]
        let (result, retire) = match result {
            Err(error) if state.snapshot_retired.load(Ordering::Acquire) => (Err(error), true),
            Err(error) => match state.attachments.refresh(connection) {
                Err(cleanup) if cleanup.code() != ErrorCode::CAPABILITY_UNSUPPORTED => {
                    (Err(cleanup), true)
                }
                _ => (Err(error), false),
            },
            Ok(start) => (Ok(start), false),
        };
        #[cfg(not(windows))]
        let retire = false;
        let _ = reply.send(result);
        retire
    } else {
        execute_with_results(
            connection,
            request,
            (params, explain),
            reply,
            receiver,
            state,
        )
    };
    observe_transaction(connection, transaction);
    *state
        .active
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    close
}

fn script_requires_idle_session() -> Error {
    Error::failed_precondition(
        ErrorCode::TRANSACTION_ALREADY_ACTIVE,
        "SQL file execution requires a session without an open transaction",
    )
}

fn file_cancelled(state: &QueryState, cancel: Option<&QueryCancellation>) -> bool {
    state.cancelled.load(Ordering::SeqCst) || cancel.is_some_and(QueryCancellation::is_cancelled)
}

struct FileProgress<'a>(&'a mut Connection);

impl Drop for FileProgress<'_> {
    fn drop(&mut self) {
        let _ = self.0.progress_handler(0, None::<fn() -> bool>);
    }
}

fn execute_file(
    connection: &mut Connection,
    sql: &str,
    state: &Arc<QueryState>,
    cancel: Option<&QueryCancellation>,
) -> Result<ExecutionStart> {
    if !connection.is_autocommit() {
        return Err(script_requires_idle_session());
    }
    let progress_state = Arc::clone(state);
    let progress_cancel = cancel.cloned();
    // An interrupt on an idle connection is transient. Keep cancellation visible at
    // native VM checkpoints, including the jump at the beginning of a short write.
    connection
        .progress_handler(
            1,
            Some(move || file_cancelled(&progress_state, progress_cancel.as_ref())),
        )
        .map_err(|error| map_sqlite_error(error, "Failed to install SQLite script cancellation"))?;
    let progress = FileProgress(connection);
    let connection = &*progress.0;
    let mut offset = 0;
    let mut index = 0;
    loop {
        if file_cancelled(state, cancel) {
            return Err(cancelled_error());
        }
        let Some(segment) = crate::sql::next_segment(connection, sql, offset)
            .map_err(|error| script_error(error, index))?
        else {
            return Ok(ExecutionStart::script_complete());
        };
        // The native prepare tail handles trigger bodies and quoted separators. Step
        // through every row without materializing or retaining application values.
        let row_error = |error| {
            script_error(
                map_sqlite_error(error, "Failed to execute SQLite statement"),
                index,
            )
        };
        #[cfg(windows)]
        state.attachments.reset_probe();
        let mut statement = connection.prepare(&segment.sql).map_err(row_error)?;
        #[cfg(windows)]
        if statement.is_explain() == 0 {
            state
                .attachments
                .before_step()
                .map_err(|error| script_error(error, index))?;
        }
        let mut rows = statement.query([]).map_err(row_error)?;
        // A nested ATTACH can be denied while stepping VACUUM INTO. Reconcile
        // before returning SQLite's error so the conflict keeps its statement
        // index and the open reservation lasts through native cleanup.
        let execution = loop {
            if file_cancelled(state, cancel) {
                break Err(cancelled_error());
            }
            match rows.next() {
                Ok(Some(_)) => {}
                Ok(None) => break Ok(()),
                Err(error) => break Err(row_error(error)),
            }
        };
        drop(rows);
        drop(statement);
        #[cfg(windows)]
        if let Err(error) = state.attachments.refresh(connection) {
            if error.code() != ErrorCode::CAPABILITY_UNSUPPORTED {
                state.snapshot_retired.store(true, Ordering::Release);
            }
            return Err(script_error(error, index));
        }
        execution?;
        offset = segment.next;
        index += 1;
    }
}

fn execute_with_results(
    connection: &Connection,
    request: ExecuteRequest,
    (params, explain): (&[Value], bool),
    reply: oneshot::Sender<Result<ExecutionStart>>,
    receiver: &mut mpsc::UnboundedReceiver<Command>,
    state: &QueryState,
) -> bool {
    // 引擎切分探测（#187）：单语句走既有流式路径，行为完全不变；
    // 多语句走顺序急执行 + 缓冲路径。参数化执行保持单语句：参数在多语句
    // 脚本里没有明确的绑定对象，显式拒绝而不是静默只执行第一条。
    let probe = if explain {
        crate::sql::validate_plan(connection, &request.sql)
            .map(|()| crate::sql::ScriptProbe::Single)
    } else {
        crate::sql::probe(connection, &request.sql)
    };
    match probe {
        Ok(crate::sql::ScriptProbe::Multiple { first }) => {
            if params.is_empty() {
                serve_script(connection, request, first, reply, receiver, state)
            } else {
                let _ = reply.send(Err(Error::unsupported(
                    ErrorCode::CAPABILITY_UNSUPPORTED,
                    "Parameterized execution supports only one SQL statement",
                )));
                false
            }
        }
        Ok(crate::sql::ScriptProbe::Single) => {
            serve_query(connection, request, params, reply, receiver, state)
        }
        Err(error) => {
            let _ = reply.send(Err(error));
            false
        }
    }
}

/// 执行查询并服务后续 `Fetch`，直到查询结束、会话关闭或通道断开。
///
/// 返回 `true` 表示会话应关闭（收到 Close 或通道断开）。
///
/// 这里刻意保持线性状态机：执行 → 首批 → 内层 Fetch 循环，
/// 便于审阅游标与资源释放路径；拆分会引入跨函数持有 `Rows` 的生命周期问题。
#[allow(clippy::too_many_lines, clippy::needless_pass_by_value)]
fn serve_query(
    connection: &Connection,
    request: ExecuteRequest,
    params: &[Value],
    reply: oneshot::Sender<Result<ExecutionStart>>,
    receiver: &mut mpsc::UnboundedReceiver<Command>,
    state: &QueryState,
) -> bool {
    let query_id = request.query_id;
    let limit = batch_limit(request.max_rows);

    // 绑定参数在准备语句之前转换：`Value` 里可能有 SQLite 表示不了的类型
    // （`Unsupported` / 数组 / 超出 i64 的 `UInt`），此时必须在执行前失败，
    // 而不是让语句带着错误的参数跑起来。
    let mut bound = Vec::with_capacity(params.len());
    for value in params {
        match bind_parameter(value) {
            Ok(value) => bound.push(value),
            Err(error) => {
                let _ = reply.send(Err(error));
                return false;
            }
        }
    }

    let generation = crate::query_edit::generation(connection);
    #[cfg(windows)]
    state.attachments.reset_probe();
    let mut statement = match connection.prepare(&request.sql) {
        Ok(statement) => statement,
        Err(error) => {
            let _ = reply.send(Err(prepare_error(error)));
            return false;
        }
    };

    let columns = column_metadata(&statement);
    let has_result_set = statement.column_count() > 0;
    let mut summary = StatementSummary {
        index: 0,
        sql_preview: sql_preview(&request.sql),
        columns: columns.clone(),
        rows_affected: None,
        has_result_set,
        elapsed: None,
    };

    if state.cancelled.load(Ordering::SeqCst) {
        let _ = reply.send(Err(cancelled_error()));
        return false;
    }
    if !has_result_set {
        #[cfg(windows)]
        if let Err(error) = state.attachments.before_step() {
            let _ = reply.send(Err(error));
            return false;
        }
        // 逐语句计时（#238）：起点在语句真正下发之前，终点是 update count 已知。
        // 准备语句、参数绑定在这之前完成，因此不计入本条语句的执行时间。
        let started = Instant::now();
        let execution = statement.execute(rusqlite::params_from_iter(bound.iter()));
        #[cfg(windows)]
        if let Err(error) = state.attachments.refresh(connection) {
            let retire = error.code() != ErrorCode::CAPABILITY_UNSUPPORTED;
            let _ = reply.send(Err(error));
            return retire;
        }
        let affected = match execution {
            Ok(affected) => affected,
            Err(error) => {
                let _ = reply.send(Err(map_sqlite_error(
                    error,
                    "Failed to execute SQLite statement",
                )));
                return false;
            }
        };
        let summary = StatementSummary {
            rows_affected: Some(u64::try_from(affected).unwrap_or(u64::MAX)),
            elapsed: Some(started.elapsed()),
            ..summary
        };
        let _ = reply.send(Ok(ExecutionStart::single(summary, None)));
        return false;
    }

    let edit_target =
        crate::query_edit::prove(connection, &statement, state.session_id, &request.sql)
            .filter(|target| Some(&target.version) == generation.as_ref());
    // 有结果集：起点同样在 `sqlite3_step` 之前，终点取「首批可读」。
    let started = Instant::now();
    let mut rows = match statement.query(rusqlite::params_from_iter(bound.iter())) {
        Ok(rows) => rows,
        Err(error) => {
            let _ = reply.send(Err(map_sqlite_error(
                error,
                "Failed to execute SQLite query",
            )));
            return false;
        }
    };

    if state.cancelled.load(Ordering::SeqCst) {
        let _ = reply.send(Err(cancelled_error()));
        return false;
    }
    let (first_rows, has_more, mut pending) = match read_batch(&mut rows, &columns, limit, None) {
        Ok(batch) => batch,
        Err(error) => {
            let _ = reply.send(Err(error));
            return false;
        }
    };
    // 首批已可读 = 该语句终态已确立；后续取批属于结果集消费，不再累加。
    summary.elapsed = Some(started.elapsed());

    let first_len = first_rows.len();
    let next_cursor = if has_more {
        Some(first_len.to_string())
    } else {
        None
    };
    let first_batch = ResultBatch {
        statement_index: 0,
        rows: first_rows,
        next_cursor,
        has_more,
    };
    if reply
        .send(Ok(ExecutionStart {
            edit_target: edit_target
                .filter(|target| crate::query_edit::verify(connection, target).is_ok()),
            ..ExecutionStart::single(summary, Some(first_batch))
        }))
        .is_err()
    {
        // 调用方已放弃该查询，释放语句与游标。
        return false;
    }
    if !has_more {
        // 首批即读完，无需进入内层循环。
        return false;
    }

    let mut rows_read = u64::try_from(first_len).unwrap_or(u64::MAX);

    loop {
        let Some(command) = receiver.blocking_recv() else {
            return true;
        };
        match command {
            Command::SessionContext { reply } => {
                let _ = reply.send(session_context(connection));
            }
            Command::Close { reply } => {
                let _ = reply.send(());
                return true;
            }
            Command::CloseQuery {
                query_id: requested,
                reply,
            } => {
                if requested == query_id {
                    let _ = reply.send(Ok(()));
                    return false;
                }
                let _ = reply.send(Err(Error::not_found(
                    ErrorCode::QUERY_NOT_FOUND,
                    "The query does not exist",
                )));
            }
            Command::Execute { reply, .. } | Command::ExecuteParameterized { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "The current session already has an in-flight query. Finish reading or close it first",
                )));
            }
            // 事务命令在游标未读完时不执行：语句已经准备好并绑定在连接上，
            // 此刻提交或回滚会与游标冲突。与 Execute 一样用 SQLITE_QUERY_ACTIVE 拒绝。
            Command::Begin { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before starting a transaction",
                )));
            }
            Command::Commit { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before committing the transaction",
                )));
            }
            Command::Rollback { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before rolling back the transaction",
                )));
            }
            // 元数据读取要在游标释放后进行：语句与 Rows 正借用连接，
            // 此时再准备新语句会与游标交错。调用方先读完或 close_query。
            Command::InspectDdl { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "The current session already has an in-flight query",
                )));
            }
            Command::Schema(command) => command.reject(Error::failed_precondition(
                SQLITE_QUERY_ACTIVE,
                "Close the in-flight query before using the SQLite structure service",
            )),
            Command::Metadata { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before reading metadata",
                )));
            }
            // 浏览要准备并执行自己的语句，同样必须等游标释放，否则会与在途
            // 结果集在同一个连接上交错。
            Command::TableData { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before browsing table data",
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
                    let _ = reply.send(Err(Error::not_found(
                        ErrorCode::QUERY_NOT_FOUND,
                        "Query or statement does not exist",
                    )));
                    continue;
                }
                if state.cancelled.load(Ordering::SeqCst) {
                    let _ = reply.send(Err(cancelled_error()));
                    return false;
                }
                let expected = rows_read.to_string();
                if cursor.as_deref() != Some(expected.as_str()) {
                    let _ = reply.send(Err(Error::invalid_argument(
                        SQLITE_CURSOR_INVALID,
                        "The pagination cursor does not match the current query",
                    )));
                    continue;
                }

                let limit = batch_limit(Some(max_rows));
                match read_batch(&mut rows, &columns, limit, pending.take()) {
                    Ok((fetched, more, next_pending)) => {
                        let count = u64::try_from(fetched.len()).unwrap_or(u64::MAX);
                        rows_read = rows_read.saturating_add(count);
                        let next_cursor = if more {
                            Some(rows_read.to_string())
                        } else {
                            None
                        };
                        pending = next_pending;
                        let _ = reply.send(Ok(ResultBatch {
                            statement_index: 0,
                            rows: fetched,
                            next_cursor,
                            has_more: more,
                        }));
                        if !more {
                            // 结果已读完，释放语句并回到空闲状态。
                            return false;
                        }
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                        return false;
                    }
                }
            }
        }
    }
}

/// 脚本执行错误的失败位置附加（#187）。
///
/// 取消保持既有 `QUERY_CANCELLED` 语义（不附加位置）；其余错误保留驱动
/// classify 原样，只附加 `StatementFailure`。遇错即停时 `completed_statements`
/// 等于失败序号：前 k 条已成功，第 k 条（0 起始）失败。
fn script_error(error: Error, index: u32) -> Error {
    if error.code() == ErrorCode::QUERY_CANCELLED {
        return error;
    }
    error.with_statement_failure(StatementFailure {
        failed_index: index,
        completed_statements: index,
    })
}

/// 多语句脚本：顺序急执行 + 全结果集内存缓冲（ADR 0006 修订，#187）。
///
/// 与单语句流式路径（`serve_query`）并列：每条语句立即跑完，结果集整体缓冲
/// （复用既有行表示与截断语义），`statements[]` 返回全量摘要，`first_batch`
/// 交付第一个结果集的首批；后续 `Fetch(statement_index, cursor)` 从缓冲续拉。
///
/// 切分随执行推进：第 k+1 条在第 k 条执行完之后才切分——DDL→DML 脚本
/// （`CREATE TABLE …; INSERT …`）依赖前序语句的副作用，提前切分会误报。
///
/// 遇错即停、不隐式回滚：失败附 `StatementFailure`，已缓冲结果集随函数返回
/// 丢弃，剩余语句不执行。取消在语句间隙与读块间隙查标志，语句内走既有
/// interrupt 通道。返回 `true` 表示会话应关闭。
#[allow(clippy::too_many_lines, clippy::needless_pass_by_value)]
fn serve_script(
    connection: &Connection,
    request: ExecuteRequest,
    first: crate::sql::Segment,
    reply: oneshot::Sender<Result<ExecutionStart>>,
    receiver: &mut mpsc::UnboundedReceiver<Command>,
    state: &QueryState,
) -> bool {
    let query_id = request.query_id;
    let limit = batch_limit(request.max_rows);

    let mut summaries: Vec<StatementSummary> = Vec::new();
    // buffers[i] 对应第 i 条语句的结果集；写语句为空 Vec（fetch 返回空批）。
    let mut buffers: Vec<Vec<sqarvo_driver_api::Row>> = Vec::new();
    let mut total_rows: u64 = 0;
    let mut first_result_index: Option<u32> = None;
    let mut next_offset = first.next;
    let mut current = Some(first);
    let mut index: u32 = 0;

    loop {
        // 语句间隙的取消检查（幂等：只看标志，不重复 interrupt）。
        if state.cancelled.load(Ordering::SeqCst) {
            let _ = reply.send(Err(cancelled_error()));
            return false;
        }
        let segment = match current.take() {
            Some(segment) => segment,
            None => match crate::sql::next_segment(connection, &request.sql, next_offset) {
                Ok(Some(segment)) => segment,
                Ok(None) => break,
                Err(error) => {
                    let _ = reply.send(Err(script_error(error, index)));
                    return false;
                }
            },
        };
        next_offset = segment.next;

        #[cfg(windows)]
        state.attachments.reset_probe();
        let mut statement = match connection.prepare(&segment.sql) {
            Ok(statement) => statement,
            Err(error) => {
                let _ = reply.send(Err(script_error(
                    map_sqlite_error(error, "Failed to prepare SQLite statement"),
                    index,
                )));
                return false;
            }
        };
        let columns = column_metadata(&statement);
        let has_result_set = statement.column_count() > 0;
        let mut summary = StatementSummary {
            index,
            sql_preview: sql_preview(&segment.sql),
            columns: columns.clone(),
            rows_affected: None,
            has_result_set,
            elapsed: None,
        };

        if has_result_set {
            // 逐语句计时（#238）：每条语句各起一次时钟。上一条语句的执行与取批
            // 都在循环上一轮完成，因此这里不会把等待或前一条的耗时算进来。
            let started = Instant::now();
            let mut rows = match statement.query([]) {
                Ok(rows) => rows,
                Err(error) => {
                    let _ = reply.send(Err(script_error(
                        map_sqlite_error(error, "Failed to execute SQLite query"),
                        index,
                    )));
                    return false;
                }
            };
            let mut buffer: Vec<sqarvo_driver_api::Row> = Vec::new();
            let mut pending = None;
            loop {
                // 读块间隙的取消检查；语句内的中断走既有 interrupt 通道，
                // read_batch 会以 QUERY_CANCELLED 分类失败。
                if state.cancelled.load(Ordering::SeqCst) {
                    let _ = reply.send(Err(cancelled_error()));
                    return false;
                }
                match read_batch(&mut rows, &columns, SCRIPT_READ_CHUNK, pending.take()) {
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
                            let _ = reply.send(Err(crate::sql::script_too_large(index)));
                            return false;
                        }
                        if !more {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = reply.send(Err(script_error(error, index)));
                        return false;
                    }
                }
            }
            if first_result_index.is_none() {
                first_result_index = Some(index);
            }
            buffers.push(buffer);
        } else {
            // 写语句：时钟从下发到 update count 已知（`execute` 返回）。
            #[cfg(windows)]
            if let Err(error) = state.attachments.before_step() {
                let _ = reply.send(Err(script_error(error, index)));
                return false;
            }
            let started = Instant::now();
            let execution = statement.execute([]);
            #[cfg(windows)]
            if let Err(error) = state.attachments.refresh(connection) {
                let retire = error.code() != ErrorCode::CAPABILITY_UNSUPPORTED;
                let _ = reply.send(Err(script_error(error, index)));
                return retire;
            }
            match execution {
                Ok(affected) => {
                    summary.rows_affected = Some(u64::try_from(affected).unwrap_or(u64::MAX));
                    summary.elapsed = Some(started.elapsed());
                }
                Err(error) => {
                    let _ = reply.send(Err(script_error(
                        map_sqlite_error(error, "Failed to execute SQLite statement"),
                        index,
                    )));
                    return false;
                }
            }
            buffers.push(Vec::new());
        }
        summaries.push(summary);
        index += 1;
    }

    // first_batch：第一个结果集的首批（批大小沿用既有 max_rows 语义）；
    // 全部是写语句时为 None，对齐既有单语句写语句行为。
    // A result with columns needs one delivery even if its buffer is empty.
    let mut pending_results: Vec<bool> = summaries.iter().map(|item| item.has_result_set).collect();
    let mut delivered = vec![0usize; buffers.len()];
    let first_batch = first_result_index.map(|statement_index| {
        let buffer = &buffers[usize::try_from(statement_index).unwrap_or(usize::MAX)];
        let end = buffer.len().min(limit);
        delivered[usize::try_from(statement_index).unwrap_or(usize::MAX)] = end;
        let has_more = end < buffer.len();
        pending_results[usize::try_from(statement_index).unwrap_or(usize::MAX)] = has_more;
        ResultBatch {
            statement_index,
            rows: buffer[..end].to_vec(),
            next_cursor: has_more.then(|| end.to_string()),
            has_more,
        }
    });
    if reply
        .send(Ok(ExecutionStart {
            statements: summaries,
            first_batch,
            edit_target: None,
        }))
        .is_err()
    {
        // 调用方已放弃该查询：丢弃全部缓冲。
        return false;
    }
    if !pending_results.iter().any(|pending| *pending) {
        // 全部结果集已随首批交付完毕（含全部是写语句）：对齐单语句路径，
        // 立即释放缓冲回到空闲状态，后续 Fetch 由上层以 QUERY_NOT_FOUND 拒绝。
        return false;
    }

    // 脚本已急执行完毕：从缓冲服务 Fetch，直到全部结果集读完或查询关闭。
    loop {
        let Some(command) = receiver.blocking_recv() else {
            return true;
        };
        match command {
            Command::SessionContext { reply } => {
                let _ = reply.send(session_context(connection));
            }
            Command::Close { reply } => {
                let _ = reply.send(());
                return true;
            }
            Command::CloseQuery {
                query_id: requested,
                reply,
            } => {
                if requested == query_id {
                    let _ = reply.send(Ok(()));
                    return false;
                }
                let _ = reply.send(Err(Error::not_found(
                    ErrorCode::QUERY_NOT_FOUND,
                    "The query does not exist",
                )));
            }
            Command::Execute { reply, .. } | Command::ExecuteParameterized { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "The current session already has an in-flight query. Finish reading or close it first",
                )));
            }
            Command::Begin { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before starting a transaction",
                )));
            }
            Command::Commit { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before committing the transaction",
                )));
            }
            Command::Rollback { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before rolling back the transaction",
                )));
            }
            Command::InspectDdl { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "The current session already has an in-flight query",
                )));
            }
            Command::Schema(command) => command.reject(Error::failed_precondition(
                SQLITE_QUERY_ACTIVE,
                "Close the in-flight query before using the SQLite structure service",
            )),
            Command::Metadata { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before reading metadata",
                )));
            }
            Command::TableData { reply, .. } => {
                let _ = reply.send(Err(Error::failed_precondition(
                    SQLITE_QUERY_ACTIVE,
                    "Finish reading or close the in-flight query before browsing table data",
                )));
            }
            Command::Fetch {
                query_id: requested,
                statement_index,
                cursor,
                max_rows,
                reply,
            } => {
                if requested != query_id {
                    let _ = reply.send(Err(Error::not_found(
                        ErrorCode::QUERY_NOT_FOUND,
                        "Query or statement does not exist",
                    )));
                    continue;
                }
                if state.cancelled.load(Ordering::SeqCst) {
                    let _ = reply.send(Err(cancelled_error()));
                    return false;
                }
                let Some(buffer) =
                    buffers.get(usize::try_from(statement_index).unwrap_or(usize::MAX))
                else {
                    let _ = reply.send(Err(Error::invalid_argument(
                        SQLITE_STATEMENT_INDEX_INVALID,
                        "Statement index is out of range",
                    )));
                    continue;
                };
                // 游标编码与既有风格一致：已交付行数的十进制字符串。
                // 未开始交付的语句（delivered == 0）允许无游标首批。
                let expected = delivered[usize::try_from(statement_index).unwrap_or(usize::MAX)];
                let start = match cursor.as_deref() {
                    None if expected == 0 => 0,
                    Some(text) if text.parse::<usize>().ok() == Some(expected) => expected,
                    _ => {
                        let _ = reply.send(Err(Error::invalid_argument(
                            SQLITE_CURSOR_INVALID,
                            "The pagination cursor does not match the current query",
                        )));
                        continue;
                    }
                };
                let fetch_limit = batch_limit(Some(max_rows));
                let end = buffer.len().min(start.saturating_add(fetch_limit));
                let has_more = end < buffer.len();
                delivered[usize::try_from(statement_index).unwrap_or(usize::MAX)] = end;
                pending_results[usize::try_from(statement_index).unwrap_or(usize::MAX)] = has_more;
                let _ = reply.send(Ok(ResultBatch {
                    statement_index,
                    rows: buffer[start..end].to_vec(),
                    next_cursor: has_more.then(|| end.to_string()),
                    has_more,
                }));
                if !pending_results.iter().any(|pending| *pending) {
                    // 全部结果集读完：释放缓冲，回到空闲状态。
                    return false;
                }
            }
        }
    }
}

/// 参数化执行的绑定值：`Value` → SQLite 存储值。
///
/// 与行编辑的 `table_data::bind_value` 有两点不同，都是刻意的：
///
/// - **允许 NULL**：参数化语句可以绑定 NULL（行编辑的主键定位不能）；
/// - 日期/时间类按 SQLite 的文本约定绑定 ISO-8601 文本——SQLite 没有日期类型，
///   绑定成整数或浮点会丢掉「这是日期」的事实。
///
/// 拒绝 `Value::Unsupported`、数组以及超出 `i64` 的 `UInt`：SQLite 无法表示它们，
/// 必须在执行前失败，而不是静默截断。错误信息只带类型名，不带值内容。
fn bind_parameter(value: &Value) -> Result<rusqlite::types::Value> {
    use rusqlite::types::Value as SqlValue;

    let bound = match value {
        Value::Null => SqlValue::Null,
        Value::Bool(value) => SqlValue::Integer(i64::from(*value)),
        Value::Int(value) => SqlValue::Integer(*value),
        Value::UInt(value) => i64::try_from(*value)
            .map(SqlValue::Integer)
            .map_err(|_| unsupported_parameter_value("uint64"))?,
        Value::Float(value) => SqlValue::Real(*value),
        Value::Decimal(value) => SqlValue::Text(value.to_string()),
        Value::Text(value) | Value::Json(value) => SqlValue::Text(value.clone()),
        Value::Bytes(value) => SqlValue::Blob(value.clone()),
        Value::Uuid(value) => SqlValue::Text(value.to_string()),
        Value::Date(value) => SqlValue::Text(value.to_string()),
        Value::Time(value) => SqlValue::Text(value.to_string()),
        Value::DateTime(value) => SqlValue::Text(value.to_string()),
        Value::Timestamp(value) => SqlValue::Text(value.to_string()),
        Value::Array(_) => return Err(unsupported_parameter_value("array")),
        Value::Unsupported { type_name, .. } => return Err(unsupported_parameter_value(type_name)),
    };
    Ok(bound)
}

/// 绑定参数里出现 SQLite 表示不了的类型。
fn unsupported_parameter_value(kind: &str) -> Error {
    Error::unsupported(
        ErrorCode::CAPABILITY_UNSUPPORTED,
        format!("The SQLite driver cannot bind values of type {kind} as parameters"),
    )
}

/// 读取一批行；多读一行用于判断 `has_more`，多出的行留作下一批的 `pending`。
fn read_batch(
    rows: &mut Rows<'_>,
    columns: &[ColumnMeta],
    limit: usize,
    pending: Option<sqarvo_driver_api::Row>,
) -> Result<(
    Vec<sqarvo_driver_api::Row>,
    bool,
    Option<sqarvo_driver_api::Row>,
)> {
    let mut batch = Vec::with_capacity(limit.saturating_add(1));
    if let Some(row) = pending {
        batch.push(row);
    }
    while batch.len() <= limit {
        match rows
            .next()
            .map_err(|error| map_sqlite_error(error, "Failed to read a SQLite result row"))?
        {
            Some(row) => batch.push(map_row(row, columns)?),
            None => return Ok((batch, false, None)),
        }
    }
    let extra = batch.pop().expect("Read limit+1 rows");
    Ok((batch, true, Some(extra)))
}

pub(crate) fn map_row(
    row: &rusqlite::Row<'_>,
    columns: &[ColumnMeta],
) -> Result<sqarvo_driver_api::Row> {
    let mut cells = Vec::with_capacity(columns.len());
    for index in 0..columns.len() {
        let value = row
            .get_ref(index)
            .map_err(|error| map_sqlite_error(error, "Failed to read SQLite column values"))?;
        cells.push(map_value(value));
    }
    Ok(cells)
}

pub(crate) fn map_value(value: ValueRef<'_>) -> Cell {
    match value {
        ValueRef::Null => Cell::new(Value::Null),
        ValueRef::Integer(number) => Cell::new(Value::Int(number)),
        ValueRef::Real(number) => Cell::new(Value::Float(number)),
        // SQLite 不强制 TEXT 是合法 UTF-8。无法无损表示为字符串时按原始字节返回，
        // 不用 `U+FFFD` 静默替换（那会永久丢失数据）。
        ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => {
                let (value, truncated) = truncate_text(text, DEFAULT_MAX_CELL_BYTES);
                Cell {
                    value: Value::Text(value),
                    truncated,
                }
            }
            Err(_) => bytes_cell(bytes),
        },
        ValueRef::Blob(bytes) => bytes_cell(bytes),
    }
}

/// 二进制单元格：超过单格上限时只传前缀并标记截断。
fn bytes_cell(bytes: &[u8]) -> Cell {
    if bytes.len() > DEFAULT_MAX_CELL_BYTES {
        Cell::truncated(Value::Bytes(bytes[..DEFAULT_MAX_CELL_BYTES].to_vec()))
    } else {
        Cell::new(Value::Bytes(bytes.to_vec()))
    }
}

pub(crate) fn column_metadata(statement: &Statement<'_>) -> Vec<ColumnMeta> {
    statement
        .columns()
        .enumerate()
        .map(|(index, column)| {
            let declared = column.decl_type();
            ColumnMeta {
                name: column.name().to_owned(),
                ordinal: u32::try_from(index).unwrap_or(u32::MAX),
                column_type: map_declared_type(declared),
                // SQLite 的列默认可空；精确的可空性需要查询表定义，v0.1 不做猜测。
                nullable: true,
                original_type_name: declared.map(str::to_owned),
                // 结果集列没有默认值、字符集、排序规则信息（SQLite 也没有列级字符集）；
                // 一律返回「未知 / 不适用」，不猜、不从 `decl_type` 反推。
                default_value: ColumnDefault::Unspecified,
                character_set: None,
                collation: None,
            }
        })
        .collect()
}

/// 按 SQLite 的类型亲和性把声明类型映射为逻辑类型。
///
/// `NUMERIC` / `DECIMAL` / 日期类不伪造具体类型：它们可能以 INTEGER/REAL/TEXT
/// 存储，统一标记为 `Unsupported` 并保留原始声明类型（ADR 0009）。
fn map_declared_type(declared: Option<&str>) -> ColumnType {
    let Some(raw) = declared else {
        return ColumnType::Unsupported {
            type_name: String::new(),
        };
    };
    let upper = raw.trim().to_ascii_uppercase();
    if upper == "BOOL" || upper == "BOOLEAN" {
        // 与 metadata.rs::declared_type 同一口径：SQLite 的 BOOLEAN 以 INTEGER 0/1
        // 存储，按小整数返回（与 MariaDB tinyint(1) 一致），不伪造成布尔也不落到
        // Unsupported（否则结果集里这一列也被判成不可编辑）。
        ColumnType::Integer {
            bits: 8,
            unsigned: false,
        }
    } else if matches!(
        upper
            .split_once('(')
            .map_or(upper.as_str(), |(base, _)| base.trim()),
        "DATE" | "DATETIME" | "TIMESTAMP"
    ) {
        // 与 metadata.rs::declared_type 同一口径：ADR 0009 规定日期类以 TEXT 存储时
        // 返回 Text + 原始类型名，不猜测解析。声明类型报 Text（而非 Unsupported），
        // 结果集里的这一列才不会被判成不可编辑；与 map_value 的 Value::Text 一致。
        ColumnType::Text { length: None }
    } else if upper.contains("INT") {
        ColumnType::Integer {
            bits: 64,
            unsigned: false,
        }
    } else if upper.contains("CHAR") || upper.contains("CLOB") || upper.contains("TEXT") {
        ColumnType::Text { length: None }
    } else if upper.contains("BLOB") || upper.is_empty() {
        ColumnType::Binary { length: None }
    } else if upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB") {
        ColumnType::Float { bits: 64 }
    } else {
        ColumnType::Unsupported {
            type_name: raw.to_owned(),
        }
    }
}

fn batch_limit(requested: Option<u32>) -> usize {
    let rows = requested
        .unwrap_or(DEFAULT_BATCH_ROWS)
        .clamp(1, MAX_BATCH_ROWS);
    usize::try_from(rows).unwrap_or(DEFAULT_BATCH_ROWS as usize)
}

fn cancelled_error() -> Error {
    Error::new(
        ErrorCode::QUERY_CANCELLED,
        ErrorCategory::Cancelled,
        "Query canceled",
    )
}

/// 准备失败的分类映射。
///
/// 多语句拒绝映射已退役（#187）：多语句 SQL 在 `execute_statement` 里被引擎
/// 切分探测路由到 `serve_script`，不会再走到这里；单语句 prepare 失败按
/// SQLite 原始错误分类。
fn prepare_error(error: rusqlite::Error) -> Error {
    map_sqlite_error(error, "Failed to prepare SQLite statement")
}

#[async_trait::async_trait]
impl DriverSession for SqliteSession {
    fn table_action_query_identity(
        &self,
        target: &sqarvo_driver_api::QueryEditTarget,
    ) -> Option<u64> {
        target.version.parse().ok()
    }

    fn table_action_domain(&self) -> Option<String> {
        self.table_action_domain.clone()
    }

    async fn table_target_domain(
        &self,
        object: &sqarvo_driver_api::ObjectRef,
    ) -> Result<Option<String>> {
        let catalog = object.qualified_name.catalog.as_deref().unwrap_or("");
        if catalog.is_empty()
            || catalog.eq_ignore_ascii_case("main")
            || catalog.eq_ignore_ascii_case("temp")
        {
            return Ok(self.table_action_domain.clone());
        }
        match self
            .table_data_call(crate::table_data::TableDataRequest::ResolveDomain(
                object.clone(),
            ))
            .await?
        {
            crate::table_data::TableDataReply::Domain(domain) => Ok(domain),
            _ => Err(Error::internal(
                "SQLite returned an unexpected table domain reply",
            )),
        }
    }

    fn session_id(&self) -> SessionId {
        self.session_id
    }

    fn schema_field_capabilities(&self) -> Option<sqarvo_driver_api::schema::FieldCapabilities> {
        Some(crate::ddl::field_capabilities(self.read_only))
    }

    async fn preview_view_data(
        &self,
        request: sqarvo_driver_api::view_preview::Request,
    ) -> Result<sqarvo_driver_api::view_preview::Output> {
        self.send_schema(|reply| SchemaCommand::Preview(request, reply))?
            .await
            .map_err(|_| Self::closed_error())?
    }

    async fn schema_snapshot(&self, target: SchemaTarget) -> Result<Snapshot> {
        self.send_schema(|reply| SchemaCommand::Read(target, reply))?
            .await
            .map_err(|_| Self::closed_error())?
    }

    async fn schema_inspect(&self, change: DdlChange) -> Result<ChangeInspection> {
        let metadata = self
            .send_schema(|reply| SchemaCommand::Inspect(change, reply))?
            .await
            .map_err(|_| Self::closed_error())??;
        Ok(ChangeInspection {
            metadata,
            policy: crate::schema::EXECUTION_POLICY,
        })
    }

    async fn schema_apply(&self, steps: Vec<Step>, marker: RecoveryMarker) -> Result<Execution> {
        let step_count = steps.len();
        let reply = self.send_schema(|reply| SchemaCommand::Apply(steps, marker, reply))?;
        match reply.await {
            Ok(result) => result,
            Err(_) => Ok(Execution {
                outcome: Outcome::Unknown,
                steps: vec![
                    StepResult {
                        state: StepState::Unconfirmed,
                        error: Some(SESSION_CLOSED.to_string()),
                    };
                    step_count
                ],
            }),
        }
    }

    async fn schema_recovery_marker(&self) -> Result<RecoveryMarker> {
        self.send_schema(SchemaCommand::Marker)?
            .await
            .map_err(|_| Self::closed_error())?
    }

    async fn schema_recovery_stopped(&self, marker: RecoveryMarker) -> Result<bool> {
        self.send_schema(|reply| SchemaCommand::Stopped(marker, reply))?
            .await
            .map_err(|_| Self::closed_error())?
    }

    fn explain_format(&self) -> Option<sqarvo_driver_api::driver::ExplainFormat> {
        Some(sqarvo_driver_api::driver::ExplainFormat::SqliteQueryPlan)
    }

    fn metadata(&self) -> Option<&dyn sqarvo_driver_api::MetadataProvider> {
        Some(self)
    }

    fn table_data(&self) -> Option<&dyn sqarvo_driver_api::TableDataProvider> {
        Some(self)
    }

    /// 文件型驱动的库上下文恒为 `main`（ADR 0030）：SQLite 连接的主库没有别名，
    /// `temp` / `ATTACH` 是另外的 catalog 名字，不是「当前库」。
    async fn session_context(&self) -> Result<SessionContext> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::SessionContext { reply })
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())
    }

    /// SQLite 没有「切当前库」这个概念：显式拒绝，而不是静默忽略（ADR 0030 第 3 条）。
    ///
    /// 能力位 `session_catalog_switch` 为 `false`，前端据此隐藏库选择入口；
    /// 万一旧客户端仍发了非空 `catalog`，这里必须让它看到明确失败。
    async fn use_catalog(&self, _catalog: &str) -> Result<()> {
        Err(Error::unsupported(
            ErrorCode::CAPABILITY_UNSUPPORTED,
            "SQLite does not switch the current database. Use qualified names in SQL for main, temp, and attached databases",
        ))
    }

    async fn execute(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        self.send_execute(request, false, None).await
    }

    async fn execute_cancellable(
        &self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<ExecutionStart> {
        self.send_execute(request, false, Some(cancel))
            .await
            .map_err(Self::classify_worker_loss)
    }

    fn dispatch_script(
        &self,
        request: ExecuteRequest,
        cancel: QueryCancellation,
    ) -> Result<CommandReply<ExecutionStart>> {
        let receipt = self.queue_command(|reply| Command::Execute {
            request,
            explain: false,
            script: true,
            cancel: Some(cancel),
            reply,
        })?;
        Ok(Box::pin(async move {
            receipt
                .await
                .unwrap_or_else(|_| Err(Self::closed_error()))
                .map_err(Self::classify_worker_loss)
        }))
    }

    async fn execute_explain(&self, request: ExecuteRequest) -> Result<ExecutionStart> {
        self.send_execute(request, true, None).await
    }

    /// SQLite 驱动已实现参数绑定（#59）：值经 `rusqlite` 绑定，不拼进 SQL 文本。
    fn supports_parameterized_statements(&self) -> bool {
        true
    }

    /// SQLite 驱动已实现多语句脚本（#187）：引擎切分 + 顺序急执行 + 缓冲。
    fn supports_multiple_statements(&self) -> bool {
        true
    }

    fn dispatch_ddl(&self, request: ExecuteRequest) -> Result<sqarvo_driver_api::ddl::Dispatch> {
        use sqarvo_driver_api::ddl::Acknowledgment;
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Execute {
                request,
                explain: false,
                script: false,
                cancel: None,
                reply,
            })
            .map_err(|_| Self::closed_error())?;
        Ok(Box::pin(async move {
            match wait.await {
                Ok(Ok(_)) => Acknowledgment::Confirmed,
                Ok(Err(error)) => Acknowledgment::Rejected(error),
                Err(_) => Acknowledgment::Unconfirmed(Self::closed_error()),
            }
        }))
    }

    fn dispatch_ddl_commit(
        &self,
        transaction_id: TransactionId,
    ) -> Result<sqarvo_driver_api::ddl::Dispatch> {
        use sqarvo_driver_api::ddl::Acknowledgment;
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Commit {
                strict: true,
                transaction_id,
                reply,
            })
            .map_err(|_| Self::closed_error())?;
        Ok(Box::pin(async move {
            match wait.await {
                Ok(Ok(())) => Acknowledgment::Confirmed,
                Ok(Err(error)) => Acknowledgment::Rejected(error),
                Err(_) => Acknowledgment::Unconfirmed(Self::closed_error()),
            }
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
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn ddl_syntax(&self) -> Option<sqarvo_driver_api::ddl::Syntax> {
        Some(crate::ddl::syntax())
    }

    fn write_dialect(&self) -> Option<sqarvo_driver_api::WriteDialect> {
        Some(sqarvo_driver_api::WriteDialect::Sqlite)
    }

    fn quote_identifier(&self, name: &str) -> Option<String> {
        Some(crate::table_data::quote_identifier(name))
    }

    async fn execute_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<ExecutionStart> {
        let wait = self.queue_command(|reply| Command::ExecuteParameterized { request, reply })?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn dispatch_parameterized(
        &self,
        request: ParameterizedExecuteRequest,
    ) -> Result<CommandReply<ExecutionStart>> {
        let wait = self.queue_command(|reply| Command::ExecuteParameterized { request, reply })?;
        Ok(Box::pin(async move {
            wait.await.map_err(|_| Self::closed_error())?
        }))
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
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    async fn cancel(&self, query_id: &QueryId) -> Result<()> {
        self.ensure_open()?;
        let active = self
            .state
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match *active {
            Some(current) if current == *query_id => {
                // 重复取消保持成功，不重复中断。
                if !self.state.cancelled.swap(true, Ordering::SeqCst) {
                    self.interrupt.interrupt();
                }
                Ok(())
            }
            Some(_) => Err(Error::not_found(
                ErrorCode::QUERY_NOT_FOUND,
                "This query is not running",
            )),
            // 查询已结束：取消是幂等的。
            None => Ok(()),
        }
    }

    async fn close_query(&self, query_id: &QueryId) -> Result<()> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::CloseQuery {
                query_id: *query_id,
                reply,
            })
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    async fn begin_transaction(&self, options: TransactionOptions) -> Result<TransactionId> {
        self.begin_with_snapshot(options, None).await
    }

    async fn begin_table_snapshot(
        &self,
        object: &sqarvo_driver_api::ObjectRef,
        _options: &sqarvo_driver_api::BrowseOptions,
    ) -> Result<TransactionId> {
        crate::metadata::validate_session(self.session_id(), object)?;
        self.begin_with_snapshot(
            TransactionOptions {
                isolation: IsolationLevel::Serializable,
                read_only: true,
            },
            Some(object.clone()),
        )
        .await
    }

    fn retire_unsettled_operation(&self) {
        self.closed.store(true, Ordering::Release);
        if self.state.snapshot_retired.swap(true, Ordering::AcqRel) {
            return;
        }
        self.interrupt.interrupt();
        let (reply, _) = oneshot::channel();
        let _ = self.sender.send(Command::Close { reply });
    }

    async fn wait_table_snapshot_retired(&self) {
        let _ = self.native_exit.clone().changed().await;
    }

    async fn commit_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        let wait = self.queue_command(|reply| Command::Commit {
            strict: false,
            transaction_id: *transaction_id,
            reply,
        })?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    fn dispatch_commit(&self, transaction_id: TransactionId) -> Result<CommandReply<()>> {
        let wait = self.queue_command(|reply| Command::Commit {
            strict: true,
            transaction_id,
            reply,
        })?;
        Ok(Box::pin(async move {
            wait.await.map_err(|_| Self::closed_error())?
        }))
    }

    async fn rollback_transaction(&self, transaction_id: &TransactionId) -> Result<()> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Rollback {
                transaction_id: *transaction_id,
                reply,
            })
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    async fn close(&self) -> Result<()> {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let (reply, _) = oneshot::channel();
            let _ = self.sender.send(Command::Close { reply });
        }
        // Admission can be closed before the actor releases its native connection.
        self.wait_table_snapshot_retired().await;

        let join = self
            .join
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = join {
            tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await
            .map_err(|error| {
                Error::internal("The SQLite session thread did not shut down successfully")
                    .with_source(error)
            })?;
        }
        Ok(())
    }
}

impl SqliteSession {
    fn classify_worker_loss(error: Error) -> Error {
        if error.code() == SESSION_CLOSED {
            Error::not_found(ErrorCode::SESSION_NOT_FOUND, "SQLite query worker exited")
                .with_source(error)
        } else {
            error
        }
    }

    async fn send_execute(
        &self,
        request: ExecuteRequest,
        explain: bool,
        cancel: Option<QueryCancellation>,
    ) -> Result<ExecutionStart> {
        let wait = self.queue_command(|reply| Command::Execute {
            request,
            explain,
            script: false,
            cancel,
            reply,
        })?;
        wait.await.map_err(|_| Self::closed_error())?
    }

    async fn begin_with_snapshot(
        &self,
        options: TransactionOptions,
        snapshot: Option<sqarvo_driver_api::ObjectRef>,
    ) -> Result<TransactionId> {
        self.ensure_open()?;
        let (reply, wait) = oneshot::channel();
        self.sender
            .send(Command::Begin {
                options,
                snapshot,
                reply,
            })
            .map_err(|_| Self::closed_error())?;
        wait.await.map_err(|_| Self::closed_error())?
    }
}

impl Drop for SqliteSession {
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let (reply, _wait) = oneshot::channel();
            let _ = self.sender.send(Command::Close { reply });
        }
    }
}

/// 连接建立时显式设置的写锁等待上限（ADR 0021 决策 5）。
///
/// **只设 `busy_timeout`，不改 `journal_mode`**：
///
/// - `busy_timeout` 只决定「遇到锁时等多久再报 `SQLITE_BUSY`」，对文件形态、持久化
///   与跨连接可见性零副作用；两个连接同时写时，后来者等待而不是立刻失败；
/// - 切到 WAL 会派生 `-wal` / `-shm` 文件、改变持久化与检查点语义，只读连接也无法
///   切换，属于连接之外的产品决策，不在驱动建立连接时偷偷做。
///
/// rusqlite 0.41 当前的新连接默认值也是 5000 ms，但那是上游实现细节；契约要求
/// 驱动显式设置，避免上游改默认值时行为悄悄漂移。
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(5_000);

/// 打开 SQLite 连接。只读模式不会创建文件。
pub(crate) fn open_connection(path: &str, read_only: bool) -> Result<Connection> {
    let connection = if path == ":memory:" {
        if read_only {
            return Err(Error::invalid_argument(
                ErrorCode::CONFIG_INVALID,
                "Memory database does not support read-only mode",
            ));
        }
        Connection::open_in_memory().map_err(map_open_error)?
    } else {
        let flags = if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_URI
        };
        Connection::open_with_flags(path, flags).map_err(map_open_error)?
    };
    configure_busy_timeout(connection)
}

/// Opens a literal file path without SQLite's CREATE or URI flags.
pub(crate) fn open_existing_connection(
    path: &str,
    read_only: bool,
    identity: Option<FileIdentity>,
) -> Result<Connection> {
    if let Some(identity) = identity {
        identity.verify_path(std::path::Path::new(path))?;
    }
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let flags = if identity.is_some() {
        flags | OpenFlags::SQLITE_OPEN_NOFOLLOW
    } else {
        flags
    };
    let connection = Connection::open_with_flags(path, flags).map_err(map_open_error)?;
    if let Some(identity) = identity {
        identity.verify_connection(&connection)?;
        if connection.path() != Some(path) {
            return Err(Error::new(
                crate::error::SQLITE_IDENTITY_UNAVAILABLE,
                ErrorCategory::FailedPrecondition,
                "SQLite resolved the selected file to a different path",
            ));
        }
    }
    let connection = configure_busy_timeout(connection)?;
    // Opening a handle is lazy. Force SQLite to read the actual database schema.
    connection
        .query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
            row.get::<_, i64>(0)
        })
        .map_err(|error| {
            if matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
            ) {
                Error::invalid_argument(
                    crate::error::SQLITE_INVALID_FILE,
                    "Malformed SQLite database",
                )
            } else {
                map_sqlite_error(error, "Failed to read the SQLite database schema")
            }
        })?;
    if let Some(identity) = identity {
        identity.verify_path(std::path::Path::new(path))?;
    }
    Ok(connection)
}

fn configure_busy_timeout(connection: Connection) -> Result<Connection> {
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| map_sqlite_error(error, "Failed to set the SQLite busy timeout"))?;
    Ok(connection)
}

#[cfg(test)]
mod type_mapping_tests {
    use super::*;

    #[test]
    fn declared_boolean_maps_to_integer_in_result_sets() {
        // 与 metadata.rs::declared_type 同一口径：BOOLEAN 以 INTEGER 0/1 存储，
        // 按小整数返回而不是 Unsupported，结果集里的这一列才不会被判成不可编辑。
        let expected = ColumnType::Integer {
            bits: 8,
            unsigned: false,
        };
        assert_eq!(map_declared_type(Some("BOOLEAN")), expected);
        assert_eq!(map_declared_type(Some("bool")), expected);
        assert_eq!(
            map_declared_type(None),
            ColumnType::Unsupported {
                type_name: String::new(),
            }
        );
    }

    #[test]
    fn declared_datetime_maps_to_text_in_result_sets() {
        // 与 metadata.rs::declared_type 同一口径：ADR 0009 规定日期类以 TEXT 存储时
        // 按 Text 返回，不猜测解析。声明类型报 Text 而非 Unsupported，结果集里的
        // create_time/update_time 才不会被判成不可编辑。
        let expected = ColumnType::Text { length: None };
        assert_eq!(map_declared_type(Some("DATE")), expected);
        assert_eq!(map_declared_type(Some("DATETIME")), expected);
        assert_eq!(map_declared_type(Some("TIMESTAMP")), expected);
        assert_eq!(map_declared_type(Some("datetime(6)")), expected);
    }
}

#[cfg(test)]
mod execute_cancellation_tests {
    use super::*;

    #[test]
    fn file_cancel_during_native_prepare_preserves_only_committed_prefix() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        use std::sync::mpsc::sync_channel;
        use std::time::Duration;

        let file = tempfile::NamedTempFile::new().unwrap();
        let mut connection = Connection::open(file.path()).unwrap();
        connection
            .execute_batch("CREATE TABLE prefix(id); CREATE TABLE following(id);")
            .unwrap();
        let interrupt = connection.get_interrupt_handle();
        let state = Arc::new(QueryState {
            #[cfg(windows)]
            attachments: Attachments::default(),
            session_id: SessionId::new(),
            active: Mutex::new(Some(QueryId::new())),
            cancelled: AtomicBool::new(false),
            snapshot_retired: AtomicBool::new(false),
        });
        let (pause_signal, paused) = sync_channel(1);
        let (resume, resumed) = sync_channel(1);
        let mut prepares = 0;
        connection
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if matches!(
                    ctx.action,
                    AuthAction::Insert {
                        table_name: "following"
                    }
                ) {
                    prepares += 1;
                    // The first native prepare locates the tail. Pause the second,
                    // executable prepare before control returns to the row step.
                    if prepares == 2 {
                        pause_signal.send(()).unwrap();
                        resumed.recv_timeout(Duration::from_secs(3)).unwrap();
                    }
                }
                Authorization::Allow
            }))
            .unwrap();
        let executing = Arc::clone(&state);
        let thread = std::thread::spawn(move || {
            execute_file(
                &mut connection,
                "INSERT INTO prefix VALUES (1); INSERT INTO following VALUES (2);",
                &executing,
                None,
            )
        });
        paused.recv_timeout(Duration::from_secs(3)).unwrap();
        state.cancelled.store(true, Ordering::SeqCst);
        interrupt.interrupt();
        resume.send(()).unwrap();
        let error = thread.join().unwrap().unwrap_err();
        assert_eq!(error.code(), ErrorCode::QUERY_CANCELLED);
        let observer = Connection::open(file.path()).unwrap();
        let counts: (i64, i64) = observer
            .query_row(
                "SELECT (SELECT count(*) FROM prefix), (SELECT count(*) FROM following)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (1, 0));
    }

    #[tokio::test]
    async fn revoked_command_never_runs_sql_on_the_actor() {
        let session = SqliteSession::connect(":memory:".to_owned(), false)
            .await
            .unwrap();
        let request = |sql: &str| ExecuteRequest {
            query_id: QueryId::new(),
            sql: sql.to_owned(),
            max_rows: Some(10),
            timeout: None,
        };
        let create = request("CREATE TABLE revoked (id INTEGER)");
        let cancel = QueryCancellation::new(create.query_id);
        cancel.cancel();
        let error = session
            .execute_cancellable(create, cancel)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::QUERY_CANCELLED);

        let check = session
            .execute(request(
                "SELECT name FROM sqlite_master WHERE name = 'revoked'",
            ))
            .await
            .unwrap();
        assert_eq!(
            check.first_batch.unwrap().rows,
            Vec::<sqarvo_driver_api::Row>::new()
        );
        session.close().await.unwrap();
    }
}

#[cfg(test)]
mod snapshot_close_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_file_domain_failed_rollback_retires_actor_under_reservation() {
        use crate::table_action::windows_file::{REGISTRY_TEST, track_session};
        use crate::table_data::TableDataRequest;
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
        use sqarvo_driver_api::{ObjectKind, ObjectRef, QualifiedName, table_action::TableAction};

        // SQLite owns this callback until the native connection is closed.
        struct CloseProbe(Connection, Arc<AtomicBool>);
        impl Drop for CloseProbe {
            fn drop(&mut self) {
                self.1
                    .store(track_session(&self.0, false).is_err(), Ordering::Release);
            }
        }
        let _isolation = REGISTRY_TEST.blocking_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollback.sqlite");
        let mut db = Connection::open(&path).unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys=ON; CREATE TABLE t(id INTEGER);
             INSERT INTO t VALUES(1),(2);
             CREATE TRIGGER keep_one BEFORE DELETE ON t WHEN old.id=2
             BEGIN SELECT RAISE(IGNORE); END",
        )
        .unwrap();
        let protected = Arc::new(AtomicBool::new(false));
        let probe = CloseProbe(Connection::open(&path).unwrap(), Arc::clone(&protected));
        db.authorizer(Some(move |ctx: AuthContext<'_>| {
            let _keep_alive = &probe;
            if matches!(
                ctx.action,
                AuthAction::Transaction {
                    operation: TransactionOperation::Rollback
                }
            ) {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }))
        .unwrap();
        let session_id = SessionId::new();
        let state = Arc::new(QueryState {
            attachments: Attachments::default(),
            session_id,
            active: Mutex::new(None),
            cancelled: AtomicBool::new(false),
            snapshot_retired: AtomicBool::new(false),
        });
        let (sender, receiver) = mpsc::unbounded_channel();
        let (reply, result) = oneshot::channel();
        sender
            .send(Command::TableData {
                request: TableDataRequest::Action {
                    object: ObjectRef {
                        session_id,
                        qualified_name: QualifiedName::new(Some("main".into()), None, "t"),
                        kind: ObjectKind::Table,
                    },
                    action: TableAction::Empty,
                    editors: vec![],
                },
                reply,
            })
            .unwrap();
        let (reply, later) = oneshot::channel();
        sender.send(Command::SessionContext { reply }).unwrap();
        drop(sender);
        run_connection(db, receiver, state, false);
        let Err(error) = result.blocking_recv().unwrap() else {
            panic!("unexpected action success")
        };
        assert_eq!(
            error.code(),
            ErrorCode::from_static("table_data.action_outcome_unknown")
        );
        assert!(later.blocking_recv().is_err());
        assert!(protected.load(Ordering::Acquire));
        let observer = Connection::open(&path).unwrap();
        assert!(track_session(&observer, false).unwrap().is_some());
        assert_eq!(
            observer
                .query_row("SELECT count(*) FROM t", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn close_waits_for_retired_snapshot_connection() {
        use std::future::{Future, poll_fn};
        use std::task::Poll;

        let database = tempfile::NamedTempFile::new().unwrap();
        let connection = Connection::open(database.path()).unwrap();
        connection
            .execute_batch("CREATE TABLE probe(id INTEGER PRIMARY KEY); BEGIN")
            .unwrap();
        connection
            .query_row("SELECT COUNT(*) FROM probe", [], |_| Ok(()))
            .unwrap();
        let interrupt = Arc::new(connection.get_interrupt_handle());
        let (sender, mut commands) = mpsc::unbounded_channel();
        let (native_owner, native_exit) = tokio::sync::watch::channel(());
        let (releasing, release) = oneshot::channel();
        let join = std::thread::spawn(move || {
            let _native_owner = native_owner;
            assert!(matches!(
                commands.blocking_recv(),
                Some(Command::Close { .. })
            ));
            // The actor has received retirement but still holds its native lock.
            let _ = release.blocking_recv();
            drop(connection);
        });
        let session_id = SessionId::new();
        let session = SqliteSession {
            table_action_domain: None,
            read_only: false,
            session_id,
            sender,
            closed: AtomicBool::new(false),
            join: Mutex::new(Some(join)),
            native_exit,
            interrupt,
            state: Arc::new(QueryState {
                #[cfg(windows)]
                attachments: Attachments::default(),
                session_id,
                active: Mutex::new(None),
                cancelled: AtomicBool::new(false),
                snapshot_retired: AtomicBool::new(false),
            }),
        };
        session.retire_table_snapshot();

        let mut close = std::pin::pin!(session.close());
        let mut repeated_close = std::pin::pin!(session.close());
        poll_fn(|cx| {
            assert!(close.as_mut().poll(cx).is_pending());
            assert!(repeated_close.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        let independent = Connection::open(database.path()).unwrap();
        independent.busy_timeout(std::time::Duration::ZERO).unwrap();
        assert!(independent.execute_batch("BEGIN EXCLUSIVE").is_err());
        releasing.send(()).unwrap();
        let (close, repeated_close) =
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                tokio::join!(close, repeated_close)
            })
            .await
            .unwrap();
        close.unwrap();
        repeated_close.unwrap();
        independent
            .execute_batch("BEGIN EXCLUSIVE; ROLLBACK")
            .unwrap();
    }
}
