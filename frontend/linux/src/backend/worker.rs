//! 后台握手 worker：tokio 运行时独占一个线程，GTK 主线程只收发消息。
//!
//! 线程模型：
//!
//! - UI → worker：`tokio::sync::mpsc`（`send` 永不阻塞主线程）；
//! - worker → UI：`async_channel`，由主线程用 `glib::spawn_future_local` 消费，
//!   保证更新 GTK 对象的代码只在主线程执行。
//!
//! worker 负责整条启动链路：获取端点 → 建立 Channel → `GetVersion` 核对版本 →
//! 进入已连接状态（周期性 `GetHealth` 探测）→ 收到断开/退出指令时清理子进程。
//!
//! # 连接对话框（#27）
//!
//! 「测试连接」与「保存并连接」都在本线程执行：写凭据（`CredentialService`）、
//! `TestConnection`、`Connect`、`ListSessions` 全是异步 RPC，绝不能跑在 GTK 主线程上。
//! UI 只提交 [`ConnectionDraft`]，拿回 [`TestReport`] / [`ConnectOutcome`] 或分类错误。
//! 密码随 [`Command`] 进入本线程后再也不离开：结果类型与日志里都只有引用。
//!
//! # 一标签一会话（#116，ADR 0021）
//!
//! 后端连接仍是**单进程、单 Channel、多会话**：本 worker 用一个 `BackendClient`，
//! 为每个标签持有自己的数据库会话与执行状态（查询游标 / 表游标 / 事务 / 在途批次）。
//! 所有命令与事件都带 [`TabId`]，主线程按标签路由——**不存在**「按最近一次请求推断
//! 归属」的路径。
//!
//! 「保存并连接」建立的会话先挂在 `pooled` 里，由**第一个**标签在指纹（驱动 + 地址 +
//! 库 + 凭据引用）完全一致时领养：这样连接对话框不会留下一条没人用的会话，
//! 验收里的「1 条浏览会话 + N 个标签会话」也才数得清。
//!
//! # 取消与关闭（#117）
//!
//! 归属判定（哪个标签、哪一代结果、这次取消是否已发过）抽在 [`crate::backend::routing`]，
//! 纯函数 + 单测。本文件只负责把判定结果落成 RPC：
//!
//! - `Executed` / `Fetched` 带发起时的**代数**；对不上（标签已关闭、或同一标签里更早一次
//!   执行的结果晚到）就丢弃并补发 `Close`，绝不写进当前查询；
//! - 取消只作用于目标标签的槽位，重复取消不再发 RPC；
//! - `CloseTabSession` 先摘归属，再在**后台**按 Cancel → Close → Disconnect 收尾，
//!   worker 循环不等待这些 RPC（否则关标签会把其它标签的翻页结果堵在队列里）。
//!
//! 每条事件都带 `tab_id`：标签已关闭就丢弃并记一行日志，不会落到别的标签或已摘掉的控件。

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use uuid::Uuid;

use crate::backend::client::{BackendClient, DriverSummary, VersionInfo};
use crate::backend::connection::{ConnectOutcome, ConnectionDraft, ConnectionFailure, TestReport};
use crate::backend::endpoint::{self, EndpointInfo};
use crate::backend::error::BackendError;
use crate::backend::execution::{ExecutionSnapshot, RunInput, RunRequest};
use crate::backend::query::{
    ExecuteOutcome, FetchOutcome, MAX_ROWS_PER_BATCH, QueryFailure, ResultBudget, ResultMeter,
    RowView, SessionDatabaseContext, StatementView,
};
use crate::backend::routing::{CancelPlan, Delivery, QuerySlots};
use crate::backend::supervisor::{BackendSupervisor, Stage};
use crate::backend::table::{
    ApplyReport, BrowsePage, BrowseQuery, BrowseSpec, InsertReport, TABLE_PAGE_SIZE, TableEntry,
    TableFailure, TableOpen, TxnSnapshot,
};
use crate::browse_view::BrowseCapabilities;
use crate::config::{self, SavedConnection};
use crate::export::{
    ExportProgress, ExportReport, ExportRow, ExportSink, ExportTally, FormatOptions, SqlTable,
};
use crate::proto::services::v1::{
    CancelTableSnapshotRequest, ConnectionParams, DisconnectRequest, InsertRow, IsolationLevel,
    ObjectRef, ReadTableSnapshotRequest, RowDelete, RowUpdate, SchemaSessionBinding,
    TransactionState, connection_service_client::ConnectionServiceClient, table_snapshot_event,
};
use crate::sqlite_open::SqliteFile;
use crate::submit_batch::{CancelRequest, SubmitOutcome, SubmitRegistry, SubmitSnapshot};

/// 已连接状态下的健康探测间隔。
const HEALTH_INTERVAL: Duration = Duration::from_secs(5);

/// 取消标志的轮询间隔：让握手与退出指令的竞争尽快收敛。
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// A structure connection can require an exact native default catalog while
/// retaining the saved profile's verified connection parameters.
#[derive(Debug)]
pub(crate) struct StructureSession {
    pub binding: SchemaSessionBinding,
    pub mysql_catalog: Option<String>,
}

/// 一次行变更提交的选项（风险确认 + 随批插入的新行）。
///
/// 插入与更新走同一次「提交更改」：界面先提交新行（`InsertRows`，整批原子），
/// 成功后再提交脏行——两者都在这里表达，worker 只需看 `inserts` 是否为空。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubmitOptions {
    /// 风险确认（> 100 行或包含删除时由界面确认后置为 true）。
    pub acknowledge_risk: bool,
    /// 待插入的行（单行插入 = 一条；空表示本次只提交更新/删除）。
    pub inserts: Vec<InsertRow>,
    pub source_query_id: String,
    pub browse_edit_proof: String,
}

impl SubmitOptions {
    /// 只提交行变更（不插入）。
    #[must_use]
    pub fn changes(acknowledge_risk: bool) -> Self {
        Self {
            acknowledge_risk,
            inserts: Vec::new(),
            source_query_id: String::new(),
            browse_edit_proof: String::new(),
        }
    }

    /// 只插入一批新行（不带更新/删除）。
    #[must_use]
    pub fn insert(rows: Vec<InsertRow>, acknowledge_risk: bool) -> Self {
        Self {
            acknowledge_risk,
            inserts: rows,
            source_query_id: String::new(),
            browse_edit_proof: String::new(),
        }
    }
}

/// 开始事务的选项（隔离级别 + 只读）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeginOptions {
    /// 是否只读事务。
    pub read_only: bool,
    /// 隔离级别；`Unspecified` = 交给数据库默认值。
    pub isolation: IsolationLevel,
}

impl BeginOptions {
    /// 默认隔离级别 + 指定的只读开关。
    #[must_use]
    pub fn new(read_only: bool, isolation: IsolationLevel) -> Self {
        Self {
            read_only,
            isolation,
        }
    }
}

/// 标签 ID（一标签一会话，ADR 0021）。
///
/// worker 的每条会话级命令与事件都要求它：主线程按标签路由，不按「最近一次请求」推断。
pub type TabId = String;

/// 会话库上下文请求的结果回执（oneshot：一次请求一次回答，不广播）。
///
/// 主线程用 `glib::spawn_future_local` 直接等它；worker 在自己的 tokio 任务里发出结果。
pub type SessionContextReply =
    tokio::sync::oneshot::Sender<Result<SessionDatabaseContext, QueryFailure>>;

/// 主线程侧的等待端（配 [`SessionContextReply`]）。
///
/// 它不是 `Send` 之外的特殊类型：`glib::spawn_future_local(async { wait.await })` 直接就能
/// 消费——tokio 的 oneshot 不依赖运行时，唤醒由 worker 线程触发，主线程只是重新调度这个 future。
pub type SessionContextWait =
    tokio::sync::oneshot::Receiver<Result<SessionDatabaseContext, QueryFailure>>;

/// 标签会话建立成功后的可展示信息（不含密码 / 凭据引用）。
#[derive(Debug, Clone)]
pub struct TabSessionOpened {
    /// 标签 ID（与请求逐字一致）。
    pub tab_id: TabId,
    /// 后端会话 ID：该标签所有 RPC 都用它。
    pub session_id: String,
    /// 后端连接 ID（关闭标签时 `Disconnect` 用它）。
    pub connection_id: String,
    /// 驱动 ID（隔离级别能力与只读判定用）。
    pub driver_id: String,
    /// 驱动能力位名称（`ConnectResponse.capabilities`）。
    ///
    /// 查询标签的库选择器按 `session_catalog_switch` 决定是否渲染（ADR 0030）：
    /// 能力位来自服务端，前端不按驱动名猜。
    pub capabilities: Vec<String>,
    /// 从发起到拿到的毫秒数；领养时为 0。
    pub latency_millis: u64,
    /// 是否是领养「保存并连接」留下的那条会话（不额外占一条连接）。
    pub adopted: bool,
    /// Database verified on the PostgreSQL connection opened for this tab.
    pub physical_database: Option<String>,
}

/// UI 发给 worker 的指令。
///
/// 连接类指令携带 [`ConnectionDraft`]（含本次输入的密码）：草稿被移进 worker 线程，
/// 处理完即丢弃，不会被存进任何长期结构。
#[derive(Debug)]
pub enum Command {
    ResolveTableActionImpact {
        request: crate::proto::services::v1::ResolveTableActionImpactRequest,
        reply: tokio::sync::oneshot::Sender<
            Result<Vec<crate::proto::services::v1::TableActionRelation>, String>,
        >,
    },
    ExecuteTableAction {
        request: crate::proto::services::v1::ExecuteTableActionRequest,
        reply: tokio::sync::oneshot::Sender<Result<(), super::schema::SettlementError>>,
    },
    ReadSchema {
        read: super::schema::Read,
        reply: tokio::sync::oneshot::Sender<Result<super::schema::Response, String>>,
    },
    EditorMetadata {
        tab_id: Option<String>,
        session_id: String,
        catalog: String,
        scope: super::assist::Lookup,
        reply: tokio::sync::oneshot::Sender<Result<super::assist::Rows, String>>,
    },
    /// 读取共享 MCP 策略、统计档案或持久化用户已确认的策略变更。
    McpServer {
        request: super::mcp_server::Action,
        reply: Sender<Result<super::mcp_server::Snapshot, &'static str>>,
    },
    McpPolicy {
        request: super::mcp_access::PolicyRequest,
        reply: Sender<Option<super::mcp_access::PolicyReply>>,
    },
    /// 发起握手（已在连接中时忽略）。
    Connect,
    /// 主动断开：终止自己启动的后端并进入断开状态。
    Disconnect,
    /// 应用退出：清理后结束 worker 线程。
    Shutdown,
    InspectSqliteFile {
        file: SqliteFile,
        profiles: Vec<SavedConnection>,
        reply: tokio::sync::oneshot::Sender<Result<Option<SavedConnection>, ConnectionFailure>>,
    },
    /// 测试连接：写凭据 → `TestConnection`。
    TestConnection {
        request: Uuid,
        draft: Box<ConnectionDraft>,
    },
    /// 删除指定版本的连接档案，保留其凭据。
    DeleteProfile { profile_id: String, revision: u64 },
    /// 保存并连接：写凭据 → `TestConnection` → `Connect` → `ListSessions` → 写配置。
    SaveAndConnect {
        request: Uuid,
        draft: Box<ConnectionDraft>,
    },
    /// 只保存（编辑已有连接）：写凭据 → 写配置，**不**建会话、不连库。
    SaveOnly {
        request: Uuid,
        draft: Box<ConnectionDraft>,
    },
    /// 为标签建立一条**新的**数据库会话（或领养「保存并连接」留下的那条）。
    OpenTabSession {
        /// 标签 ID。
        tab_id: TabId,
        /// Frontend attempt that owns the session.
        attempt: u64,
        /// UUID of the saved profile bound to this tab.
        profile_id: String,
        /// 连接参数（只带凭据引用，不含密码）。
        params: Box<ConnectionParams>,
        /// 会话显示名（日志与诊断用）。
        display_name: String,
        structure: Option<StructureSession>,
    },
    /// 关闭标签会话：尽力取消在途查询 / 批次，再 `Disconnect`。
    CloseTabSession {
        /// 标签 ID。
        tab_id: TabId,
        request: u64,
    },
    /// 执行 SQL（使用该标签自己的会话）。
    ExecuteSql(RunRequest),
    /// 读会话的库上下文真值（`ConnectionService.GetSessionContext`）。
    ///
    /// 结果按 oneshot 回给调用方（主线程用 `glib::spawn_future_local` 等它），不进事件泵：
    /// 这是一次轻量往返，回答只属于发起它的那次刷新，广播出去反而要再按请求 ID 分拣。
    FetchSessionContext {
        /// 标签 ID（会话归属）。
        tab_id: TabId,
        /// 结果回执。
        reply: SessionContextReply,
    },
    /// 把会话切到某个库（`ConnectionService.SetSessionContext`，ADR 0030）。
    ///
    /// 返回切完之后的上下文，调用方不必再问一次。
    SetSessionContext {
        /// 标签 ID（会话归属）。
        tab_id: TabId,
        /// 目标库；空串 = 不改变（服务端幂等返回当前上下文）。
        catalog: String,
        /// 结果回执。
        reply: SessionContextReply,
    },
    /// Fetch the next batch for an explicitly identified result.
    FetchNext {
        tab_id: TabId,
        ordinal: u64,
        query_id: String,
        statement_index: u32,
    },
    /// 取消当前查询（幂等：重复调用不会重复发 RPC，也不产生错误提示）。
    CancelQuery { tab_id: TabId, ordinal: u64 },
    /// 关闭当前查询游标（界面关闭结果、断连、退出时调用）。
    CloseQuery {
        /// 标签 ID。
        tab_id: TabId,
    },
    /// 列出某条会话的表与视图（元数据根节点）。使用调用方给定的会话（浏览会话）。
    #[allow(
        dead_code,
        reason = "v0.2.3.2 删掉侧栏平铺列表后界面不再发起 ListTables；RPC 接线保留（Event::Tables 仍消费）"
    )]
    ListTables {
        /// 用来查询元数据的会话 ID（不是标签会话）。
        session_id: String,
    },
    /// 打开（或重新打开）一张表：按 offset 浏览首页 + 读取主键（#118）。
    OpenTable {
        /// 标签 ID。
        tab_id: TabId,
        /// 目标对象。
        reference: Box<ObjectRef>,
        request: Option<u64>,
        resume: Option<Box<BrowseQuery>>,
    },
    /// Retire the object, its pending responses and its cached write evidence.
    InvalidateTable { tab_id: TabId },
    /// 跳到指定 offset（分页器的首页/上页/下页/末页）。
    BrowseToOffset {
        /// 标签 ID。
        tab_id: TabId,
        /// 起始行（0 起）；None 表示重读当前有效页。
        offset: Option<u64>,
    },
    /// 下一页（QA 的滚行探测；界面翻页走 `BrowseToOffset`）。
    BrowseNextPage {
        /// 标签 ID。
        tab_id: TabId,
    },
    /// 换排序 / 筛选：**回到第一页**并重新取数（#118）。
    SetBrowse {
        /// 标签 ID。
        tab_id: TabId,
        request: u64,
        object: Box<ObjectRef>,
        spec: BrowseSpec,
    },
    /// 重新浏览当前表的第一页（保持排序/筛选；提交/回滚后刷新）。
    ReloadTable {
        /// 标签 ID。
        tab_id: TabId,
    },
    /// 按当前排序与筛选流式读取已验证的表快照。
    ///
    /// 与 [`Command::BrowseToOffset`] 的区别：这条**不改**标签的浏览状态（不动用户
    /// 正在看的那一页），也不把整表读进内存——后台线程边读边写，进度每页回报一次。
    ExportTable {
        /// 目标表的对象引用（含所属标签的会话 ID：`ExportSource` 拿不到 `tab_id`）。
        object: Box<ObjectRef>,
        /// 目标文件（绝对路径；写入前由 `ExportSink` 再校验一次）。
        target: PathBuf,
        /// 写出口径（公式注入防护开关；SQL 导出不使用）。
        options: FormatOptions,
        /// SQL 输出参数（`None` = CSV，一行一条 INSERT 时是 `Some`）。
        sql: Option<SqlTable>,
        /// 是否在文件头写建表语句（转储表）。
        with_ddl: bool,
        /// 冻结的浏览查询：`None` = 用该标签当前的排序 / 筛选。
        ///
        /// 对象树右键「转储表」没有标签：这里直接给一份「第一页、无排序无筛选」，
        /// 表名与会话仍在 `object` 里，因此不需要标签也能读完整张表。
        base: Option<BrowseQuery>,
        /// 目标已存在时是否覆盖（界面已经确认过）。
        allow_overwrite: bool,
        /// 取消位（点取消 / 关闭标签 / 断连 / 退出都会置位；重复置位无副作用）。
        cancel: Arc<AtomicBool>,
        /// 进度与结果（每页一条；`std::sync::mpsc` 让界面不必有异步运行时）。
        progress: std::sync::mpsc::Sender<ExportProgress>,
        /// QA：写满 N 行后走与「取消」相同的清理路径。
        cancel_after_rows: Option<u64>,
    },
    /// 提交一批行变更（值已按列类型转换；不带任何 SQL 文本）。
    ApplyRowChanges {
        /// 标签 ID。
        tab_id: TabId,
        /// 显式目标表：查询标签没有浏览状态，必须由调用方给出；
        /// `None` 表示用该标签当前浏览的表（表数据页的老路径）。
        object: Option<Box<ObjectRef>>,
        /// 更新（主键值 + 列变更）。
        updates: Vec<RowUpdate>,
        /// 删除。
        deletes: Vec<RowDelete>,
        /// 同一次提交信封里的选项（风险确认 + 待插入的新行）。
        options: SubmitOptions,
    },
    /// 取消正在提交的行变更批次（幂等：重复点、批次已结束都只记日志）。
    CancelRowChanges {
        /// 标签 ID。
        tab_id: TabId,
    },
    /// 开始事务（一个会话同时最多一个）。
    BeginTransaction {
        /// 标签 ID。
        tab_id: TabId,
        /// 只读 / 隔离级别。
        options: BeginOptions,
    },
    /// 提交当前事务（幂等）。
    CommitTransaction {
        /// 标签 ID。
        tab_id: TabId,
    },
    /// 回滚当前事务（失败态也可以回滚）。
    RollbackTransaction {
        /// 标签 ID。
        tab_id: TabId,
    },
    /// 后台 RPC 任务的结果（只有 worker 循环会改查询状态，任务只回报）。
    Task(TaskUpdate),
}

/// 后台 RPC 任务回报给 worker 循环的结果。
///
/// 只有 worker 循环持有会话状态：任务完成后不直接改界面，而是回到循环里按 `tab_id`
/// 统一更新状态机，避免「任务还在跑、状态已被下一次点击改掉」的竞争。
#[derive(Debug)]
pub enum TaskUpdate {
    /// 标签会话已建立（`Connect` 返回）。
    TabConnected {
        /// 标签 ID。
        tab_id: TabId,
        /// Frontend attempt that owns the session.
        attempt: u64,
        /// The backend that created the session, also used to release a late reply.
        client: BackendClient,
        backend_pid: u32,
        /// 结果。
        result: Box<Result<ConnectedTab, ConnectionFailure>>,
        rejected_connection: Option<String>,
    },
    TabReleaseSettled {
        tab_id: TabId,
        request: Option<u64>,
        backend_pid: u32,
        target: (BackendClient, String),
        result: Result<(), String>,
    },
    Prepared {
        tab_id: TabId,
        epoch: u64,
        snapshot: Option<ExecutionSnapshot>,
    },
    PriorClosed {
        tab_id: TabId,
        epoch: u64,
        snapshot: ExecutionSnapshot,
        result: Result<(), QueryFailure>,
    },
    /// The context check rejected the run before any Execute RPC was sent.
    PreflightRejected {
        tab_id: TabId,
        epoch: u64,
        failure: QueryFailure,
    },
    /// `Execute` 返回（成功或失败）。
    Executed {
        /// 标签 ID。
        tab_id: TabId,
        /// 发起这次执行时的查询代数（对不上就是过期结果，丢弃）。
        epoch: u64,
        /// 结果。
        result: Result<ExecuteOutcome, QueryFailure>,
    },
    /// `FetchBatch` 返回。
    Fetched {
        /// 标签 ID。
        tab_id: TabId,
        /// 发起这次拉取时的查询代数。
        epoch: u64,
        query_id: String,
        statement_index: u32,
        elapsed: Duration,
        result: Result<FetchOutcome, QueryFailure>,
    },
    /// 用户取消后的服务端结算。结果区关闭保护等待这条回执。
    Cancelled {
        tab_id: TabId,
        epoch: u64,
        query_id: String,
        cancel: Option<Result<(), QueryFailure>>,
        close: Result<(), QueryFailure>,
    },
    /// `Close` 的 RPC 结果（失败只记日志：游标随后端/会话一起消失，或已幂等结束）。
    Closed {
        ordinal: Option<u64>,
        /// 标签 ID（日志归属用）。
        tab_id: TabId,
        /// 被释放的服务端查询 ID。
        query_id: String,
        /// 结果。
        result: Result<(), QueryFailure>,
    },
    /// 表列表（工作区级，不属于任何标签）。
    TablesListed(Result<Vec<TableEntry>, TableFailure>),
    /// 打开表：浏览首页 + 主键定义（`generation` 用于丢弃过期的结果）。
    TableOpened {
        /// 标签 ID。
        tab_id: TabId,
        browse: TableBrowse,
        /// 结果。
        result: Result<OpenedTable, TableFailure>,
    },
    /// 行变更提交结果。
    Applied {
        /// 标签 ID。
        tab_id: TabId,
        attempt: u64,
        /// 结果。
        result: Result<ApplyReport, TableFailure>,
    },
    /// `CancelRowChanges` 的往返结果（失败才需要改界面：批次仍在执行）。
    RowChangesCancel {
        /// 标签 ID。
        tab_id: TabId,
        attempt: u64,
        /// 被取消的批次 ID（与请求逐字一致）。
        query_id: String,
        /// RPC 结果。
        result: Result<(), TableFailure>,
        /// 往返耗时（毫秒），证明取消没有排在批次后面。
        elapsed_ms: u128,
    },
    /// 插入新行结果（`InsertRows`）。
    Inserted {
        /// 标签 ID。
        tab_id: TabId,
        attempt: u64,
        /// 结果。
        result: Result<InsertReport, TableFailure>,
    },
    /// 开始事务。
    TransactionBegun {
        /// 标签 ID。
        tab_id: TabId,
        attempt: u64,
        /// 结果。
        result: Result<TxnSnapshot, TableFailure>,
    },
    /// 提交事务。
    TransactionCommitted {
        /// 标签 ID。
        tab_id: TabId,
        attempt: u64,
        /// 结果。
        result: Result<(), TableFailure>,
    },
    /// 回滚事务。
    TransactionRolledBack {
        /// 标签 ID。
        tab_id: TabId,
        attempt: u64,
        /// 结果。
        result: Result<(), TableFailure>,
    },
    /// 整表导出线程已结束（成功 / 取消 / 失败都走这一条）：摘掉取消登记。
    TableExportDone {
        /// 没有标签时，任务由对象树登记。
        tab_id: Option<TabId>,
        /// 导出任务 ID（登记时给出，逐字回收）。
        id: u64,
        session_id: String,
        lost: Option<String>,
    },
}

/// `Connect` 返回的、标签会话需要记住的三元组。
#[derive(Debug, Clone)]
pub struct ConnectedTab {
    /// 后端连接 ID。
    pub connection_id: String,
    /// 数据库会话 ID。
    pub session_id: String,
    /// 驱动 ID。
    pub driver_id: String,
    /// 驱动能力位名称（`table_browse_sort_filter_total` 等）。
    pub capabilities: Vec<String>,
    /// 建连耗时（毫秒）。
    pub latency_millis: u64,
    pub physical_database: Option<String>,
}

/// 打开表时 worker 拿到的两部分结果。
#[derive(Debug)]
pub struct OpenedTable {
    /// 首页浏览结果。
    pub page: BrowsePage,
    /// 主键列名（按主键顺序）。
    pub primary_key: Vec<String>,
}

/// 查询事件的界面侧表达。
#[derive(Debug)]
pub enum QueryEvent {
    Accepted(Arc<ExecutionSnapshot>),
    Rejected {
        cancelled: bool,
    },
    ExecuteUnconfirmed,
    CancelUnconfirmed,
    CursorClosed,
    PriorCursorClosed,
    CursorCloseFailed(QueryFailure),
    /// 执行成功：语句摘要 + 首批行。
    Started {
        /// 服务端查询 ID。
        query_id: String,
        edit_target: Option<crate::proto::services::v1::QueryEditTarget>,
        /// 语句摘要。
        statements: Vec<StatementView>,
        warnings: Vec<String>,
        limited: bool,
        /// 首批行。
        rows: Vec<RowView>,
        /// 是否还有后续批次。
        has_more: bool,
        /// 已加载行数。
        loaded: u64,
    },
    /// 后续批次到达。
    Batch {
        /// #190：本批行所属语句下标（0 起；单语句恒为 0）。
        statement_index: u32,
        /// 本批行。
        rows: Vec<RowView>,
        /// 该语句是否还有后续批次。
        has_more: bool,
        /// 整个脚本的结果是否已经交付完毕。
        complete: bool,
        elapsed: Duration,
        /// 该语句累计已加载行数。
        loaded: u64,
    },
    /// 实际收到取消或剩余结果读取已停止。
    Cancelled {
        /// 补充说明：例如查询 ID 尚未返回、无法通知服务端。
        note: Option<String>,
    },
    /// 达到客户端结果集上限：保留已接收的行，停止拉取（`result.limit_reached`）。
    Limited {
        /// #190：触顶时正在拉取的语句下标（0 起；单语句恒为 0）。
        statement_index: u32,
        /// 最后一批里放得下的行（可能为空：首批已随 `Started` 送出）。
        rows: Vec<RowView>,
        /// 该语句累计已保留行数。
        loaded: u64,
        /// 触顶记录（原因、已保留行数、生效上限）。
        stop: crate::backend::query::LimitStop,
        elapsed: Option<Duration>,
        has_more: bool,
    },
    /// Failed FetchBatch with its actual request target and measured duration.
    ReadFailed {
        statement_index: u32,
        elapsed: Duration,
        failure: QueryFailure,
    },
    /// 查询失败。
    Failed(QueryFailure),
}

impl QueryEvent {
    /// 事件名（界面事件序列与日志用；与变体一一对应，不随载荷变化）。
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Accepted(_) => "accepted",
            Self::Rejected { .. } => "rejected",
            Self::ExecuteUnconfirmed => "execute-unconfirmed",
            Self::CancelUnconfirmed => "cancel-unconfirmed",
            Self::CursorClosed => "cursor-closed",
            Self::PriorCursorClosed => "prior-cursor-closed",
            Self::CursorCloseFailed(_) => "cursor-close-failed",
            Self::ReadFailed { .. } => "read-failed",
            Self::Started { .. } => "started",
            Self::Batch { .. } => "batch",
            Self::Cancelled { .. } => "cancelled",
            Self::Limited { .. } => "limited",
            Self::Failed(_) => "failed",
        }
    }
}

/// 一个活动查询的 worker 侧状态。
#[derive(Debug)]
struct ActiveQuery {
    /// 服务端查询 ID；`Execute` 返回前为 `None`（协议缺口：此时无法 `Cancel`/`Close`）。
    query_id: Option<String>,
    /// 不透明分页 token（当前语句的游标，与 `cursors[current]` 同步）。
    page_token: String,
    /// 当前语句是否还有后续批次。
    has_more: bool,
    /// 是否有 `Execute` / `FetchBatch` 在途（防止重复拉取）。
    loading: bool,
    ordinal: u64,
    previous: Option<Box<ActiveQuery>>,
    cancel_requested: bool,
    cancel_confirmed: Option<bool>,
    closing: bool,
    release_unconfirmed: bool,
    read_failed_during_cancel: bool,
    cancel_close_confirmed: bool,
    preparation_cancel: Arc<AtomicBool>,
    /// 当前语句已加载行数（下一条的起始行号 = loaded + 1）。
    loaded: u64,
    /// 结果集计量（行数 + 估算字节）：到上限后停止拉取并上报 `result.limit_reached`。
    /// 多语句脚本共享同一份预算（保护的是客户端总内存，不是单条语句）。
    meter: ResultMeter,
    /// #190：逐语句游标（与 `Execute` 返回的语句摘要一一对应；单语句只有一项）。
    cursors: Vec<StatementCursor>,
    /// #190：`FetchNext` 当前目标的语句下标（0 起；单语句恒为 0）。
    current: u32,
}

/// #190：一条语句的分页游标。写语句没有结果集，`has_more` 恒 false。
#[derive(Debug, Clone)]
struct StatementCursor {
    /// 不透明分页 token；尚未首拉的语句为空串（服务端允许 delivered=0 时空 token 首拉）。
    page_token: String,
    /// 该语句是否还有后续批次。
    has_more: bool,
    /// 该语句已加载行数。
    loaded: u64,
    /// 是否已向服务端请求过该语句的行（第一个结果集语句的首批随 `Execute` 交付）。
    started: bool,
}

impl ActiveQuery {
    fn new(budget: ResultBudget) -> Self {
        Self {
            query_id: None,
            page_token: String::new(),
            has_more: false,
            loading: true,
            ordinal: 0,
            previous: None,
            cancel_requested: false,
            cancel_confirmed: None,
            closing: false,
            release_unconfirmed: false,
            read_failed_during_cancel: false,
            cancel_close_confirmed: false,
            preparation_cancel: Arc::new(AtomicBool::new(false)),
            loaded: 0,
            meter: ResultMeter::new(budget),
            cursors: Vec::new(),
            current: 0,
        }
    }

    /// #190：`Execute` 返回后初始化逐语句游标。
    ///
    /// 第一个结果集语句的首批已随 `Execute` 交付（token/has_more/loaded 用当前镜像值）；
    /// 其余结果集语句尚未首拉（空 token，点选后由界面触发首拉）；
    /// 写语句没有游标可言（has_more=false，续拉判定会拦住）。
    fn init_cursors(&mut self, statements: &[StatementView]) {
        let first_result = statements
            .iter()
            .position(|statement| statement.has_result_set);
        self.cursors = statements
            .iter()
            .enumerate()
            .map(|(position, statement)| {
                if Some(position) == first_result {
                    StatementCursor {
                        page_token: self.page_token.clone(),
                        has_more: self.has_more,
                        loaded: self.loaded,
                        started: true,
                    }
                } else if statement.has_result_set {
                    StatementCursor {
                        page_token: String::new(),
                        has_more: false,
                        loaded: 0,
                        started: false,
                    }
                } else {
                    StatementCursor {
                        page_token: String::new(),
                        has_more: false,
                        loaded: 0,
                        started: true,
                    }
                }
            })
            .collect();
        self.current = first_result.map_or(0, |position| position as u32);
    }

    /// #190：把当前语句的游标同步到镜像字段（`FetchNext` 与阻塞判定读镜像）。
    fn sync_current(&mut self) {
        if let Some(cursor) = self.cursors.get(self.current as usize) {
            self.page_token = cursor.page_token.clone();
            self.has_more = cursor.has_more || !cursor.started;
            self.loaded = cursor.loaded;
        }
    }
}

/// `FetchNext` 能否发出下一批；返回 `Some(原因)` 表示必须忽略这次请求。
///
/// 抽成函数是为了单测「超限后不再发 FetchBatch」与「同一时刻只有一批在途」，
/// 并让日志里能直接打印被拦下的原因（便于复核背压）。
fn fetch_block_reason(query: &ActiveQuery) -> Option<&'static str> {
    if query.meter.is_stopped() {
        return Some("已达客户端结果集上限（result.limit_reached）");
    }
    if query.cancel_requested {
        return Some("查询已取消");
    }
    if !query.has_more {
        return Some("没有更多批次");
    }
    if query.loading {
        return Some("上一批仍在途（单批背压）");
    }
    if query.query_id.is_none() {
        return Some("查询 ID 尚未返回");
    }
    None
}

/// Authenticated transport and an OS handle to the process behind that handshake.
#[derive(Clone)]
pub(crate) struct Companion {
    pub(crate) client: BackendClient,
    pub(crate) pid: u32,
    pub(crate) process: Option<std::sync::Arc<std::os::fd::OwnedFd>>,
}

impl std::fmt::Debug for Companion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Companion")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

fn process_handle(pid: u32) -> Option<Arc<std::os::fd::OwnedFd>> {
    use std::os::fd::FromRawFd;
    let pid = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0)?;
    // SAFETY: pidfd_open takes an integer PID and zero flags. A nonnegative
    // result is an owned descriptor for that exact process, never a reused PID.
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    (descriptor >= 0).then(|| {
        // SAFETY: successful pidfd_open returned a fresh descriptor.
        Arc::new(unsafe { std::os::fd::OwnedFd::from_raw_fd(descriptor as libc::c_int) })
    })
}

/// 握手结果。展示字段与浏览路由复用的已认证客户端分开。
#[derive(Debug, Clone)]
pub struct ConnectedSnapshot {
    /// `GetVersion` 返回的后端版本。
    pub service_version: String,
    /// 后端协议版本。
    pub protocol_version: String,
    /// `debug` / `release`。
    pub build_profile: String,
    /// 传输方式描述。
    pub transport: String,
    /// 端点描述文件路径。
    pub endpoint_path: String,
    /// 后端进程 PID。
    pub backend_pid: u32,
    pub(crate) companion: Companion,
    /// 端点描述里记录的版本，用于与 `GetVersion` 对照。
    pub endpoint_service_version: String,
    /// 端点记录与 `GetVersion` 是否不一致（不一致时必须展示）。
    pub version_mismatch: bool,
    /// 后端是否由前端启动。
    pub started_by_frontend: bool,
    /// `SystemService.ListDrivers` 返回的驱动（连接对话框的下拉数据源）。
    ///
    /// 读取失败时为空并已记日志：界面会如实说「后端未返回驱动列表」，
    /// 而不是伪造一份 MariaDB 清单。
    pub drivers: Vec<DriverSummary>,
}

/// 表数据事件的界面侧表达。
#[derive(Debug)]
pub enum TableEvent {
    /// 表已打开 / 已翻到新的一页：列、本页行、只读原因、排序与总数（#118）。
    Opened(Box<TableOpen>, Option<u64>),
    /// 浏览请求失败，携带候选筛选/排序的请求代次（如果有）。
    BrowseFailed(TableFailure, Option<u64>),
    /// 行变更已提交（逐行结果）。
    Applied(ApplyReport),
    /// 新行已插入（或整批回滚）：界面按 `rolled_back` 判定成败，逐行错误码逐条展示。
    Inserted(InsertReport),
    /// 在途提交批次的状态变化（按钮切成「取消提交」/「正在取消…」/恢复）。
    Submit(SubmitSnapshot),
    /// 表数据 / 事务操作失败（已分类，界面直接展示）。
    Failed(TableFailure),
    /// 事务状态变化（徽标数据）。
    Transaction(TxnSnapshot),
}

impl TableEvent {
    /// 事件名（界面事件序列与日志用；与变体一一对应）。
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Opened(..) => "opened",
            Self::BrowseFailed(..) => "failed",
            Self::Applied(_) => "applied",
            Self::Inserted(_) => "inserted",
            Self::Submit(_) => "submit",
            Self::Failed(_) => "failed",
            Self::Transaction(_) => "transaction",
        }
    }
}

/// 一次请求的不可变参数。只有匹配的成功回执能把候选查询发布到工作区。
#[derive(Debug)]
pub struct TableBrowse {
    generation: u64,
    request: Option<u64>,
    object: ObjectRef,
    query: BrowseQuery,
    refresh_current: bool,
}

/// 表数据浏览的 worker 侧状态（cursor 只有这里持有，界面不接触）。
#[derive(Debug)]
struct TableState {
    /// 目标对象（含 session_id）。
    object: ObjectRef,
    /// 最新浏览请求的代次，过期回执直接丢弃。
    generation: u64,
    /// 是否还有下一页。
    has_more: bool,
    /// 是否有一页在途（单批背压）。
    loading: bool,
    /// 本页行数（offset 分页：每次只持有一页）。
    loaded: u64,
    /// 最后成功的浏览参数，供翻页、重读和整表导出使用。
    query: BrowseQuery,
    /// 最近一次拿到的总数三态（`offset > 0` 的页复用，不再重复计数）。
    total_rows: u64,
    /// 总数三态（`TotalKind` 的 `i32`）。
    total_kind: i32,
    /// 请求了精确计数但被跳过。
    total_skipped: bool,
    /// 主键列名（打开时读一次；翻页时复用，不重复读元数据）。
    primary_key: Vec<String>,
}

/// 当前事务（一个会话最多一个）。
#[derive(Debug, Clone)]
struct OpenTransaction {
    /// 事务 ID。
    id: String,
    /// 是否只读。
    read_only: bool,
    /// 是否进入失败态（只能回滚）。
    failed: bool,
}

impl OpenTransaction {
    fn snapshot(&self) -> TxnSnapshot {
        TxnSnapshot {
            transaction_id: Some(self.id.clone()),
            read_only: self.read_only,
            state: if self.failed {
                TransactionState::Failed
            } else {
                TransactionState::Active
            },
        }
    }
}

/// 表数据操作被拦下的原因（本地判定，不发 RPC）。
///
/// offset 分页下「没有更多页」不再是翻页前置条件：末页也允许回到首页/上页。
fn table_block_reason(table: Option<&TableState>, session: Option<&str>) -> Option<&'static str> {
    if session.is_none() {
        return Some(crate::l10n::t("data_page.browse_rejected"));
    }
    let Some(table) = table else {
        return Some(crate::l10n::t("data_page.st_no_table"));
    };
    if table.loading {
        return Some(crate::l10n::t("data_page.pager_still_loading"));
    }
    None
}

/// 每个标签在跑的整表导出：任务 ID → 取消位。
///
/// 界面自己持有取消位（点「取消」直接置位）；这里额外登记是为了让**关闭标签 /
/// 断连 / 退出**也能停下来——否则后台线程会继续把整张表读并写完，往一个已经
/// 没人要的文件里写。摘除靠 `TaskUpdate::TableExportDone`（任务结束即失效）。
#[derive(Debug, Default)]
struct ExportRuns {
    next_id: u64,
    runs: HashMap<u64, Arc<AtomicBool>>,
}

impl ExportRuns {
    /// 登记一次导出，返回任务 ID（从 1 起，逐标签递增）。
    fn begin(&mut self, cancel: Arc<AtomicBool>) -> u64 {
        self.next_id = self.next_id.saturating_add(1);
        self.runs.insert(self.next_id, cancel);
        self.next_id
    }

    /// 置位所有取消位（幂等：重复调用只是再写一次 `true`）；返回在跑的导出数。
    fn cancel_all(&self) -> usize {
        for cancel in self.runs.values() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.runs.len()
    }

    /// 任务结束：摘掉登记（重复摘除无副作用）。
    fn finish(&mut self, id: u64) {
        self.runs.remove(&id);
    }

    /// 在跑的导出数（日志与单测用）。
    #[cfg(test)]
    fn len(&self) -> usize {
        self.runs.len()
    }
}

/// worker 发给 UI 的事件。
///
/// 会话级事件（查询 / 表数据 / 标签会话）**必须**带 `tab_id`：主线程按标签路由，
/// 不做「最近一次请求」推断（ADR 0021 §7）。
#[derive(Debug)]
pub enum Event {
    /// 握手阶段进度（用于 Loading 状态文案）。
    ///
    /// 只携带枚举本身：文案在 UI 线程显示边界经 `Stage::message()` → `l10n::t`
    /// 取。#200 遗留修复后生效语言是**进程级原子全局**（启动设置、只读），worker
    /// 线程构造的状态消息也能取到正确语言的文案；但阶段文案仍统一走显示边界，
    /// worker 不发预渲染字符串。
    Stage(Stage),
    /// 握手完成。
    Connected(ConnectedSnapshot),
    /// 握手失败，错误文案已可直接展示。
    Error(String),
    /// 连接断开（主动断开或后端消失）。
    Disconnected { reason: String },
    /// All database resources belonging to this process are gone.
    BackendSessionsReleased(u32),
    /// 「测试连接」结果（成功含延迟与服务端版本）。
    Tested {
        request: Uuid,
        result: Result<TestReport, ConnectionFailure>,
    },
    /// 「保存并连接」结果。
    ConnectResult {
        request: Uuid,
        name: String,
        result: Result<ConnectOutcome, ConnectionFailure>,
    },
    /// 「保存」（编辑态）的结果。
    Saved {
        request: Uuid,
        result: Result<SavedConnection, ConnectionFailure>,
    },
    /// 启动或修订冲突后从服务端获取的档案列表。
    ProfilesLoaded {
        startup: bool,
        result: Result<Vec<SavedConnection>, ConnectionFailure>,
    },
    /// 删除档案的结果。
    ProfileDeleted {
        profile_id: String,
        result: Result<(), ConnectionFailure>,
    },
    /// 标签会话已建立（或失败）。
    TabSession {
        /// 标签 ID。
        tab_id: TabId,
        /// Frontend attempt that owns the session.
        attempt: u64,
        /// 结果。
        result: Result<TabSessionOpened, ConnectionFailure>,
        release: Result<(), String>,
    },
    /// 标签会话已释放（`Disconnect` 的往返结果）。
    TabSessionClosed {
        /// 标签 ID。
        tab_id: TabId,
        request: u64,
        /// 结果。
        result: Result<(), String>,
    },
    /// 某个标签的会话失效（例如数据库侧断开）：界面把它标成 Disconnected，保留已加载行。
    TabLost {
        /// 标签 ID。
        tab_id: TabId,
        attempt: u64,
        /// 可展示的原因。
        reason: String,
        /// 事务请求缺少确定回执。
        transaction_unconfirmed: bool,
    },
    /// A whole-table export retired this exact database session.
    BrowseSessionRetired { session_id: String, reason: String },
    /// 查询事件（执行 / 分批 / 取消 / 失败），按 `tab_id` 路由。
    Query {
        /// 标签 ID。
        tab_id: TabId,
        ordinal: u64,
        /// 事件本体。
        event: QueryEvent,
    },
    /// 表数据事件（浏览 / 翻页 / 提交 / 事务），按 `tab_id` 路由。
    Table {
        /// 标签 ID。
        tab_id: TabId,
        attempt: u64,
        /// 事件本体。
        event: TableEvent,
    },
    /// 工作区级表列表（平铺回退视图），不属于任何标签。
    Tables(Result<Vec<TableEntry>, TableFailure>),
    /// 清理完成，可以关闭窗口。
    ShutdownComplete,
}

/// worker 线程句柄。
pub struct WorkerHandle {
    commands: UnboundedSender<Command>,
    cancel: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl WorkerHandle {
    /// 启动 worker 线程，返回句柄与事件接收端。
    pub fn spawn(endpoint_path: PathBuf) -> Result<(Rc<Self>, Receiver<Event>), BackendError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| BackendError::Runtime {
                detail: format!("无法创建 tokio 运行时：{error}"),
            })?;

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = unbounded_channel();
        let cancel = Arc::new(AtomicBool::new(false));

        let thread_cancel = Arc::clone(&cancel);
        let loop_commands = commands_tx.clone();
        let join = std::thread::Builder::new()
            .name("sqarvo-backend-worker".to_owned())
            .spawn(move || {
                runtime.block_on(worker_loop(
                    commands_rx,
                    loop_commands,
                    events_tx,
                    endpoint_path,
                    thread_cancel,
                ));
            })
            .map_err(|error| BackendError::Runtime {
                detail: format!("无法创建后端 worker 线程：{error}"),
            })?;

        Ok((
            Rc::new(Self {
                commands: commands_tx,
                cancel,
                join: Mutex::new(Some(join)),
            }),
            events_rx,
        ))
    }

    #[cfg(test)]
    pub(crate) fn test_commands() -> (Rc<Self>, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let (commands, receiver) = unbounded_channel();
        (
            Rc::new(Self {
                commands,
                cancel: Arc::new(AtomicBool::new(false)),
                join: Mutex::new(None),
            }),
            receiver,
        )
    }

    pub async fn editor_metadata(
        &self,
        tab_id: String,
        session_id: String,
        catalog: String,
        scope: super::assist::Lookup,
    ) -> Option<Result<super::assist::Rows, String>> {
        self.read_editor_metadata(Some(tab_id), session_id, catalog, scope)
            .await
    }

    /// Read from the registry's already open browsing session. Design
    /// sessions remain reserved for structure service calls.
    pub(crate) async fn browse_editor_metadata(
        &self,
        session_id: String,
        catalog: String,
        scope: super::assist::Lookup,
    ) -> Option<Result<super::assist::Rows, String>> {
        self.read_editor_metadata(None, session_id, catalog, scope)
            .await
    }

    async fn read_editor_metadata(
        &self,
        tab_id: Option<String>,
        session_id: String,
        catalog: String,
        scope: super::assist::Lookup,
    ) -> Option<Result<super::assist::Rows, String>> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        self.commands
            .send(Command::EditorMetadata {
                tab_id,
                session_id,
                catalog,
                scope,
                reply,
            })
            .ok()?;
        rx.await.ok()
    }

    pub fn mcp_server(
        &self,
        request: super::mcp_server::Action,
    ) -> Receiver<Result<super::mcp_server::Snapshot, &'static str>> {
        let (reply, response) = async_channel::bounded(1);
        let _ = self.commands.send(Command::McpServer { request, reply });
        response
    }

    /// 在 worker 执行 MCP 策略 RPC，返回主线程可异步等待的一次性结果。
    pub fn mcp_policy(
        &self,
        request: super::mcp_access::PolicyRequest,
    ) -> Receiver<Option<super::mcp_access::PolicyReply>> {
        let (reply, response) = async_channel::bounded(1);
        let _ = self.commands.send(Command::McpPolicy { request, reply });
        response
    }

    /// 请求握手。
    pub fn connect(&self) {
        let _ = self.commands.send(Command::Connect);
    }

    /// 请求断开（不退出应用）。
    pub fn disconnect(&self) {
        let _ = self.commands.send(Command::Disconnect);
    }

    pub(crate) async fn inspect_sqlite_file(
        &self,
        file: SqliteFile,
        profiles: Vec<SavedConnection>,
    ) -> Result<Option<SavedConnection>, ConnectionFailure> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.commands
            .send(Command::InspectSqliteFile {
                file,
                profiles,
                reply,
            })
            .map_err(|_| ConnectionFailure::backend_unavailable())?;
        result
            .await
            .map_err(|_| ConnectionFailure::backend_unavailable())?
    }

    /// 请求测试连接（写凭据 + `TestConnection`），非阻塞。
    pub fn test_connection(&self, request: Uuid, draft: ConnectionDraft) -> bool {
        self.commands
            .send(Command::TestConnection {
                request,
                draft: Box::new(draft),
            })
            .is_ok()
    }

    /// 请求保存并连接，非阻塞。
    pub fn save_and_connect(&self, request: Uuid, draft: ConnectionDraft) -> bool {
        self.commands
            .send(Command::SaveAndConnect {
                request,
                draft: Box::new(draft),
            })
            .is_ok()
    }

    /// 只保存连接信息（编辑已有连接用）：写凭据 + 写配置，不建会话。
    pub fn save_only(&self, request: Uuid, draft: ConnectionDraft) -> bool {
        self.commands
            .send(Command::SaveOnly {
                request,
                draft: Box::new(draft),
            })
            .is_ok()
    }

    /// 删除用户确认时的档案版本。
    pub fn delete_profile(&self, profile_id: String, revision: u64) {
        let _ = self.commands.send(Command::DeleteProfile {
            profile_id,
            revision,
        });
    }

    /// 为标签建立一条数据库会话（或领养「保存并连接」留下的那条）。
    pub(crate) fn open_tab_session(
        &self,
        tab_id: &str,
        attempt: u64,
        profile_id: &str,
        params: ConnectionParams,
        display_name: &str,
        structure: Option<StructureSession>,
    ) -> bool {
        self.commands
            .send(Command::OpenTabSession {
                tab_id: tab_id.to_owned(),
                attempt,
                profile_id: profile_id.to_owned(),
                params: Box::new(params),
                display_name: display_name.to_owned(),
                structure,
            })
            .is_ok()
    }

    pub(crate) async fn resolve_table_action_impact(
        &self,
        request: crate::proto::services::v1::ResolveTableActionImpactRequest,
    ) -> Result<Vec<crate::proto::services::v1::TableActionRelation>, String> {
        let (reply, receive) = tokio::sync::oneshot::channel();
        let unavailable = || crate::l10n::t("object_tree.target_unavailable").to_owned();
        self.commands
            .send(Command::ResolveTableActionImpact { request, reply })
            .map_err(|_| unavailable())?;
        receive.await.map_err(|_| unavailable())?
    }

    pub(crate) async fn execute_table_action(
        &self,
        request: crate::proto::services::v1::ExecuteTableActionRequest,
    ) -> Result<(), super::schema::SettlementError> {
        let (reply, receive) = tokio::sync::oneshot::channel();
        let disconnected = || {
            super::schema::SettlementError::Unresolved(
                crate::l10n::t("object_tree.table_action_unknown").to_owned(),
            )
        };
        self.commands
            .send(Command::ExecuteTableAction { request, reply })
            .map_err(|_| disconnected())?;
        receive.await.map_err(|_| disconnected())?
    }

    pub(crate) async fn read_schema(
        &self,
        read: super::schema::Read,
    ) -> Result<super::schema::Response, String> {
        let (reply, receive) = tokio::sync::oneshot::channel();
        self.commands
            .send(Command::ReadSchema { read, reply })
            .map_err(|_| crate::l10n::t("table_design.disconnected").to_owned())?;
        receive
            .await
            .map_err(|_| crate::l10n::t("table_design.disconnected").to_owned())?
    }

    /// 释放标签会话（未提交事务由服务端回滚）。
    pub fn close_tab_session(&self, tab_id: &str, request: u64) {
        let _ = self.commands.send(Command::CloseTabSession {
            tab_id: tab_id.to_owned(),
            request,
        });
    }

    /// 请求执行 SQL，非阻塞（长语句在后台任务里跑，不占主线程）。
    ///
    /// `catalog` 是用户意图（ADR 0030）：非空 = 服务端执行前把这条会话切到该库；
    /// `None` = 不改变会话当前库（旧行为）。
    pub(crate) fn execute_sql(&self, request: RunRequest) -> bool {
        self.commands.send(Command::ExecuteSql(request)).is_ok()
    }

    /// 读这条标签会话的库上下文真值（`GetSessionContext`）。
    ///
    /// 返回 `None` 表示 worker 已经不在了（窗口正在关闭）：调用方不必再等。
    pub fn fetch_session_context(&self, tab_id: &str) -> Option<SessionContextWait> {
        let (reply, wait) = tokio::sync::oneshot::channel();
        self.commands
            .send(Command::FetchSessionContext {
                tab_id: tab_id.to_owned(),
                reply,
            })
            .ok()?;
        Some(wait)
    }

    /// 把会话切到某个库（`SetSessionContext`）；回答里是**切完之后的**上下文。
    pub fn set_session_context(&self, tab_id: &str, catalog: &str) -> Option<SessionContextWait> {
        let (reply, wait) = tokio::sync::oneshot::channel();
        self.commands
            .send(Command::SetSessionContext {
                tab_id: tab_id.to_owned(),
                catalog: catalog.to_owned(),
                reply,
            })
            .ok()?;
        Some(wait)
    }

    /// 请求下一批（界面在接近末尾时调用；worker 自己防止重复请求）。
    pub fn fetch_next(
        &self,
        tab_id: &str,
        ordinal: u64,
        query_id: &str,
        statement_index: u32,
    ) -> bool {
        self.commands
            .send(Command::FetchNext {
                tab_id: tab_id.to_owned(),
                ordinal,
                query_id: query_id.to_owned(),
                statement_index,
            })
            .is_ok()
    }

    /// 请求取消当前查询（幂等）。
    pub fn cancel_query(&self, tab_id: &str, ordinal: u64) {
        let _ = self.commands.send(Command::CancelQuery {
            tab_id: tab_id.to_owned(),
            ordinal,
        });
    }

    /// 请求释放当前查询游标。
    pub fn close_query(&self, tab_id: &str) {
        let _ = self.commands.send(Command::CloseQuery {
            tab_id: tab_id.to_owned(),
        });
    }

    /// 请求列出某条会话的表（非阻塞）：用浏览会话，不占标签会话。
    #[allow(
        dead_code,
        reason = "v0.2.3.2 删掉侧栏平铺列表后没有调用方；保留入口给后续「按会话列表」的诊断"
    )]
    pub fn list_tables(&self, session_id: &str) {
        let _ = self.commands.send(Command::ListTables {
            session_id: session_id.to_owned(),
        });
    }

    /// 请求打开（或重新打开）一张表，非阻塞。
    pub fn open_table(&self, tab_id: &str, reference: ObjectRef) {
        self.open_table_request(tab_id, reference, None);
    }

    pub fn open_table_request(&self, tab_id: &str, reference: ObjectRef, request: Option<u64>) {
        let _ = self.commands.send(Command::OpenTable {
            tab_id: tab_id.to_owned(),
            reference: Box::new(reference),
            request,
            resume: None,
        });
    }

    pub fn resume_table(&self, tab_id: &str, reference: ObjectRef, query: BrowseQuery) {
        let _ = self.commands.send(Command::OpenTable {
            tab_id: tab_id.to_owned(),
            reference: Box::new(reference),
            request: None,
            resume: Some(Box::new(query)),
        });
    }

    pub fn invalidate_table(&self, tab_id: &str) {
        let _ = self.commands.send(Command::InvalidateTable {
            tab_id: tab_id.to_owned(),
        });
    }

    /// 请求跳到指定 offset（分页器驱动；worker 自己防重复）。
    pub fn browse_to_offset(&self, tab_id: &str, offset: u64) {
        let _ = self.commands.send(Command::BrowseToOffset {
            tab_id: tab_id.to_owned(),
            offset: Some(offset),
        });
    }

    /// Read the last accepted offset and effective query in this tab's session.
    pub fn refresh_table_page(&self, tab_id: &str) {
        let _ = self.commands.send(Command::BrowseToOffset {
            tab_id: tab_id.to_owned(),
            offset: None,
        });
    }

    /// 请求换排序 / 筛选（worker 会把 offset 清 0 再取第一页）。
    pub fn set_browse(&self, tab_id: &str, request: u64, object: ObjectRef, spec: BrowseSpec) {
        let _ = self.commands.send(Command::SetBrowse {
            tab_id: tab_id.to_owned(),
            request,
            object: Box::new(object),
            spec,
        });
    }

    /// 下一页（QA 的「滚到第 N 行」用；界面本身的翻页走分页器）。
    pub fn fetch_table_page(&self, tab_id: &str) {
        let _ = self.commands.send(Command::BrowseNextPage {
            tab_id: tab_id.to_owned(),
        });
    }

    /// 请求重新浏览当前表的第一页（提交/回滚后刷新）。
    pub fn reload_table(&self, tab_id: &str) {
        let _ = self.commands.send(Command::ReloadTable {
            tab_id: tab_id.to_owned(),
        });
    }

    /// 请求提交一批行变更（或一批新行），非阻塞。
    ///
    /// `options.inserts` 非空时提交的是 `InsertRows`（整批原子），否则是
    /// `ApplyRowChanges`——两者不能混在同一个 RPC 里，排序由界面控制。
    pub fn apply_row_changes(
        &self,
        tab_id: &str,
        updates: Vec<RowUpdate>,
        deletes: Vec<RowDelete>,
        options: SubmitOptions,
    ) {
        let _ = self.commands.send(Command::ApplyRowChanges {
            tab_id: tab_id.to_owned(),
            object: None,
            updates,
            deletes,
            options,
        });
    }

    /// 请求取消在途的行变更批次（幂等：重复调用不会重复发 RPC）。
    /// 查询标签提交行变更：目标表由调用方显式给出（没有浏览状态可用）。
    pub fn apply_row_changes_for(
        &self,
        tab_id: &str,
        object: crate::proto::services::v1::ObjectRef,
        updates: Vec<RowUpdate>,
        deletes: Vec<RowDelete>,
        options: SubmitOptions,
    ) -> bool {
        self.commands
            .send(Command::ApplyRowChanges {
                tab_id: tab_id.to_owned(),
                object: Some(Box::new(object)),
                updates,
                deletes,
                options,
            })
            .is_ok()
    }

    pub fn cancel_row_changes(&self, tab_id: &str) {
        let _ = self.commands.send(Command::CancelRowChanges {
            tab_id: tab_id.to_owned(),
        });
    }

    /// 请求开始事务（可指定隔离级别），非阻塞。
    pub fn begin_transaction(&self, tab_id: &str, options: BeginOptions) {
        let _ = self.commands.send(Command::BeginTransaction {
            tab_id: tab_id.to_owned(),
            options,
        });
    }

    /// 请求提交事务，非阻塞。
    pub fn commit_transaction(&self, tab_id: &str) {
        let _ = self.commands.send(Command::CommitTransaction {
            tab_id: tab_id.to_owned(),
        });
    }

    /// 请求回滚事务，非阻塞。
    pub fn rollback_transaction(&self, tab_id: &str) {
        let _ = self.commands.send(Command::RollbackTransaction {
            tab_id: tab_id.to_owned(),
        });
    }

    /// 请求退出清理；不阻塞调用方。
    pub fn shutdown(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.commands.send(Command::Shutdown);
    }

    /// 等待 worker 线程结束（应用退出阶段调用，可能等待 SIGTERM 宽限期）。
    ///
    /// 句柄可能被多处共享（标签页工厂持有 `Rc<WorkerHandle>`），因此用
    /// `Mutex<Option<JoinHandle>>`：谁先调用谁等，第二次调用立即返回。
    pub fn join(&self) {
        let join = self
            .join
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(join) = join {
            let _ = join.join();
        }
    }
}

/// 握手成功后的会话。
struct Session {
    client: BackendClient,
    endpoint: EndpointInfo,
    version: VersionInfo,
    version_mismatch: bool,
    /// 后端注册的驱动（连接对话框的下拉数据源）。
    drivers: Vec<DriverSummary>,
}

/// 一个标签的会话状态（一标签一会话，ADR 0021 §1）。
///
/// 查询游标、表游标、事务与在途批次都**只属于这个标签**：跨标签共享的任何一项都会
/// 让两个标签互相踩状态（事务尤其如此）。
struct TabSession {
    tab_id: TabId,
    attempt: u64,
    /// 后端连接 ID（关闭标签时 `Disconnect` 用它）。连接中为空。
    connection_id: String,
    /// 数据库会话 ID。连接中为空。
    session_id: String,
    /// 驱动 ID（隔离级别能力与只读判定用）。
    driver: String,
    physical_database: Option<String>,
    /// 驱动能力位名称（`ConnectResponse.capabilities`；#118 的排序/筛选/总数门控）。
    capabilities: Vec<String>,
    /// 该标签的活动查询。
    query: Option<ActiveQuery>,
    /// 该标签的表浏览状态。
    table: Option<TableState>,
    /// 该标签的事务（一个会话最多一个）。
    transaction: Option<OpenTransaction>,
    /// 该标签的在途提交批次。
    submit: SubmitRegistry,
    /// 该标签在跑的整表导出（取消位登记；任务结束时摘除）。
    exports: ExportRuns,
}

impl TabSession {
    /// 连接中的占位条目：先登记，`TabConnected` 到达时补齐。
    fn connecting(tab_id: &str, attempt: u64) -> Self {
        Self {
            tab_id: tab_id.to_owned(),
            attempt,
            connection_id: String::new(),
            session_id: String::new(),
            driver: String::new(),
            physical_database: None,
            capabilities: Vec::new(),
            query: None,
            table: None,
            transaction: None,
            submit: SubmitRegistry::new(),
            exports: ExportRuns::default(),
        }
    }

    /// 会话是否已经建立。
    fn is_ready(&self) -> bool {
        !self.session_id.is_empty()
    }
}

/// 「保存并连接」留下的会话：等使用同一档案和参数的标签来领养。
///
/// 不留着的话，连接对话框会多出一条没人用的会话，验收里的「1 条浏览 + N 个标签」
/// 就永远差一条。档案与参数都匹配才能复用，以保留档案各自的会话设置。
struct PooledSession {
    profile_id: String,
    params: ConnectionParams,
    connection_id: String,
    session_id: String,
    driver: String,
    capabilities: Vec<String>,
}

impl PooledSession {
    fn matches(&self, profile_id: &str, params: &ConnectionParams) -> bool {
        self.profile_id == profile_id && self.params == *params
    }
}

/// 把会话级的失败事件发出去（会话失效 = 只影响这个标签）。
async fn send_tab_query(events: &Sender<Event>, tab_id: &str, ordinal: u64, event: QueryEvent) {
    let _ = events
        .send(Event::Query {
            tab_id: tab_id.to_owned(),
            ordinal,
            event,
        })
        .await;
}

/// 同上，表数据事件。
async fn send_tab_table(events: &Sender<Event>, tab_id: &str, attempt: u64, event: TableEvent) {
    let _ = events
        .send(Event::Table {
            tab_id: tab_id.to_owned(),
            attempt,
            event,
        })
        .await;
}

/// 标签会话失效：界面把它标成 Disconnected 并保留已加载行（ADR 0021 §6）。
async fn send_tab_lost(
    events: &Sender<Event>,
    tab_id: &str,
    attempt: u64,
    reason: &str,
    transaction_unconfirmed: bool,
) {
    let _ = events
        .send(Event::TabLost {
            tab_id: tab_id.to_owned(),
            attempt,
            reason: reason.to_owned(),
            transaction_unconfirmed,
        })
        .await;
}

async fn release_backend_slots(
    pid: u32,
    closing: &mut HashMap<TabId, (u32, u64, u64)>,
    unconfirmed: &mut HashMap<TabId, UnconfirmedTabConnect>,
    unreleased: &mut HashSet<u32>,
    events: &Sender<Event>,
) {
    closing.retain(|_, (owner, _, _)| *owner != pid);
    unconfirmed.retain(|_, pending| pending.backend_pid != pid);
    if unreleased.remove(&pid) {
        let _ = events.send(Event::BackendSessionsReleased(pid)).await;
    }
}

struct UnconfirmedTabConnect {
    backend_pid: u32,
    error: String,
    target: Option<(BackendClient, String)>,
}

fn retry_tab_release(
    commands: &UnboundedSender<Command>,
    tab_id: TabId,
    request: Option<u64>,
    backend_pid: u32,
    target: (BackendClient, String),
) {
    let commands = commands.clone();
    tokio::spawn(async move {
        let result = disconnect_session(&target.0, &target.1).await;
        if result.is_ok() {
            eprintln!("[tabs] 标签 {tab_id} 已确认释放未能绑定的会话");
        }
        let _ = commands.send(Command::Task(TaskUpdate::TabReleaseSettled {
            tab_id,
            request,
            backend_pid,
            target,
            result,
        }));
    });
}

fn connect_failure_release(failure: &ConnectionFailure) -> Result<(), String> {
    if matches!(failure.code(), "transport.unconfirmed") {
        Err(failure.code().to_owned())
    } else {
        Ok(())
    }
}

async fn open_tab_connection(
    client: &BackendClient,
    params: ConnectionParams,
    display_name: &str,
    structure: Option<StructureSession>,
    rejected_connection: &mut Option<String>,
) -> Result<ConnectedTab, ConnectionFailure> {
    let started = Instant::now();
    let (binding, catalog) = match structure {
        Some(structure) => (Some(structure.binding), structure.mysql_catalog),
        None => (None, None),
    };
    let opened = client
        .connect_bound_database(params.clone(), display_name, binding)
        .await?;
    if let Some(catalog) = catalog {
        let verified = opened.driver_id == "mysql"
            && opened
                .capabilities
                .iter()
                .any(|name| name == "session_catalog_switch")
            && client
                .set_session_context(&opened.session_id, &catalog)
                .await
                .is_ok_and(|context| {
                    context.session_id == opened.session_id
                        && context.driver_id == opened.driver_id
                        && context.default_catalog.as_deref() == Some(catalog.as_str())
                });
        if !verified {
            let released = release_rejected_tab(client, &opened.connection_id).await;
            if !released {
                *rejected_connection = Some(opened.connection_id);
            }
            return Err(ConnectionFailure::Other {
                code: if released {
                    "tab.context_unavailable"
                } else {
                    "transport.unconfirmed"
                }
                .to_owned(),
                message: crate::l10n::t("object_tree.target_unavailable").to_owned(),
            });
        }
    }
    let physical_database =
        match super::database_scope::verify_database(client, &params, &opened).await {
            Ok(database) => database,
            Err(failure) => {
                if !release_rejected_tab(client, &opened.connection_id).await {
                    *rejected_connection = Some(opened.connection_id);
                    return Err(ConnectionFailure::Other {
                        code: "transport.unconfirmed".to_owned(),
                        message: failure.detail().to_owned(),
                    });
                }
                return Err(failure);
            }
        };
    Ok(ConnectedTab {
        connection_id: opened.connection_id,
        session_id: opened.session_id,
        driver_id: opened.driver_id,
        capabilities: opened.capabilities,
        latency_millis: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        physical_database,
    })
}

async fn release_rejected_tab(client: &BackendClient, connection_id: &str) -> bool {
    #[cfg(debug_assertions)]
    if qa_skip_tab_disconnect("SQARVO_QA_REJECTED_TAB_DISCONNECT_UNSENT", "rejected tab") {
        return false;
    }
    let released = disconnect_session(client, connection_id).await.is_ok();
    #[cfg(debug_assertions)]
    if released && drop_success_reply_for_qa("RejectedTabDisconnect") {
        return false;
    }
    released
}

#[cfg(debug_assertions)]
fn qa_skip_tab_disconnect(variable: &str, context: &str) -> bool {
    static SKIPPED: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("SQARVO_UI_SCOPE").is_some()
        && std::env::var_os(variable).is_some()
        && !SKIPPED.swap(true, Ordering::Relaxed)
    {
        eprintln!("[qa.reply] {context} Disconnect was not dispatched");
        return true;
    }
    false
}

async fn disconnect_established_tab(
    client: &BackendClient,
    connection_id: &str,
) -> Result<(), String> {
    #[cfg(debug_assertions)]
    let unsent = qa_skip_tab_disconnect(
        "SQARVO_QA_ESTABLISHED_TAB_DISCONNECT_UNSENT",
        "established tab",
    );
    #[cfg(not(debug_assertions))]
    let unsent = false;
    if !unsent && disconnect_session(client, connection_id).await.is_ok() {
        return Ok(());
    }
    // Disconnect is idempotent for this connection ID. Keep the exact target
    // registered if neither attempt establishes a terminal result.
    let result = disconnect_session(client, connection_id).await;
    if result.is_ok() {
        eprintln!("[tabs] 已按原连接确认关闭现有会话");
    }
    result
}

/// 断开一条数据库会话（`ConnectionService.Disconnect`）。
async fn disconnect_session(client: &BackendClient, connection_id: &str) -> Result<(), String> {
    if connection_id.is_empty() {
        return Ok(());
    }
    let mut service: ConnectionServiceClient<_> = client
        .connection_service()
        .map_err(|error| format!("无法建立连接服务客户端：{}", error.short()))?;
    tokio::time::timeout(
        Duration::from_secs(10),
        service.disconnect(DisconnectRequest {
            connection_id: connection_id.to_owned(),
        }),
    )
    .await
    .map_err(|_| "断开会话超时（10 秒）".to_owned())?
    .or_else(|status| {
        if status.code() == tonic::Code::NotFound {
            Ok(tonic::Response::new(crate::proto::common::v1::Empty {}))
        } else {
            Err(format!("{}（{}）", status.message(), status.code()))
        }
    })?;
    Ok(())
}

/// 进程级命令入口（整表导出用）。
///
/// `ExportSource` 只携带页面对象（`Rc<DataPage>`），拿不到 `Rc<WorkerHandle>`；而整表
/// 导出必须由 worker 侧发起——只有它持有 `BackendClient`，也只有它知道这个标签当前
/// 生效的排序与筛选。worker 线程启动时在这里登记自己的命令发送端，页面侧把
/// [`Command::ExportTable`] 投进来即可：不新增事件变体，`ui.rs` 的事件路由不需要改。
///
/// 只登记「最新一次」：重启后端会重建 worker，旧通道自然失效（`send` 返回错误，
/// 界面如实提示「导出未就绪」，而不是假装成功）。
static COMMAND_PORT: Mutex<Option<UnboundedSender<Command>>> = Mutex::new(None);

/// 登记命令入口（worker 线程启动时调用一次）。
fn set_command_port(sender: UnboundedSender<Command>) {
    let mut port = COMMAND_PORT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *port = Some(sender);
}

/// 取命令入口（worker 尚未启动或已退出时返回 `None`）。
#[must_use]
pub fn command_port() -> Option<UnboundedSender<Command>> {
    COMMAND_PORT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

async fn worker_loop(
    mut commands: UnboundedReceiver<Command>,
    commands_tx: UnboundedSender<Command>,
    events: Sender<Event>,
    endpoint_path: PathBuf,
    cancel: Arc<AtomicBool>,
) {
    // 页面侧（整表导出）要能投命令进来：这里登记，随 worker 生命周期失效。
    set_command_port(commands_tx.clone());
    let mut supervisor = BackendSupervisor::new(endpoint_path, Arc::clone(&cancel));
    // 结果集上限（环境变量可调）：进程启动时读一次，之后保持不变。
    let budget = ResultBudget::from_env();
    eprintln!("[query] 结果集上限：{}", budget.describe());
    let mut session: Option<Session> = None;
    // 标签 → 会话（一标签一会话）。所有会话级状态都在这里，不共享。
    let mut tabs: HashMap<TabId, TabSession> = HashMap::new();
    let mut tree_exports = ExportRuns::default();
    let mut browse_generation = 0u64;
    let mut closing_connects: HashMap<TabId, (u32, u64, u64)> = HashMap::new();
    let mut unconfirmed_connects: HashMap<TabId, UnconfirmedTabConnect> = HashMap::new();
    let mut unreleased_backends = HashSet::new();
    // 标签 → 查询代数 / 取消标记（纯归属逻辑，单测见 `backend::routing`）。
    // 与 `tabs` 同一批 `tab_id`：登记、摘除都在这里同步，绝不按「最近一次请求」推断。
    let mut slots = QuerySlots::new();
    // 「保存并连接」留下的会话，等第一个同参数的标签领养。
    let mut pooled: Option<PooledSession> = None;
    let mut health = tokio::time::interval(HEALTH_INTERVAL);
    health.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else { break };
                match command {
                    Command::Shutdown => {
                        // 退出：整表导出线程也要停（否则它会在进程退出前继续读表/写文件）。
                        tree_exports.cancel_all();
                        for tab in tabs.values_mut() {
                            let running = tab.exports.cancel_all();
                            if running > 0 {
                                eprintln!("[export] 退出清理：停止 {} 个整表导出", running);
                            }
                        }
                        break;
                    }
                    Command::Disconnect => {
                        // 主动断开：后端即将被终止，所有标签会话一起消失。
                        tree_exports.cancel_all();
                        if let Some(active_session) = session.as_ref() {
                            let client = active_session.client.clone();
                            for tab in tabs.values_mut() {
                                cleanup_query(&client, &tab.tab_id, &mut tab.query).await;
                            }
                        }
                        for tab in tabs.values_mut() {
                            abandon_submit_batch(&mut tab.submit, session.as_ref(), "主动断开").await;
                        }
                        for tab in tabs.values_mut() {
                            let running = tab.exports.cancel_all();
                            if running > 0 {
                                eprintln!("[export] 断连清理：停止标签 {} 的整表导出", tab.tab_id);
                            }
                        }
                        for (tab_id, _) in tabs.drain() {
                            slots.close(&tab_id);
                        }
                        pooled = None;
                        if let Some(previous) = session.take() {
                            let pid = previous.endpoint.pid;
                            unreleased_backends.insert(pid);
                            let owned = supervisor.child_pid() == Some(pid);
                            let shutdown = supervisor.shutdown().await;
                            if owned && shutdown.is_ok() {
                                release_backend_slots(pid, &mut closing_connects, &mut unconfirmed_connects, &mut unreleased_backends, &events).await;
                            }
                            let reason = match shutdown {
                                Ok(()) => "已断开与后端的连接。".to_owned(),
                                Err(error) => format!("已断开连接，但后端清理未完成：{error}"),
                            };
                            let _ = events.send(Event::Disconnected { reason }).await;
                        }
                    }
                    Command::InspectSqliteFile { file, profiles, reply } => {
                        if let Some(active_session) = session.as_ref() {
                            let client = active_session.client.clone();
                            tokio::spawn(async move {
                                let _ = reply.send(inspect_sqlite_file(&client, file, profiles).await);
                            });
                        } else {
                            let _ = reply.send(Err(ConnectionFailure::backend_unavailable()));
                        }
                    }
                    Command::TestConnection { request, draft } => {
                        let result = match session.as_ref() {
                            Some(active_session) => run_test(&active_session.client, &draft).await,
                            None => Err(ConnectionFailure::backend_unavailable()),
                        };
                        let _ = events.send(Event::Tested { request, result }).await;
                    }
                    Command::DeleteProfile { profile_id, revision } => {
                        let result = match session.as_ref() {
                            Some(active_session) => {
                                config::delete_profile(&active_session.client, profile_id.clone(), revision).await
                            }
                            None => Err(ConnectionFailure::backend_unavailable()),
                        };
                        let refresh = refresh_after_conflict(&result);
                        let _ = events.send(Event::ProfileDeleted { profile_id, result }).await;
                        if refresh && let Some(active_session) = session.as_ref() {
                            send_profiles(&events, &active_session.client, false).await;
                        }
                    }
                    Command::SaveAndConnect { request, draft } => {
                        let outcome = match session.as_ref() {
                            Some(active_session) => {
                                run_save_and_connect(&active_session.client, &draft).await
                            }
                            None => Err(ConnectionFailure::backend_unavailable()),
                        };
                        if let Ok(outcome) = &outcome
                            && let Some(saved) = &outcome.saved_profile
                        {
                            // 上一个「保存并连接」留下的会话如果还没被领养，也要还回去。
                            if let Some(previous) = pooled.take()
                                && let Some(active_session) = session.as_ref()
                                && let Err(error) = disconnect_session(
                                    &active_session.client,
                                    &previous.connection_id,
                                )
                                .await
                            {
                                eprintln!("[tabs] 释放未领养的会话失败：{error}");
                            }
                            pooled = Some(PooledSession {
                                profile_id: saved.profile_id.clone(),
                                params: draft.params(&outcome.credential_ref),
                                connection_id: outcome.connection_id.clone(),
                                session_id: outcome.session_id.clone(),
                                driver: outcome.driver_id.clone(),
                                capabilities: outcome.capabilities.clone(),
                            });
                            eprintln!(
                                "[tabs] 「保存并连接」的会话 {} 待领养（驱动 {}）",
                                short_session(&outcome.session_id),
                                outcome.driver_id
                            );
                        }
                        let refresh = refresh_after_conflict(&outcome);
                        let _ = events.send(Event::ConnectResult {
                            request,
                            name: draft.name,
                            result: outcome,
                        }).await;
                        if refresh && let Some(active_session) = session.as_ref() {
                            send_profiles(&events, &active_session.client, false).await;
                        }
                    }
                    Command::SaveOnly { request, draft } => {
                        let outcome = match session.as_ref() {
                            Some(active_session) => {
                                run_save_only(&active_session.client, &draft).await
                            }
                            None => Err(ConnectionFailure::backend_unavailable()),
                        };
                        if outcome.is_ok() {
                            eprintln!(
                                "[connections] 已保存连接（不重连，下次连接时生效）"
                            );
                        }
                        let refresh = refresh_after_conflict(&outcome);
                        let _ = events.send(Event::Saved { request, result: outcome }).await;
                        if refresh && let Some(active_session) = session.as_ref() {
                            send_profiles(&events, &active_session.client, false).await;
                        }
                    }
                    Command::OpenTabSession {
                        tab_id,
                        attempt,
                        profile_id,
                        params,
                        display_name,
                        structure,
                    } => {
                        if tabs.contains_key(&tab_id) || closing_connects.contains_key(&tab_id) {
                            eprintln!("[tabs] 标签 {tab_id} 已有会话，忽略重复建立");
                            continue;
                        }
                        if let Some(pending) = unconfirmed_connects.get(&tab_id) {
                            let _ = events.send(Event::TabSession {
                                tab_id,
                                attempt,
                                result: Err(ConnectionFailure::Other {
                                    code: "transport.unconfirmed".to_owned(),
                                    message: crate::l10n::t("object_tree.target_unavailable").to_owned(),
                                }),
                                release: Err(pending.error.clone()),
                            }).await;
                            continue;
                        }
                        // 归属先登记：之后到达的关闭 / 执行 / 取消请求都能按 tab_id 命中。
                        slots.open(&tab_id);
                        if let Some(adopt) = pooled.take_if(|pooled| {
                            params.driver_id != super::database_scope::DRIVER_ID
                                && structure.is_none()
                                && pooled.matches(&profile_id, &params)
                        }) {
                            eprintln!(
                                "[tabs] 标签 {tab_id} 领养「保存并连接」的会话 {}",
                                short_session(&adopt.session_id)
                            );
                            tabs.insert(
                                tab_id.clone(),
                                TabSession {
                                    tab_id: tab_id.clone(),
                                    attempt,
                                    connection_id: adopt.connection_id.clone(),
                                    session_id: adopt.session_id.clone(),
                                    driver: adopt.driver.clone(),
                                    physical_database: None,
                                    capabilities: adopt.capabilities.clone(),
                                    query: None,
                                    table: None,
                                    transaction: None,
                                    submit: SubmitRegistry::new(),
                                    exports: ExportRuns::default(),
                                },
                            );
                            let opened = TabSessionOpened {
                                tab_id: tab_id.clone(),
                                session_id: adopt.session_id,
                                connection_id: adopt.connection_id,
                                driver_id: adopt.driver,
                                capabilities: adopt.capabilities,
                                latency_millis: 0,
                                adopted: true,
                                physical_database: None,
                            };
                            let _ = events
                                .send(Event::TabSession {
                                    tab_id,
                                    attempt,
                                    result: Ok(opened),
                                    release: Ok(()),
                                })
                                .await;
                            continue;
                        }
                        let Some(active_session) = session.as_ref() else {
                            slots.close(&tab_id);
                            let _ = events
                                .send(Event::TabSession {
                                    tab_id,
                                    attempt,
                                    result: Err(ConnectionFailure::backend_unavailable()),
                                    release: Ok(()),
                                })
                                .await;
                            continue;
                        };
                        // 先登记「连接中」：关闭请求与迟到的命令都能按 tab_id 找到归属。
                        tabs.insert(tab_id.clone(), TabSession::connecting(&tab_id, attempt));
                        let backend_pid = active_session.endpoint.pid;
                        let client = active_session.client.clone();
                        let sender = commands_tx.clone();
                        let display_name = display_name.clone();
                        eprintln!("[tabs] 标签 {tab_id} 建立会话");
                        tokio::spawn(async move {
                            let mut rejected_connection = None;
                            let result = open_tab_connection(
                                &client, *params, &display_name, structure, &mut rejected_connection,
                            ).await;
                            if let Err(error) = sender.send(Command::Task(TaskUpdate::TabConnected {
                                tab_id,
                                attempt,
                                client: client.clone(),
                                backend_pid,
                                result: Box::new(result),
                                rejected_connection,
                            })) && let Command::Task(TaskUpdate::TabConnected { result, rejected_connection, .. }) = error.0
                            {
                                let connection = result.ok().map(|connected| connected.connection_id)
                                    .or(rejected_connection);
                                if let Some(connection) = connection {
                                    let _ = disconnect_session(&client, &connection).await;
                                }
                            }
                        });
                    }
                    Command::CloseTabSession { tab_id, request } => {
                        if closing_connects.contains_key(&tab_id) {
                            continue;
                        }
                        let Some(mut tab) = tabs.remove(&tab_id) else {
                            let result = if let Some(pending) = unconfirmed_connects.get_mut(&tab_id) {
                                if let Some(target) = pending.target.take() {
                                    retry_tab_release(&commands_tx, tab_id, Some(request), pending.backend_pid, target);
                                    continue;
                                }
                                Err(pending.error.clone())
                            } else {
                                Ok(())
                            };
                            // 幂等：已关闭 / 尚未登记。迟到的 TabConnected 会自行回收会话。
                            eprintln!("[tabs] 关闭标签 {tab_id}：没有登记（幂等）");
                            let _ = events
                                .send(Event::TabSessionClosed {
                                    tab_id,
                                    request,
                                    result,
                                })
                                .await;
                            continue;
                        };
                        // 关闭前先读一次归属：已经取消过的查询不再重复发 Cancel（幂等），
                        // 但游标仍要 Close，随后的 Disconnect 才是最后一步。
                        let needs_cancel = !slots.is_cancelled(&tab_id);
                        // 整表导出：这次标签要没了，后台线程必须停（幂等；没有导出就什么都不做）。
                        let running = tab.exports.cancel_all();
                        if running > 0 {
                            eprintln!(
                                "[export] 标签 {tab_id} 关闭前停止 {running} 个整表导出"
                            );
                        }
                        // 归属先摘：之后任何事件（Executed / Fetched / TablePage）都会被
                        // 当作「标签不存在」丢弃——不会投到别的标签，也不会写到已摘掉的控件。
                        slots.close(&tab_id);
                        if !tab.is_ready() {
                            if let Some(active) = session.as_ref() {
                                closing_connects.insert(tab_id, (active.endpoint.pid, tab.attempt, request));
                            }
                            continue;
                        }
                        // 在途查询：Cancel + Close 在后台按顺序发出，worker 循环不再等这些
                        // RPC——否则关闭标签 A 会把标签 B 正在返回的翻页结果堵在队列里。
                        let pending = tab.query.take();
                        if let Some(query) = &pending {
                            query.preparation_cancel.store(true, Ordering::Release);
                        }
                        let query_id = pending.as_ref().and_then(|query| {
                            (!query.cancel_requested).then(|| query.query_id.clone()).flatten()
                        });
                        if pending.is_some() && query_id.is_none() {
                            eprintln!(
                                "[tabs] 关闭标签 {tab_id}：在途查询还没有 query_id（Execute 未返回），\
                                 无从 Cancel；Disconnect 会随会话释放它"
                            );
                        }
                        // 在途提交批次：登记必须先清空（有界 200 ms），不等批次结束。
                        abandon_submit_batch(&mut tab.submit, session.as_ref(), "关闭标签").await;
                        let closing_tab = tab_id.clone();
                        let connection_id = tab.connection_id.clone();
                        eprintln!(
                            "[tabs] 关闭标签 {tab_id} 的会话 {}（连接 {connection_id}）",
                            short_session(&tab.session_id)
                        );
                        match session.as_ref() {
                            Some(active_session) => {
                                let client = active_session.client.clone();
                                let backend_pid = active_session.endpoint.pid;
                                let sender = commands_tx.clone();
                                unconfirmed_connects.insert(closing_tab.clone(), UnconfirmedTabConnect {
                                    backend_pid,
                                    error: "transport.unconfirmed".to_owned(),
                                    target: None,
                                });
                                tokio::spawn(async move {
                                    if let Some(query_id) = query_id {
                                        if needs_cancel
                                            && let Err(error) =
                                                client.cancel_query(&query_id).await
                                        {
                                            eprintln!(
                                                "[tabs] 关闭标签 {closing_tab} 时 Cancel 失败（忽略）：[{}]",
                                                error.code()
                                            );
                                        }
                                        match client.close_query(&query_id).await {
                                            Ok(()) => eprintln!(
                                                "[tabs] 关闭标签 {closing_tab}：在途查询 {query_id} 已 Cancel + Close"
                                            ),
                                            Err(error) => eprintln!(
                                                "[tabs] 关闭标签 {closing_tab} 时 Close 失败（忽略）：[{}]",
                                                error.code()
                                            ),
                                        }
                                    }
                                    let result = disconnect_established_tab(&client, &connection_id).await;
                                    let _ = sender
                                        .send(Command::Task(TaskUpdate::TabReleaseSettled {
                                            tab_id: closing_tab,
                                            request: Some(request),
                                            backend_pid,
                                            target: (client, connection_id),
                                            result,
                                        }));
                                });
                            }
                            None => {
                                let _ = events
                                    .send(Event::TabSessionClosed {
                                        tab_id: closing_tab,
                                        request,
                                        result: Err("backend connection unavailable".to_owned()),
                                    })
                                    .await;
                            }
                        }
                    }
                    Command::ExecuteSql(request) => {
                        let tab_id = request.tab_id.clone();
                        let ordinal = request.ordinal;
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(active_session) = session.as_ref().filter(|_| {
                            tab.is_ready() && tab.session_id == request.session_id
                        }) else {
                            send_tab_query(&events, &tab_id, ordinal, QueryEvent::Failed(
                                QueryFailure::SessionLost {
                                    message: "该标签的原会话已不可用".to_owned(),
                                },
                            )).await;
                            continue;
                        };
                        // Worker-side guard, including writes requested through QA.
                        if tab.query.as_ref().is_some_and(|query|
                            query.loading || query.cancel_requested || query.closing || query.release_unconfirmed
                        ) {
                            send_tab_query(&events, &tab_id, ordinal, QueryEvent::Rejected { cancelled: false }).await;
                            continue;
                        }
                        let Some(epoch) = slots.begin(&tab_id) else { continue };
                        let mut query = ActiveQuery::new(budget);
                        query.ordinal = ordinal;
                        query.previous = tab.query.take().map(Box::new);
                        let cancelled = query.preparation_cancel.clone();
                        tab.query = Some(query);
                        let client = active_session.client.clone();
                        let sender = commands_tx.clone();
                        tokio::spawn(async move {
                            let snapshot = if matches!(&request.input, RunInput::Current { .. }) {
                                let ctx = if request.driver_id == super::database_scope::SQL_SERVER {
                                    None
                                } else {
                                    client.session_context(&request.session_id).await.ok()
                                };
                                let worker_cancel = cancelled.clone();
                                let analysis = tokio::task::spawn_blocking(move || {
                                    request.resolve(ctx.as_ref(), &worker_cancel)
                                });
                                match tokio::time::timeout(Duration::from_millis(250), analysis).await {
                                    Ok(Ok(snapshot)) => snapshot,
                                    _ => {
                                        cancelled.store(true, Ordering::Release);
                                        None
                                    }
                                }
                            } else {
                                request.resolve(None, &cancelled)
                            };
                            let _ = sender.send(Command::Task(TaskUpdate::Prepared {
                                tab_id, epoch, snapshot,
                            }));
                        });
                    }
                    Command::FetchSessionContext { tab_id, reply } => {
                        // 会话不存在时**也要回**：调用方在等 oneshot，静默丢弃会让它一直挂着。
                        let Some(tab) = tabs.get(&tab_id) else {
                            eprintln!(
                                "[tabs] 读取库上下文被忽略：标签 {tab_id} 不存在（可能已关闭）"
                            );
                            let _ = reply.send(Err(QueryFailure::SessionLost {
                                message: "标签已关闭：读不到会话的库上下文".to_owned(),
                            }));
                            continue;
                        };
                        let Some(active_session) = session.as_ref() else {
                            let _ = reply.send(Err(QueryFailure::SessionLost {
                                message: "尚未连接数据库：读不到会话的库上下文".to_owned(),
                            }));
                            continue;
                        };
                        let session_id = tab.session_id.clone();
                        let client = active_session.client.clone();
                        eprintln!("[tabs] 标签 {tab_id} 读取库上下文（GetSessionContext）");
                        tokio::spawn(async move {
                            let result = client.session_context(&session_id).await;
                            let _ = reply.send(result);
                        });
                    }
                    Command::SetSessionContext {
                        tab_id,
                        catalog,
                        reply,
                    } => {
                        let Some(tab) = tabs.get(&tab_id) else {
                            eprintln!("[tabs] 切库被忽略：标签 {tab_id} 不存在（可能已关闭）");
                            let _ = reply.send(Err(QueryFailure::SessionLost {
                                message: "标签已关闭：无法切换库".to_owned(),
                            }));
                            continue;
                        };
                        let Some(active_session) = session.as_ref() else {
                            let _ = reply.send(Err(QueryFailure::SessionLost {
                                message: "尚未连接数据库：无法切换库".to_owned(),
                            }));
                            continue;
                        };
                        let session_id = tab.session_id.clone();
                        let client = active_session.client.clone();
                        eprintln!("[tabs] 标签 {tab_id} 执行切库（SetSessionContext）");
                        tokio::spawn(async move {
                            let result = client.set_session_context(&session_id, &catalog).await;
                            let _ = reply.send(result);
                        });
                    }
                    Command::FetchNext { tab_id, ordinal, query_id, statement_index } => {
                        let Some(tab) = tabs.get_mut(&tab_id).filter(|tab| tab.is_ready()) else { continue };
                        let Some(query) = tab.query.as_mut() else { continue };
                        if query.ordinal != ordinal
                            || query.query_id.as_deref() != Some(&query_id)
                            || query.loading
                            || query.closing
                            || query.release_unconfirmed
                            || query.cursors.get(statement_index as usize).is_none()
                        {
                            continue;
                        }
                        query.current = statement_index;
                        query.sync_current();
                        if let Some(reason) = fetch_block_reason(query) {
                            eprintln!("[query] 忽略标签 {tab_id} 的 FetchNext：{reason}");
                            continue;
                        }
                        let Some(active_session) = session.as_ref() else { continue };
                        let Some(epoch) = slots.epoch(&tab_id) else { continue };
                        query.loading = true;
                        let page_token = query.page_token.clone();
                        let first_number = query.loaded + 1;
                        #[cfg(debug_assertions)]
                        let session_id = tab.session_id.clone();
                        let client = active_session.client.clone();
                        let sender = commands_tx.clone();
                        tokio::spawn(async move {
                            let started = std::time::Instant::now();
                            let result = client
                                .fetch_batch(
                                    &query_id,
                                    statement_index,
                                    &page_token,
                                    MAX_ROWS_PER_BATCH,
                                    first_number,
                                )
                                .await;
                            // The isolated test retires the session externally, which also
                            // removes its cursor. Verify session loss without submitting a write.
                            #[cfg(debug_assertions)]
                            let result = if matches!(&result, Err(QueryFailure::NotFound { .. }))
                                && crate::qa::verify_fetch_session_loss()
                                && let Err(failure @ QueryFailure::SessionLost { .. }) =
                                    client.session_context(&session_id).await
                            {
                                Err(failure)
                            } else {
                                result
                            };
                            let _ = sender.send(Command::Task(TaskUpdate::Fetched {
                                tab_id, epoch, query_id, statement_index, elapsed: started.elapsed(), result,
                            }));
                        });
                    }
                    Command::CancelQuery { tab_id, ordinal } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(query) = tab.query.as_mut() else { continue };
                        if query.ordinal != ordinal {
                            continue;
                        }
                        let Some(plan) = slots.cancel(&tab_id, query.query_id.as_deref()) else {
                            continue;
                        };
                        if plan == CancelPlan::AlreadyCancelled {
                            continue;
                        }
                        eprintln!("[query] 标签 {tab_id} 的取消决策：{}", plan.name());
                        query.cancel_requested = true;
                        query.preparation_cancel.store(true, Ordering::Release);
                        if let CancelPlan::Send { query_id } = plan
                            && let (Some(session), Some(epoch)) = (session.as_ref(), slots.epoch(&tab_id))
                        {
                            settle_cancel_in_background(
                                &session.client, &tab_id, epoch, query_id, &commands_tx,
                            );
                        }
                    }
                    Command::CloseQuery { tab_id } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(query) = tab.query.as_mut() else { continue };
                        if query.cancel_requested || query.closing || query.loading {
                            continue;
                        }
                        request_cursor_close(session.as_ref().map(|session| &session.client),
                            &tab_id, query, &commands_tx);
                    }
                    Command::ResolveTableActionImpact { request, reply } => {
                        let Some(active) = session.as_ref() else {
                            let _ = reply.send(Err(crate::l10n::t("object_tree.target_unavailable").to_owned()));
                            continue;
                        };
                        let client = active.client.clone();
                        tokio::spawn(async move {
                            let _ = reply.send(super::table_action::resolve_impact(&client, request).await);
                        });
                    }
                    Command::ExecuteTableAction { request, reply } => {
                        let Some(active) = session.as_ref() else {
                            let _ = reply.send(Err(super::schema::SettlementError::Unresolved(
                                crate::l10n::t("table_design.disconnected").to_owned(),
                            )));
                            continue;
                        };
                        let client = active.client.clone();
                        tokio::spawn(async move {
                            let _ = reply.send(super::table_action::execute(&client, request).await);
                        });
                    }
                    Command::ReadSchema { read, mut reply } => {
                        static LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
                        static PREVIEWS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
                        static PREVIEW_STOPS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
                        let refusal = |key| {
                            let message = crate::l10n::t(key).to_owned();
                            match read {
                                super::schema::Read::Apply(_) => Ok(super::schema::Response::ApplyRejected(
                                    super::schema::SettlementError::Rejected(message),
                                )),
                                super::schema::Read::ViewData { .. } => {
                                    Ok(super::schema::Response::ViewDataRejected(message))
                                }
                                _ => Err(message),
                            }
                        };
                        let limit = match &read {
                            super::schema::Read::ViewData { .. } => &PREVIEWS,
                            super::schema::Read::CancelViewData { .. } => &PREVIEW_STOPS,
                            _ => &LIMIT,
                        };
                        let Ok(permit) = limit.try_acquire() else {
                            let _ = reply.send(refusal("table_design.read_busy"));
                            continue;
                        };
                        let Some(active) = session.as_ref() else {
                            let _ = reply.send(refusal("table_design.disconnected"));
                            continue;
                        };
                        if let Some((tab_id, session_id)) = read.tab_session()
                            && !tabs.get(tab_id).is_some_and(|tab| tab.is_ready() && tab.session_id == session_id)
                        {
                            let _ = reply.send(refusal("table_design.disconnected"));
                            continue;
                        }
                        let client = active.client.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            tokio::select! {
                                () = reply.closed() => (),
                                result = super::schema::read(&client, read) => { let _ = reply.send(result); }
                            }
                        });
                    }
                    Command::EditorMetadata { tab_id, session_id, catalog, scope, mut reply } => {
                        static LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
                        let Ok(permit) = LIMIT.try_acquire() else { continue };
                        let Some(active) = session.as_ref() else { continue };
                        if tab_id.as_ref().is_some_and(|id|
                            !tabs.get(id).is_some_and(|tab| tab.is_ready() && tab.session_id == session_id)
                        ) {
                            continue;
                        }
                        let driver = tab_id.as_ref().and_then(|id| tabs.get(id))
                            .map(|tab| tab.driver.clone());
                        let client = active.client.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let read = async {
                                match driver.as_deref() {
                                    Some(super::database_scope::SQL_SERVER) => {
                                        super::assist::read_database_schema(&client, &session_id, &catalog, Some("dbo"), false, &scope).await
                                    }
                                    Some(super::database_scope::DRIVER_ID) => {
                                        super::assist::read_database_schema(&client, &session_id, &catalog, None, true, &scope).await
                                    }
                                    _ => super::assist::read(&client, &session_id, &catalog, &scope).await,
                                }
                            };
                            tokio::select! {
                                () = reply.closed() => (),
                                result = read => {
                                    let _ = reply.send(result.map_err(|error| error.message().to_owned()));
                                }
                            }
                        });
                    }
                    Command::ListTables { session_id } => {
                        let Some(active_session) = session.as_ref() else {
                            let _ = events
                                .send(Event::Tables(Err(TableFailure::SessionLost {
                                    message: "尚未连接数据库：请先通过「新建连接」建立会话".to_owned(),
                                })))
                                .await;
                            continue;
                        };
                        if session_id.trim().is_empty() {
                            let _ = events
                                .send(Event::Tables(Err(TableFailure::SessionLost {
                                    message: "没有可用的浏览会话：请先在对象树里展开该连接"
                                        .to_owned(),
                                })))
                                .await;
                            continue;
                        }
                        let client = active_session.client.clone();
                        let sender = commands_tx.clone();
                        tokio::spawn(async move {
                            let result = client.list_tables(&session_id).await;
                            let _ = sender.send(Command::Task(TaskUpdate::TablesListed(result)));
                        });
                    }
                    Command::InvalidateTable { tab_id } => {
                        if let Some(tab) = tabs.get_mut(&tab_id) {
                            tab.table.take();
                            tab.exports.cancel_all();
                        }
                    }
                    Command::OpenTable { tab_id, reference, request, resume } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else {
                            eprintln!("[data] 忽略打开表请求：标签 {tab_id} 不存在（可能已关闭）");
                            continue;
                        };
                        let Some(active_session) = session.as_ref() else {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::SessionLost {
                                    message: "尚未连接数据库：请先通过「新建连接」建立会话".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        };
                        if !tab.is_ready() {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::SessionLost {
                                    message: "该标签的会话尚未建立：请稍候再打开".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        }
                        let mut object = *reference;
                        if tab.driver == super::database_scope::DRIVER_ID
                            && (tab.physical_database.as_deref() != super::database_scope::database(&object)
                                || object.catalog.is_empty() || object.schema.is_empty() || object.name.is_empty())
                        {
                            send_tab_table(&events, &tab_id, tab.attempt, TableEvent::Failed(
                                TableFailure::Other {
                                    code: "postgresql.object_scope_mismatch".to_owned(),
                                    message: crate::l10n::t("object_tree.target_unavailable").to_owned(),
                                },
                            )).await;
                            continue;
                        }
                        // 标签的会话是唯一归属：对象引用里带的浏览会话一律覆盖，
                        // 否则会把表读到浏览会话上，事务与编辑就落到别的连接里去了。
                        object.session_id.clone_from(&tab.session_id);
                        browse_generation += 1;
                        let generation = browse_generation;
                        eprintln!(
                            "[data] 标签 {tab_id} 打开表（代号 {generation}，offset 分页）"
                        );
                        let capabilities =
                            BrowseCapabilities::from_names(&tab.capabilities);
                        eprintln!(
                            "[data] 标签 {tab_id} 的能力位：{:?}（sort/filter/total={}）",
                            tab.capabilities, capabilities.sort_filter_total
                        );
                        let refresh_current = resume.is_some();
                        let mut query = resume.map_or_else(
                            || BrowseQuery::first_page(TABLE_PAGE_SIZE, capabilities.totals()),
                            |query| *query,
                        );
                        query.include_total = capabilities.totals();
                        tab.table = Some(TableState {
                            object: object.clone(),
                            generation,
                            has_more: false,
                            loading: true,
                            loaded: 0,
                            query: query.clone(),
                            total_rows: 0,
                            total_kind: crate::proto::services::v1::TotalKind::Unknown as i32,
                            total_skipped: false,
                            primary_key: Vec::new(),
                        });
                        spawn_open_table(
                            active_session.client.clone(),
                            commands_tx.clone(),
                            tab_id.clone(),
                            TableBrowse { generation, request, object, query, refresh_current },
                            None,
                        );
                    }
                    Command::ReloadTable { tab_id } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(active_session) = session.as_ref() else { continue };
                        if !tab.is_ready() {
                            continue;
                        }
                        let Some(state) = tab.table.as_mut().filter(|state| !state.loading) else { continue };
                        browse_generation += 1;
                        let generation = browse_generation;
                        let object = state.object.clone();
                        let capabilities = BrowseCapabilities::from_names(&tab.capabilities);
                        let mut query = state.query.clone();
                        query.offset = 0;
                        query.include_total = capabilities.totals();
                        state.generation = generation;
                        state.loading = true;
                        eprintln!(
                            "[data] 标签 {tab_id} 重新浏览（代号 {generation}，回到第一页）：排序键 {} 个，筛选 {} 条",
                            query.spec.sort.len(),
                            query.spec.filter.as_ref().map_or(0, |filter| filter.conditions.len())
                        );
                        spawn_open_table(
                            active_session.client.clone(),
                            commands_tx.clone(),
                            tab_id,
                            TableBrowse { generation, request: None, object, query, refresh_current: false },
                            None,
                        );
                    }
                    Command::ExportTable {
                        object,
                        target,
                        options,
                        sql,
                        with_ddl,
                        base,
                        allow_overwrite,
                        cancel: token,
                        progress,
                        cancel_after_rows,
                    } => {
                        let Some(active_session) = session.as_ref() else {
                            let _ = progress.send(ExportProgress::Failed {
                                message: "整表导出未开始：尚未连接数据库。".to_owned(),
                            });
                            continue;
                        };
                        // 两种来源：
                        // - `base = Some(..)`：对象树「转储表」，没有标签，会话来自 `object.session_id`；
                        // - `base = None`：表标签的整表导出，用标签冻结的排序 / 筛选与取消登记。
                        let (tab_id, job_base, export_registration) = match base {
                            Some(query) => {
                                if object.session_id.is_empty() {
                                    let _ = progress.send(ExportProgress::Failed {
                                        message: "整表导出未开始：这个对象没有可用的数据库会话。"
                                            .to_owned(),
                                    });
                                    continue;
                                }
                                (None, query, tree_exports.begin(Arc::clone(&token)))
                            }
                            None => {
                                // `ExportSource` 只带得到页面对象，带不到 tab_id：用对象里的
                                // 会话 ID 定位标签（一标签一会话，session_id 唯一），再核对
                                // 表名/库名/类型。
                                let session_scope = object.session_id.clone();
                                let found = tabs
                                    .values_mut()
                                    .find(|tab| {
                                        tab.is_ready()
                                            && tab.session_id == session_scope
                                            && tab.table.as_ref().is_some_and(|state| {
                                                state.object.name == object.name
                                                    && state.object.catalog == object.catalog
                                                    && state.object.kind == object.kind
                                            })
                                    })
                                    .map(|tab| (tab.tab_id.clone(), tab));
                                let Some((tab_id, tab)) = found else {
                                    eprintln!(
                                        "[export] 忽略整表导出：找不到浏览会话（标签可能已关闭）"
                                    );
                                    let _ = progress.send(ExportProgress::Failed {
                                        message: "整表导出未开始：这张表的标签已经关闭，或它已被重新打开。"
                                            .to_owned(),
                                    });
                                    continue;
                                };
                                let Some(state) = tab.table.as_ref() else {
                                    let _ = progress.send(ExportProgress::Failed {
                                        message: "整表导出未开始：这个标签还没有打开表。"
                                            .to_owned(),
                                    });
                                    continue;
                                };
                                // 冻结排序/筛选：导出期间用户改排序，不会把两种顺序混进同一个文件。
                                let query = state.query.clone();
                                let registration = tab.exports.begin(Arc::clone(&token));
                                (Some(tab_id), query, registration)
                            }
                        };
                        let job = TableExportJob {
                            client: active_session.client.clone(),
                            object: *object,
                            base: job_base,
                            output: TableExportOutput {
                                target,
                                options,
                                sql,
                                with_ddl,
                                allow_overwrite,
                                cancel: Arc::clone(&token),
                                progress,
                                cancel_after_rows,
                            },
                        };
                        eprintln!(
                            "[export] t=+{}ms 整表导出开始：{}，格式 {}，排序键 {} 个，筛选 {} 条，页大小 {TABLE_PAGE_SIZE}",
                            crate::qa::elapsed_ms(),
                            tab_id
                                .as_ref()
                                .map_or_else(|| "对象树".to_owned(), |id| format!("标签 {id}")),
                            if job.output.sql.is_some() { "INSERT" } else { "CSV" },
                            job.base.spec.sort.len(),
                            job.base.spec
                                .filter
                                .as_ref()
                                .map_or(0, |filter| filter.conditions.len())
                        );
                        spawn_table_export(job, commands_tx.clone(), tab_id, export_registration);
                    }
                    Command::BrowseToOffset { tab_id, offset } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(active_session) = session.as_ref() else { continue };
                        let capabilities = BrowseCapabilities::from_names(&tab.capabilities);
                        if let Some(reason) = table_block_reason(
                            tab.table.as_ref(),
                            tab.is_ready().then_some(tab.session_id.as_str()),
                        ) {
                            eprintln!("[data] 忽略标签 {tab_id} 的跳页：{reason}");
                            continue;
                        }
                        if tab.transaction.as_ref().is_some_and(|txn| txn.failed) {
                            send_tab_table(&events, &tab_id, tab.attempt, TableEvent::BrowseFailed(
                                TableFailure::TransactionFailed {
                                    message: crate::l10n::t("data_page.txn_failed_rollback_only").to_owned(),
                                },
                                None,
                            )).await;
                            continue;
                        }
                        let Some(state) = tab.table.as_mut() else { continue };
                        browse_generation += 1;
                        let generation = browse_generation;
                        state.generation = generation;
                        state.loading = true;
                        let mut query = state.query.clone();
                        let refresh_current = offset.is_none();
                        query.offset = offset.unwrap_or(state.query.offset);
                        query.include_total = capabilities.totals() && if refresh_current {
                            state.total_kind == crate::proto::services::v1::TotalKind::Exact as i32
                        } else {
                            query.offset == 0
                        };
                        let object = state.object.clone();
                        let primary_key = state.primary_key.clone();
                        eprintln!(
                            "[data] 标签 {tab_id} 浏览：offset={}，主动刷新={refresh_current}，计数={}，排序键 {} 个，筛选 {} 条",
                            query.offset,
                            query.include_total,
                            query.spec.sort.len(),
                            query.spec.filter.as_ref().map_or(0, |filter| filter.conditions.len())
                        );
                        spawn_open_table(
                            active_session.client.clone(),
                            commands_tx.clone(),
                            tab_id,
                            TableBrowse { generation, request: None, object, query, refresh_current },
                            (!refresh_current).then_some(primary_key),
                        );
                    }
                    Command::BrowseNextPage { tab_id } => {
                        // QA 的「滚到第 N 行」：按 offset 步进一页（不是滚动自动取下一页）。
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(state) = tab.table.as_ref() else { continue };
                        if !state.has_more || state.loading {
                            continue;
                        }
                        let next = state.query.offset + u64::from(state.query.page_size);
                        let _ = commands_tx.send(Command::BrowseToOffset {
                            tab_id: tab_id.clone(),
                            offset: Some(next),
                        });
                    }
                    Command::SetBrowse { tab_id, request, object, spec } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let capabilities = BrowseCapabilities::from_names(&tab.capabilities);
                        let reason = table_block_reason(
                            tab.table.as_ref(),
                            (tab.is_ready() && session.is_some()).then_some(tab.session_id.as_str()),
                        ).or_else(|| {
                            if tab.transaction.as_ref().is_some_and(|txn| txn.failed) {
                                Some(crate::l10n::t("data_page.txn_failed_rollback_only"))
                            } else if tab.table.as_ref().is_some_and(|state| state.object != *object) {
                                Some(crate::l10n::t("data_page.browse_target_changed"))
                            } else if (!spec.sort.is_empty() && !capabilities.sorting())
                                || (spec.filter.is_some() && !capabilities.filtering())
                            {
                                Some(crate::l10n::t("data_page.browse_unsupported"))
                            } else {
                                None
                            }
                        });
                        if let Some(reason) = reason {
                            send_tab_table(&events, &tab_id, tab.attempt, TableEvent::BrowseFailed(
                                TableFailure::Other { code: "browse.unavailable".to_owned(), message: reason.to_owned() },
                                Some(request),
                            )).await;
                            continue;
                        }
                        let (Some(active_session), Some(state)) = (session.as_ref(), tab.table.as_mut()) else { continue };
                        browse_generation += 1;
                        let generation = browse_generation;
                        state.generation = generation;
                        state.loading = true;
                        let query = BrowseQuery {
                            offset: 0,
                            page_size: state.query.page_size,
                            spec,
                            include_total: capabilities.totals(),
                        };
                        let primary_key = state.primary_key.clone();
                        eprintln!(
                            "[data] t=+{}ms 标签 {tab_id} 换排序/筛选：offset 重置为 0，排序键 {} 个，筛选 {} 条",
                            crate::qa::elapsed_ms(),
                            query.spec.sort.len(),
                            query.spec.filter.as_ref().map_or(0, |filter| filter.conditions.len())
                        );
                        spawn_open_table(
                            active_session.client.clone(),
                            commands_tx.clone(),
                            tab_id,
                            TableBrowse { generation, request: Some(request), object: *object, query, refresh_current: false },
                            Some(primary_key),
                        );
                    }
                    Command::ApplyRowChanges {
                        tab_id,
                        object,
                        updates,
                        deletes,
                        options,
                    } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else {
                            eprintln!("[data] 忽略行变更：标签 {tab_id} 不存在（可能已关闭）");
                            continue;
                        };
                        let Some(active_session) = session.as_ref() else {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::SessionLost {
                                    message: "尚未连接数据库：行变更未提交".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        };
                        if !tab.is_ready() {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::SessionLost {
                                    message: "该标签的会话尚未建立：行变更未提交".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        }
                        // 查询标签没有浏览状态：调用方显式给 object；表数据页沿用当前表。
                        let object = match object {
                            Some(object) => *object,
                            None => {
                                let Some(object) =
                                    tab.table.as_ref().map(|state| state.object.clone())
                                else {
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Failed(TableFailure::Other {
                                            code: "table_data.not_open".to_owned(),
                                            message: "尚未打开表：行变更未提交".to_owned(),
                                        }),
                                    )
                                    .await;
                                    continue;
                                };
                                object
                            }
                        };
                        if !options.source_query_id.is_empty() && (tab.query.is_some() || object.session_id != tab.session_id) {
                            send_tab_table(&events, &tab_id, tab.attempt, TableEvent::Failed(TableFailure::Other {
                                code: "query.edit_not_released".to_owned(),
                                message: crate::l10n::t("tabs.query_apply_unconfirmed").to_owned(),
                            })).await;
                            continue;
                        }
                        if let Some(open) = tab.transaction.as_ref()
                            && open.failed
                        {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::TransactionFailed {
                                    message: "事务已失败，只能回滚：行变更未提交".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        }
                        let session_id = tab.session_id.clone();
                        let transaction_id = tab.transaction.as_ref().map(|open| open.id.clone());
                        if !options.inserts.is_empty() {
                            let count = options.inserts.len();
                            eprintln!(
                                "[data] t=+{}ms 标签 {tab_id} 提交 {count} 行插入（事务：{}）",
                                crate::qa::elapsed_ms(),
                                transaction_id.as_deref().unwrap_or("自动提交")
                            );
                            let client = active_session.client.clone();
                            let sender = commands_tx.clone();
                            let attempt = tab.attempt;
                            tokio::spawn(async move {
                                let result = crate::backend::table::insert_rows(
                                    &client,
                                    &session_id,
                                    &object,
                                    transaction_id.as_deref(),
                                    options.inserts,
                                    options.acknowledge_risk,
                                    &options.source_query_id,
                                    &options.browse_edit_proof,
                                )
                                .await;
                                #[cfg(debug_assertions)]
                                let result = result.and_then(|report| {
                                    if report.committed() && drop_success_reply_for_qa("InsertRows") {
                                        return Err(TableFailure::Other {
                                            code: "deadline_exceeded".to_owned(),
                                            message: "QA: InsertRows reply withheld".to_owned(),
                                        });
                                    }
                                    Ok(report)
                                });
                                let _ = sender.send(Command::Task(TaskUpdate::Inserted {
                                    tab_id,
                                    attempt,
                                    result,
                                }));
                            });
                            continue;
                        }
                        let count = updates.len() + deletes.len();
                        let snapshot = match tab.submit.begin(count) {
                            Ok(snapshot) => snapshot,
                            Err(blocked) => {
                                eprintln!(
                                    "[data] t=+{}ms {}（标签 {tab_id} 在途批次 {}）",
                                    crate::qa::elapsed_ms(),
                                    blocked.reason(),
                                    tab.submit.snapshot().short_id()
                                );
                                let current = tab.submit.snapshot();
                                send_tab_table(&events, &tab_id, tab.attempt, TableEvent::Submit(current)).await;
                                continue;
                            }
                        };
                        let query_id = snapshot.query_id.clone().unwrap_or_default();
                        eprintln!(
                            "[data] t=+{}ms 标签 {tab_id} 提交 {count} 条行变更（事务：{}，query_id={query_id}）",
                            crate::qa::elapsed_ms(),
                            transaction_id.as_deref().unwrap_or("自动提交")
                        );
                        send_tab_table(&events, &tab_id, tab.attempt, TableEvent::Submit(snapshot)).await;
                        let client = active_session.client.clone();
                        let sender = commands_tx.clone();
                        let attempt = tab.attempt;
                        tokio::spawn(async move {
                            let result = client
                                .apply_row_changes(
                                    &session_id,
                                    &object,
                                    transaction_id.as_deref(),
                                    updates,
                                    deletes,
                                    options.acknowledge_risk,
                                    &query_id,
                                    &options.source_query_id,
                                    &options.browse_edit_proof,
                                )
                                .await;
                            let _ = sender.send(Command::Task(TaskUpdate::Applied {
                                tab_id,
                                    attempt,
                                result,
                            }));
                        });
                    }
                    Command::CancelRowChanges { tab_id } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        match tab.submit.request_cancel() {
                            CancelRequest::Send { query_id } => {
                                eprintln!(
                                    "[data] t=+{}ms 标签 {tab_id} 发送 CancelRowChanges（query_id={query_id}）",
                                    crate::qa::elapsed_ms()
                                );
                                let snapshot = tab.submit.snapshot();
                                send_tab_table(&events, &tab_id, tab.attempt, TableEvent::Submit(snapshot)).await;
                                match session.as_ref() {
                                    Some(active_session) => {
                                        let client = active_session.client.clone();
                                        let sender = commands_tx.clone();
                                        let attempt = tab.attempt;
                                        tokio::spawn(async move {
                                            let started = Instant::now();
                                            let result = client.cancel_row_changes(&query_id).await;
                                            let elapsed_ms = started.elapsed().as_millis();
                                            match &result {
                                                Ok(()) => eprintln!(
                                                    "[data] t=+{}ms CancelRowChanges 返回成功（query_id={query_id}，往返 {elapsed_ms}ms）",
                                                    crate::qa::elapsed_ms()
                                                ),
                                                Err(failure) => eprintln!(
                                                    "[data] t=+{}ms CancelRowChanges 失败（query_id={query_id}，往返 {elapsed_ms}ms）：[{}]",
                                                    crate::qa::elapsed_ms(),
                                                    failure.code()
                                                ),
                                            }
                                            let _ = sender.send(Command::Task(
                                                TaskUpdate::RowChangesCancel {
                                                    tab_id,
                                                    attempt,
                                                    query_id,
                                                    result,
                                                    elapsed_ms,
                                                },
                                            ));
                                        });
                                    }
                                    None => eprintln!(
                                        "[data] 未连接数据库：CancelRowChanges 未发送（query_id={query_id}）"
                                    ),
                                }
                            }
                            CancelRequest::Ignore { reason } => eprintln!(
                                "[data] t=+{}ms 忽略标签 {tab_id} 的取消提交：{reason}",
                                crate::qa::elapsed_ms()
                            ),
                        }
                    }
                    Command::BeginTransaction { tab_id, options } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(active_session) = session.as_ref() else {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::SessionLost {
                                    message: "尚未连接数据库：无法开始事务".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        };
                        if !tab.is_ready() {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::SessionLost {
                                    message: "该标签的会话尚未建立：无法开始事务".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        }
                        let session_id = tab.session_id.clone();
                        let client = active_session.client.clone();
                        let sender = commands_tx.clone();
                        eprintln!(
                            "[data] t=+{}ms 标签 {tab_id} 开始事务：{}（只读={}）",
                            crate::qa::elapsed_ms(),
                            crate::table_data::isolation_label(options.isolation),
                            options.read_only
                        );
                        let attempt = tab.attempt;
                        tokio::spawn(async move {
                            let result = crate::backend::table::begin_transaction_with(
                                &client,
                                &session_id,
                                options.isolation,
                                options.read_only,
                            )
                            .await;
                            let _ = sender.send(Command::Task(TaskUpdate::TransactionBegun {
                                tab_id,
                                    attempt,
                                result,
                            }));
                        });
                    }
                    Command::CommitTransaction { tab_id } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(open) = tab.transaction.clone() else {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::TransactionNotFound {
                                    message: "当前标签没有打开的事务".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        };
                        if open.failed {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::TransactionFailed {
                                    message: "事务已失败，只能回滚".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        }
                        let Some(active_session) = session.as_ref() else { continue };
                        let client = active_session.client.clone();
                        let sender = commands_tx.clone();
                        let id = open.id.clone();
                        let attempt = tab.attempt;
                        tokio::spawn(async move {
                            let result = client.commit_transaction(&id).await;
                            #[cfg(debug_assertions)]
                            let result = if result.is_ok() && drop_success_reply_for_qa("CommitTransaction") {
                                Err(TableFailure::Other {
                                    code: "deadline_exceeded".to_owned(),
                                    message: "QA dropped the successful transaction commit reply".to_owned(),
                                })
                            } else {
                                result
                            };
                            let _ = sender.send(Command::Task(TaskUpdate::TransactionCommitted {
                                tab_id,
                                    attempt,
                                result,
                            }));
                        });
                    }
                    Command::RollbackTransaction { tab_id } => {
                        let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                        let Some(open) = tab.transaction.clone() else {
                            send_tab_table(
                                &events,
                                &tab_id, tab.attempt,
                                TableEvent::Failed(TableFailure::TransactionNotFound {
                                    message: "当前标签没有打开的事务".to_owned(),
                                }),
                            )
                            .await;
                            continue;
                        };
                        let Some(active_session) = session.as_ref() else { continue };
                        let client = active_session.client.clone();
                        let sender = commands_tx.clone();
                        let attempt = tab.attempt;
                        tokio::spawn(async move {
                            let result = client.rollback_transaction(&open.id).await;
                            let _ = sender.send(Command::Task(
                                TaskUpdate::TransactionRolledBack { tab_id, attempt, result },
                            ));
                        });
                    }
                    Command::Task(update) => match update {
                        TaskUpdate::TabReleaseSettled { tab_id, request, backend_pid, target, mut result } => {
                            if let Some(pending) = unconfirmed_connects.get_mut(&tab_id)
                                && pending.backend_pid == backend_pid
                            {
                                if let Err(error) = &result {
                                    pending.error.clone_from(error);
                                    pending.target = Some(target);
                                } else {
                                    unconfirmed_connects.remove(&tab_id);
                                }
                            } else {
                                // The recorded backend has already exited and released its sessions.
                                result = Ok(());
                            }
                            if let Some(request) = request {
                                let _ = events.send(Event::TabSessionClosed { tab_id, request, result }).await;
                            }
                        }
                        TaskUpdate::TabConnected { tab_id, attempt, client, backend_pid, result, rejected_connection } => {
                            let mut rejected_target = rejected_connection.map(|id| (client.clone(), id));
                            if let Some((_, opening, request)) = closing_connects.get(&tab_id).copied()
                                && opening == attempt
                            {
                                closing_connects.remove(&tab_id);
                                let late_connection = result.as_ref().as_ref().ok()
                                    .map(|opened| (client.clone(), opened.connection_id.clone()));
                                if let Some(target) = rejected_target.take().or(late_connection) {
                                    unconfirmed_connects.insert(tab_id.clone(), UnconfirmedTabConnect {
                                        backend_pid,
                                        error: "transport.unconfirmed".to_owned(),
                                        target: None,
                                    });
                                    retry_tab_release(&commands_tx, tab_id, Some(request), backend_pid, target);
                                    continue;
                                }
                                let result = result.err().map_or(Ok(()), |failure| connect_failure_release(&failure));
                                if let Err(error) = &result {
                                    unconfirmed_connects.insert(tab_id.clone(), UnconfirmedTabConnect {
                                        backend_pid, error: error.clone(), target: None,
                                    });
                                }
                                let _ = events.send(Event::TabSessionClosed { tab_id, request, result }).await;
                                continue;
                            }
                            match *result {
                                Ok(connected) => {
                                    let Some(tab) = tabs.get_mut(&tab_id).filter(|tab| tab.attempt == attempt) else {
                                        // 标签在连接期间被关闭：把会话立刻还回去，不留孤儿连接。
                                        eprintln!(
                                            "[tabs] 标签 {tab_id} 已关闭，释放迟到的会话 {}",
                                            short_session(&connected.session_id)
                                        );
                                        tokio::spawn(async move {
                                            if let Err(error) =
                                                disconnect_session(&client, &connected.connection_id).await
                                            {
                                                eprintln!("[tabs] 释放迟到会话失败：{error}");
                                            }
                                        });
                                        continue;
                                    };
                                    tab.connection_id = connected.connection_id.clone();
                                    tab.session_id = connected.session_id.clone();
                                    tab.driver = connected.driver_id.clone();
                                    tab.physical_database.clone_from(&connected.physical_database);
                                    tab.capabilities = connected.capabilities.clone();
                                    eprintln!(
                                        "[tabs] 标签 {tab_id} 的会话已建立：{}（{connection_id}，{} ms）",
                                        short_session(&connected.session_id),
                                        connected.latency_millis,
                                        connection_id = connected.connection_id
                                    );
                                    let _ = events
                                        .send(Event::TabSession {
                                            tab_id: tab_id.clone(),
                                            attempt,
                                            result: Ok(TabSessionOpened {
                                                tab_id,
                                                session_id: connected.session_id,
                                                connection_id: connected.connection_id,
                                                driver_id: connected.driver_id,
                                                capabilities: connected.capabilities,
                                                latency_millis: connected.latency_millis,
                                                adopted: false,
                                                physical_database: connected.physical_database,
                                            }),
                                            release: Ok(()),
                                        })
                                        .await;
                                }
                                Err(failure) => {
                                    if tabs.get(&tab_id).is_none_or(|tab| tab.attempt != attempt) {
                                        if let Some(target) = rejected_target.take() {
                                            unconfirmed_connects.insert(tab_id.clone(), UnconfirmedTabConnect {
                                                backend_pid,
                                                error: "transport.unconfirmed".to_owned(),
                                                target: None,
                                            });
                                            retry_tab_release(&commands_tx, tab_id, None, backend_pid, target);
                                        }
                                        continue;
                                    }
                                    tabs.remove(&tab_id);
                                    slots.close(&tab_id);
                                    let release = connect_failure_release(&failure);
                                    if let Err(error) = &release {
                                        unconfirmed_connects.insert(tab_id.clone(), UnconfirmedTabConnect {
                                            backend_pid, error: error.clone(), target: rejected_target,
                                        });
                                    }
                                    eprintln!(
                                        "[tabs] 标签 {tab_id} 建立会话失败：[{}]",
                                        failure.code()
                                    );
                                    let _ = events
                                        .send(Event::TabSession {
                                            tab_id,
                                            attempt,
                                            result: Err(failure),
                                            release,
                                        })
                                        .await;
                                }
                            }
                        }
                        TaskUpdate::Prepared { tab_id, epoch, snapshot } => {
                            if !matches!(slots.accepts(&tab_id, epoch), Delivery::Deliver) {
                                continue;
                            }
                            let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                            let ready = tab.is_ready();
                            let Some(query) = tab.query.as_mut() else { continue };
                            let was_cancelled = query.cancel_requested;
                            let Some(snapshot) = snapshot.filter(|_| !was_cancelled) else {
                                if let Some((ordinal, event)) = settle_undispatched_run(&mut tab.query, None) {
                                    send_tab_query(&events, &tab_id, ordinal, event).await;
                                }
                                continue;
                            };
                            let Some(active_session) = session.as_ref().filter(|_| {
                                ready && tab.session_id == snapshot.session_id
                            }) else { continue };
                            let previous = query.previous.as_ref().and_then(|prior| prior.query_id.clone());
                            if let Some(previous) = previous {
                                let client = active_session.client.clone();
                                let sender = commands_tx.clone();
                                tokio::spawn(async move {
                                    let result = client.close_query(&previous).await;
                                    let _ = sender.send(Command::Task(TaskUpdate::PriorClosed {
                                        tab_id, epoch, snapshot, result,
                                    }));
                                });
                            } else {
                                dispatch_accepted_run(&active_session.client, snapshot, epoch, &events, &commands_tx, query.preparation_cancel.clone());
                            }
                        }
                        TaskUpdate::PriorClosed { tab_id, epoch, snapshot, result } => {
                            if !matches!(slots.accepts(&tab_id, epoch), Delivery::Deliver) {
                                continue;
                            }
                            let Some(tab) = tabs.get_mut(&tab_id).filter(|tab| {
                                tab.is_ready() && tab.session_id == snapshot.session_id
                            }) else { continue };
                            let Some(query) = tab.query.as_mut() else { continue };
                            let ordinal = query.ordinal;
                            if let Err(failure) = result {
                                tab.query = query.previous.take().map(|mut previous| {
                                    previous.ordinal = ordinal;
                                    previous.release_unconfirmed = true;
                                    *previous
                                });
                                send_tab_query(&events, &tab_id, ordinal, QueryEvent::CursorCloseFailed(failure)).await;
                                continue;
                            }
                            query.previous = None;
                            send_tab_query(&events, &tab_id, ordinal, QueryEvent::PriorCursorClosed).await;
                            if query.cancel_requested {
                                tab.query = None;
                                send_tab_query(&events, &tab_id, ordinal, QueryEvent::Rejected { cancelled: true }).await;
                            } else if let Some(active_session) = session.as_ref() {
                                dispatch_accepted_run(&active_session.client, snapshot, epoch, &events, &commands_tx, query.preparation_cancel.clone());
                            }
                        }
                        TaskUpdate::PreflightRejected { tab_id, epoch, failure } => {
                            if !matches!(slots.accepts(&tab_id, epoch), Delivery::Deliver) {
                                continue;
                            }
                            let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                            let lost = failure.is_session_lost().then(|| failure.message());
                            if let Some((ordinal, event)) = settle_undispatched_run(&mut tab.query, Some(failure)) {
                                send_tab_query(&events, &tab_id, ordinal, event).await;
                            }
                            if let Some(reason) = lost {
                                slots.close(&tab_id);
                                send_tab_lost(&events, &tab_id, tab.attempt, &reason, false).await;
                            }
                        }
                        TaskUpdate::Executed {
                            tab_id,
                            epoch,
                            result,
                        } => {
                            // 归属判定先于一切状态改动：标签已关闭 / 结果属于更早的一次执行，
                            // 都只补发 Close 释放游标，绝不写进任何标签的当前查询。
                            if let Delivery::Drop(reason) = slots.accepts(&tab_id, epoch) {
                                if let Ok(outcome) = &result {
                                    eprintln!(
                                        "[query] {}；补发 Close 释放游标 {}",
                                        reason.log_line(&tab_id),
                                        outcome.query_id
                                    );
                                    close_in_background(
                                        session.as_ref().map(|session| &session.client),
                                        &tab_id,
                                        &outcome.query_id,
                                        None,
                                        &commands_tx,
                                    );
                                } else {
                                    eprintln!("[query] {}", reason.log_line(&tab_id));
                                }
                                continue;
                            }
                            let lost = {
                                let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                                let client = session.as_ref().map(|session| &session.client);
                                handle_executed(
                                    result,
                                    &mut tab.query,
                                    &events,
                                    &commands_tx,
                                    client,
                                    &tab_id,
                                    epoch,
                                )
                                .await
                            };
                            if let Some(reason) = lost {
                                slots.close(&tab_id);
                                if let Some(tab) = tabs.get(&tab_id) {
                                    send_tab_lost(&events, &tab_id, tab.attempt, &reason, false).await;
                                }
                            }
                        }
                        TaskUpdate::Fetched {
                            tab_id,
                            epoch,
                            query_id,
                            statement_index,
                            elapsed,
                            result,
                        } => {
                            if let Delivery::Drop(reason) = slots.accepts(&tab_id, epoch) {
                                if let Ok(batch) = &result {
                                    eprintln!(
                                        "[query] {}；本批 {} 行未写入界面",
                                        reason.log_line(&tab_id),
                                        batch.rows.len()
                                    );
                                } else {
                                    eprintln!("[query] {}", reason.log_line(&tab_id));
                                }
                                continue;
                            }
                            let lost = {
                                let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                                if !tab.query.as_ref().is_some_and(|query| {
                                    query.loading && query.current == statement_index
                                        && query.query_id.as_deref() == Some(&query_id)
                                }) {
                                    continue;
                                }
                                let client = session.as_ref().map(|session| &session.client);
                                handle_fetched(
                                    (result, elapsed),
                                    &mut tab.query,
                                    &events,
                                    &commands_tx,
                                    client,
                                    &tab_id,
                                )
                                .await
                            };
                            if let Some(reason) = lost {
                                slots.close(&tab_id);
                                if let Some(tab) = tabs.get(&tab_id) {
                                    send_tab_lost(&events, &tab_id, tab.attempt, &reason, false).await;
                                }
                            }
                        }
                        TaskUpdate::Cancelled {
                            tab_id,
                            epoch,
                            query_id,
                            cancel,
                            close,
                        } => {
                            if let Some(Err(error)) = &cancel {
                                eprintln!(
                                    "[query] 标签 {tab_id} 的 Cancel 失败（query_id={query_id}）：[{}]",
                                    error.code()
                                );
                            }
                            if let Err(error) = &close {
                                eprintln!(
                                    "[query] 标签 {tab_id} 取消后的 Close 失败（query_id={query_id}）：[{}]",
                                    error.code()
                                );
                            } else {
                                eprintln!("[query] 取消后已 Close 游标 {query_id}（标签 {tab_id}）");
                            }
                            if matches!(slots.accepts(&tab_id, epoch), Delivery::Deliver)
                                && let Some(tab) = tabs.get_mut(&tab_id)
                                && let Some(query) = tab.query.as_mut()
                            {
                                if query.query_id.as_deref() != Some(&query_id) || !query.cancel_requested {
                                    continue;
                                }
                                query.cancel_close_confirmed = close.is_ok();
                                query.cancel_confirmed = Some(close.is_ok() && cancel.is_some_and(|r| r.is_ok()));
                                publish_cancel_outcome(&mut tab.query, &events, &tab_id).await;
                            }
                        }
                        TaskUpdate::Closed { tab_id, ordinal, query_id, result } => {
                            if let Err(error) = &result {
                                eprintln!("[query] 标签 {tab_id} 的 Close 失败（query_id={query_id}）：[{}]",
                                    error.code());
                            }
                            if let Some(ordinal) = ordinal
                                && let Some(tab) = tabs.get_mut(&tab_id)
                                && let Some(query) = tab.query.as_mut()
                                && query.ordinal == ordinal
                                && query.query_id.as_deref() == Some(&query_id)
                            {
                                let event = match result {
                                    Ok(()) => {
                                        tab.query = None;
                                        slots.invalidate(&tab_id);
                                        QueryEvent::CursorClosed
                                    }
                                    Err(failure) => {
                                        query.closing = false;
                                        query.release_unconfirmed = true;
                                        QueryEvent::CursorCloseFailed(failure)
                                    }
                                };
                                send_tab_query(&events, &tab_id, ordinal, event).await;
                            }
                        }
                        TaskUpdate::TablesListed(result) => {
                            match &result {
                                Ok(tables) => eprintln!(
                                    "[data] t=+{}ms 表列表：{} 个对象",
                                    crate::qa::elapsed_ms(),
                                    tables.len()
                                ),
                                Err(failure) => eprintln!(
                                    "[data] 表列表失败：[{}]",
                                    failure.code()
                                ),
                            }
                            let _ = events.send(Event::Tables(result)).await;
                        }
                        TaskUpdate::TableOpened { tab_id, browse, result } => {
                            let TableBrowse { generation, object, mut query, request, refresh_current } = browse;
                            let Some(tab) = tabs.get_mut(&tab_id) else { continue };
                            if !tab.is_ready() || !tab.table.as_ref().is_some_and(|state| {
                                state.generation == generation && state.loading && state.object == object
                            }) {
                                eprintln!(
                                    "[data] 丢弃过期的打开结果（标签 {tab_id}，代号 {generation}）"
                                );
                                continue;
                            }
                            match result {
                                Ok(opened) => {
                                    let mut columns = opened.page.columns.clone();
                                    for (position, name) in opened.primary_key.iter().enumerate() {
                                        if let Some(column) =
                                            columns.iter_mut().find(|column| &column.name == name)
                                        {
                                            column.primary_key_position = Some(
                                                u32::try_from(position)
                                                    .unwrap_or(u32::MAX)
                                                    .saturating_add(1),
                                            );
                                        }
                                    }
                                    let read_only_reason = if opened.page.read_only {
                                        match opened.page.read_only_reason {
                                            crate::proto::services::v1::ReadOnlyReason::Unspecified => {
                                                if opened.primary_key.is_empty() {
                                                    crate::proto::services::v1::ReadOnlyReason::NoPrimaryKey
                                                } else {
                                                    crate::proto::services::v1::ReadOnlyReason::DriverUnsupported
                                                }
                                            }
                                            other => other,
                                        }
                                    } else {
                                        opened.page.read_only_reason
                                    };
                                    let kind = crate::proto::services::v1::ObjectKind::try_from(
                                        object.kind,
                                    )
                                    .unwrap_or(crate::proto::services::v1::ObjectKind::Table);
                                    let rows = opened.page.rows.clone();
                                    let row_count = u64::try_from(rows.len()).unwrap_or(0);
                                    // 翻页（offset > 0）不重复计数：服务端回 UNKNOWN 时沿用
                                    // 上一页拿到的总数三态；换排序/筛选时状态已重置为 UNKNOWN。
                                    let (total_kind, total_rows, total_skipped) = {
                                        let mut kind = opened.page.total_kind;
                                        let mut rows_total = opened.page.total_rows;
                                        let mut skipped = opened.page.total_skipped;
                                        if kind == crate::proto::services::v1::TotalKind::Unknown as i32
                                            && !skipped
                                            && !query.include_total
                                            && (query.offset > 0 || refresh_current)
                                            && let Some(state) = tab.table.as_ref()
                                                && state.total_kind
                                                    != crate::proto::services::v1::TotalKind::Unknown as i32
                                            {
                                                kind = state.total_kind;
                                                rows_total = state.total_rows;
                                                skipped = state.total_skipped;
                                            }
                                        (kind, rows_total, skipped)
                                    };
                                    let open = TableOpen {
                                        browse_edit_proof: opened.page.browse_edit_proof,
                                        table: TableEntry {
                                            reference: object.clone(),
                                            display_name: object.name.clone(),
                                            kind,
                                        },
                                        columns,
                                        rows,
                                        has_more: opened.page.has_more,
                                        read_only: opened.page.read_only,
                                        read_only_reason,
                                        ordering: opened.page.ordering,
                                        driver_id: Some(tab.driver.clone()),
                                        capabilities: tab.capabilities.clone(),
                                        offset: opened.page.offset,
                                        page_size: opened.page.page_size,
                                        total_rows,
                                        total_kind,
                                        total_skipped,
                                    };
                                    if let Some(state) = tab.table.as_mut() {
                                        query.offset = opened.page.offset;
                                        query.page_size = opened.page.page_size;
                                        state.query = query;
                                        state.has_more = opened.page.has_more;
                                        state.loading = false;
                                        state.loaded = row_count;
                                        state.primary_key = opened.primary_key.clone();
                                        state.total_rows = total_rows;
                                        state.total_kind = total_kind;
                                        state.total_skipped = total_skipped;
                                    }
                                    eprintln!(
                                        "[data] t=+{}ms 标签 {tab_id} 已绑定表：offset={}，{} 行，只读={}（{:?}），排序={:?}，总数={}（kind={total_kind}，skipped={}），主键列 {} 个",
                                        crate::qa::elapsed_ms(),
                                        opened.page.offset,
                                        row_count,
                                        opened.page.read_only,
                                        read_only_reason,
                                        opened.page.ordering,
                                        opened.page.total_rows,
                                        opened.page.total_skipped,
                                        opened.primary_key.len()
                                    );
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Opened(Box::new(open), request),
                                    )
                                    .await;
                                }
                                Err(failure) => {
                                    // 翻页/排序失败不销毁会话级的浏览状态：保留排序与
                                    // offset，用户重试或换条件时不必重新打开表。
                                    if let Some(state) = tab.table.as_mut() {
                                        state.loading = false;
                                    }
                                    eprintln!("[data] 标签 {tab_id} 浏览失败（代号 {generation}）：[{}]", failure.code());
                                    if failure.is_session_lost()
                                        || matches!(
                                            failure.code(),
                                            "deadline_exceeded" | "mariadb.query_timeout"
                                                | "mariadb.connection_failed"
                                        )
                                    {
                                        tab.table = None;
                                        slots.close(&tab_id);
                                        send_tab_lost(&events, &tab_id, tab.attempt, &failure.message(), false).await;
                                    } else {
                                        if failure.is_transaction_failed()
                                            && let Some(transaction) = tab.transaction.as_mut()
                                        {
                                            transaction.failed = true;
                                        }
                                        send_tab_table(
                                            &events,
                                            &tab_id, tab.attempt,
                                            TableEvent::BrowseFailed(failure, request),
                                        )
                                        .await;
                                    }
                                }
                            }
                        }
                        TaskUpdate::Applied { tab_id, attempt, result } => {
                            let Some(tab) = tabs.get_mut(&tab_id).filter(|tab| tab.attempt == attempt) else { continue };
                            // 批次结束（成功 / 取消 / 失败）：**先**清理在途登记，
                            // 再按结果更新界面。断连、失败、取消都在这一条路径上收敛。
                            let registered = tab
                                .submit
                                .in_flight()
                                .map(|batch| batch.query_id().to_owned());
                            if let Ok(report) = &result
                                && registered.as_deref() != Some(report.query_id.as_str())
                            {
                                eprintln!(
                                    "[data] 批次 ID 不一致：请求={registered:?}，响应={}",
                                    report.query_id
                                );
                            }
                            let outcome = match &result {
                                Ok(report) if report.cancelled => SubmitOutcome::Cancelled,
                                Ok(_) => SubmitOutcome::Applied,
                                Err(_) => SubmitOutcome::Failed,
                            };
                            let executed = match &result {
                                Ok(report) => report.executed_changes,
                                Err(_) => 0,
                            };
                            if registered.is_some() {
                                let snapshot = tab.submit.finish(outcome, executed);
                                eprintln!(
                                    "[data] t=+{}ms 标签 {tab_id} 批次登记已清理（query_id={}，结果={}）",
                                    crate::qa::elapsed_ms(),
                                    snapshot.query_id.as_deref().unwrap_or(""),
                                    outcome.name()
                                );
                                send_tab_table(&events, &tab_id, tab.attempt, TableEvent::Submit(snapshot))
                                    .await;
                            }
                            match result {
                                Ok(report) => {
                                    eprintln!(
                                        "[data] t=+{}ms 标签 {tab_id} 行变更已提交：影响 {} 行，失败 {} 行，钳制={}，未执行 {}，已取消={}，已执行 {} 条",
                                        crate::qa::elapsed_ms(),
                                        report.total_rows_affected,
                                        report.failed_rows(),
                                        report.clamped,
                                        report.deferred_changes,
                                        report.cancelled,
                                        report.executed_changes
                                    );
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Applied(report),
                                    )
                                    .await;
                                }
                                Err(failure) => {
                                    if failure.is_transaction_failed()
                                        && let Some(open) = tab.transaction.as_mut()
                                    {
                                        open.failed = true;
                                        let snapshot = open.snapshot();
                                        send_tab_table(
                                            &events,
                                            &tab_id, tab.attempt,
                                            TableEvent::Transaction(snapshot),
                                        )
                                        .await;
                                    }
                                    if failure.is_session_lost() {
                                        slots.close(&tab_id);
                                        send_tab_lost(&events, &tab_id, attempt, &failure.message(), false).await;
                                    } else {
                                        send_tab_table(
                                            &events,
                                            &tab_id, tab.attempt,
                                            TableEvent::Failed(failure),
                                        )
                                        .await;
                                    }
                                }
                            }
                        }
                        TaskUpdate::RowChangesCancel {
                            tab_id,
                            attempt,
                            query_id,
                            result,
                            elapsed_ms,
                        } => {
                            if let Err(failure) = result {
                                eprintln!(
                                    "[data] t=+{}ms 取消提交未生效（标签 {tab_id}，query_id={query_id}，往返 {elapsed_ms}ms），批次仍在执行",
                                    crate::qa::elapsed_ms()
                                );
                                let Some(tab) = tabs.get_mut(&tab_id).filter(|tab| {
                                    tab.attempt == attempt && tab.submit.in_flight()
                                        .is_some_and(|batch| batch.query_id() == query_id)
                                }) else { continue };
                                let snapshot = tab.submit.cancel_failed(format!(
                                    "取消失败：[{}] {}",
                                    failure.code(),
                                    failure.detail()
                                ));
                                send_tab_table(&events, &tab_id, tab.attempt, TableEvent::Submit(snapshot))
                                    .await;
                            }
                        }
                        TaskUpdate::Inserted { tab_id, attempt, result } => {
                            if tabs.get(&tab_id).is_none_or(|tab| tab.attempt != attempt) {
                                continue;
                            }
                            match result {
                                Ok(report) => {
                                    eprintln!(
                                        "[data] t=+{}ms 标签 {tab_id} 插入结果：语句成功 {} 行，净影响 {} 行，整批回滚={}，失败 {} 行，钳制={}，未执行 {}",
                                        crate::qa::elapsed_ms(),
                                        report.inserted_rows,
                                        report.total_rows_affected,
                                        report.rolled_back,
                                        report.failures().len(),
                                        report.clamped,
                                        report.deferred_rows
                                    );
                                    for failure in report.failures() {
                                        eprintln!(
                                            "[data] 插入失败行 {}：[{}]",
                                            failure.number, failure.code
                                        );
                                    }

                                    send_tab_table(
                                        &events,
                                        &tab_id, attempt,
                                        TableEvent::Inserted(report),
                                    )
                                    .await;
                                }
                                Err(failure) => {
                                    if failure.is_session_lost() {
                                        slots.close(&tab_id);
                                        send_tab_lost(&events, &tab_id, attempt, &failure.message(), false).await;
                                    } else {
                                        send_tab_table(
                                            &events,
                                            &tab_id, attempt,
                                            TableEvent::Failed(failure),
                                        )
                                        .await;
                                    }
                                }
                            }
                        }
                        TaskUpdate::TransactionBegun { tab_id, attempt, result } => {
                            let Some(tab) = tabs.get_mut(&tab_id).filter(|tab| tab.attempt == attempt) else { continue };
                            match result {
                                Ok(snapshot) => {
                                    let id = snapshot.transaction_id.clone().unwrap_or_default();
                                    eprintln!(
                                        "[data] t=+{}ms 标签 {tab_id} 事务已开始：{id}（只读={}）",
                                        crate::qa::elapsed_ms(),
                                        snapshot.read_only
                                    );
                                    tab.transaction = Some(OpenTransaction {
                                        id,
                                        read_only: snapshot.read_only,
                                        failed: matches!(snapshot.state, TransactionState::Failed),
                                    });
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Transaction(snapshot),
                                    )
                                    .await;
                                }
                                Err(failure) if tab.table.is_some() && failure.transaction_outcome_unconfirmed() => {
                                    tab.table = None;
                                    slots.close(&tab_id);
                                    send_tab_lost(&events, &tab_id, attempt, &failure.message(), true).await;
                                }
                                Err(failure) => {
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Failed(failure),
                                    )
                                    .await;
                                }
                            }
                        }
                        TaskUpdate::TransactionCommitted { tab_id, attempt, result } => {
                            let Some(tab) = tabs.get_mut(&tab_id).filter(|tab| tab.attempt == attempt) else { continue };
                            match result {
                                Ok(()) => {
                                    eprintln!(
                                        "[data] t=+{}ms 标签 {tab_id} 事务已提交",
                                        crate::qa::elapsed_ms()
                                    );
                                    tab.transaction = None;
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Transaction(TxnSnapshot::none()),
                                    )
                                    .await;
                                }
                                Err(failure) if tab.table.is_some() && failure.transaction_outcome_unconfirmed() => {
                                    tab.table = None;
                                    slots.close(&tab_id);
                                    send_tab_lost(&events, &tab_id, attempt, &failure.message(), true).await;
                                }
                                Err(failure) => {
                                    if failure.is_transaction_failed()
                                        && let Some(open) = tab.transaction.as_mut()
                                    {
                                        open.failed = true;
                                        let snapshot = open.snapshot();
                                        send_tab_table(
                                            &events,
                                            &tab_id, tab.attempt,
                                            TableEvent::Transaction(snapshot),
                                        )
                                        .await;
                                    }
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Failed(failure),
                                    )
                                    .await;
                                }
                            }
                        }
                        TaskUpdate::TransactionRolledBack { tab_id, attempt, result } => {
                            let Some(tab) = tabs.get_mut(&tab_id).filter(|tab| tab.attempt == attempt) else { continue };
                            match result {
                                Ok(()) => {
                                    eprintln!(
                                        "[data] t=+{}ms 标签 {tab_id} 事务已回滚",
                                        crate::qa::elapsed_ms()
                                    );
                                    tab.transaction = None;
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Transaction(TxnSnapshot::none()),
                                    )
                                    .await;
                                }
                                Err(failure) if tab.table.is_some() && failure.transaction_outcome_unconfirmed() => {
                                    tab.table = None;
                                    slots.close(&tab_id);
                                    send_tab_lost(&events, &tab_id, attempt, &failure.message(), true).await;
                                }
                                Err(failure) => {
                                    send_tab_table(
                                        &events,
                                        &tab_id, tab.attempt,
                                        TableEvent::Failed(failure),
                                    )
                                    .await;
                                }
                            }
                        }
                        TaskUpdate::TableExportDone { tab_id, id, session_id, lost } => {
                            if let Some(tab_id) = tab_id.as_ref() {
                                if let Some(tab) = tabs.get_mut(tab_id)
                                    && tab.session_id == session_id
                                {
                                    tab.exports.finish(id);
                                }
                            } else {
                                tree_exports.finish(id);
                            }
                            if let Some(reason) = lost {
                                let affected = tabs.iter().find(|(_, tab)| tab.session_id == session_id)
                                    .map(|(tab_id, _)| tab_id.clone());
                                if let Some(tab_id) = affected
                                    && let Some(tab) = tabs.remove(&tab_id)
                                {
                                    tab.exports.cancel_all();
                                    slots.close(&tab_id);
                                    send_tab_lost(&events, &tab_id, tab.attempt, &reason, false).await;
                                }
                                let _ = events.send(Event::BrowseSessionRetired { session_id, reason }).await;
                            }
                        }
                    },
                    Command::McpServer { request, reply } => {
                        let Some(active) = session.as_ref() else {
                            let _ = reply.send(Err("disconnected")).await;
                            continue;
                        };
                        let client = active.client.clone();
                        tokio::spawn(async move {
                            let result = super::mcp_server::request(&client, request).await;
                            let _ = reply.send(result).await;
                        });
                    }
                    Command::McpPolicy { request, reply } => {
                        let Some(active) = session.as_ref() else {
                            let _ = reply.send(None).await;
                            continue;
                        };
                        let client = active.client.clone();
                        tokio::spawn(async move {
                            let result = super::mcp_access::request(&client, request).await;
                            let _ = reply.send(result).await;
                        });
                    }
                    Command::Connect => {
                        if session.is_some() {
                            continue;
                        }
                        if let Some(pid) = supervisor.child_pid() {
                            match supervisor.shutdown().await {
                                Ok(()) => release_backend_slots(pid, &mut closing_connects, &mut unconfirmed_connects, &mut unreleased_backends, &events).await,
                                Err(error) => {
                                    let _ = events.send(Event::Error(error.to_string())).await;
                                    continue;
                                }
                            }
                        }
                        let exited: Vec<_> = unreleased_backends.iter().copied().filter(|pid| {
                            std::fs::metadata(format!("/proc/{pid}"))
                                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                        }).collect();
                        for pid in exited {
                            release_backend_slots(pid, &mut closing_connects, &mut unconfirmed_connects, &mut unreleased_backends, &events).await;
                        }
                        match establish(&mut supervisor, &events, &cancel).await {
                            Ok(new_session) => {
                                let snapshot = snapshot(&supervisor, &new_session);
                                session = Some(new_session);
                                let _ = events.send(Event::Connected(snapshot)).await;
                                if let Some(active_session) = session.as_ref() {
                                    send_profiles(&events, &active_session.client, true).await;
                                }
                            }
                            Err(BackendError::Cancelled) => {}
                            Err(error) => {
                                // stderr 同时写入 desktop.log。只记录分类或稳定 gRPC 状态码。
                                let reason = match &error {
                                    BackendError::EndpointInvalid { .. } => "端点描述文件不可用",
                                    BackendError::EndpointTimeout { .. } => "等待端点描述文件超时",
                                    BackendError::ProtocolIncompatible { .. }
                                    | BackendError::ProtocolVersionUnparsable => "协议版本不兼容",
                                    BackendError::BackendBinaryNotFound
                                    | BackendError::BackendSpawnFailed { .. } => "无法启动后端进程",
                                    BackendError::BackendExited { .. } => "后端进程提前退出",
                                    BackendError::ConnectFailed { .. } => "无法建立后端连接",
                                    BackendError::Rpc { code, .. } => code.as_str(),
                                    _ => "本地后端不可用",
                                };
                                eprintln!("[sqarvo-desktop] 握手失败：{reason}");
                                let _ = events.send(Event::Error(error.to_string())).await;
                            }
                        }
                    }
                }
            }
            _ = health.tick(), if session.is_some() => {
                let Some(active_session) = session.as_ref() else { continue };
                match active_session.client.get_health().await {
                    Ok(_) => {}
                    Err(error) => {
                        let mut reason = format!("与后端的连接已断开（{}）。", error.short());
                        tree_exports.cancel_all();
                        // 断连清理：每个标签的活动查询 Cancel + Close，失败忽略（要求 8）。
                        let client = active_session.client.clone();
                        for tab in tabs.values_mut() {
                            cleanup_query(&client, &tab.tab_id, &mut tab.query).await;
                        }
                        for tab in tabs.values_mut() {
                            abandon_submit_batch(&mut tab.submit, Some(active_session), "健康探测失败")
                                .await;
                        }
                        for (tab_id, tab) in tabs.drain() {
                            tab.exports.cancel_all();
                            slots.close(&tab_id);
                        }
                        pooled = None;
                        let pid = active_session.endpoint.pid;
                        unreleased_backends.insert(pid);
                        session = None;
                        let owned = supervisor.child_pid() == Some(pid);
                        let shutdown = supervisor.shutdown().await;
                        if owned && shutdown.is_ok() {
                            release_backend_slots(pid, &mut closing_connects, &mut unconfirmed_connects, &mut unreleased_backends, &events).await;
                        }
                        if let Err(cleanup) = shutdown {
                            reason.push_str(&format!("\n后端清理未完成：{cleanup}"));
                        }
                        let _ = events.send(Event::Disconnected { reason }).await;
                    }
                }
            }
        }
    }

    eprintln!("[tabs] 退出清理：开始（{} 个标签）", tabs.len());
    // 退出前尽力释放每个标签的游标与在途批次，再断开它们的会话。
    // 后端进程随后会被终止，但先把「正常关闭」的路径走完，不留悬空登记。
    for tab in tabs.values_mut() {
        if let Some(active_session) = session.as_ref() {
            cleanup_query(&active_session.client, &tab.tab_id, &mut tab.query).await;
        }
    }
    for tab in tabs.values_mut() {
        abandon_submit_batch(&mut tab.submit, session.as_ref(), "退出").await;
    }
    if let Some(active_session) = session.as_ref() {
        for tab in tabs.values() {
            if let Err(error) = disconnect_session(&active_session.client, &tab.connection_id).await
            {
                eprintln!("[tabs] 退出时释放标签会话失败（{}）：{error}", tab.tab_id);
            }
        }
        if let Some(pooled) = pooled.take()
            && let Err(error) =
                disconnect_session(&active_session.client, &pooled.connection_id).await
        {
            eprintln!("[tabs] 退出时释放未领养的会话失败：{error}");
        }
    }
    eprintln!("[tabs] 退出清理：断开后端");
    if let Err(error) = supervisor.shutdown().await {
        // 清理失败必须如实报告，不能假装成功。
        eprintln!("[sqarvo-desktop] 退出时清理后端失败：{error}");
    }
    let _ = events.send(Event::ShutdownComplete).await;
}

/// Fail once, after a real successful reply but before publishing it to the workspace.
#[cfg(debug_assertions)]
pub(crate) fn drop_success_reply_for_qa(method: &str) -> bool {
    static DROPPED: AtomicBool = AtomicBool::new(false);
    if std::env::var_os("SQARVO_UI_SCOPE").is_none()
        || std::env::var("SQARVO_QA_DROP_SUCCESS_REPLY").as_deref() != Ok(method)
        || DROPPED.swap(true, Ordering::Relaxed)
    {
        return false;
    }
    eprintln!("[qa.reply] suppressed successful {method}");
    true
}

fn dispatch_accepted_run(
    client: &BackendClient,
    snapshot: ExecutionSnapshot,
    epoch: u64,
    events: &Sender<Event>,
    commands: &UnboundedSender<Command>,
    cancelled: Arc<AtomicBool>,
) {
    let snapshot = Arc::new(snapshot);
    let client = client.clone();
    let events = events.clone();
    let commands = commands.clone();
    tokio::spawn(async move {
        let tab_id = snapshot.tab_id.clone();
        if cancelled.load(Ordering::Acquire) {
            let _ = commands.send(Command::Task(TaskUpdate::Prepared {
                tab_id,
                epoch,
                snapshot: None,
            }));
            return;
        }
        if snapshot.driver_id == super::database_scope::SQL_SERVER {
            let context = client.session_context(&snapshot.session_id).await;
            if cancelled.load(Ordering::Acquire) {
                let _ = commands.send(Command::Task(TaskUpdate::Prepared {
                    tab_id,
                    epoch,
                    snapshot: None,
                }));
                return;
            }
            if !context
                .as_ref()
                .is_ok_and(|context| snapshot.confirms_sql_server_dispatch(context))
            {
                let failure = context
                    .err()
                    .filter(QueryFailure::is_session_lost)
                    .unwrap_or_else(|| QueryFailure::Other {
                        code: "sqlserver.database_unverified".to_owned(),
                        message: crate::l10n::t("tabs.query_sqlserver_database_unverified")
                            .to_owned(),
                    });
                let _ = commands.send(Command::Task(TaskUpdate::PreflightRejected {
                    tab_id,
                    epoch,
                    failure,
                }));
                return;
            }
        }
        send_tab_query(
            &events,
            &tab_id,
            snapshot.ordinal,
            QueryEvent::Accepted(snapshot.clone()),
        )
        .await;
        eprintln!("[db-rpc] ExecuteQuery");
        let result = client
            .execute_query(
                &snapshot.session_id,
                &snapshot.sql,
                MAX_ROWS_PER_BATCH,
                snapshot.catalog_for_dispatch(),
                snapshot.script.as_ref(),
            )
            .await;
        #[cfg(debug_assertions)]
        let result = result.and_then(|outcome| {
            if drop_success_reply_for_qa("Execute") {
                return Err(QueryFailure::Timeout {
                    message: "QA: Execute reply withheld".to_owned(),
                });
            }
            Ok(outcome)
        });
        let _ = commands.send(Command::Task(TaskUpdate::Executed {
            tab_id,
            epoch,
            result,
        }));
    });
}

fn settle_undispatched_run(
    active: &mut Option<ActiveQuery>,
    failure: Option<QueryFailure>,
) -> Option<(u64, QueryEvent)> {
    let query = active.take()?;
    let ordinal = query.ordinal;
    *active = query.previous.map(|mut previous| {
        previous.ordinal = ordinal;
        *previous
    });
    let event = match failure {
        Some(failure) if !query.cancel_requested => QueryEvent::Failed(failure),
        _ => QueryEvent::Rejected {
            cancelled: query.cancel_requested,
        },
    };
    Some((ordinal, event))
}

/// Publish the reply to its originating tab. A returned reason invalidates that tab's session.
async fn handle_executed(
    result: Result<ExecuteOutcome, QueryFailure>,
    active: &mut Option<ActiveQuery>,
    events: &Sender<Event>,
    commands_tx: &UnboundedSender<Command>,
    client: Option<&BackendClient>,
    tab_id: &str,
    epoch: u64,
) -> Option<String> {
    let query = active.as_ref()?;
    let ordinal = query.ordinal;
    let cancel_requested = query.cancel_requested;
    match result {
        Ok(outcome) => {
            if !outcome.script
                && (outcome.statements.is_empty()
                    || outcome
                        .statements
                        .iter()
                        .enumerate()
                        .any(|(index, statement)| {
                            usize::try_from(statement.index).ok() != Some(index)
                        }))
            {
                let failure = QueryFailure::Other {
                    code: "query.statement_identity_unconfirmed".to_owned(),
                    message: crate::l10n::t("tabs.results_read_unconfirmed").to_owned(),
                };
                if let Some(query) = active.as_mut() {
                    query.query_id = Some(outcome.query_id);
                    query.loading = false;
                    request_cursor_close(client, tab_id, query, commands_tx);
                }
                send_tab_query(
                    events,
                    tab_id,
                    ordinal,
                    QueryEvent::ReadFailed {
                        statement_index: 0,
                        elapsed: Duration::ZERO,
                        failure,
                    },
                )
                .await;
                return None;
            }
            // 上限判定在首批就生效：放不下的行直接丢弃，保留已接收的前缀。
            let mut rows = outcome.rows;
            let mut stop = None;
            let accepted = match active.as_mut() {
                Some(query) => {
                    let accepted = query.meter.admit_prefix(&mut rows);
                    stop = query.meter.stop().cloned();
                    accepted
                }
                None => rows.len(),
            };
            let loaded = u64::try_from(accepted).unwrap_or(0);
            let has_more = outcome.has_more;
            // #190：多个结果集语句时，首批读完不等于整查询交付完毕——其余语句的
            // 游标还活着，Close 必须等 `FetchBatchResponse.complete`（#187 语义）。
            let more_result_sets = outcome
                .statements
                .iter()
                .filter(|statement| statement.has_result_set)
                .count()
                > 1;
            if (has_more || more_result_sets)
                && stop.is_none()
                && let Some(query) = active.as_mut()
            {
                query.meter.stop_at_capacity();
                stop = query.meter.stop().cloned();
            }
            let current = if let Some(query) = active.as_mut() {
                query.query_id = Some(outcome.query_id.clone());
                query.page_token = outcome.page_token.clone();
                query.has_more = has_more;
                query.loading = false;
                query.loaded = loaded;
                query.init_cursors(&outcome.statements);
                query.current
            } else {
                0
            };
            let query_id = outcome.query_id.clone();
            let cancel_remaining = cancel_requested && (outcome.has_more || more_result_sets);
            if cancel_remaining && let Some(client) = client {
                settle_cancel_in_background(client, tab_id, epoch, query_id.clone(), commands_tx);
            }
            send_tab_query(
                events,
                tab_id,
                ordinal,
                QueryEvent::Started {
                    query_id,
                    statements: outcome.statements,
                    edit_target: outcome.edit_target,
                    warnings: outcome.warnings,
                    limited: stop.is_some(),
                    rows,
                    has_more,
                    loaded,
                },
            )
            .await;
            if cancel_remaining && client.is_none() {
                send_tab_query(events, tab_id, ordinal, QueryEvent::CancelUnconfirmed).await;
            }
            if cancel_remaining && stop.is_none() {
                return None;
            }
            if let Some(stop) = stop {
                // 已达客户端上限：停止拉取、释放游标，并把原因交给界面（保留已加载行）。
                eprintln!(
                    "[query] t=+{}ms 标签 {tab_id} 达到客户端结果集上限：{} 行 / 估算 {}（{}），停止拉取",
                    crate::qa::elapsed_ms(),
                    stop.rows,
                    crate::backend::query::human_bytes(stop.bytes),
                    stop.reason.label()
                );
                if !cancel_remaining && let Some(query) = active.as_mut() {
                    request_cursor_close(client, tab_id, query, commands_tx);
                }
                send_tab_query(
                    events,
                    tab_id,
                    ordinal,
                    QueryEvent::Limited {
                        statement_index: current,
                        rows: Vec::new(),
                        loaded,
                        stop,
                        elapsed: None,
                        has_more,
                    },
                )
                .await;
                return None;
            }
            if !has_more && !more_result_sets {
                if let Some(query) = active.as_ref() {
                    eprintln!(
                        "[query] t=+{}ms 标签 {tab_id} 结果集计量：{} 行，估算 {}（上限 {} 行 / {}）",
                        crate::qa::elapsed_ms(),
                        query.meter.rows(),
                        crate::backend::query::human_bytes(query.meter.bytes()),
                        query.meter.budget().row_limit,
                        crate::backend::query::human_bytes(query.meter.budget().byte_limit)
                    );
                }
                // 结果已经读完：立即 Close（服务端也已释放，Close 幂等）。
                *active = None;
                close_in_background(client, tab_id, &outcome.query_id, None, commands_tx);
            }
            None
        }
        Err(failure) => {
            if failure.is_session_lost() {
                return Some(failure.message());
            }
            let event = match failure {
                QueryFailure::Cancelled { .. } => QueryEvent::Cancelled { note: None },
                failure @ (QueryFailure::Timeout { .. }
                | QueryFailure::ExecuteUnconfirmed { .. }) => {
                    eprintln!("[query] Execute outcome unconfirmed [{}]", failure.code());
                    if cancel_requested {
                        QueryEvent::CancelUnconfirmed
                    } else {
                        QueryEvent::ExecuteUnconfirmed
                    }
                }
                QueryFailure::Other { .. } if cancel_requested => QueryEvent::CancelUnconfirmed,
                failure => QueryEvent::Failed(failure),
            };
            if matches!(event, QueryEvent::ExecuteUnconfirmed) {
                // The session can still own an unreported cursor. Guard it until release.
                if let Some(query) = active.as_mut() {
                    query.loading = false;
                    query.release_unconfirmed = true;
                }
            } else if !matches!(event, QueryEvent::CancelUnconfirmed) {
                *active = None;
            }
            send_tab_query(events, tab_id, ordinal, event).await;
            None
        }
    }
}

async fn publish_cancel_outcome(
    active: &mut Option<ActiveQuery>,
    events: &Sender<Event>,
    tab_id: &str,
) {
    let Some(query) = active.as_ref().filter(|query| !query.loading) else {
        return;
    };
    let Some(confirmed) = query.cancel_confirmed else {
        return;
    };
    let ordinal = query.ordinal;
    let event = if query.read_failed_during_cancel && query.cancel_close_confirmed {
        *active = None;
        QueryEvent::CursorClosed
    } else if query.read_failed_during_cancel {
        if let Some(query) = active.as_mut() {
            query.cancel_requested = false;
        }
        QueryEvent::CursorCloseFailed(QueryFailure::Other {
            code: "query.close_unconfirmed".to_owned(),
            message: crate::l10n::t("tabs.results_read_unconfirmed").to_owned(),
        })
    } else if confirmed {
        *active = None;
        QueryEvent::Cancelled { note: None }
    } else {
        QueryEvent::CancelUnconfirmed
    };
    send_tab_query(events, tab_id, ordinal, event).await;
}

fn settle_cancel_in_background(
    client: &BackendClient,
    tab_id: &str,
    epoch: u64,
    query_id: String,
    commands: &UnboundedSender<Command>,
) {
    let client = client.clone();
    let tab_id = tab_id.to_owned();
    let commands = commands.clone();
    tokio::spawn(async move {
        let cancel = Some(client.cancel_query(&query_id).await);
        let close = client.close_query(&query_id).await;
        let _ = commands.send(Command::Task(TaskUpdate::Cancelled {
            tab_id,
            epoch,
            query_id,
            cancel,
            close,
        }));
    });
}

/// 处理 `FetchBatch` 的返回（只动**这个标签**的查询状态）。
async fn handle_fetched(
    response: (Result<FetchOutcome, QueryFailure>, Duration),
    active: &mut Option<ActiveQuery>,
    events: &Sender<Event>,
    commands_tx: &UnboundedSender<Command>,
    client: Option<&BackendClient>,
    tab_id: &str,
) -> Option<String> {
    let (result, elapsed) = response;
    let query = active.as_mut()?;
    query.loading = false;
    let ordinal = query.ordinal;
    let cancel_requested = query.cancel_requested;
    if cancel_requested {
        if result.as_ref().is_err_and(QueryFailure::is_session_lost) {
            return result.err().map(|failure| failure.message());
        }
        if matches!(
            result,
            Err(QueryFailure::Cancelled { .. } | QueryFailure::NotFound { .. })
        ) {
            publish_cancel_outcome(active, events, tab_id).await;
            return None;
        }
    }
    match result {
        Ok(batch) => {
            // #190：本批属于当前选中语句；行号/loaded 都是该语句口径。
            let current = query.current;
            // 上限判定：只接收放得下的前缀，触顶后本批剩余行丢弃、游标释放。
            let mut rows = batch.rows;
            let accepted = query.meter.admit_prefix(&mut rows);
            if !batch.complete {
                query.meter.stop_at_capacity();
            }
            let stop = query.meter.stop().cloned();
            query.page_token = batch.page_token.clone();
            query.loaded += u64::try_from(accepted).unwrap_or(0);
            let loaded = query.loaded;
            let has_more = batch.has_more;
            query.has_more = has_more;
            // #190：把本批结果写回该语句的游标（切走再切回时从这里续拉）。
            if let Some(cursor) = query.cursors.get_mut(current as usize) {
                cursor.page_token = query.page_token.clone();
                cursor.has_more = has_more;
                cursor.loaded = loaded;
                cursor.started = true;
            }
            let query_id = query.query_id.clone();
            if let Some(stop) = stop {
                // 触顶：不再发普通批次（否则界面会先显示「已完成」），直接上报上限。
                eprintln!(
                    "[query] t=+{}ms 标签 {tab_id} 达到客户端结果集上限：{} 行 / 估算 {}（{}），停止拉取",
                    crate::qa::elapsed_ms(),
                    stop.rows,
                    crate::backend::query::human_bytes(stop.bytes),
                    stop.reason.label()
                );
                if batch.complete || !cancel_requested {
                    query.cancel_requested = false;
                    query.cancel_confirmed = None;
                    request_cursor_close(client, tab_id, query, commands_tx);
                }
                send_tab_query(
                    events,
                    tab_id,
                    ordinal,
                    QueryEvent::Limited {
                        statement_index: current,
                        rows,
                        loaded,
                        stop,
                        elapsed: Some(elapsed),
                        has_more,
                    },
                )
                .await;
                if cancel_requested && !batch.complete {
                    publish_cancel_outcome(active, events, tab_id).await;
                }
                return None;
            }
            let meter_rows = query.meter.rows();
            let meter_bytes = query.meter.bytes();
            let budget = query.meter.budget();
            // #190：`complete` = 整查询交付完毕（#187 语义）。多语句脚本里当前语句
            // 读完（has_more=false）但其它语句还没拉时 complete=false：游标必须活着，
            // 等界面切到下一条语句续拉。单语句时 complete == !has_more，行为不变。
            if batch.complete {
                *active = None;
            }
            if batch.complete {
                // 可观测证据：估算字节与实际 RSS 的对照由基准脚本记录。
                eprintln!(
                    "[query] t=+{}ms 标签 {tab_id} 结果集计量：{} 行，估算 {}（上限 {} 行 / {}）",
                    crate::qa::elapsed_ms(),
                    meter_rows,
                    crate::backend::query::human_bytes(meter_bytes),
                    budget.row_limit,
                    crate::backend::query::human_bytes(budget.byte_limit)
                );
            }
            send_tab_query(
                events,
                tab_id,
                ordinal,
                QueryEvent::Batch {
                    statement_index: current,
                    rows,
                    has_more,
                    complete: batch.complete,
                    elapsed,
                    loaded,
                },
            )
            .await;
            if !batch.complete && cancel_requested {
                publish_cancel_outcome(active, events, tab_id).await;
            }
            if batch.complete
                && !cancel_requested
                && let Some(query_id) = query_id
            {
                close_in_background(client, tab_id, &query_id, None, commands_tx);
            }
            None
        }
        Err(failure) => {
            if failure.is_session_lost() {
                return Some(failure.message());
            }
            let statement_index = query.current;
            if cancel_requested {
                query.read_failed_during_cancel = true;
            } else {
                request_cursor_close(client, tab_id, query, commands_tx);
            }
            send_tab_query(
                events,
                tab_id,
                ordinal,
                QueryEvent::ReadFailed {
                    statement_index,
                    elapsed,
                    failure,
                },
            )
            .await;
            if cancel_requested {
                publish_cancel_outcome(active, events, tab_id).await;
            }
            None
        }
    }
}

/// 整表导出的后台任务参数（字段与 [`Command::ExportTable`] 一一对应）。
///
/// 用一个结构体而不是十来个位置参数：这些字段里有三个 `bool`/`Option`，位置参数
/// 很容易传反，而传反的后果是「写错文件/不清理临时文件」这类不该发生的事故。
struct TableExportJob {
    /// 该标签的 gRPC 客户端（跨线程复用同一条通道）。
    client: BackendClient,
    /// 目标表的对象引用（含会话 ID）。
    object: ObjectRef,
    /// 冻结的浏览查询，提供排序、筛选和页大小。
    base: BrowseQuery,
    output: TableExportOutput,
}

/// File publication state and cancellation shared by live and tested streams.
struct TableExportOutput {
    /// 目标文件。
    target: PathBuf,
    /// 写出口径。
    options: FormatOptions,
    /// SQL 输出参数（`None` = CSV）。
    sql: Option<SqlTable>,
    /// 是否在文件头写建表语句（转储表）。
    with_ddl: bool,
    /// 目标已存在时是否覆盖。
    allow_overwrite: bool,
    /// 取消位（界面 / 关标签 / 断连 / 退出共用同一个）。
    cancel: Arc<AtomicBool>,
    /// 进度与结果回报。
    progress: std::sync::mpsc::Sender<ExportProgress>,
    /// QA：写满 N 行后取消。
    cancel_after_rows: Option<u64>,
}

/// 独立线程读取快照并流式写出 CSV 或 INSERT。
///
/// 为什么不放在 worker 的事件循环里：每页 500 行的 RPC 往返与磁盘写入都是阻塞
/// 耗时，塞进 current-thread 运行时会和「打开标签 / 翻页 / 取消」排同一条队。
/// 独立线程自带一个单线程运行时，只借用 worker 的 `BackendClient`（gRPC 通道可
/// 跨线程复用）；读写失败与取消都在这个线程里收尾，临时文件由 `ExportSink::drop` 删除。
///
/// `tab` 为 `None` 时由对象树持有取消登记。
fn spawn_table_export(
    job: TableExportJob,
    sender: UnboundedSender<Command>,
    tab_id: Option<TabId>,
    registration: u64,
) {
    let done_sender = sender.clone();
    let done_tab = tab_id.clone();
    let error_sender = sender;
    let error_tab = tab_id.clone();
    let error_progress = job.output.progress.clone();
    let error_target = job.output.target.clone();
    let session_id = job.object.session_id.clone();
    let error_session = session_id.clone();
    let spawned = std::thread::Builder::new()
        .name("sqarvo-table-export".to_owned())
        .spawn(move || {
            let lost = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(run_table_export(job)),
                Err(error) => {
                    let _ = job.output.progress.send(ExportProgress::Failed {
                        message: format!("无法创建导出线程的运行时：{error}（目标未写入）"),
                    });
                    None
                }
            };
            let _ = done_sender.send(Command::Task(TaskUpdate::TableExportDone {
                tab_id: done_tab,
                id: registration,
                session_id,
                lost,
            }));
        });
    if let Err(error) = spawned {
        let _ = error_progress.send(ExportProgress::Failed {
            message: format!(
                "无法启动导出线程：{error}（目标 {} 未写入）",
                error_target.display()
            ),
        });
        let _ = error_sender.send(Command::Task(TaskUpdate::TableExportDone {
            tab_id: error_tab,
            id: registration,
            session_id: error_session,
            lost: None,
        }));
    }
}

/// Publish only after the backend has finished reading and released its snapshot.
async fn run_table_export(job: TableExportJob) -> Option<String> {
    let mut tally = ExportTally::default();
    let mut lost = None;
    match write_table_snapshot(&job, &mut tally, &mut lost).await {
        Ok(Some(report)) => {
            eprintln!(
                "[export] 整表导出完成：{} 行，{} 字节",
                report.rows, report.bytes
            );
            let _ = job.output.progress.send(ExportProgress::Finished {
                report,
                truncated_cells: tally.truncated_cells,
            });
        }
        Ok(None) => report_export_cancelled(&job.output.progress, tally.written),
        Err(message) => report_export_failed(&job.output.progress, &message),
    }
    lost
}

async fn write_table_snapshot(
    job: &TableExportJob,
    tally: &mut ExportTally,
    lost: &mut Option<String>,
) -> Result<Option<ExportReport>, String> {
    if job.output.cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let mut client = job
        .client
        .table_data_service()
        .map_err(|error| error.short())?;
    let snapshot_id = uuid::Uuid::new_v4().to_string();
    let request = ReadTableSnapshotRequest {
        object: Some(job.object.clone()),
        page_size: job.base.page_size,
        sort: job.base.spec.sort.clone(),
        filter: job.base.spec.filter.clone(),
        include_ddl: job.output.with_ddl,
        snapshot_id: snapshot_id.clone(),
    };
    let response =
        tokio::time::timeout(Duration::from_secs(10), client.read_table_snapshot(request))
            .await
            .map_err(|_| invalid_export_snapshot())?
            .map_err(|status| report_snapshot_status(&status, lost).message())?;
    let mut stream = response.into_inner();
    let mut terminal = false;
    let result = write_snapshot_events(&job.output, tally, async || {
        let event = stream.message().await;
        match &event {
            Ok(event) => terminal = snapshot_completed(event.as_ref()),
            Err(status) => {
                report_snapshot_status(status, lost);
                terminal = true;
            }
        }
        event
    })
    .await;

    if !terminal && !matches!(&result, Ok(Some(_))) {
        // Local cancellation or a writer failure drops the staged file first.
        // Keep the stream alive until the server reports what happened to its session.
        let released = tokio::time::timeout(Duration::from_secs(15), async {
            let cancel = tokio::time::timeout(
                Duration::from_secs(3),
                client.cancel_table_snapshot(CancelTableSnapshotRequest { snapshot_id }),
            );
            let drain = async {
                while let Some(event) = stream.message().await? {
                    if snapshot_completed(Some(&event)) {
                        return Ok(true);
                    }
                }
                Ok::<_, tonic::Status>(false)
            };
            let (_, released) = tokio::join!(cancel, drain);
            released
        })
        .await;
        match released {
            Ok(Ok(true)) => {}
            Ok(Err(status)) => {
                let failure = report_snapshot_status(&status, lost);
                let cancelled = status.code() == tonic::Code::Cancelled
                    && (failure.is_session_lost() || failure.code() == "query.cancelled");
                if result.is_ok() && !cancelled {
                    return Err(failure.message());
                }
            }
            Ok(Ok(false)) | Err(_) if result.is_ok() => {
                return Err(crate::l10n::t("dialogs.export_cleanup_unconfirmed").to_owned());
            }
            Ok(Ok(false)) | Err(_) => {}
        }
    }
    result
}

fn snapshot_completed(event: Option<&crate::proto::services::v1::TableSnapshotEvent>) -> bool {
    matches!(
        event.and_then(|event| event.event.as_ref()),
        Some(table_snapshot_event::Event::Completed(_))
    )
}

fn report_snapshot_status(status: &tonic::Status, lost: &mut Option<String>) -> TableFailure {
    let failure = super::table::failure_from_status(status);
    if failure.is_session_lost() {
        *lost = Some(failure.message());
    }
    failure
}

async fn write_snapshot_events(
    output: &TableExportOutput,
    tally: &mut ExportTally,
    mut next: impl AsyncFnMut() -> Result<
        Option<crate::proto::services::v1::TableSnapshotEvent>,
        tonic::Status,
    >,
) -> Result<Option<ExportReport>, String> {
    let mut sink = None;
    let mut columns = Vec::new();
    loop {
        let Some(event) = wait_export_rpc(&output.cancel, next()).await? else {
            return Ok(None);
        };
        match event.and_then(|event| event.event) {
            Some(table_snapshot_event::Event::Page(page)) => {
                let writer = match sink.as_mut() {
                    None => {
                        if page.columns.is_empty() || output.with_ddl != page.ddl.is_some() {
                            return Err(invalid_export_snapshot());
                        }
                        columns = page.columns;
                        sink.insert(open_snapshot_sink(output, &columns, page.ddl)?)
                    }
                    Some(writer) => {
                        if columns != page.columns || page.ddl.is_some() {
                            return Err(invalid_export_snapshot());
                        }
                        writer
                    }
                };
                for row in page.rows {
                    if output.cancel.load(Ordering::Relaxed)
                        || tally.reached(output.cancel_after_rows)
                    {
                        return Ok(None);
                    }
                    if row.values.len() != columns.len() {
                        return Err(invalid_export_snapshot());
                    }
                    if output.sql.is_some()
                        && row.values.iter().any(|value| {
                            matches!(
                                value.value,
                                Some(crate::proto::common::v1::column_value::Value::BytesValue(_))
                            )
                        })
                    {
                        return Err(crate::l10n::t("dialogs.export_snapshot_binary").to_owned());
                    }
                    let row = ExportRow::from_values(&row.values, columns.len());
                    if !row.truncated_columns.is_empty() {
                        return Err(crate::l10n::t("dialogs.export_snapshot_truncated").to_owned());
                    }
                    writer.record_row(&row).map_err(|error| error.message())?;
                    tally.record(&row);
                }
                if output
                    .progress
                    .send(ExportProgress::Page {
                        written: tally.written,
                        truncated_cells: tally.truncated_cells,
                    })
                    .is_err()
                {
                    return Ok(None);
                }
            }
            Some(table_snapshot_event::Event::Completed(_)) => {
                if output.cancel.load(Ordering::Relaxed) || tally.reached(output.cancel_after_rows)
                {
                    return Ok(None);
                }
                return sink
                    .ok_or_else(invalid_export_snapshot)?
                    .finish_unless_cancelled(|| output.cancel.load(Ordering::Relaxed))
                    .map_err(|error| error.message());
            }
            None => return Err(invalid_export_snapshot()),
        }
    }
}

fn open_snapshot_sink(
    output: &TableExportOutput,
    columns: &[crate::proto::common::v1::ColumnMeta],
    ddl: Option<String>,
) -> Result<ExportSink, String> {
    let titles: Vec<String> = columns.iter().map(|column| column.name.clone()).collect();
    let mut sink = match output.sql.clone() {
        Some(mut table) => {
            table.prelude = ddl;
            ExportSink::create_sql(&output.target, output.allow_overwrite, table)
        }
        None if ddl.is_none() => {
            ExportSink::create_with_options(&output.target, output.allow_overwrite, output.options)
        }
        None => return Err(invalid_export_snapshot()),
    }
    .map_err(|error| error.message())?;
    sink.header(&titles).map_err(|error| error.message())?;
    Ok(sink)
}

fn invalid_export_snapshot() -> String {
    crate::l10n::t("dialogs.export_snapshot_incomplete").to_owned()
}

async fn wait_export_rpc<T>(
    cancel: &AtomicBool,
    response: impl Future<Output = Result<T, tonic::Status>>,
) -> Result<Option<T>, String> {
    tokio::select! {
        biased;
        () = async {
            while !cancel.load(Ordering::Relaxed) {
                tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
            }
        } => Ok(None),
        result = tokio::time::timeout(Duration::from_secs(60), response) => {
            let result = result.map_err(|_| crate::l10n::t("dialogs.export_snapshot_timeout").to_owned())?;
            result.map(Some).map_err(|status| {
                match crate::backend::table::failure_from_status(&status) {
                    TableFailure::NoPrimaryKey { .. } => crate::l10n::t("dialogs.export_snapshot_no_key").to_owned(),
                    failure => failure.message(),
                }
            })
        }
    }
}

/// 失败回报（文案可直接展示；不含连接串、密码或堆栈）。
fn report_export_failed(progress: &std::sync::mpsc::Sender<ExportProgress>, message: &str) {
    eprintln!("[export] 整表导出失败");
    let _ = progress.send(ExportProgress::Failed {
        message: message.to_owned(),
    });
}

/// 取消回报：临时文件此时已删除，目标路径没有新文件。
fn report_export_cancelled(progress: &std::sync::mpsc::Sender<ExportProgress>, written: u64) {
    eprintln!("[export] 整表导出已取消：已写入 {written} 行，临时文件已删除");
    let _ = progress.send(ExportProgress::Cancelled { written });
}

/// 在后台打开一张表：浏览首页 + 读取主键，结果回到 worker 循环统一处理。
/// 取一页表数据（并回传主键：首次读元数据，翻页复用缓存）。
///
/// `primary_key = None` 表示这次要顺便读主键（打开/重新浏览）；
/// `Some(..)` 表示翻页/排序/筛选，复用已知主键，不重复读元数据。
fn spawn_open_table(
    client: BackendClient,
    sender: UnboundedSender<Command>,
    tab_id: TabId,
    browse: TableBrowse,
    primary_key: Option<Vec<String>>,
) {
    tokio::spawn(async move {
        let first_number = browse.query.offset.saturating_add(1);
        let result = async {
            let mut page = client
                .browse_table(&browse.object, &browse.query, first_number)
                .await?;
            if browse.refresh_current {
                let pager = crate::browse_view::PagerState::new(
                    page.offset,
                    page.page_size,
                    crate::browse_view::TotalInfo::from_proto(
                        page.total_kind,
                        page.total_rows,
                        page.total_skipped,
                    ),
                    page.has_more,
                    page.rows.len() as u64,
                );
                if let Some(offset) = pager.refresh_fallback() {
                    eprintln!(
                        "[data] 当前页越界：offset={}，仅回退一次到 {offset}",
                        page.offset
                    );
                    let query = BrowseQuery {
                        offset,
                        include_total: false,
                        ..browse.query.clone()
                    };
                    let mut fallback = client
                        .browse_table(&browse.object, &query, offset.saturating_add(1))
                        .await?;
                    if fallback.rows.len() as u64 == page.total_rows.saturating_sub(offset)
                        && !fallback.has_more
                    {
                        fallback.total_kind = page.total_kind;
                        fallback.total_rows = page.total_rows;
                    }
                    page = fallback;
                }
            }
            let primary_key = match primary_key {
                Some(primary_key) => primary_key,
                None => client
                    .get_primary_key(&browse.object)
                    .await?
                    .into_iter()
                    .map(|column| column.name)
                    .collect(),
            };
            Ok(OpenedTable { page, primary_key })
        }
        .await;
        let _ = sender.send(Command::Task(TaskUpdate::TableOpened {
            tab_id,
            browse,
            result,
        }));
    });
}

/// 断连清理：清空在途提交登记，并尽力让服务端在下一个行边界停下。
///
/// 登记**先**清空（之后再问「还有在途批次吗」一定是没有），取消是尽力而为：
/// 最多等 200 ms，绝不让断连流程卡在一个已经不健康的后端上。这也是「断连不留
/// 悬空登记」的唯一实现点，单测在 [`crate::submit_batch`]。
async fn abandon_submit_batch(
    submit: &mut SubmitRegistry,
    session: Option<&Session>,
    reason: &str,
) {
    let cleanup = submit.disconnect();
    let Some(query_id) = cleanup.cancel_query_id else {
        return;
    };
    eprintln!("[data] 断连清理：在途批次 {query_id} 登记已清空（{reason}），请求取消");
    let Some(client) = session.map(|session| session.client.clone()) else {
        return;
    };
    match tokio::time::timeout(
        Duration::from_millis(200),
        client.cancel_row_changes(&query_id),
    )
    .await
    {
        Ok(Ok(())) => eprintln!("[data] 断连清理：CancelRowChanges 已送达（query_id={query_id}）"),
        Ok(Err(failure)) => eprintln!(
            "[data] 断连清理：CancelRowChanges 失败（忽略）：[{}]",
            failure.code()
        ),
        Err(_) => eprintln!(
            "[data] 断连清理：CancelRowChanges 超时（忽略，后端即将终止，query_id={query_id}）"
        ),
    }
}

/// Retain the query ID until the matching release acknowledgement.
fn request_cursor_close(
    client: Option<&BackendClient>,
    tab_id: &str,
    query: &mut ActiveQuery,
    commands: &UnboundedSender<Command>,
) {
    if let Some(id) = query.query_id.as_deref() {
        query.closing = true;
        close_in_background(client, tab_id, id, Some(query.ordinal), commands);
    }
}

/// 后台补发 `Close`：释放游标，失败只记日志（幂等，不影响界面状态）。
fn close_in_background(
    client: Option<&BackendClient>,
    tab_id: &str,
    query_id: &str,
    ordinal: Option<u64>,
    commands_tx: &UnboundedSender<Command>,
) {
    let Some(client) = client.cloned() else {
        return;
    };
    let tab_id = tab_id.to_owned();
    let query_id = query_id.to_owned();
    let sender = commands_tx.clone();
    tokio::spawn(async move {
        let result = client.close_query(&query_id).await;
        if result.is_ok() {
            // 可观测证据：结果读完/取消后会真的释放游标，而不是只改界面状态。
            eprintln!(
                "[query] t=+{}ms 已 Close 游标 {query_id}（标签 {tab_id}）",
                crate::qa::elapsed_ms()
            );
        }
        let _ = sender.send(Command::Task(TaskUpdate::Closed {
            tab_id,
            ordinal,
            query_id,
            result,
        }));
    });
}

/// 尽力取消并关闭活动查询；断连场景下失败是正常的，只记录不冒泡。
async fn cleanup_query(client: &BackendClient, tab_id: &str, active: &mut Option<ActiveQuery>) {
    let Some(query) = active.take() else { return };
    let Some(query_id) = query.query_id else {
        // Execute 尚未返回：协议没有客户端查询 ID，此时无从取消；
        // `TaskUpdate::Executed` 分支会在返回后补发 Close。
        eprintln!(
            "[query] 断连清理：标签 {tab_id} 的活动查询尚无 query_id，跳过 Cancel/Close（协议缺口）"
        );
        return;
    };
    if !query.cancel_requested
        && let Err(error) = client.cancel_query(&query_id).await
    {
        eprintln!(
            "[query] 断连清理：标签 {tab_id} 的 Cancel 失败（忽略）：[{}]",
            error.code()
        );
    }
    if let Err(error) = client.close_query(&query_id).await {
        eprintln!(
            "[query] 断连清理：标签 {tab_id} 的 Close 失败（忽略）：[{}]",
            error.code()
        );
    }
}
/// 会话 ID 的短形式（日志与诊断用；完整值在 tooltip 里）。
fn short_session(session_id: &str) -> String {
    let head: String = session_id.chars().take(8).collect();
    if session_id.chars().count() > 8 {
        format!("{head}…")
    } else {
        head
    }
}

/// 执行握手：端点 → 版本校验 → Channel → `GetVersion` 核对。
async fn establish(
    supervisor: &mut BackendSupervisor,
    events: &Sender<Event>,
    cancel: &Arc<AtomicBool>,
) -> Result<Session, BackendError> {
    let progress = |stage: Stage| {
        let _ = events.try_send(Event::Stage(stage));
    };

    let info = supervisor.acquire(&progress).await?;
    if cancel.load(Ordering::Relaxed) {
        return Err(BackendError::Cancelled);
    }

    progress(Stage::Connecting);
    let client = until_cancelled(cancel, BackendClient::connect(&info)).await??;

    progress(Stage::VerifyingVersion);
    let version = until_cancelled(cancel, client.get_version()).await??;

    // 以 GetVersion 的返回为准再校验一次：端点文件可能被旧版后端写出。
    endpoint::ensure_protocol_compatible(&version.protocol_version)?;

    let version_mismatch = version.service_version != info.service_version;
    if version_mismatch {
        eprintln!(
            "[sqarvo-desktop] 版本不一致：端点记录 {}，GetVersion 返回 {}",
            info.service_version, version.service_version
        );
    }
    eprintln!(
        "[sqarvo-desktop] 握手完成：后端版本 {}，协议 {}，构建 {}",
        version.service_version, version.protocol_version, version.build_profile
    );

    // 驱动清单来自后端（`ListDrivers`），不在这里硬编码：后端多一个驱动，
    // 对话框下拉就多一项。读取失败不阻止握手（没有驱动也能看状态页），
    // 但必须记日志并在界面上如实反映「没有可用驱动」。
    let drivers = match until_cancelled(cancel, client.list_drivers()).await {
        Ok(Ok(drivers)) => {
            eprintln!(
                "[sqarvo-desktop] 已注册驱动：{}",
                if drivers.is_empty() {
                    "（无）".to_owned()
                } else {
                    drivers
                        .iter()
                        .map(|driver| format!("{} {}", driver.driver_id, driver.version))
                        .collect::<Vec<_>>()
                        .join("、")
                }
            );
            drivers
        }
        Ok(Err(error)) => {
            eprintln!("[sqarvo-desktop] 驱动列表读取失败：{}", error.short());
            Vec::new()
        }
        Err(error) => return Err(error),
    };

    Ok(Session {
        client,
        endpoint: info,
        version,
        version_mismatch,
        drivers,
    })
}

/// 本次已解析好的凭据引用。
struct PreparedCredential {
    /// 实际使用的引用；免凭据驱动为空。
    reference: String,
    /// 引用是本次新生成的（配置与对话框此前都没有）：失败时可以放心丢弃。
    created: bool,
}

/// 输入新密码时使用未发布的引用，避免覆盖其他共享档案仍使用的凭据。
async fn prepare_reference(
    client: &BackendClient,
    draft: &ConnectionDraft,
) -> Result<PreparedCredential, ConnectionFailure> {
    if !draft.needs_credential() {
        return Ok(PreparedCredential {
            reference: String::new(),
            created: false,
        });
    }
    let current = draft
        .credential_ref
        .as_deref()
        .filter(|value| !value.is_empty());
    if draft.has_password() {
        let reference = client.store_credential(None, &draft.password).await?;
        return Ok(PreparedCredential {
            reference,
            created: true,
        });
    }
    current
        .map(|reference| PreparedCredential {
            reference: reference.to_owned(),
            created: false,
        })
        .ok_or_else(|| ConnectionFailure::InvalidInput {
            message: crate::l10n::t("dialogs.profile_password_required").to_owned(),
        })
}

/// 尽力删除刚写入但没能用上的凭据，避免在密钥环里留下无人引用的条目。
///
/// 清理失败只记录错误码与文案，不影响用户看到的原始失败原因；没有引用
/// （SQLite 这类免凭据驱动）时什么都不做。
async fn discard_credential(client: &BackendClient, reference: &str) {
    if reference.is_empty() {
        return;
    }
    if let Err(error) = client.delete_credential(reference).await {
        eprintln!("[sqarvo-desktop] 清理未使用的凭据失败：[{}]", error.code());
    }
}

fn refresh_after_conflict<T>(result: &Result<T, ConnectionFailure>) -> bool {
    result.as_ref().is_err_and(|failure| {
        matches!(
            failure.code(),
            "profile.revision_conflict" | "profile.ambiguous_name" | "profile.not_found"
        )
    })
}

async fn send_profiles(
    events: &async_channel::Sender<Event>,
    client: &BackendClient,
    startup: bool,
) {
    let result = config::list_profiles(client).await;
    let _ = events.send(Event::ProfilesLoaded { startup, result }).await;
}

async fn inspect_sqlite_file(
    client: &BackendClient,
    file: SqliteFile,
    profiles: Vec<SavedConnection>,
) -> Result<Option<SavedConnection>, ConnectionFailure> {
    client
        .test_connection(file.probe_params(&file.path), "")
        .await?;
    let selected = file.identity.property();
    let identity = file.identity.clone();
    let (literal, backend_paths) = tokio::task::spawn_blocking(move || {
        let mut backend_paths = Vec::new();
        for profile in profiles {
            if profile
                .properties
                .get("file_identity")
                .is_some_and(|value| value != &selected)
            {
                continue;
            }
            if profile.file_path == ":memory:" {
                continue;
            }
            let path = std::path::Path::new(&profile.file_path);
            if !path.is_absolute() {
                backend_paths.push(profile);
            } else if identity.matches(path) {
                return (Some(profile), Vec::new());
            }
        }
        (None, backend_paths)
    })
    .await
    .map_err(|_| ConnectionFailure::backend_unavailable())?;
    if literal.is_some() {
        return Ok(literal);
    }
    // URI interpretation belongs to SQLite and relative paths use the backend's CWD.
    // Bound the whole comparison pass as well as the individual RPC.
    let limit = Duration::from_secs(4);
    tokio::time::timeout(limit, async {
        let mut unverified = false;
        for profile in backend_paths {
            match client
                .test_connection(file.probe_params(&profile.file_path), "")
                .await
            {
                Ok(_) => return Ok(Some(profile)),
                Err(error) if error.code() == "sqlite.file_changed" => {}
                Err(_) => unverified = true,
            }
        }
        if unverified {
            return Err(ConnectionFailure::Other {
                code: "sqlite.duplicate_unverified".into(),
                message: crate::l10n::t("dialogs.sqlite_open_duplicate_unverified").into(),
            });
        }
        Ok(None)
    })
    .await
    .map_err(|_| ConnectionFailure::timeout(crate::l10n::t("dialogs.sqlite_open_title"), limit))?
}

/// 「测试连接」：写凭据 → `TestConnection`。
async fn run_test(
    client: &BackendClient,
    draft: &ConnectionDraft,
) -> Result<TestReport, ConnectionFailure> {
    let prepared = prepare_reference(client, draft).await?;
    let mut result = client
        .test_connection(draft.params(&prepared.reference), &prepared.reference)
        .await;
    if prepared.created {
        discard_credential(client, &prepared.reference).await;
        if let Ok(report) = &mut result {
            report.credential_ref.clear();
        }
    }
    result
}

/// 「保存」更新共享档案，无需建立数据库会话。
async fn run_save_only(
    client: &BackendClient,
    draft: &ConnectionDraft,
) -> Result<SavedConnection, ConnectionFailure> {
    let prepared = prepare_reference(client, draft).await?;
    save_prepared_profile(client, draft, &prepared).await
}

async fn save_prepared_profile(
    client: &BackendClient,
    draft: &ConnectionDraft,
    prepared: &PreparedCredential,
) -> Result<SavedConnection, ConnectionFailure> {
    let result = config::save_profile(client, draft, &prepared.reference).await;
    // 只有服务端明确拒绝时，刚生成的引用才肯定没有发布。超时可能发生在提交之后。
    if prepared.created && refresh_after_conflict(&result) {
        discard_credential(client, &prepared.reference).await;
    }
    result
}

async fn run_save_and_connect(
    client: &BackendClient,
    draft: &ConnectionDraft,
) -> Result<ConnectOutcome, ConnectionFailure> {
    let prepared = prepare_reference(client, draft).await?;
    let reference = prepared.reference.clone();

    let report = match client
        .test_connection(draft.params(&reference), &reference)
        .await
    {
        Ok(report) => report,
        Err(failure) => {
            if prepared.created {
                discard_credential(client, &reference).await;
            }
            return Err(failure);
        }
    };

    let opened = match client
        .connect_database(draft.params(&reference), &draft.name)
        .await
    {
        Ok(opened) => opened,
        Err(failure) => {
            if prepared.created {
                discard_credential(client, &reference).await;
            }
            return Err(failure);
        }
    };
    let (connection_id, session_id, driver_id, capabilities) = (
        opened.connection_id,
        opened.session_id,
        opened.driver_id,
        opened.capabilities,
    );

    if let Some(identity) = draft.file_identity.clone() {
        let path = draft.file_path.clone();
        let matches = tokio::task::spawn_blocking(move || {
            let path = std::path::Path::new(&path);
            path.canonicalize().is_ok_and(|canonical| canonical == path) && identity.matches(path)
        })
        .await
        .unwrap_or(false);
        if !matches {
            let _ = disconnect_session(client, &connection_id).await;
            return Err(ConnectionFailure::sqlite_file_changed());
        }
    }
    let saved_profile = match save_prepared_profile(client, draft, &prepared).await {
        Ok(saved) => saved,
        Err(error) => {
            if let Err(cleanup_error) = disconnect_session(client, &connection_id).await {
                eprintln!("[connections] 关闭未保存档案的会话失败：{cleanup_error}");
            }
            return Err(error);
        }
    };

    let sessions = client.list_sessions().await.unwrap_or_else(|error| {
        // 连接已经成功，列表读取失败不该把结论改成「连接失败」。
        eprintln!("[sqarvo-desktop] 会话列表读取失败：[{}]", error.code());
        Vec::new()
    });

    Ok(ConnectOutcome {
        credential_ref: reference,
        connection_id,
        session_id,
        driver_id,
        server_version: report.server_version,
        latency_millis: report.latency_millis,
        sessions,
        capabilities,
        saved_profile: Some(saved_profile),
    })
}

/// 取消标志置位时提前放弃尚未完成的异步操作。
async fn until_cancelled<T>(
    cancel: &Arc<AtomicBool>,
    future: impl Future<Output = T>,
) -> Result<T, BackendError> {
    tokio::select! {
        value = future => Ok(value),
        () = wait_cancelled(cancel) => Err(BackendError::Cancelled),
    }
}

async fn wait_cancelled(cancel: &Arc<AtomicBool>) {
    while !cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(CANCEL_POLL_INTERVAL).await;
    }
}

fn snapshot(supervisor: &BackendSupervisor, session: &Session) -> ConnectedSnapshot {
    ConnectedSnapshot {
        service_version: session.version.service_version.clone(),
        protocol_version: session.version.protocol_version.clone(),
        build_profile: session.version.build_profile.clone(),
        transport: session.endpoint.transport_label(),
        endpoint_path: supervisor.endpoint_path().display().to_string(),
        backend_pid: session.endpoint.pid,
        companion: Companion {
            client: session.client.clone(),
            pid: session.endpoint.pid,
            process: process_handle(session.endpoint.pid),
        },
        endpoint_service_version: session.endpoint.service_version.clone(),
        version_mismatch: session.version_mismatch,
        started_by_frontend: supervisor.owns_backend(),
        drivers: session.drivers.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::query::{CellStyle, CellView, LimitReason};

    #[test]
    fn pooled_session_requires_the_saved_profile_and_its_connection_options() {
        let params = ConnectionParams {
            driver_id: "sqlite".to_owned(),
            host: ":memory:".to_owned(),
            properties: [("read_only".to_owned(), "false".to_owned())].into(),
            ..ConnectionParams::default()
        };
        let session = PooledSession {
            profile_id: "original".to_owned(),
            params: params.clone(),
            connection_id: String::new(),
            session_id: String::new(),
            driver: params.driver_id.clone(),
            capabilities: Vec::new(),
        };
        assert!(session.matches("original", &params));
        assert!(!session.matches("copy", &params));
        let mut read_only = params;
        read_only
            .properties
            .insert("read_only".to_owned(), "true".to_owned());
        assert!(!session.matches("original", &read_only));
    }

    // ---- 整表导出：取消登记（纯逻辑） ----

    #[tokio::test]
    async fn snapshot_eof_cleans_temporary_file_without_replacing_original() {
        use crate::proto::{
            common::v1::{ColumnMeta, ColumnValue, Row, ValueKind, column_value::Value},
            services::v1::{TableSnapshotEvent, TableSnapshotPage},
        };
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("existing.csv");
        std::fs::write(&target, b"original export").unwrap();
        let (progress, events) = std::sync::mpsc::channel();
        let output = TableExportOutput {
            target: target.clone(),
            options: FormatOptions::default(),
            sql: None,
            with_ddl: false,
            allow_overwrite: true,
            cancel: Arc::new(AtomicBool::new(false)),
            progress,
            cancel_after_rows: None,
        };
        let mut page = Some(TableSnapshotEvent {
            event: Some(table_snapshot_event::Event::Page(TableSnapshotPage {
                columns: vec![ColumnMeta {
                    name: "id".into(),
                    ..ColumnMeta::default()
                }],
                rows: vec![Row {
                    values: vec![ColumnValue {
                        kind: ValueKind::Int64 as i32,
                        value: Some(Value::Int64Value(1)),
                        ..ColumnValue::default()
                    }],
                }],
                ddl: None,
            })),
        });
        let mut tally = ExportTally::default();
        let result = write_snapshot_events(&output, &mut tally, async || {
            if page.is_none() {
                assert!(matches!(
                    events.try_recv(),
                    Ok(ExportProgress::Page { written: 1, .. })
                ));
                assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
                assert_eq!(std::fs::read(&target).unwrap(), b"original export");
            }
            Ok(page.take())
        })
        .await;
        assert_eq!(result.unwrap_err(), invalid_export_snapshot());
        assert_eq!(std::fs::read(&target).unwrap(), b"original export");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn export_runs_registers_and_removes_by_id() {
        let mut runs = ExportRuns::default();
        let token = Arc::new(AtomicBool::new(false));
        let id = runs.begin(Arc::clone(&token));
        assert_eq!(id, 1, "任务 ID 从 1 起");
        assert_eq!(runs.len(), 1);
        assert!(!token.load(Ordering::Relaxed), "登记时不得预先取消");
        runs.finish(id);
        assert_eq!(runs.len(), 0);
        // 重复摘除（迟到的回报）无副作用。
        runs.finish(id);
        assert_eq!(runs.len(), 0);
    }

    #[test]
    fn export_runs_cancel_all_is_idempotent() {
        let mut runs = ExportRuns::default();
        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));
        runs.begin(Arc::clone(&first));
        runs.begin(Arc::clone(&second));
        assert_eq!(runs.cancel_all(), 2);
        assert!(first.load(Ordering::Relaxed));
        assert!(second.load(Ordering::Relaxed));
        // 重复取消：不报错、不重复计数（返回值仍是在跑的任务数）。
        assert_eq!(runs.cancel_all(), 2);
        // 已结束的任务不再计入，也不会复活。
        let finished_token = Arc::new(AtomicBool::new(false));
        let id = runs.begin(Arc::clone(&finished_token));
        runs.finish(id);
        assert_eq!(runs.cancel_all(), 2);
        assert!(
            !finished_token.load(Ordering::Relaxed),
            "已摘除的任务不再被置位"
        );
    }

    #[test]
    fn export_runs_ids_are_distinct_per_start() {
        let mut runs = ExportRuns::default();
        let a = runs.begin(Arc::new(AtomicBool::new(false)));
        let b = runs.begin(Arc::new(AtomicBool::new(false)));
        assert_ne!(a, b);
        assert_eq!(runs.len(), 2);
        runs.finish(a);
        assert_eq!(runs.len(), 1, "只摘掉自己那一条");
    }

    fn row(number: u64) -> RowView {
        RowView {
            number,
            cells: vec![CellView {
                text: format!("row-{number}"),
                style: CellStyle::Normal,
                tooltip: String::new(),
                truncated: false,
            }],
            values: Vec::new(),
        }
    }

    fn ready_query(row_limit: u64) -> ActiveQuery {
        let mut query = ActiveQuery::new(ResultBudget {
            row_limit,
            byte_limit: u64::MAX,
        });
        // 模拟 Execute 已返回：有查询 ID、还有后续批次、没有批次在途。
        query.loading = false;
        query.has_more = true;
        query.query_id = Some("q-1".to_owned());
        query
    }

    #[test]
    fn cancel_after_preflight_failure_is_known_and_releases_the_unsent_run() {
        for cancelled in [true, false] {
            let mut query = ActiveQuery::new(ResultBudget {
                row_limit: 10,
                byte_limit: u64::MAX,
            });
            query.ordinal = 17;
            let failure = QueryFailure::Other {
                code: "sqlserver.database_unverified".to_owned(),
                message: "Database context could not be verified.".to_owned(),
            };
            // The failure reply has already been queued, but Cancel is handled first.
            query.cancel_requested = cancelled;
            let mut active = Some(query);
            let (ordinal, event) = settle_undispatched_run(&mut active, Some(failure)).unwrap();
            assert_eq!(ordinal, 17);
            assert!(active.is_none());
            if cancelled {
                assert!(matches!(event, QueryEvent::Rejected { cancelled: true }));
            } else {
                assert!(matches!(
                    event,
                    QueryEvent::Failed(QueryFailure::Other { .. })
                ));
            }
        }
    }

    #[test]
    fn fetch_is_blocked_once_the_result_limit_is_hit() {
        let mut query = ready_query(2);
        let mut rows: Vec<RowView> = (1..=5).map(row).collect();
        assert_eq!(query.meter.admit_prefix(&mut rows), 2);
        assert_eq!(rows.len(), 2);
        assert!(query.meter.is_stopped());
        assert_eq!(
            query.meter.stop().map(|stop| stop.reason),
            Some(LimitReason::Rows)
        );
        // 关键断言：超限后不再允许任何 FetchBatch。
        assert_eq!(
            fetch_block_reason(&query),
            Some("已达客户端结果集上限（result.limit_reached）")
        );
    }

    #[test]
    fn fetch_is_blocked_while_a_batch_is_in_flight() {
        let mut query = ready_query(1_000);
        query.loading = true;
        assert_eq!(fetch_block_reason(&query), Some("上一批仍在途（单批背压）"));
        query.loading = false;
        assert_eq!(fetch_block_reason(&query), None);
    }

    #[test]
    fn fetch_is_blocked_after_cancel_or_when_exhausted() {
        let mut query = ready_query(1_000);
        query.cancel_requested = true;
        assert_eq!(fetch_block_reason(&query), Some("查询已取消"));

        query.cancel_requested = false;
        query.has_more = false;
        assert_eq!(fetch_block_reason(&query), Some("没有更多批次"));

        query.has_more = true;
        query.query_id = None;
        assert_eq!(fetch_block_reason(&query), Some("查询 ID 尚未返回"));
    }

    #[tokio::test]
    async fn cancellation_waits_for_fetch_and_retains_unconfirmed_run() {
        let (sender, receiver) = async_channel::bounded(2);
        let mut query = ready_query(1_000);
        query.ordinal = 44;
        query.loading = true;
        query.cancel_requested = true;
        query.cancel_confirmed = Some(false);
        let mut active = Some(query);

        publish_cancel_outcome(&mut active, &sender, "tab-q1").await;
        assert!(receiver.try_recv().is_err());

        active.as_mut().unwrap().loading = false;
        publish_cancel_outcome(&mut active, &sender, "tab-q1").await;
        assert!(matches!(
            receiver.try_recv().unwrap(),
            Event::Query {
                ordinal: 44,
                event: QueryEvent::CancelUnconfirmed,
                ..
            }
        ));
        assert!(fetch_block_reason(active.as_ref().unwrap()).is_some());

        active.as_mut().unwrap().cancel_confirmed = Some(true);
        publish_cancel_outcome(&mut active, &sender, "tab-q1").await;
        assert!(matches!(
            receiver.try_recv().unwrap(),
            Event::Query {
                ordinal: 44,
                event: QueryEvent::Cancelled { .. },
                ..
            }
        ));
        assert!(active.is_none());
    }

    #[test]
    fn event_names_are_the_trace_vocabulary() {
        // 事件序列断言只依赖这些名字：改名即等于改变证据口径，必须被单测挡住。
        assert_eq!(QueryEvent::Cancelled { note: None }.name(), "cancelled");
        assert_eq!(
            QueryEvent::Batch {
                statement_index: 0,
                rows: Vec::new(),
                has_more: false,
                complete: false,
                elapsed: Duration::ZERO,
                loaded: 0,
            }
            .name(),
            "batch"
        );
        // #118 起翻页复用 `Opened`（offset 分页每次替换整页），不再有独立的 `Page` 事件。
        assert_eq!(
            TableEvent::Transaction(TxnSnapshot::none()).name(),
            "transaction"
        );
    }

    #[test]
    fn meter_accumulates_across_batches() {
        let mut query = ready_query(3);
        let mut first: Vec<RowView> = (1..=2).map(row).collect();
        assert_eq!(query.meter.admit_prefix(&mut first), 2);
        query.loaded += 2;

        let mut second: Vec<RowView> = (3..=6).map(row).collect();
        assert_eq!(query.meter.admit_prefix(&mut second), 1);
        assert_eq!(second.len(), 1);
        query.loaded += 1;

        assert_eq!(query.meter.stop().map(|stop| stop.rows), Some(3));
        assert_eq!(query.loaded, 3);
        assert!(query.meter.is_stopped());
    }

    /// #190：构造一条语句摘要（测试用）。
    fn statement(index: u32, has_result_set: bool) -> StatementView {
        StatementView {
            index,
            preview: format!("SELECT {index}"),
            columns: Vec::new(),
            rows_affected: if has_result_set { 0 } else { 3 },
            has_result_set,
            elapsed_millis: 5,
        }
    }

    #[test]
    fn cursors_track_each_statement_independently() {
        // SELECT(0) + UPDATE(1) + SELECT(2)：首批属于语句 0，语句 2 尚未首拉。
        let mut query = ready_query(1_000);
        query.page_token = "token-0".to_owned();
        query.loaded = 5;
        query.init_cursors(&[statement(0, true), statement(1, false), statement(2, true)]);
        assert_eq!(query.current, 0);
        assert_eq!(query.cursors.len(), 3);
        assert_eq!(query.cursors[0].page_token, "token-0");
        assert!(query.cursors[0].started);
        // 写语句没有游标可言：续拉判定会拦住。
        assert!(!query.cursors[1].has_more);
        // 语句 2 未首拉：空 token + has_more（服务端允许 delivered=0 时空 token 首拉）。
        assert_eq!(query.cursors[2].page_token, "");
        assert!(!query.cursors[2].has_more);
        assert!(!query.cursors[2].started);

        // 切到语句 2：镜像字段跟着走，FetchNext 会带 statement_index=2 + 空 token。
        query.current = 2;
        query.sync_current();
        assert_eq!(query.page_token, "");
        assert!(query.has_more);
        assert_eq!(query.loaded, 0);
        assert_eq!(fetch_block_reason(&query), None);

        // 语句 2 拉完一批：写回它自己的游标，语句 0 的进度不受影响。
        query.page_token = "token-2".to_owned();
        query.loaded = 7;
        query.has_more = false;
        if let Some(cursor) = query.cursors.get_mut(2) {
            cursor.page_token = query.page_token.clone();
            cursor.has_more = false;
            cursor.loaded = 7;
            cursor.started = true;
        }
        // 切回语句 0：从它自己的 token/行数续拉，不丢已加载行。
        query.current = 0;
        query.sync_current();
        assert_eq!(query.page_token, "token-0");
        assert_eq!(query.loaded, 5);
        assert!(query.has_more);
        // 语句 2 已读完：切回去也不允许再拉。
        query.current = 2;
        query.sync_current();
        assert_eq!(fetch_block_reason(&query), Some("没有更多批次"));
    }

    #[test]
    fn single_statement_cursor_mirrors_the_legacy_fields() {
        // 单语句：cursors 只有一项，current 恒 0，镜像与旧字段完全一致。
        let mut query = ready_query(1_000);
        query.page_token = "only".to_owned();
        query.loaded = 42;
        query.init_cursors(&[statement(0, true)]);
        assert_eq!(query.current, 0);
        assert_eq!(query.cursors.len(), 1);
        assert_eq!(query.cursors[0].page_token, "only");
        assert_eq!(query.cursors[0].loaded, 42);
        assert!(query.cursors[0].has_more);
        query.sync_current();
        assert_eq!(query.page_token, "only");
        assert_eq!(query.loaded, 42);
        assert!(query.has_more);
    }

    #[test]
    fn all_write_script_has_no_result_cursor() {
        // 全写脚本：没有结果集语句，current 回落 0，所有游标 has_more=false。
        let mut query = ready_query(1_000);
        query.has_more = false;
        query.init_cursors(&[statement(0, false), statement(1, false)]);
        assert_eq!(query.current, 0);
        assert!(query.cursors.iter().all(|cursor| !cursor.has_more));
        assert_eq!(fetch_block_reason(&query), Some("没有更多批次"));
    }
}
